//! Common JSON Key Record Decoder (`api_key_auth::providers::record`).
//!
//! ```text
//!   ETP Payload Bytes (or JSON Value)
//!        │
//!        ├─► `active == Some(false)` or `revoked == Some(true)` ──► ColdOutcome::Unauthorized
//!        ├─► `expires_at > 0 && now_epoch >= expires_at`        ──► ColdOutcome::Unauthorized
//!        └─► Else compile `inject_headers` -> `SharedInjectedHeaders`
//!                                                               ──► ColdOutcome::Allow(Some/None)
//! ```

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use http::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use aurora_engine::HeaderKey;

use super::super::arena::SharedInjectedHeaders;
use super::super::cache::ColdOutcome;

#[derive(Debug, Deserialize)]
struct ApiKeyJsonRecord {
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    revoked: Option<bool>,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    inject_headers: Option<HashMap<String, String>>,
}

/// Evaluates raw UTF-8 JSON bytes returned by an external provider against current coarse epoch.
pub(crate) fn eval_record_bytes(
    payload: &[u8],
    now_epoch: u64,
    provider_label: &str,
) -> (Option<u64>, ColdOutcome) {
    let trimmed = payload.trim_ascii();
    if trimmed.is_empty() || trimmed == b"null" {
        return (None, ColdOutcome::Unauthorized);
    }
    let parsed: ApiKeyJsonRecord = match serde_json::from_slice(trimmed) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                target: "velda_plugin::api_key_auth",
                provider = provider_label,
                error = %e,
                "External API key record is invalid JSON; failing closed"
            );
            return (None, ColdOutcome::Unavailable);
        }
    };
    eval_parsed_record(parsed, now_epoch)
}

/// Evaluates an already-parsed `serde_json::Value` object (e.g. unwrapped from Vault KV envelope).
pub(crate) fn eval_record_value(
    val: &serde_json::Value,
    now_epoch: u64,
    provider_label: &str,
) -> (Option<u64>, ColdOutcome) {
    if val.is_null() {
        return (None, ColdOutcome::Unauthorized);
    }
    let parsed: ApiKeyJsonRecord = match serde_json::from_value(val.clone()) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                target: "velda_plugin::api_key_auth",
                provider = provider_label,
                error = %e,
                "External API key value object is malformed; failing closed"
            );
            return (None, ColdOutcome::Unavailable);
        }
    };
    eval_parsed_record(parsed, now_epoch)
}

fn eval_parsed_record(rec: ApiKeyJsonRecord, now_epoch: u64) -> (Option<u64>, ColdOutcome) {
    if rec.active == Some(false) || rec.revoked == Some(true) {
        return (None, ColdOutcome::Unauthorized);
    }
    let exp_opt = rec.expires_at.filter(|&e| e > 0);
    if let Some(exp) = exp_opt
        && now_epoch >= exp
    {
        return (None, ColdOutcome::Unauthorized);
    }

    let hdrs = rec.inject_headers.and_then(|map| {
        if map.is_empty() {
            None
        } else {
            compile_runtime_headers(map)
        }
    });

    (exp_opt, ColdOutcome::Allow(hdrs))
}

/// Converts a `HashMap<String, String>` into `SharedInjectedHeaders`, skipping invalid HTTP header entries.
pub(crate) fn compile_runtime_headers(
    map: HashMap<String, String>,
) -> Option<SharedInjectedHeaders> {
    let mut pairs: Vec<(HeaderKey, HeaderValue)> = Vec::with_capacity(map.len());
    let mut sorted: Vec<(String, String)> = map.into_iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    for (k, v) in sorted {
        let Ok(name) = HeaderName::from_str(k.trim()) else {
            continue;
        };
        let Ok(val) = HeaderValue::from_str(&v) else {
            continue;
        };
        pairs.push((HeaderKey::from_bytes(name.as_str().as_bytes()), val));
    }

    if pairs.is_empty() {
        None
    } else {
        Some(Arc::from(pairs.into_boxed_slice()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_eval_record_bytes_cases() {
        let now = 2_000;
        let (_, missing) = eval_record_bytes(b"null", now, "test");
        assert!(matches!(missing, ColdOutcome::Unauthorized));

        let (_, revoked) = eval_record_bytes(br#"{"active":true,"revoked":true}"#, now, "test");
        assert!(matches!(revoked, ColdOutcome::Unauthorized));

        let (_, expired) = eval_record_bytes(br#"{"active":true,"expires_at":2000}"#, now, "test");
        assert!(matches!(expired, ColdOutcome::Unauthorized));

        let (exp, allow) = eval_record_bytes(
            br#"{"active":true,"expires_at":2500,"inject_headers":{"x-tenant-id":"acme"}}"#,
            now,
            "test",
        );
        assert_eq!(exp, Some(2500));
        match allow {
            ColdOutcome::Allow(Some(hdrs)) => {
                assert_eq!(hdrs.len(), 1);
                assert_eq!(hdrs[0].1.to_str().unwrap(), "acme");
            }
            _ => panic!("expected Allow with headers"),
        }
    }
}
