//! Upstash Serverless Redis REST API Adapter for `api_key_auth`.
//!
//! ```text
//!   UpstashEtp::acquire() ──► StreamLease (HTTP/1.1 keep-alive + retry)
//!        └─► GET {base_path}/get/{url_encoded(prefix:sha256_hex)}
//!              ├─► {"result": null}           ──► ColdOutcome::Unauthorized
//!              └─► {"result": "<json>"|{...}} ──► eval_record_{bytes,value}
//! ```

use std::time::Duration;

use serde_json::Value;
use aurora_etp::EtpInstance;

use super::super::cache::ColdOutcome;
use super::http::{build_kv_full_key, send_and_read_http1, url_encode_segment};
use super::record::{eval_record_bytes, eval_record_value};

/// Fetches an API key JSON record over Upstash HTTP REST API (`GET /get/<key>`).
pub async fn lookup(
    etp: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            tracing::warn!(
                target: "velda_plugin::api_key_auth",
                provider = "upstash",
                etp_id = %etp.id,
                error = %e,
                "Upstash acquire failed"
            );
            return (None, ColdOutcome::Unavailable);
        }
        Err(_) => {
            tracing::warn!(
                target: "velda_plugin::api_key_auth",
                provider = "upstash",
                etp_id = %etp.id,
                "Upstash acquire timed out"
            );
            return (None, ColdOutcome::Unavailable);
        }
    };
    let Ok(lease) = etp_lease.upstash() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();
    let full_key = build_kv_full_key(cfg.key_prefix.as_deref(), key_prefix, key_hex, ':');
    let encoded_key = url_encode_segment(&full_key);
    let base = cfg.base_path.trim_end_matches('/');
    let req = format!(
        "GET {base}/get/{encoded_key} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: keep-alive\r\n\r\n",
        cfg.host_header, cfg.token
    );

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if !(200..300).contains(&status) {
                    tracing::warn!(
                        target: "velda_plugin::api_key_auth",
                        provider = "upstash",
                        status,
                        "Upstash REST returned non-2xx status"
                    );
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(val) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let result_val = &val["result"];
                let now = aurora_engine::clock::coarse_sec();
                if result_val.is_null() {
                    return (None, ColdOutcome::Unauthorized);
                }
                if let Some(s) = result_val.as_str() {
                    return eval_record_bytes(s.as_bytes(), now, "upstash");
                }
                if result_val.is_object() {
                    return eval_record_value(result_val, now, "upstash");
                }
                return (None, ColdOutcome::Unavailable);
            }
            Ok(Err(e)) => {
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = "upstash",
                    error = %e,
                    "Upstash HTTP request failed"
                );
                return (None, ColdOutcome::Unavailable);
            }
            Err(_) => {
                lease.recreate_in_background();
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = "upstash",
                    "Upstash HTTP request timed out"
                );
                return (None, ColdOutcome::Unavailable);
            }
        }
    }

    (None, ColdOutcome::Unavailable)
}
