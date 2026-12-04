use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aurora_engine::{Action, HeaderKey, L7Request, LocalBody, LocalResponse};
use serde::{Deserialize, Serialize};

use crate::capability::{PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;

pub const MAX_BODY_BYTES: usize = 1_048_576;
pub const MAX_HEADERS_COUNT: usize = 48;
const MAX_HEADER_NAME_LEN: usize = 256;
const MAX_HEADER_VALUE_LEN: usize = 8_192;

#[inline(always)]
pub const fn is_bodyless_status(status_code: u16) -> bool {
    matches!(status_code, 204 | 205 | 304)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestTerminationConfig {
    pub status_code: u16,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub content_type: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

#[inline(always)]
const fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn validate_header_name(plugin_id: &str, name: &str) -> Result<(), PluginError> {
    if name.is_empty() || name.len() > MAX_HEADER_NAME_LEN {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': header name '{name}' must be 1..={MAX_HEADER_NAME_LEN} bytes"
        )));
    }
    if !name.bytes().all(is_tchar) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid RFC 9110 header name '{name}'"
        )));
    }
    Ok(())
}

fn validate_header_value(plugin_id: &str, field: &str, value: &str) -> Result<(), PluginError> {
    if value.len() > MAX_HEADER_VALUE_LEN {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': value for '{field}' exceeds {MAX_HEADER_VALUE_LEN} bytes"
        )));
    }
    if !value.bytes().all(|b| b == b'\t' || (0x20..=0x7E).contains(&b)) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': value for '{field}' contains illegal HTTP header bytes"
        )));
    }
    Ok(())
}

fn is_forbidden_response_header(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "content-length"
            | "content-type"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "x-request-id"
    )
}

fn validate_fields(plugin_id: &str, cfg: &RequestTerminationConfig) -> Result<(), PluginError> {
    if !(200..=599).contains(&cfg.status_code) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': status_code ({}) must be in 200..=599",
            cfg.status_code
        )));
    }

    if cfg.body.len() > MAX_BODY_BYTES {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': body ({} bytes) exceeds {MAX_BODY_BYTES} bytes",
            cfg.body.len()
        )));
    }

    if is_bodyless_status(cfg.status_code) {
        if !cfg.body.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': status_code {} cannot carry a response body",
                cfg.status_code
            )));
        }
        if !cfg.content_type.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': status_code {} cannot declare content_type",
                cfg.status_code
            )));
        }
    } else if cfg.body.is_empty() {
        if !cfg.content_type.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': content_type must be empty when body is empty"
            )));
        }
    } else {
        if cfg.content_type.trim().is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': content_type is required when body is non-empty"
            )));
        }
        validate_header_value(plugin_id, "content_type", &cfg.content_type)?;
    }

    if cfg.headers.len() > MAX_HEADERS_COUNT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': headers count ({}) exceeds {MAX_HEADERS_COUNT}",
            cfg.headers.len()
        )));
    }

    let mut seen_lower = HashSet::with_capacity(cfg.headers.len());
    for (name, value) in &cfg.headers {
        validate_header_name(plugin_id, name)?;
        let lower = name.to_ascii_lowercase();
        if is_forbidden_response_header(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': header '{name}' is managed by Aurora or forbidden"
            )));
        }
        if !seen_lower.insert(lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate header '{name}' (case-insensitive)"
            )));
        }
        validate_header_value(plugin_id, name, value)?;
    }

    Ok(())
}

pub fn validate_request_termination_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<RequestTerminationConfig, PluginError> {
    let cfg: RequestTerminationConfig =
        serde_json::from_value(config_val.clone()).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}' has invalid request_termination config: {e}"
            ))
        })?;
    validate_fields(plugin_id, &cfg)?;
    Ok(cfg)
}

#[repr(C, align(64))]
#[derive(Debug, Clone)]
pub struct RequestTerminationPlugin {
    body: Option<Arc<[u8]>>,
    headers: Box<[(HeaderKey, Box<[u8]>)]>,
    status: u16,
    id: Box<str>,
}

const _: () = assert!(std::mem::size_of::<RequestTerminationPlugin>() == 64);

