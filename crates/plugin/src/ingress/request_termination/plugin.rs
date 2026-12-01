//! Request Termination Ingress Plugin (`request_termination::plugin`).
//!
//! ```text
//!   Sync / Config Compile
//!     RequestTerminationConfig ──► validate_config_fields()
//!       └──► Static header directives + Body::Empty|Bytes ──► Action::Respond(LocalResponse)
//!
//!   Frontline Worker Hot Path (SupportedProtocols::ALL_HTTP, AccessLevel::None)
//!     on_upstream_request(_req, _targets)
//!       └──► Action::Respond(self.base_response.clone())
//!              └─► aurora-gateway cancels targets, injects x-request-id, runs egress_hooks, sends wire response
//! ```

use bytes::Bytes;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue};
use http::{StatusCode, Version};
use aurora_engine::{Action, Body, L7Request, LocalResponse};

use super::config::{RequestTerminationConfig, forbids_content_length};
use super::validation::{validate_config_fields, validate_request_termination_config};
use crate::capability::{PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;

/// Lightweight ingress plugin returning a pre-compiled synthetic [`LocalResponse`] + bypass headers.
#[repr(C, align(64))]
#[derive(Debug, Clone)]
pub struct RequestTerminationPlugin {
    pub status: StatusCode,
    pub body: Body,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub id: String,
    pub config: RequestTerminationConfig,
}

impl RequestTerminationPlugin {
    /// Compiles and validates a [`RequestTerminationPlugin`] from declarative configuration.
    pub fn new(
        id: impl Into<String>,
        config: RequestTerminationConfig,
    ) -> Result<Self, PluginError> {
        let id = id.into();
        validate_config_fields(&id, &config)?;

        let status = StatusCode::from_u16(config.status_code).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{id}': invalid status_code {}: {e}",
                config.status_code
            ))
        })?;

        let has_body = !config.body.is_empty();
        let emit_cl = !forbids_content_length(config.status_code);
        let slot_cap = config.headers.len() + usize::from(has_body) + usize::from(emit_cl);

        let mut compiled_headers: Vec<(HeaderName, HeaderValue)> = Vec::with_capacity(slot_cap);
        for (k, v) in &config.headers {
            let hname = HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
                PluginError::Config(format!("Plugin '{id}': invalid header name '{k}': {e}"))
            })?;
            let hval = HeaderValue::from_str(v).map_err(|e| {
                PluginError::Config(format!(
                    "Plugin '{id}': invalid header value for '{k}': {e}"
                ))
            })?;
            compiled_headers.push((hname, hval));
        }
        compiled_headers.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));

        if has_body {
            let ct = HeaderValue::from_str(&config.content_type).map_err(|e| {
                PluginError::Config(format!("Plugin '{id}': invalid content_type: {e}"))
            })?;
            compiled_headers.push((CONTENT_TYPE, ct));
        }

        if emit_cl {
            let mut itoa_buf = itoa::Buffer::new();
            let cl = HeaderValue::from_str(itoa_buf.format(config.body.len()))
                .unwrap_or_else(|_| HeaderValue::from_static("0"));
            compiled_headers.push((CONTENT_LENGTH, cl));
        }

        let body = if has_body {
            Body::Bytes(Bytes::copy_from_slice(config.body.as_bytes()))
        } else {
            Body::Empty
        };

        Ok(Self {
            status,
            body,
            headers: compiled_headers,
            id,
            config,
        })
    }

    /// Parses, validates, and constructs an instance from raw [`PluginConfig`].
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_request_termination_config(&config.id, &config.config)?;
        Self::new(&config.id, cfg)
    }

    #[inline(always)]
    pub fn reply_header(&self, name: &str) -> Option<&[u8]> {
        self.headers
            .iter()
            .rev()
            .find(|(k, _)| k.as_str().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_bytes())
    }
}

