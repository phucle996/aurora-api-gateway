//! `ja4_filter` Ingress Plugin.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────────────────────┐
//! │                     JA4 FILTER HOT-PATH EXECUTION                                       │
//! ├─────────────────────────────────────────────────────────────────────────────────────────┤
//! │  Routed L7Request                                                                       │
//! │    │                                                                                    │
//! │    ▼ Read req.state.{is_tls, ja4} inside 64B L1d RequestState cache line                │
//! │    ├── !is_tls (plaintext listener) ─────────────────────► Action::Continue             │
//! │    └── is_tls == true                                                                   │
//! │          ├── ja4 == 0 (fail-closed) ─────────────────────► Action::Respond(403)       │
//! │          └── Scan/BSearch denied_ids: Box<[u64]>                                        │
//! │                ├── Match    ─────────────────────────────► Action::Respond(403)       │
//! │                └── No Match ─────────────────────────────► Action::Continue             │
//! └─────────────────────────────────────────────────────────────────────────────────────────┘
//! ```

use aurora_engine::{Action, L7Request, LocalResponse};
use http::StatusCode;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;
use crate::ingress::ja4_filter::config::Ja4FilterConfig;

/// Threshold below which linear scan outperforms binary search due to branch predictability.
const LINEAR_SCAN_THRESHOLD: usize = 16;

/// Ingress plugin that rejects requests matching configured JA4 TLS fingerprints.
#[derive(Debug, Clone)]
pub struct Ja4FilterPlugin {
    id: String,
    denied_ids: Box<[u64]>,
}

impl Ja4FilterPlugin {
    /// Creates a new `Ja4FilterPlugin` directly from compiled 64-bit JA4 IDs.
    pub fn new(id: impl Into<String>, mut denied_ids: Vec<u64>) -> Self {
        denied_ids.retain(|&v| v != 0);
        denied_ids.sort_unstable();
        denied_ids.dedup();
        Self {
            id: id.into(),
            denied_ids: denied_ids.into_boxed_slice(),
        }
    }

    /// Instantiates `Ja4FilterPlugin` from a declarative [`PluginConfig`].
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let parsed: Ja4FilterConfig =
            serde_json::from_value(config.config.clone()).map_err(|e| {
                PluginError::Config(format!(
                    "Invalid configuration for plugin '{}' (ja4_filter): {e}",
                    config.id
                ))
            })?;
        let denied_ids = parsed.compile_deny_ids()?;
        if denied_ids.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{}' (ja4_filter) requires at least one entry in 'deny'",
                config.id
            )));
        }
        Ok(Self {
            id: config.id.clone(),
            denied_ids,
        })
    }

    #[inline(always)]
    fn is_denied(&self, ja4: u64) -> bool {
        if self.denied_ids.len() <= LINEAR_SCAN_THRESHOLD {
            self.denied_ids.contains(&ja4)
        } else {
            self.denied_ids.binary_search(&ja4).is_ok()
        }
    }
}

impl PreUpstreamPlugin for Ja4FilterPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline]
    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        if !req.state.is_tls {
            return Action::Continue;
        }
        let ja4 = req.state.ja4;
        if ja4 == 0 || self.is_denied(ja4) {
            return Action::Respond(LocalResponse::json_error(
                StatusCode::FORBIDDEN,
                br#"{"error":"ip_blocked"}"#,
            ));
        }
        Action::Continue
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::new(AccessLevel::None, AccessLevel::None)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP.union(SupportedProtocols::GRPC)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::{Method, Uri, Version};
    use serde_json::json;
    use aurora_engine::{Body, HeaderView, ja4_fingerprint_id};

    fn make_req(is_tls: bool, ja4: u64) -> L7Request<'static> {
        let mut req = L7Request::new(
            Method::GET,
            Uri::from_static("/login"),
            Version::HTTP_11,
            HeaderView::empty(),
            Body::Empty,
        );
        req.state.is_tls = is_tls;
        req.state.ja4 = ja4;
        req
    }

    #[test]
    fn test_ja4_filter_denies_matching_string_and_hex() {
        let fp_str = "t13d1516h2_8daaf6152771_e5627efa2ab1";
        let fp_id = ja4_fingerprint_id(fp_str);
        let hex_id = 0xdead_beef_cafe_babe_u64;

        let cfg = PluginConfig {
            id: "ja4_filter".to_string(),
            kind: "ja4_filter".to_string(),
            config: json!({
                "deny": [fp_str, format!("0x{hex_id:x}")]
            }),
        };

        let plugin = Ja4FilterPlugin::from_config(&cfg).unwrap();
        let mut target = 0u32;

        // Matching canonical JA4 string on TLS -> Reject
        let mut req1 = make_req(true, fp_id);
        match plugin.on_upstream_request(&mut req1, &mut target) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::FORBIDDEN);
                assert_eq!(resp.body.as_slice(), br#"{"error":"ip_blocked"}"#);
            }
            other => panic!("Expected Action::Respond(403 ip_blocked), got {other:?}"),
        }

        // Matching hex ID on TLS -> Reject
        let mut req2 = make_req(true, hex_id);
        match plugin.on_upstream_request(&mut req2, &mut target) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::FORBIDDEN);
                assert_eq!(resp.body.as_slice(), br#"{"error":"ip_blocked"}"#);
            }
            other => panic!("Expected Action::Respond(403 ip_blocked), got {other:?}"),
        }

        // Non-matching JA4 on TLS -> Continue
        let mut req3 = make_req(
            true,
            ja4_fingerprint_id("t13d1516h2_000000000000_000000000000"),
        );
        assert!(matches!(
            plugin.on_upstream_request(&mut req3, &mut target),
            Action::Continue
        ));

        // Plaintext (is_tls=false, ja4=0) -> Continue
        let mut req_plain = make_req(false, 0);
        assert!(matches!(
            plugin.on_upstream_request(&mut req_plain, &mut target),
            Action::Continue
        ));

        // TLS listener missing JA4 (is_tls=true, ja4=0) -> Fail-closed Reject
        let mut req_tls_missing = make_req(true, 0);
        match plugin.on_upstream_request(&mut req_tls_missing, &mut target) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::FORBIDDEN);
                assert_eq!(resp.body.as_slice(), br#"{"error":"ip_blocked"}"#);
            }
            other => panic!("Expected Action::Respond(403 ip_blocked), got {other:?}"),
        }
    }

    #[test]
    fn test_ja4_filter_large_list_binary_search() {
        let mut ids = Vec::new();
        for i in 1..=64u64 {
            ids.push(i * 1000 + 7);
        }
        let plugin = Ja4FilterPlugin::new("ja4-large", ids);
        let mut target = 0u32;

        let mut req_hit = make_req(true, 32_007);
        match plugin.on_upstream_request(&mut req_hit, &mut target) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::FORBIDDEN);
                assert_eq!(resp.body.as_slice(), br#"{"error":"ip_blocked"}"#);
            }
            other => panic!("Expected Action::Respond(403 ip_blocked), got {other:?}"),
        }

        let mut req_miss = make_req(true, 32_008);
        assert!(matches!(
            plugin.on_upstream_request(&mut req_miss, &mut target),
            Action::Continue
        ));
    }
}
