mod format;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_observability::TelemetryBatch;
use flate2::{Compress, Compression, Crc, FlushCompress, Status};

use crate::background::log_exporter::config::{ElasticsearchTargetConfig, EsCompression};
use crate::error::PluginError;

use self::format::{format_bulk_ndjson, prebake_bulk_action_line};

const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0x04, 0xff];

#[cold]
#[inline(never)]
fn init_gzip_compress() -> Compress {
    Compress::new(Compression::fast(), false)
}

#[cold]
#[inline(never)]
fn gzip_encode_err(msg: &'static str) -> PluginError {
    PluginError::Http(msg.to_string())
}

#[cold]
#[inline(never)]
fn push_failed_err(err: aurora_etp::EtpError) -> PluginError {
    PluginError::Http(format!("Elasticsearch push failed: {err}"))
}

#[cold]
#[inline(never)]
fn bulk_http_status_err(status: u16, records: usize) -> PluginError {
    PluginError::Http(format!(
        "Elasticsearch _bulk returned HTTP {status} for {records} records"
    ))
}

struct EsGzipCompressor {
    deflate: Option<Compress>,
    crc: Crc,
}

impl EsGzipCompressor {
    fn new(compression: EsCompression) -> Self {
        let deflate = match compression {
            EsCompression::Gzip => Some(init_gzip_compress()),
            EsCompression::None => None,
        };
        Self {
            deflate,
            crc: Crc::new(),
        }
    }

    #[inline(never)]
    fn compress(&mut self, raw: &[u8], out: &mut Vec<u8>) -> Result<(), PluginError> {
        let deflate = self.deflate.get_or_insert_with(init_gzip_compress);
        deflate.reset();
        self.crc.reset();
        self.crc.update(raw);

        out.clear();
        out.reserve(GZIP_HEADER.len() + raw.len() / 2 + 64);
        out.extend_from_slice(&GZIP_HEADER);

        let mut in_offset = 0usize;
        loop {
            if out.len() == out.capacity() {
                out.reserve(raw.len().saturating_sub(in_offset).max(4096));
            }
            let before_in = deflate.total_in();
            let before_out = out.len();
            let status = deflate
                .compress_vec(&raw[in_offset..], out, FlushCompress::Finish)
                .map_err(|_| gzip_encode_err("ES gzip compress_vec failed"))?;
            in_offset += (deflate.total_in() - before_in) as usize;
            match status {
                Status::StreamEnd => break,
                Status::Ok | Status::BufError => {
                    if out.len() == out.capacity() || out.len() == before_out {
                        out.reserve(raw.len().saturating_sub(in_offset).max(4096));
                    }
                }
            }
        }

        out.extend_from_slice(&self.crc.sum().to_le_bytes());
        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        Ok(())
    }
}

pub(in crate::background::log_exporter) struct ElasticsearchLogProvider {
    etp: Arc<EtpInstance>,
    compression: EsCompression,
    pub(in crate::background::log_exporter) max_drain_batches: usize,
    pub(in crate::background::log_exporter) flush_interval_ms: u64,
    request_timeout: Duration,
    prebaked_head_prefix: Box<[u8]>,
    prebaked_action: Box<[u8]>,
    head_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    compress_buf: Vec<u8>,
    compressor: EsGzipCompressor,
    resp_buf: Vec<u8>,
}

impl ElasticsearchLogProvider {
    pub(in crate::background::log_exporter) fn new(
        etp: Arc<EtpInstance>,
        cfg: &ElasticsearchTargetConfig,
    ) -> Result<Self, PluginError> {
        let etp_cfg = etp.elasticsearch_config()?;
        let index = match cfg.index.trim() {
            "" => etp_cfg
                .index
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("velda-logs"),
            explicit => explicit,
        };
        let prebaked_head_prefix = wire::bake_bulk_prefix(etp_cfg, cfg)?;
        let prebaked_action = prebake_bulk_action_line(cfg.op_type, index);
        let head_cap = prebaked_head_prefix.len() + 32;
        let compress_buf = match cfg.compression {
            EsCompression::Gzip => Vec::with_capacity(64 * 1024),
            EsCompression::None => Vec::new(),
        };

        Ok(Self {
            etp,
            compression: cfg.compression,
            max_drain_batches: cfg.max_drain_batches.clamp(1, 4096),
            flush_interval_ms: cfg.flush_interval_ms.max(10),
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            prebaked_head_prefix,
            prebaked_action,
            head_buf: Vec::with_capacity(head_cap),
            payload_buf: Vec::with_capacity(128 * 1024),
            compress_buf,
            compressor: EsGzipCompressor::new(cfg.compression),
            resp_buf: Vec::with_capacity(1024),
        })
    }

    pub(in crate::background::log_exporter) fn name(&self) -> &'static str {
        "elasticsearch"
    }

    pub(in crate::background::log_exporter) async fn flush_batches(
        &mut self,
        batches: &[TelemetryBatch],
    ) -> Result<usize, PluginError> {
        self.payload_buf.clear();
        let encoded = format_bulk_ndjson(batches, &self.prebaked_action, &mut self.payload_buf);
        if encoded == 0 || self.payload_buf.is_empty() {
            return Ok(0);
        }

        let wire_payload: &[u8] = match self.compression {
            EsCompression::Gzip => {
                self.compressor
                    .compress(&self.payload_buf, &mut self.compress_buf)?;
                &self.compress_buf
            }
            EsCompression::None => &self.payload_buf,
        };

        let (status, has_errors) = wire::push_bulk_payload(
            &self.etp,
            &self.prebaked_head_prefix,
            &mut self.head_buf,
            wire_payload,
            &mut self.resp_buf,
            self.request_timeout,
        )
        .await
        .map_err(push_failed_err)?;

        if (200..300).contains(&status) {
            if has_errors {
                tracing::warn!(
                    etp_id = %self.etp.id,
                    records = encoded,
                    "Elasticsearch _bulk reported partial item errors"
                );
            }
            Ok(encoded)
        } else {
            Err(bulk_http_status_err(status, encoded))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn compress_gzip() {
        let sample = b"{\"index\":{}}\n{\"route\":\"orders-api\",\"http_status\":200}\n".repeat(32);
        let mut comp = EsGzipCompressor::new(EsCompression::Gzip);
        let mut out = Vec::new();
        comp.compress(&sample, &mut out).unwrap();
        assert_eq!(&out[0..2], &[0x1f, 0x8b]);
        assert!(out.len() < sample.len());

        let mut dec = flate2::read::GzDecoder::new(out.as_slice());
        let mut decoded = Vec::new();
        dec.read_to_end(&mut decoded).unwrap();
        assert_eq!(decoded, sample);
    }
}
