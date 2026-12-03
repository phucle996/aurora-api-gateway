//! Ingress Resource Limit Plugin (`resource_limit`).
//!
//! Provides ultra-low-latency ingress boundary defense before routing, body streaming,
//! and upstream connection leasing by enforcing strict thresholds on URI length,
//! header counts, and cumulative header bytes.

use crate::config::PluginConfig;
use aurora_engine::{Action, L7Request, LocalResponse};

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::error::PluginError;
use crate::ingress::PreRoutePlugin;

/// Configurable thresholds for request URI and header resource consumption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Maximum allowed total URI length in bytes (Authority + Path + Query string).
    pub max_uri_length: usize,
    /// Maximum allowed number of distinct header entries.
    pub max_headers_count: usize,
    /// Maximum allowed cumulative size of all headers in bytes (names + values + wire framing).
    pub max_header_bytes: usize,
    /// Maximum allowed size for any single header name, value, or multi-value aggregate in bytes.
    pub max_single_header_bytes: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_uri_length: 4096,
            max_headers_count: 64,
            max_header_bytes: 16384,
            max_single_header_bytes: 8192,
        }
    }
}

/// Ingress Resource Limit Plugin.
#[derive(Debug, Clone)]
pub struct ResourceLimitPlugin {
    pub id: String,
    pub limits: ResourceLimits,
}

impl ResourceLimitPlugin {
    /// Constructs a new `ResourceLimitPlugin`.
    pub fn new(id: impl Into<String>, limits: ResourceLimits) -> Self {
        Self {
            id: id.into(),
            limits,
        }
    }

    /// Deserializes and constructs an instance directly from a [`PluginConfig`].
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = super::validation::validate_resource_limit_config(&config.id, &config.config)
            .map_err(|e| {
                PluginError::Config(format!(
                    "Invalid resource_limit configuration for '{}': {e}",
                    config.id
                ))
            })?;

        Ok(Self::new(
            &config.id,
            ResourceLimits {
                max_uri_length: cfg.max_uri_length,
                max_headers_count: cfg.max_headers_count,
                max_header_bytes: cfg.max_header_bytes,
                max_single_header_bytes: cfg.max_single_header_bytes,
            },
        ))
    }
}