impl PreUpstreamPlugin for RequestTerminationPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        for (k, v) in &self.headers {
            req.headers.insert_bypass(k, v.as_bytes());
        }
        Action::Respond(LocalResponse::new(
            self.status,
            Version::HTTP_11,
            self.body.clone(),
        ))
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::default()
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use aurora_engine::HeaderView;
    use http::{Method, Uri};

    fn empty_req() -> L7Request<'static> {
        L7Request::new(
            Method::GET,
            Uri::from_static("/test"),
            Version::HTTP_11,
            HeaderView::empty(),
            Body::Empty,
        )
    }

    #[test]
    fn test_exact_body_and_no_dummy_request_id() {
        let cfg = RequestTerminationConfig {
            status_code: 503,
            body: r#"{"error":"maintenance"}"#.to_string(),
            content_type: "application/json".to_string(),
            headers: HashMap::from([("Retry-After".into(), "300".into())]),
        };
        let plugin = RequestTerminationPlugin::new("maint", cfg).unwrap();

        let mut req = empty_req();
        let mut target = 1;
        match plugin.on_upstream_request(&mut req, &mut target) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::SERVICE_UNAVAILABLE);
                assert!(req.headers.bypass_get("x-request-id").is_none());
                assert_eq!(req.headers.bypass_get("retry-after").unwrap(), b"300");
                assert_eq!(
                    req.headers.bypass_get("content-type").unwrap(),
                    b"application/json"
                );
                assert_eq!(req.headers.bypass_get("content-length").unwrap(), b"23");
                assert_eq!(resp.body.as_slice(), br#"{"error":"maintenance"}"#);
            }
            _ => panic!("Expected Action::Respond"),
        }
    }

    #[test]
    fn test_empty_body_200_and_301_redirect_emit_zero_length_without_content_type() {
        let redirect = RequestTerminationPlugin::new(
            "redir",
            RequestTerminationConfig {
                status_code: 301,
                body: String::new(),
                content_type: String::new(),
                headers: HashMap::from([("location".into(), "https://example.com/v2".into())]),
            },
        )
        .unwrap();

        let mut req = empty_req();
        let mut target = 1;
        match redirect.on_upstream_request(&mut req, &mut target) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::MOVED_PERMANENTLY);
                assert_eq!(resp.body, Body::Empty);
                assert!(req.headers.bypass_get("content-type").is_none());
                assert_eq!(req.headers.bypass_get("content-length").unwrap(), b"0");
                assert_eq!(
                    req.headers.bypass_get("location").unwrap(),
                    b"https://example.com/v2"
                );
            }
            _ => panic!("Expected Action::Respond"),
        }
    }

    #[test]
    fn test_204_and_304_omit_content_length_and_reject_body() {
        for status in [204, 304] {
            let ok = RequestTerminationPlugin::new(
                "no-body",
                RequestTerminationConfig {
                    status_code: status,
                    body: String::new(),
                    content_type: String::new(),
                    headers: HashMap::new(),
                },
            )
            .unwrap();
            assert_eq!(ok.status.as_u16(), status);
            assert_eq!(ok.body, Body::Empty);
            assert!(ok.reply_header("content-length").is_none());
            assert!(ok.reply_header("content-type").is_none());

            let err = RequestTerminationPlugin::new(
                "bad-body",
                RequestTerminationConfig {
                    status_code: status,
                    body: "illegal".into(),
                    content_type: "text/plain".into(),
                    headers: HashMap::new(),
                },
            );
            assert!(err.is_err());
        }
    }

    #[test]
    fn test_from_config_json() {
        let plugin_cfg = PluginConfig {
            id: "request_termination".into(),
            kind: "request_termination".into(),
            config: serde_json::json!({
                "status_code": 418,
                "body": "I'm a teapot\n",
                "content_type": "text/plain",
                "headers": {
                    "x-tea-type": "EarlGrey"
                }
            }),
        };

        let plugin = RequestTerminationPlugin::from_config(&plugin_cfg).unwrap();
        assert_eq!(plugin.status.as_u16(), 418);
        assert_eq!(plugin.reply_header("x-tea-type").unwrap(), b"EarlGrey");
    }
}
