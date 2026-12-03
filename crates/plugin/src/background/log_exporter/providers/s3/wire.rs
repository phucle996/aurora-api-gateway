use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_etp::EtpInstance;
use ring::digest;

use crate::background::log_exporter::config::{S3Compression, S3TargetConfig};
use crate::background::wire::{Http1Outcome, exchange_http1, validate_http_header_pair};
use crate::error::PluginError;
use crate::wire_baked::{format_amz_timestamps_bytes, format_hex64};

use super::format::compress_object;
use super::sigv4::SigV4Signer;

pub(super) struct S3WireState {
    etp: Arc<EtpInstance>,
    signer: SigV4Signer,
    uri_prefix: Vec<u8>,
    session_token: Option<String>,
    compression: S3Compression,
    request_timeout: Duration,
    zstd_comp: Option<zstd::bulk::Compressor<'static>>,
    seq: u64,
    uri_buf: Vec<u8>,
    head_buf: Vec<u8>,
    compress_buf: Vec<u8>,
    resp_buf: Vec<u8>,
}

impl S3WireState {
    pub(super) fn new(etp: Arc<EtpInstance>, cfg: &S3TargetConfig) -> Result<Self, PluginError> {
        let etp_cfg = etp.s3_config()?;
        validate_http_header_pair("Host", &etp_cfg.host_header, "S3")?;
        if let Some(tok) = &etp_cfg.session_token {
            validate_http_header_pair("x-amz-security-token", tok, "S3")?;
        }
        let signer = SigV4Signer::new(
            &etp_cfg.access_key_id,
            &etp_cfg.secret_access_key,
            &etp_cfg.region,
            &etp_cfg.host_header,
        );

        let trimmed_prefix = cfg.prefix.trim_matches('/');
        let mut uri_prefix = Vec::with_capacity(etp_cfg.bucket.len() + trimmed_prefix.len() + 2);
        if etp_cfg.force_path_style && !etp_cfg.bucket.is_empty() {
            uri_prefix.push(b'/');
            uri_prefix.extend_from_slice(etp_cfg.bucket.as_bytes());
        }
        if !trimmed_prefix.is_empty() {
            uri_prefix.push(b'/');
            uri_prefix.extend_from_slice(trimmed_prefix.as_bytes());
        }

        let zstd_comp = if matches!(cfg.compression, S3Compression::Zstd) {
            zstd::bulk::Compressor::new(3).ok()
        } else {
            None
        };
        let session_token = etp_cfg.session_token.clone();

        Ok(Self {
            etp,
            signer,
            uri_prefix,
            session_token,
            compression: cfg.compression,
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            zstd_comp,
            seq: 0,
            uri_buf: Vec::with_capacity(128),
            head_buf: Vec::with_capacity(1024),
            compress_buf: Vec::new(),
            resp_buf: Vec::with_capacity(2048),
        })
    }
}

pub(super) async fn upload_batch(
    state: &mut S3WireState,
    ndjson_payload: &[u8],
) -> Result<u16, PluginError> {
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let amz_timestamps = format_amz_timestamps_bytes(unix_secs);
    let amz_date = &amz_timestamps.1;
    state.seq = state.seq.wrapping_add(1);
    let seq = state.seq;

    let (wire_len, ext) = {
        let (compressed, ext) = compress_object(
            ndjson_payload,
            state.compression,
            &mut state.zstd_comp,
            &mut state.compress_buf,
        )
        .map_err(|e| PluginError::Http(format!("S3 compression error: {e}")))?;
        (compressed.len(), ext)
    };
    let wire_bytes: &[u8] = match state.compression {
        S3Compression::None => ndjson_payload,
        S3Compression::Zstd | S3Compression::Gzip => state.compress_buf.as_slice(),
    };

    state.uri_buf.clear();
    state.uri_buf.extend_from_slice(&state.uri_prefix);
    state.uri_buf.extend_from_slice(b"/year=");
    state.uri_buf.extend_from_slice(&amz_date[0..4]);
    state.uri_buf.extend_from_slice(b"/month=");
    state.uri_buf.extend_from_slice(&amz_date[4..6]);
    state.uri_buf.extend_from_slice(b"/day=");
    state.uri_buf.extend_from_slice(&amz_date[6..8]);
    state.uri_buf.extend_from_slice(b"/hour=");
    state.uri_buf.extend_from_slice(&amz_date[9..11]);
    state.uri_buf.extend_from_slice(b"/velda-");
    fast_write_u64(&mut state.uri_buf, unix_secs);
    state.uri_buf.push(b'-');
    fast_write_u64(&mut state.uri_buf, seq);
    state.uri_buf.push(b'.');
    state.uri_buf.extend_from_slice(ext.as_bytes());

    let mut payload_hex = [0u8; 64];
    let payload_digest = digest::digest(&digest::SHA256, wire_bytes);
    if let Ok(arr) = <&[u8; 32]>::try_from(payload_digest.as_ref()) {
        format_hex64(arr, &mut payload_hex);
    }

    state.signer.write_signed_put_headers(
        &state.uri_buf,
        wire_len,
        &payload_hex,
        &amz_timestamps,
        state.session_token.as_deref(),
        &mut state.head_buf,
    );

    let mut etp_lease = state
        .etp
        .acquire()
        .await
        .map_err(|e| PluginError::Http(format!("S3 ETP acquire error: {e}")))?;
    let lease = etp_lease.s3()?;
    let timeout_ms = u64::try_from(state.request_timeout.as_millis()).unwrap_or(u64::MAX);

    for attempt in 0..2 {
        match exchange_http1(
            &mut **lease,
            &state.head_buf,
            wire_bytes,
            &mut state.resp_buf,
            state.request_timeout,
            "S3",
            |_, _| {},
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
                return Ok(status);
            }
            Http1Outcome::RetryableIo(err) if attempt == 0 => {
                if let Err(rec_err) = lease.reconnect().await {
                    lease.recreate_in_background();
                    return Err(PluginError::Http(format!(
                        "S3 reconnect failed after {err}: {rec_err}"
                    )));
                }
            }
            Http1Outcome::RetryableIo(err) => {
                lease.recreate_in_background();
                return Err(PluginError::Http(format!("S3 PUT error: {err}")));
            }
            Http1Outcome::Protocol(msg) => {
                lease.recreate_in_background();
                return Err(PluginError::Http(msg));
            }
            Http1Outcome::Timeout => {
                lease.recreate_in_background();
                return Err(PluginError::Http(format!(
                    "S3 PUT timed out after {timeout_ms} ms"
                )));
            }
        }
    }

    lease.recreate_in_background();
    Err(PluginError::Http(format!(
        "S3 PUT failed after reconnect retry on ETP '{}'",
        state.etp.id
    )))
}