impl RequestTerminationPlugin {
    pub fn new(
        id: impl Into<String>,
        config: RequestTerminationConfig,
    ) -> Result<Self, PluginError> {
        let id = id.into();
        validate_fields(&id, &config)?;

        let has_body = !config.body.is_empty();
        let mut compiled = Vec::with_capacity(config.headers.len() + usize::from(has_body));
        for (k, v) in &config.headers {
            compiled.push((
                HeaderKey::from_bytes(k.as_bytes()),
                v.as_bytes().to_vec().into_boxed_slice(),
            ));
        }
        compiled.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

        if has_body {
            compiled.push((
                HeaderKey::from_static("content-type"),
                config.content_type.as_bytes().to_vec().into_boxed_slice(),
            ));
        }

        let body = if has_body {
            Some(Arc::from(config.body.into_bytes()))
        } else {
            None
        };

        Ok(Self {
            body,
            headers: compiled.into_boxed_slice(),
            status: config.status_code,
            id: id.into_boxed_str(),
        })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_request_termination_config(&config.id, &config.config)?;
        Self::new(&config.id, cfg)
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
            req.headers.insert_bypass(k, v);
        }
        let body = match &self.body {
            Some(b) => LocalBody::Shared(Arc::clone(b)),
            None => LocalBody::Static(&[]),
        };
        Action::Respond(LocalResponse {
            status: self.status,
            body,
        })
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
    use super::*;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    fn empty_req() -> L7Request<'static> {
        L7Request::new(
            HttpMethod::Get,
            b"/test",
            HttpVersion::Http11,
            HeaderView::empty(),
            &[],
        )
    }

    #[test]
    fn validate_config() {
        let minimal = validate_request_termination_config("t1", &json!({"status_code": 204})).unwrap();
        assert_eq!(minimal.status_code, 204);
        assert!(minimal.body.is_empty());

        assert!(validate_request_termination_config("t2", &json!({"status_code": 199})).is_err());
        assert!(validate_request_termination_config("t3", &json!({"status_code": 204, "body": "x", "content_type": "text/plain"})).is_err());
        assert!(validate_request_termination_config("t4", &json!({"status_code": 200, "body": "x"})).is_err());
        assert!(validate_request_termination_config("t5", &json!({"status_code": 200, "content_type": "text/plain"})).is_err());
        assert!(validate_request_termination_config("t6", &json!({"status_code": 403, "headers": {"x-request-id": "1"}})).is_err());
        assert!(validate_request_termination_config("t7", &json!({"status_code": 403, "headers": {"X-A": "1", "x-a": "2"}})).is_err());
        assert!(validate_request_termination_config("t8", &json!({"status_code": 403, "unknown": true})).is_err());

        let too_many: HashMap<String, String> = (0..=MAX_HEADERS_COUNT)
            .map(|i| (format!("x-h{i}"), "1".into()))
            .collect();
        assert!(
            validate_fields(
                "t9",
                &RequestTerminationConfig {
                    status_code: 403,
                    body: String::new(),
                    content_type: String::new(),
                    headers: too_many,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn terminate_static_response() {
        let plugin = RequestTerminationPlugin::from_config(&PluginConfig {
            id: "maint".into(),
            kind: "request_termination".into(),
            config: json!({
                "status_code": 503,
                "body": "{\"error\":\"maintenance\"}",
                "content_type": "application/json",
                "headers": {"Retry-After": "300"}
            }),
        })
        .unwrap();

        let mut req = empty_req();
        let mut targets = 1;
        match plugin.on_upstream_request(&mut req, &mut targets) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, 503);
                assert_eq!(resp.body.as_ref(), br#"{"error":"maintenance"}"#);
                assert_eq!(req.headers.bypass_get("retry-after"), Some(b"300".as_slice()));
                assert_eq!(
                    req.headers.bypass_get("content-type"),
                    Some(b"application/json".as_slice())
                );
                assert!(req.headers.bypass_get("content-length").is_none());
            }
            other => panic!("expected Respond, got {other:?}"),
        }
    }

    #[test]
    fn terminate_bodyless_and_redirect() {
        let redirect = RequestTerminationPlugin::from_config(&PluginConfig {
            id: "redir".into(),
            kind: "request_termination".into(),
            config: json!({
                "status_code": 301,
                "headers": {"Location": "https://example.com/v2"}
            }),
        })
        .unwrap();

        let mut req = empty_req();
        let mut targets = 1;
        match redirect.on_upstream_request(&mut req, &mut targets) {
            Action::Respond(resp) => {
                assert_eq!(resp.status, 301);
                assert!(resp.body.is_empty());
                assert!(req.headers.bypass_get("content-type").is_none());
                assert_eq!(
                    req.headers.bypass_get("location"),
                    Some(b"https://example.com/v2".as_slice())
                );
            }
            other => panic!("expected Respond, got {other:?}"),
        }
    }
}