impl PreRoutePlugin for ResourceLimitPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    fn on_request(&self, req: &mut L7Request<'_>) -> Action {
        let query_len = if req.query.is_empty() {
            0
        } else {
            1 + req.query.len()
        };
        let uri_len = req.host.len() + req.path.len() + query_len;

        if uri_len > self.limits.max_uri_length {
            return Action::Respond(LocalResponse::from_static(
                414,
                br#"{"error":"uri_too_long"}"#,
            ));
        }

        let header_count = req.headers.len();
        if header_count > self.limits.max_headers_count {
            return Action::Respond(LocalResponse::from_static(
                431,
                br#"{"error":"header_fields_too_large"}"#,
            ));
        }

        let mut prev_name: Option<&[u8]> = None;
        let mut current_key_val_bytes = 0usize;
        let mut max_single_header_seen = 0usize;
        let mut total_header_bytes = 0usize;

        for (name, val) in req.headers.iter() {
            let name_len = name.len();
            let val_len = val.len();

            total_header_bytes += name_len + val_len + 4;
            max_single_header_seen = max_single_header_seen.max(name_len);

            if prev_name.is_some_and(|prev| prev.eq_ignore_ascii_case(name)) {
                current_key_val_bytes += val_len + 2;
            } else {
                prev_name = Some(name);
                current_key_val_bytes = val_len;
            }
            max_single_header_seen = max_single_header_seen.max(current_key_val_bytes);
        }

        if (max_single_header_seen > self.limits.max_single_header_bytes)
            | (total_header_bytes > self.limits.max_header_bytes)
        {
            return Action::Respond(LocalResponse::from_static(
                431,
                br#"{"error":"header_fields_too_large"}"#,
            ));
        }

        Action::Continue
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Read)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    fn build_test_request(
        raw: &'static str,
        headers: HeaderView<'static>,
    ) -> L7Request<'static> {
        let (host, rest) = if let Some(after) = raw.strip_prefix("http://") {
            match after.find('/') {
                Some(idx) => (&after.as_bytes()[..idx], &after[idx..]),
                None => (after.as_bytes(), "/"),
            }
        } else {
            (b"".as_slice(), raw)
        };
        let (path, query) = match rest.split_once('?') {
            Some((p, q)) => (p.as_bytes(), q.as_bytes()),
            None => (rest.as_bytes(), b"".as_slice()),
        };
        let mut req = L7Request::new(HttpMethod::Get, path, HttpVersion::Http11, headers, &[]);
        req.host = host;
        req.query = query;
        req
    }

    fn assert_uri_too_long(action: Action) {
        match action {
            Action::Respond(resp) => {
                assert_eq!(resp.status, 414);
                assert_eq!(resp.body.as_ref(), br#"{"error":"uri_too_long"}"#);
            }
            other => panic!("Expected Action::Respond(414 uri_too_long), got {other:?}"),
        }
    }

    fn assert_header_fields_too_large(action: Action) {
        match action {
            Action::Respond(resp) => {
                assert_eq!(resp.status, 431);
                assert_eq!(
                    resp.body.as_ref(),
                    br#"{"error":"header_fields_too_large"}"#
                );
            }
            other => panic!("Expected Action::Respond(431 header_fields_too_large), got {other:?}"),
        }
    }

    #[test]
    fn test_normal_request_within_limits_passes() {
        let plugin = ResourceLimitPlugin::new("resource_limit", ResourceLimits::default());
        let mut headers = HeaderView::empty();
        headers.insert("accept", b"application/json");
        headers.insert("user-agent", b"Mozilla/5.0");

        let mut req = build_test_request("/api/v1/users?page=1&limit=20", headers);
        let action = plugin.on_request(&mut req);

        assert!(matches!(action, Action::Continue));
    }

    #[test]
    fn test_uri_too_long_returns_414_with_cpdos_defense() {
        let limits = ResourceLimits {
            max_uri_length: 30,
            ..Default::default()
        };
        let plugin = ResourceLimitPlugin::new("resource_limit", limits);

        // Path (14) + '?' + Query (20) = 35 bytes > 30 bytes
        let mut req = build_test_request(
            "/api/v1/orders?filter_date=2026-10-19",
            HeaderView::empty(),
        );
        let action = plugin.on_request(&mut req);
        assert_uri_too_long(action);
    }

    #[test]
    fn test_absolute_form_uri_authority_overflow_returns_414() {
        let limits = ResourceLimits {
            max_uri_length: 50,
            ..Default::default()
        };
        let plugin = ResourceLimitPlugin::new("resource_limit", limits);

        // Absolute-form URI with huge authority string: http://very-long-gateway-domain-name-exceeding-limit.example.com/api
        let mut req = build_test_request(
            "http://very-long-gateway-domain-name-exceeding-limit.example.com/api",
            HeaderView::empty(),
        );
        let action = plugin.on_request(&mut req);
        assert_uri_too_long(action);
    }

    #[test]
    fn test_headers_count_exceeded_returns_431() {
        let limits = ResourceLimits {
            max_headers_count: 2,
            ..Default::default()
        };
        let plugin = ResourceLimitPlugin::new("resource_limit", limits);

        let mut headers = HeaderView::empty();
        headers.insert("h1", b"v1");
        headers.insert("h2", b"v2");
        headers.insert("h3", b"v3");

        let mut req = build_test_request("/api/test", headers);
        let action = plugin.on_request(&mut req);
        assert_header_fields_too_large(action);
    }

    #[test]
    fn test_total_header_bytes_exceeded_returns_431() {
        let limits = ResourceLimits {
            max_header_bytes: 40,
            ..Default::default()
        };
        let plugin = ResourceLimitPlugin::new("resource_limit", limits);

        let mut headers = HeaderView::empty();
        // name (11) + ": " (2) + val (20) + "\r\n" (2) = 35
        headers.insert("x-custom-h1", b"01234567890123456789");
        // Second header pushes it well beyond 40 bytes
        headers.insert("x-custom-h2", b"01234567890123456789");

        let mut req = build_test_request("/api/test", headers);
        let action = plugin.on_request(&mut req);
        assert_header_fields_too_large(action);
    }

    #[test]
    fn test_single_header_bytes_exceeded_returns_431() {
        let limits = ResourceLimits {
            max_single_header_bytes: 20,
            ..Default::default()
        };
        let plugin = ResourceLimitPlugin::new("resource_limit", limits);

        let mut headers = HeaderView::empty();
        // Single value of 25 bytes > 20 bytes threshold
        headers.insert("x-large-cookie", b"session_id=123456789012345");

        let mut req = build_test_request("/api/test", headers);
        let action = plugin.on_request(&mut req);
        assert_header_fields_too_large(action);
    }

    #[test]
    fn test_header_name_bombing_defense_returns_431() {
        let limits = ResourceLimits {
            max_single_header_bytes: 30,
            max_header_bytes: 1024,
            ..Default::default()
        };
        let plugin = ResourceLimitPlugin::new("resource_limit", limits);

        let mut headers = HeaderView::empty();
        // Header name of 35 bytes > 30 byte max_single_header_bytes, even though value is only 1 byte
        let long_name = "x-an-extremely-long-header-name-bomb";
        headers.insert(long_name, b"1");

        let mut req = build_test_request("/api/test", headers);
        let action = plugin.on_request(&mut req);
        assert_header_fields_too_large(action);
    }

    #[test]
    fn test_multi_value_header_fragmentation_bypass_returns_431() {
        let limits = ResourceLimits {
            max_single_header_bytes: 30,
            max_header_bytes: 1024,
            ..Default::default()
        };
        let plugin = ResourceLimitPlugin::new("resource_limit", limits);

        let mut headers = HeaderView::empty();
        // Attacker sends 2 separate Cookie headers, each 18 bytes (<= 30 byte threshold),
        // but combined logical header is 18 + 2 + 18 = 38 bytes (> 30 byte threshold)
        headers.append("cookie", b"session_token=1234");
        headers.append("cookie", b"session_token=5678");

        let mut req = build_test_request("/api/test", headers);
        let action = plugin.on_request(&mut req);
        assert_header_fields_too_large(action);
    }

    #[test]
    fn test_from_config_custom_and_defaults() {
        let config = PluginConfig {
            id: "resource_limit".into(),
            kind: "resource_limit".into(),
            config: json!({
                "max_uri_length": 8192,
                "max_headers_count": 32,
                "max_header_bytes": 32768,
                "max_single_header_bytes": 4096
            }),
        };

        let plugin = ResourceLimitPlugin::from_config(&config).expect("valid config");
        assert_eq!(plugin.id, "resource_limit");
        assert_eq!(plugin.limits.max_uri_length, 8192);
        assert_eq!(plugin.limits.max_headers_count, 32);
        assert_eq!(plugin.limits.max_header_bytes, 32768);
        assert_eq!(plugin.limits.max_single_header_bytes, 4096);

        // Incomplete/empty config must fail validation (100% explicit configuration required)
        let empty_config = PluginConfig {
            id: "resource_limit".into(),
            kind: "resource_limit".into(),
            config: json!({}),
        };
        assert!(ResourceLimitPlugin::from_config(&empty_config).is_err());
    }
}
