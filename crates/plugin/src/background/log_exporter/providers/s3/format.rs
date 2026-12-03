use std::io::Write;

use aurora_engine::lut::decimal::{fast_write_u16_ptr, fast_write_u64_ptr};
use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_observability::TelemetryBatch;
use flate2::Compression;
use flate2::write::GzEncoder;

use crate::background::log_exporter::config::S3Compression;
use crate::background::wire::{prefetch_telemetry_record, write_json_escaped_ptr};

const MAX_ROW_BYTES: usize = 512 + 184 * 6;

const JSON_PREFIX: &[u8] = b"{\"timestamp\":";
const JSON_REQ_ID: &[u8] = b",\"request_id\":";
const JSON_DURATION: &[u8] = b",\"duration_ns\":";
const JSON_GW_DURATION: &[u8] = b",\"gateway_duration_ns\":";
const JSON_UP_DURATION: &[u8] = b",\"upstream_duration_ns\":";
const JSON_PEER_IP: &[u8] = b",\"peer_ip\":\"";
const JSON_ROUTE_ID: &[u8] = b"\",\"route_id\":";
const JSON_HTTP_STATUS: &[u8] = b",\"http_status\":";
const JSON_SOURCE: &[u8] = b",\"source\":\"";
const JSON_METHOD: &[u8] = b"\",\"method\":\"";
const JSON_URL: &[u8] = b"\",\"url\":\"";
const JSON_BYTES_RX: &[u8] = b"\",\"bytes_rx\":";
const JSON_BYTES_TX: &[u8] = b",\"bytes_tx\":";
const JSON_SUFFIX: &[u8] = b"}\n";

#[inline(never)]
pub(super) fn format_ndjson(batches: &[TelemetryBatch], out: &mut Vec<u8>) -> usize {
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    out.reserve(total_recs * 384);
    let mut count = 0;

    for batch in batches {
        let recs = batch.as_ref();
        for (idx, rec) in recs.iter().enumerate() {
            prefetch_telemetry_record(recs, idx + 4);

            count += 1;
            out.reserve(MAX_ROW_BYTES);

            // SAFETY: MAX_ROW_BYTES exceeds worst-case escaped TelemetryRecord JSON line length.
            unsafe {
                let base_ptr = out.as_mut_ptr();
                let mut ptr = base_ptr.add(out.len());

                core::ptr::copy_nonoverlapping(JSON_PREFIX.as_ptr(), ptr, JSON_PREFIX.len());
                ptr = ptr.add(JSON_PREFIX.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.ingress_time_nanos));

                core::ptr::copy_nonoverlapping(JSON_REQ_ID.as_ptr(), ptr, JSON_REQ_ID.len());
                ptr = ptr.add(JSON_REQ_ID.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.request_id));

                core::ptr::copy_nonoverlapping(JSON_DURATION.as_ptr(), ptr, JSON_DURATION.len());
                ptr = ptr.add(JSON_DURATION.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.duration_ns));

                core::ptr::copy_nonoverlapping(
                    JSON_GW_DURATION.as_ptr(),
                    ptr,
                    JSON_GW_DURATION.len(),
                );
                ptr = ptr.add(JSON_GW_DURATION.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.gateway_duration_ns));

                core::ptr::copy_nonoverlapping(
                    JSON_UP_DURATION.as_ptr(),
                    ptr,
                    JSON_UP_DURATION.len(),
                );
                ptr = ptr.add(JSON_UP_DURATION.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.upstream_duration_ns));

                core::ptr::copy_nonoverlapping(JSON_PEER_IP.as_ptr(), ptr, JSON_PEER_IP.len());
                ptr = ptr.add(JSON_PEER_IP.len());
                ptr = ptr.add(fast_write_ip_ptr(ptr, rec.peer_ip));

                core::ptr::copy_nonoverlapping(JSON_ROUTE_ID.as_ptr(), ptr, JSON_ROUTE_ID.len());
                ptr = ptr.add(JSON_ROUTE_ID.len());
                ptr = ptr.add(fast_write_u16_ptr(ptr, rec.route_id));

                core::ptr::copy_nonoverlapping(
                    JSON_HTTP_STATUS.as_ptr(),
                    ptr,
                    JSON_HTTP_STATUS.len(),
                );
                ptr = ptr.add(JSON_HTTP_STATUS.len());
                ptr = ptr.add(fast_write_u16_ptr(ptr, rec.http_status));

                core::ptr::copy_nonoverlapping(JSON_SOURCE.as_ptr(), ptr, JSON_SOURCE.len());
                ptr = ptr.add(JSON_SOURCE.len());
                let src = rec.response_source.as_str().as_bytes();
                core::ptr::copy_nonoverlapping(src.as_ptr(), ptr, src.len());
                ptr = ptr.add(src.len());

                core::ptr::copy_nonoverlapping(JSON_METHOD.as_ptr(), ptr, JSON_METHOD.len());
                ptr = ptr.add(JSON_METHOD.len());
                let meth = rec.method.as_bytes();
                core::ptr::copy_nonoverlapping(meth.as_ptr(), ptr, meth.len());
                ptr = ptr.add(meth.len());

                core::ptr::copy_nonoverlapping(JSON_URL.as_ptr(), ptr, JSON_URL.len());
                ptr = ptr.add(JSON_URL.len());
                ptr = ptr.add(write_json_escaped_ptr(ptr, rec.url().as_bytes()));

                core::ptr::copy_nonoverlapping(JSON_BYTES_RX.as_ptr(), ptr, JSON_BYTES_RX.len());
                ptr = ptr.add(JSON_BYTES_RX.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_rx as u64));

                core::ptr::copy_nonoverlapping(JSON_BYTES_TX.as_ptr(), ptr, JSON_BYTES_TX.len());
                ptr = ptr.add(JSON_BYTES_TX.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_tx as u64));

                core::ptr::copy_nonoverlapping(JSON_SUFFIX.as_ptr(), ptr, JSON_SUFFIX.len());
                ptr = ptr.add(JSON_SUFFIX.len());

                out.set_len(ptr as usize - base_ptr as usize);
            }
        }
    }

    count
}

