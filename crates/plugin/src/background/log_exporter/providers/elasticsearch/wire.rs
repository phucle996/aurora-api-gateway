use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_etp::elasticsearch::ElasticsearchEtpConfig;
use aurora_etp::{EtpError, EtpInstance};

use crate::background::log_exporter::config::{ElasticsearchTargetConfig, EsCompression};
use crate::background::wire::{
    Http1Outcome, encode_basic_auth, exchange_http1, validate_http_header_pair,
};
use crate::error::PluginError;

#[cold]
#[inline(never)]
fn invalid_pipeline_err(pipeline: &str) -> PluginError {
    PluginError::Config(format!(
        "Invalid Elasticsearch pipeline query parameter '{pipeline}'"
    ))
}

#[cold]
#[inline(never)]
fn protocol_err(msg: String) -> EtpError {
    EtpError::Io(Error::new(ErrorKind::InvalidData, msg))
}

#[cold]
#[inline(never)]
fn timeout_err(id: &str, timeout_ms: u64) -> EtpError {
    EtpError::Timeout {
        id: id.to_string(),
        timeout_ms,
    }
}

#[cold]
#[inline(never)]
pub(super) fn bake_bulk_prefix(
    etp_cfg: &ElasticsearchEtpConfig,
    plugin_cfg: &ElasticsearchTargetConfig,
) -> Result<Box<[u8]>, PluginError> {
    validate_http_header_pair("Host", &etp_cfg.host_header, "Elasticsearch")?;
    let bulk_path = match &plugin_cfg.pipeline {
        Some(p) => {
            if p.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0' | b' ')) {
                return Err(invalid_pipeline_err(p));
            }
            format!("{}/_bulk?pipeline={p}", etp_cfg.base_path)
        }
        None => format!("{}/_bulk", etp_cfg.base_path),
    };
    let encoding_hdr = match plugin_cfg.compression {
        EsCompression::Gzip => "Content-Encoding: gzip\r\n",
        EsCompression::None => "",
    };
    let auth_header = if let Some(key) = &etp_cfg.api_key {
        validate_http_header_pair("Authorization", key, "Elasticsearch")?;
        format!("Authorization: ApiKey {key}\r\n")
    } else if let Some(basic) = &etp_cfg.basic_auth {
        let encoded = encode_basic_auth(basic);
        validate_http_header_pair("Authorization", encoded.as_ref(), "Elasticsearch")?;
        format!("Authorization: Basic {encoded}\r\n")
    } else if let Some(token) = &etp_cfg.bearer_token {
        validate_http_header_pair("Authorization", token, "Elasticsearch")?;
        format!("Authorization: Bearer {token}\r\n")
    } else {
        String::new()
    };

    Ok(format!(
        "POST {bulk_path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-ndjson\r\n\
         {encoding_hdr}{auth_header}Connection: keep-alive\r\nContent-Length: ",
        etp_cfg.host_header,
    )
    .into_bytes()
    .into_boxed_slice())
}

fn scan_bulk_errors(
    err_tail: &mut [u8; 12],
    err_tail_len: &mut usize,
    has_errors: &mut bool,
    chunk: &[u8],
) {
    if *has_errors || chunk.is_empty() {
        return;
    }
    const NEEDLE: &[u8; 13] = b"\"errors\":true";
    let mut seam = [0u8; 24];
    let tail_keep = (*err_tail_len).min(12);
    let head_take = chunk.len().min(12);
    if let (Some(dst), Some(src)) = (seam.get_mut(..tail_keep), err_tail.get(..tail_keep)) {
        dst.copy_from_slice(src);
    }
    if let (Some(dst), Some(src)) = (
        seam.get_mut(tail_keep..tail_keep + head_take),
        chunk.get(..head_take),
    ) {
        dst.copy_from_slice(src);
    }
    if let Some(seam_slice) = seam.get(..tail_keep + head_take)
        && seam_slice.windows(13).any(|w| w == NEEDLE)
    {
        *has_errors = true;
        return;
    }
    if chunk.len() >= 13 {
        if chunk.windows(13).any(|w| w == NEEDLE) {
            *has_errors = true;
            return;
        }
        if let (Some(dst), Some(src)) = (err_tail.get_mut(..12), chunk.get(chunk.len() - 12..)) {
            dst.copy_from_slice(src);
        }
        *err_tail_len = 12;
    } else {
        let total = tail_keep + chunk.len();
        if total >= 12 {
            if let Some(src) = seam.get(total - 12..total) {
                err_tail.copy_from_slice(src);
            }
            *err_tail_len = 12;
        } else {
            if let (Some(dst), Some(src)) = (err_tail.get_mut(..total), seam.get(..total)) {
                dst.copy_from_slice(src);
            }
            *err_tail_len = total;
        }
    }
}

pub(super) async fn push_bulk_payload(
    etp: &Arc<EtpInstance>,
    prebaked_prefix: &[u8],
    head_buf: &mut Vec<u8>,
    wire_payload: &[u8],
    resp_buf: &mut Vec<u8>,
    request_timeout: Duration,
) -> Result<(u16, bool), EtpError> {
    head_buf.clear();
    head_buf.extend_from_slice(prebaked_prefix);
    fast_write_u64(head_buf, wire_payload.len() as u64);
    head_buf.extend_from_slice(b"\r\n\r\n");

    let mut etp_lease = etp.acquire().await?;
    let lease = etp_lease.elasticsearch()?;
    let timeout_ms = u64::try_from(request_timeout.as_millis()).unwrap_or(u64::MAX);

    for attempt in 0..2 {
        let mut err_tail = [0u8; 12];
        let mut err_tail_len = 0usize;
        let mut has_errors = false;

        match exchange_http1(
            &mut **lease,
            head_buf,
            wire_payload,
            resp_buf,
            request_timeout,
            "Elasticsearch",
            |_, chunk| {
                scan_bulk_errors(&mut err_tail, &mut err_tail_len, &mut has_errors, chunk);
            },
        )
        .await
        {
            Http1Outcome::Response {
                status,
                close_after,
            } => {
                if close_after || status >= 500 {
                    lease.recreate_in_background();
                }
                return Ok((status, has_errors));
            }
            Http1Outcome::RetryableIo(_) if attempt == 0 => {
                if let Err(rec_err) = lease.reconnect().await {
                    lease.recreate_in_background();
                    return Err(rec_err);
                }
            }
            Http1Outcome::RetryableIo(err) => {
                lease.recreate_in_background();
                return Err(EtpError::Io(err));
            }
            Http1Outcome::Protocol(msg) => {
                lease.recreate_in_background();
                return Err(protocol_err(msg));
            }
            Http1Outcome::Timeout => {
                lease.recreate_in_background();
                return Err(timeout_err(&etp.id, timeout_ms));
            }
        }
    }

    lease.recreate_in_background();
    Err(timeout_err(&etp.id, timeout_ms))
}
