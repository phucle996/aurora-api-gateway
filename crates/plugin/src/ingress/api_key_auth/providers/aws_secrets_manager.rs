//! AWS Secrets Manager ETP Adapter (`secretsmanager.GetSecretValue`) for `api_key_auth`.
//!
//! ```text
//!   AwsSecretsManagerEtp::acquire() ──► SigV4 POST / (GetSecretValue)
//!     ├─► SecretId = `{key_prefix}/{sha256_hex}`
//!     ├─► 400 ResourceNotFoundException ──► ColdOutcome::Unauthorized
//!     └─► 200 OK SecretString/Binary    ──► eval_record_bytes
//! ```

use std::time::Duration;

use base64::prelude::*;
use serde_json::Value;
use aurora_etp::EtpInstance;

use super::super::cache::ColdOutcome;
use super::http::{build_kv_full_key, send_and_read_http1, sha256_hex_string, sign_sigv4};
use super::record::eval_record_bytes;

/// Fetches an API key secret from AWS Secrets Manager by SHA-256 hex SecretId.
pub async fn lookup(
    aws: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, aws.acquire()).await {
        Ok(Ok(l)) => l,
        Ok(Err(_)) | Err(_) => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.aws_secrets_manager() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();

    let secret_id = build_kv_full_key(None, key_prefix, key_hex, '/');
    let payload = serde_json::json!({ "SecretId": secret_id }).to_string();
    let payload_hash = sha256_hex_string(payload.as_bytes());
    let now = aurora_engine::clock::coarse_sec();
    let (amz_date, _) = crate::wire_baked::format_amz_timestamps_bytes(now);
    let amz_date_str = String::from_utf8_lossy(&amz_date);

    let token_canon = cfg
        .session_token
        .as_deref()
        .map(|t| format!("x-amz-security-token:{t}\n"))
        .unwrap_or_default();
    let signed_headers = if cfg.session_token.is_some() {
        "content-type;host;x-amz-date;x-amz-security-token;x-amz-target"
    } else {
        "content-type;host;x-amz-date;x-amz-target"
    };
    let canon_headers = format!(
        "content-type:application/x-amz-json-1.1\nhost:{}\nx-amz-date:{amz_date_str}\n{token_canon}x-amz-target:secretsmanager.GetSecretValue\n",
        cfg.host_header
    );

    let (amz_date_out, scope, sig) = sign_sigv4(
        "secretsmanager",
        "POST",
        "/",
        &canon_headers,
        signed_headers,
        &payload_hash,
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
        "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-amz-json-1.1\r\nContent-Length: {}\r\nX-Amz-Target: secretsmanager.GetSecretValue\r\nX-Amz-Date: {amz_date_out}\r\n{sec_hdr}Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}\r\nConnection: keep-alive\r\n\r\n{payload}",
        cfg.host_header,
        payload.len(),
        cfg.access_key_id
    );

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if status == 400
                    && String::from_utf8_lossy(&body).contains("ResourceNotFoundException")
                {
                    return (None, ColdOutcome::Unauthorized);
                }
                if !(200..300).contains(&status) {
                    tracing::warn!(
                        target: "velda_plugin::api_key_auth",
                        provider = "aws_secrets_manager",
                        status,
                        "AWS Secrets Manager non-2xx"
                    );
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(root) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let eval_now = aurora_engine::clock::coarse_sec();
                if let Some(secret_str) = root["SecretString"].as_str() {
                    return eval_record_bytes(
                        secret_str.as_bytes(),
                        eval_now,
                        "aws_secrets_manager",
                    );
                }
                if let Some(b64) = root["SecretBinary"].as_str()
                    && let Ok(decoded) = BASE64_STANDARD.decode(b64.as_bytes())
                {
                    return eval_record_bytes(&decoded, eval_now, "aws_secrets_manager");
                }
                return (None, ColdOutcome::Unavailable);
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
