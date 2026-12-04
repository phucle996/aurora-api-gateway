use aurora_engine::{Action, HeaderKey, HttpMethod, L7Request, LocalResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreRoutePlugin;

const KEY_ALLOW: HeaderKey = HeaderKey::from_static("allow");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodFilterConfig {
    pub allowed_methods: Vec<String>,
}

fn parse_standard_method(s: &str) -> Option<(HttpMethod, &'static str)> {
    let b = s.as_bytes();
    match b.len() {
        3 => {
            if b.eq_ignore_ascii_case(b"GET") {
                Some((HttpMethod::Get, "GET"))
            } else if b.eq_ignore_ascii_case(b"PUT") {
                Some((HttpMethod::Put, "PUT"))
            } else {
                None
            }
        }
        4 => {
            if b.eq_ignore_ascii_case(b"POST") {
                Some((HttpMethod::Post, "POST"))
            } else if b.eq_ignore_ascii_case(b"HEAD") {
                Some((HttpMethod::Head, "HEAD"))
            } else {
                None
            }
        }
        5 => {
            if b.eq_ignore_ascii_case(b"PATCH") {
                Some((HttpMethod::Patch, "PATCH"))
            } else if b.eq_ignore_ascii_case(b"TRACE") {
                Some((HttpMethod::Trace, "TRACE"))
            } else {
                None
            }
        }
        6 => {
            if b.eq_ignore_ascii_case(b"DELETE") {
                Some((HttpMethod::Delete, "DELETE"))
            } else {
                None
            }
        }
        7 => {
            if b.eq_ignore_ascii_case(b"OPTIONS") {
                Some((HttpMethod::Options, "OPTIONS"))
            } else if b.eq_ignore_ascii_case(b"CONNECT") {
                Some((HttpMethod::Connect, "CONNECT"))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn validate_method_filter_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<MethodFilterConfig, PluginError> {
    let cfg: MethodFilterConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid method_filter config: {e}"
        ))
    })?;

    if cfg.allowed_methods.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'allowed_methods' cannot be empty"
        )));
    }

    let mut mask = 0u16;
    let mut normalized = Vec::with_capacity(cfg.allowed_methods.len());
    for raw in &cfg.allowed_methods {
        let trimmed = raw.trim();
        let Some((method, canonical)) = parse_standard_method(trimmed) else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': unsupported HTTP method '{raw}' (expected standard RFC 9110 method)"
            )));
        };
        let bit = 1u16 << (method as u8);
        if (mask & bit) == 0 {
            mask |= bit;
            normalized.push(canonical.to_string());
        }
    }

    Ok(MethodFilterConfig {
        allowed_methods: normalized,
    })
}

#[repr(C, align(64))]
pub struct MethodFilterPlugin {
    allowed_mask: u16,
    allow_header: Box<[u8]>,
    id: Box<str>,
}

const _: () = assert!(std::mem::size_of::<MethodFilterPlugin>() == 64);

impl MethodFilterPlugin {
    pub fn try_new(id: impl Into<String>, config: MethodFilterConfig) -> Result<Self, PluginError> {
        let id_str = id.into();
        let raw = serde_json::to_value(&config).map_err(|e| PluginError::Config(e.to_string()))?;
        let normalized = validate_method_filter_config(&id_str, &raw)?;
        Self::from_validated(id_str, normalized)
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let normalized = validate_method_filter_config(&config.id, &config.config)?;
        Self::from_validated(config.id.clone(), normalized)
    }

    fn from_validated(id_str: String, cfg: MethodFilterConfig) -> Result<Self, PluginError> {
        let mut allowed_mask = 0u16;
        let mut allow_buf = Vec::with_capacity(cfg.allowed_methods.len() * 8);
        for (i, m) in cfg.allowed_methods.iter().enumerate() {
            let (method, canonical) = parse_standard_method(m).ok_or_else(|| {
                PluginError::Config(format!("Plugin '{id_str}': unsupported HTTP method '{m}'"))
            })?;
            allowed_mask |= 1u16 << (method as u8);
            if i > 0 {
                allow_buf.extend_from_slice(b", ");
            }
            allow_buf.extend_from_slice(canonical.as_bytes());
        }

        Ok(Self {
            allowed_mask,
            allow_header: allow_buf.into_boxed_slice(),
            id: id_str.into_boxed_str(),
        })
    }

    #[cold]
    #[inline(never)]
    fn reject_method_not_allowed(&self, req: &mut L7Request<'_>) -> Action {
        req.headers.insert_bypass(&KEY_ALLOW, &self.allow_header);
        req.headers
            .insert_bypass_static(b"cache-control", b"no-store");
        Action::Respond(LocalResponse::from_static(
            405,
            br#"{"error":"method_not_allowed"}"#,
        ))
    }
}

impl PreRoutePlugin for MethodFilterPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn on_request(&self, req: &mut L7Request<'_>) -> Action {
        if (self.allowed_mask & (1u16 << (req.method as u8))) != 0 {
            return Action::Continue;
        }
        self.reject_method_not_allowed(req)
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
    use aurora_engine::{HeaderView, HttpVersion};
    use serde_json::json;

    #[test]
    fn filter_methods_and_emit_allow_header() {
        let cfg = PluginConfig {
            id: "mf-1".into(),
            kind: "method_filter".into(),
            config: json!({"allowed_methods": ["get", "POST", "get"]}),
        };
        let plugin = MethodFilterPlugin::from_config(&cfg).unwrap();

        let mut req_ok = L7Request::new(
            HttpMethod::Get,
            b"/v1",
            HttpVersion::Http11,
            HeaderView::new(&[]),
            b"",
        );
        assert!(matches!(plugin.on_request(&mut req_ok), Action::Continue));

        let mut req_bad = L7Request::new(
            HttpMethod::Delete,
            b"/v1",
            HttpVersion::Http11,
            HeaderView::new(&[]),
            b"",
        );
        assert!(matches!(
            plugin.on_request(&mut req_bad),
            Action::Respond(r) if r.status == 405
        ));
        assert_eq!(req_bad.headers.bypass_get("allow"), Some(b"GET, POST".as_slice()));
        assert_eq!(
            req_bad.headers.bypass_get("cache-control"),
            Some(b"no-store".as_slice())
        );

        assert!(
            validate_method_filter_config("mf", &json!({"allowed_methods": ["NONE"]})).is_err()
        );
        assert!(
            validate_method_filter_config("mf", &json!({"allowed_methods": ["GET"], "extra": 1}))
                .is_err()
        );
    }
}
