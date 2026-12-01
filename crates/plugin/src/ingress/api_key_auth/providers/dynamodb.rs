//! Amazon DynamoDB ETP Adapter (`DynamoDB_20120810.GetItem`) for `api_key_auth`.
//!
//! ```text
//!   DynamoDbEtp::acquire() ──► StreamLease (HTTP/1.1 keep-alive + AWS SigV4)
//!        └─► POST /  X-Amz-Target: DynamoDB_20120810.GetItem
//!              Key: { "pk": { "S": "<key_prefix>:<sha256_hex>" } }
//!              ├─► Item absent                 ──► ColdOutcome::Unauthorized
//!              ├─► Item.payload.S (JSON text)  ──► eval_record_bytes
//!              └─► Native AttributeValue map   ──► active/revoked/expires_at/inject_headers
//! ```

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;
use aurora_etp::EtpInstance;

use super::super::cache::ColdOutcome;
use super::http::{build_kv_full_key, send_and_read_http1, sha256_hex_string, sign_sigv4};
use super::record::{compile_runtime_headers, eval_record_bytes};

/// Fetches an API key record from DynamoDB via SigV4 `GetItem`.
pub async fn lookup(
    etp: &EtpInstance,
    key_prefix: &str,
    table_name: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            tracing::warn!(
                target: "velda_plugin::api_key_auth",
                provider = "dynamodb",
                error = %e,
                "DynamoDB acquire failed"
            );
            return (None, ColdOutcome::Unavailable);
        }
        Err(_) => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.dynamodb() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();

    let pk = build_kv_full_key(None, key_prefix, key_hex, ':');
    let payload = serde_json::json!({
        "TableName": table_name,
        "Key": { "pk": { "S": pk } }
    })
    .to_string();

    let payload_hash = sha256_hex_string(payload.as_bytes());
    let now = aurora_engine::clock::coarse_sec();
    let (amz_date, date_short) = crate::wire_baked::format_amz_timestamps_bytes(now);
    let amz_date_str = String::from_utf8_lossy(&amz_date);
    let _ = date_short;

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
        "content-type:application/x-amz-json-1.0\nhost:{}\nx-amz-date:{amz_date_str}\n{token_canon}x-amz-target:DynamoDB_20120810.GetItem\n",
        cfg.host_header
    );

    let (amz_date_out, scope, sig) = sign_sigv4(
        "dynamodb",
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
        "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-amz-json-1.0\r\nContent-Length: {}\r\nX-Amz-Target: DynamoDB_20120810.GetItem\r\nX-Amz-Date: {amz_date_out}\r\n{sec_hdr}Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}\r\nConnection: keep-alive\r\n\r\n{payload}",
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
                if !(200..300).contains(&status) {
                    tracing::warn!(
                        target: "velda_plugin::api_key_auth",
                        provider = "dynamodb",
                        status,
                        "DynamoDB GetItem failed"
                    );
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(root) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let item = &root["Item"];
                if item.is_null() || !item.is_object() {
                    return (None, ColdOutcome::Unauthorized);
                }
                let eval_now = aurora_engine::clock::coarse_sec();
                if let Some(payload_str) = item["payload"]["S"].as_str() {
                    return eval_record_bytes(payload_str.as_bytes(), eval_now, "dynamodb");
                }
                return eval_dynamodb_native_item(item, eval_now);
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(e)) => {
                lease.recreate_in_background();
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = "dynamodb",
                    error = %e,
                    "DynamoDB I/O error"
                );
                return (None, ColdOutcome::Unavailable);
            }
            Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }

    (None, ColdOutcome::Unavailable)
}

fn eval_dynamodb_native_item(item: &Value, now_epoch: u64) -> (Option<u64>, ColdOutcome) {
    if item["active"]["BOOL"].as_bool() == Some(false)
        || item["revoked"]["BOOL"].as_bool() == Some(true)
    {
        return (None, ColdOutcome::Unauthorized);
    }

    let exp_opt = item["expires_at"]["N"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&e| e > 0);
    if let Some(exp) = exp_opt
        && now_epoch >= exp
    {
        return (None, ColdOutcome::Unauthorized);
    }

    let mut hdr_map = HashMap::new();
    if let Some(attrs) = item["inject_headers"]["M"].as_object() {
        for (k, v) in attrs {
            if let Some(s) = v["S"].as_str() {
                hdr_map.insert(k.clone(), s.to_string());
            }
        }
    }
    let hdrs = if hdr_map.is_empty() {
        None
    } else {
        compile_runtime_headers(hdr_map)
    };
    (exp_opt, ColdOutcome::Allow(hdrs))
}
