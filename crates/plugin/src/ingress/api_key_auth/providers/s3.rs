//! Amazon S3 / MinIO / Cloudflare R2 SigV4 Adapter for `api_key_auth`.
//!
//! ```text
//!   S3Etp::acquire() ──► SigV4 GET /{bucket?}/{key_prefix}/{sha256_hex}
//!     ├─► 404 Not Found ──► ColdOutcome::Unauthorized
//!     └─► 200 OK JSON   ──► eval_record_bytes
//! ```

use std::time::Duration;

use aurora_etp::EtpInstance;

use super::super::cache::ColdOutcome;
use super::http::{build_kv_full_key, send_and_read_http1, sha256_hex_string, sign_sigv4};
use super::record::eval_record_bytes;

/// Fetches an API key JSON object from S3-compatible object storage by SHA-256 hex digest.
pub async fn lookup(
    s3: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, s3.acquire()).await {
        Ok(Ok(l)) => l,
        Ok(Err(_)) | Err(_) => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.s3() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();

    let rel_key = build_kv_full_key(None, key_prefix, key_hex, '/');
    let uri_path = if cfg.force_path_style && !cfg.bucket.is_empty() {
        format!("/{}/{rel_key}", cfg.bucket)
    } else {
        format!("/{rel_key}")
    };

    let empty_sha256 = sha256_hex_string(b"");
    let now = aurora_engine::clock::coarse_sec();
    let (amz_date, _) = crate::wire_baked::format_amz_timestamps_bytes(now);
    let amz_date_str = String::from_utf8_lossy(&amz_date);

    let token_canon = cfg
        .session_token
        .as_deref()
        .map(|t| format!("x-amz-security-token:{t}\n"))
        .unwrap_or_default();
    let signed_headers = if cfg.session_token.is_some() {
        "host;x-amz-content-sha256;x-amz-date;x-amz-security-token"
    } else {
        "host;x-amz-content-sha256;x-amz-date"
    };
    let canon_headers = format!(
        "host:{}\nx-amz-content-sha256:{empty_sha256}\nx-amz-date:{amz_date_str}\n{token_canon}",
        cfg.host_header
    );

    let (amz_date_out, scope, sig) = sign_sigv4(
        "s3",
        "GET",
        &uri_path,
        &canon_headers,
        signed_headers,
        &empty_sha256,
        &cfg.region,
        &cfg.secret_access_key,
        now,
    );

    let sec_hdr = cfg
        .session_token
        .as_deref()
        .map(|t| format!("X-Amz-Security-Token: {t}\r\n"))
        .unwrap_or_default();

    let req = format!(
        "GET {uri_path} HTTP/1.1\r\nHost: {}\r\nX-Amz-Content-SHA256: {empty_sha256}\r\nX-Amz-Date: {amz_date_out}\r\n{sec_hdr}Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}\r\nConnection: keep-alive\r\n\r\n",
        cfg.host_header, cfg.access_key_id
    );

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if status == 404 {
                    return (None, ColdOutcome::Unauthorized);
                }
                if !(200..300).contains(&status) {
                    tracing::warn!(
                        target: "velda_plugin::api_key_auth",
                        provider = "s3",
                        status,
                        "S3 GetObject non-2xx"
                    );
                    return (None, ColdOutcome::Unavailable);
                }
                let eval_now = aurora_engine::clock::coarse_sec();
                return eval_record_bytes(&body, eval_now, "s3");
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }

    (None, ColdOutcome::Unavailable)
}
