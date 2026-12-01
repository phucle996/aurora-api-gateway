//! HashiCorp Vault KV ETP Keep-Alive Adapter for `api_key_auth`.
//!
//! ```text
//!   VaultEtp::acquire() ──► GET /v1/{key_prefix}/{sha256_hex} (X-Vault-Token, X-Vault-Namespace)
//!     ├─► 404 Not Found         ──► ColdOutcome::Unauthorized
//!     ├─► 403 / stale lease     ──► invalidate_token() + reconnect() (1 retry)
//!     └─► 200 OK JSON           ──► unwrap `data.data` (KV v2) | `data` (KV v1) -> eval_record_value
//! ```

use std::fmt::Write as _;
use std::time::Duration;

use serde_json::Value;
use aurora_etp::EtpInstance;

use super::super::cache::ColdOutcome;
use super::http::{build_kv_full_key, send_and_read_http1};
use super::record::eval_record_value;

/// Fetches an API key secret from HashiCorp Vault KV v1/v2 over pooled keep-alive transport.
pub async fn lookup(
    vault: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let rel_path = build_kv_full_key(None, key_prefix, key_hex, '/');
    let path = if rel_path.starts_with("v1/") {
        format!("/{rel_path}")
    } else {
        format!("/v1/{rel_path}")
    };

    for attempt in 0..2 {
        let token_opt = match tokio::time::timeout(timeout, vault.vault_resolve_token()).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = "vault",
                    error = %e,
                    "Vault token resolution failed"
                );
                return (None, ColdOutcome::Unavailable);
            }
            Err(_) => return (None, ColdOutcome::Unavailable),
        };

        let mut etp_lease = match tokio::time::timeout(timeout, vault.acquire()).await {
            Ok(Ok(l)) => l,
            Ok(Err(_)) | Err(_) => return (None, ColdOutcome::Unavailable),
        };
        let Ok(lease) = etp_lease.vault() else {
            return (None, ColdOutcome::Unavailable);
        };
        let cfg = lease.config();

        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: keep-alive\r\n",
            cfg.host_header
        );
        if let Some(ref tok) = token_opt {
            let _ = write!(req, "X-Vault-Token: {tok}\r\n");
        }
        if let Some(ns) = cfg.namespace.as_deref() {
            let _ = write!(req, "X-Vault-Namespace: {ns}\r\n");
        }
        req.push_str("\r\n");

        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if status == 404 {
                    return (None, ColdOutcome::Unauthorized);
                }
                if status == 403 && attempt == 0 {
                    drop(etp_lease);
                    let _ = vault.vault_invalidate_token().await;
                    continue;
                }
                if !(200..300).contains(&status) {
                    tracing::warn!(
                        target: "velda_plugin::api_key_auth",
                        provider = "vault",
                        status,
                        "Vault HTTP lookup returned non-2xx"
                    );
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(root) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let now = aurora_engine::clock::coarse_sec();
                let inner = if root["data"]["data"].is_object() {
                    &root["data"]["data"]
                } else if root["data"].is_object() {
                    &root["data"]
                } else {
                    &root
                };
                return eval_record_value(inner, now, "vault");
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