pub(super) fn compress_object<'a>(
    raw: &'a [u8],
    compression: S3Compression,
    zstd_comp: &mut Option<zstd::bulk::Compressor<'static>>,
    out: &'a mut Vec<u8>,
) -> std::io::Result<(&'a [u8], &'static str)> {
    match compression {
        S3Compression::Zstd => {
            if zstd_comp.is_none() {
                *zstd_comp = Some(zstd::bulk::Compressor::new(3)?);
            }
            let comp = match zstd_comp.as_mut() {
                Some(comp) => comp,
                None => return Ok((raw, "jsonl")),
            };
            let bound = zstd::zstd_safe::compress_bound(raw.len());
            out.resize(bound, 0);
            let written = comp.compress_to_buffer(raw, out)?;
            out.truncate(written);
            Ok((out.as_slice(), "jsonl.zst"))
        }
        S3Compression::Gzip => {
            out.clear();
            let mut enc = GzEncoder::new(out, Compression::fast());
            enc.write_all(raw)?;
            let buf = enc.finish()?;
            Ok((buf.as_slice(), "jsonl.gz"))
        }
        S3Compression::None => Ok((raw, "jsonl")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};

    #[test]
    fn format_ndjson_test() {
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_732_011_000_123_456_789;
        rec.request_id = 42;
        rec.duration_ns = 12_500;
        rec.gateway_duration_ns = 2_500;
        rec.upstream_duration_ns = 10_000;
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_C0A8_010A;
        rec.route_id = 7;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.bytes_rx = 64;
        rec.bytes_tx = 256;
        rec.set_url("/v1/items?a=\"1\"");

        let batch = TelemetryBatch::from_arc(Arc::new([rec]));
        let mut out = Vec::new();
        let count = format_ndjson(&[batch], &mut out);
        assert_eq!(count, 1);

        let doc: serde_json::Value =
            serde_json::from_str(std::str::from_utf8(&out).unwrap().trim_end()).unwrap();
        assert_eq!(doc["request_id"], 42);
        assert_eq!(doc["http_status"], 200);
        assert_eq!(doc["source"], "upstream");
        assert_eq!(doc["gateway_duration_ns"], 2_500);
        assert_eq!(doc["upstream_duration_ns"], 10_000);
        assert_eq!(doc["peer_ip"], "192.168.1.10");
        assert_eq!(doc["url"], "/v1/items?a=\"1\"");
    }
}
