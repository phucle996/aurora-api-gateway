use aurora_engine::{HeaderKey, L7Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::egress::PostResponsePlugin;
use crate::error::PluginError;

const MAX_HEADER_VALUE_LEN: usize = 8192;

const KEY_STRICT_TRANSPORT_SECURITY: HeaderKey =
    HeaderKey::from_static("strict-transport-security");
const KEY_X_CONTENT_TYPE_OPTIONS: HeaderKey = HeaderKey::from_static("x-content-type-options");
const KEY_X_FRAME_OPTIONS: HeaderKey = HeaderKey::from_static("x-frame-options");
const KEY_REFERRER_POLICY: HeaderKey = HeaderKey::from_static("referrer-policy");
const KEY_CONTENT_SECURITY_POLICY: HeaderKey = HeaderKey::from_static("content-security-policy");
const KEY_PERMISSIONS_POLICY: HeaderKey = HeaderKey::from_static("permissions-policy");
const KEY_CROSS_ORIGIN_OPENER_POLICY: HeaderKey =
    HeaderKey::from_static("cross-origin-opener-policy");
const KEY_CROSS_ORIGIN_EMBEDDER_POLICY: HeaderKey =
    HeaderKey::from_static("cross-origin-embedder-policy");
const KEY_CROSS_ORIGIN_RESOURCE_POLICY: HeaderKey =
    HeaderKey::from_static("cross-origin-resource-policy");
const KEY_X_PERMITTED_CROSS_DOMAIN_POLICIES: HeaderKey =
    HeaderKey::from_static("x-permitted-cross-domain-policies");
const KEY_X_XSS_PROTECTION: HeaderKey = HeaderKey::from_static("x-xss-protection");

const REQUIRED_HEADER_KEYS: &[&str] = &[
    "hsts",
    "frame_options",
    "content_type_nosniff",
    "referrer_policy",
    "content_security_policy",
    "permissions_policy",
    "cross_origin_opener_policy",
    "cross_origin_embedder_policy",
    "cross_origin_resource_policy",
    "cross_domain_policies",
    "xss_protection",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HstsConfig {
    pub enable: bool,
    pub max_age_secs: u64,
    pub include_subdomains: bool,
    pub preload: bool,
}

impl Default for HstsConfig {
    fn default() -> Self {
        Self {
            enable: true,
            max_age_secs: 31_536_000,
            include_subdomains: true,
            preload: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityHeadersConfig {
    pub hsts: HstsConfig,
    pub frame_options: String,
    pub content_type_nosniff: bool,
    pub referrer_policy: String,
    pub content_security_policy: Option<String>,
    pub permissions_policy: Option<String>,
    pub cross_origin_opener_policy: Option<String>,
    pub cross_origin_embedder_policy: Option<String>,
    pub cross_origin_resource_policy: Option<String>,
    pub cross_domain_policies: Option<String>,
    pub xss_protection: Option<String>,
}

impl Default for SecurityHeadersConfig {
    fn default() -> Self {
        Self {
            hsts: HstsConfig::default(),
            frame_options: "DENY".to_string(),
            content_type_nosniff: true,
            referrer_policy: "strict-origin-when-cross-origin".to_string(),
            content_security_policy: None,
            permissions_policy: None,
            cross_origin_opener_policy: None,
            cross_origin_embedder_policy: None,
            cross_origin_resource_policy: None,
            cross_domain_policies: None,
            xss_protection: None,
        }
    }
}

#[inline]
fn is_valid_header_value(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_HEADER_VALUE_LEN
        && s.bytes().all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
}

fn validate_config_fields(
    plugin_id: &str,
    mut cfg: SecurityHeadersConfig,
) -> Result<SecurityHeadersConfig, PluginError> {
    if cfg.hsts.enable && cfg.hsts.max_age_secs == 0 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': hsts is enabled but max_age_secs is 0"
        )));
    }

    let fo_upper = cfg.frame_options.trim().to_ascii_uppercase();
    cfg.frame_options = match fo_upper.as_str() {
        "DENY" => "DENY".to_string(),
        "SAMEORIGIN" => "SAMEORIGIN".to_string(),
        "NONE" => "none".to_string(),
        other => {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid frame_options '{other}' (expected 'DENY', 'SAMEORIGIN', or 'none')"
            )));
        }
    };

    let rp_lower = cfg.referrer_policy.trim().to_ascii_lowercase();
    match rp_lower.as_str() {
        "no-referrer"
        | "no-referrer-when-downgrade"
        | "origin"
        | "origin-when-cross-origin"
        | "same-origin"
        | "strict-origin"
        | "strict-origin-when-cross-origin"
        | "unsafe-url"
        | "none" => {
            cfg.referrer_policy = rp_lower;
        }
        other => {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid referrer_policy '{other}'"
            )));
        }
    }

    if let Some(ref csp) = cfg.content_security_policy {
        let trimmed = csp.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            cfg.content_security_policy = Some("none".to_string());
        } else if !is_valid_header_value(trimmed) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid content_security_policy header value"
            )));
        } else {
            cfg.content_security_policy = Some(trimmed.to_string());
        }
    }

    if let Some(ref pp) = cfg.permissions_policy {
        let trimmed = pp.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            cfg.permissions_policy = Some("none".to_string());
        } else if !is_valid_header_value(trimmed) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid permissions_policy header value"
            )));
        } else {
            cfg.permissions_policy = Some(trimmed.to_string());
        }
    }

    if let Some(ref coop) = cfg.cross_origin_opener_policy {
        let lower = coop.trim().to_ascii_lowercase();
        match lower.as_str() {
            "same-origin" | "same-origin-allow-popups" | "unsafe-none" | "none" => {
                cfg.cross_origin_opener_policy = Some(lower);
            }
            other => {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid cross_origin_opener_policy '{other}'"
                )));
            }
        }
    }

    if let Some(ref coep) = cfg.cross_origin_embedder_policy {
        let lower = coep.trim().to_ascii_lowercase();
        match lower.as_str() {
            "require-corp" | "credentialless" | "unsafe-none" | "none" => {
                cfg.cross_origin_embedder_policy = Some(lower);
            }
            other => {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid cross_origin_embedder_policy '{other}'"
                )));
            }
        }
    }

    if let Some(ref corp) = cfg.cross_origin_resource_policy {
        let lower = corp.trim().to_ascii_lowercase();
        match lower.as_str() {
            "same-origin" | "same-site" | "cross-origin" | "none" => {
                cfg.cross_origin_resource_policy = Some(lower);
            }
            other => {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid cross_origin_resource_policy '{other}'"
                )));
            }
        }
    }

    if let Some(ref xpd) = cfg.cross_domain_policies {
        let lower = xpd.trim().to_ascii_lowercase();
        match lower.as_str() {
            "none" | "master-only" | "by-content-type" | "by-ftp-filename" | "all" => {
                cfg.cross_domain_policies = Some(lower);
            }
            other => {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid cross_domain_policies '{other}'"
                )));
            }
        }
    }

    if let Some(ref xxss) = cfg.xss_protection {
        let trimmed = xxss.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            cfg.xss_protection = Some("none".to_string());
        } else {
            match trimmed {
                "0" | "1" | "1; mode=block" => {
                    cfg.xss_protection = Some(trimmed.to_string());
                }
                other => {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': invalid xss_protection '{other}'"
                    )));
                }
            }
        }
    }

    Ok(cfg)
}

pub fn validate_security_headers_config(
    plugin_id: &str,
    config_val: &Value,
) -> Result<SecurityHeadersConfig, PluginError> {
    let obj = config_val.as_object().ok_or_else(|| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}': security_headers config must be a JSON object"
        ))
    })?;

    for &key in REQUIRED_HEADER_KEYS {
        if !obj.contains_key(key) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': missing required configuration key '{key}'"
            )));
        }
    }

    let cfg: SecurityHeadersConfig = Deserialize::deserialize(config_val).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid security_headers config: {e}"
        ))
    })?;

    validate_config_fields(plugin_id, cfg)
}

pub mod validation {
    pub use super::{HstsConfig, SecurityHeadersConfig, validate_security_headers_config};
}

#[repr(align(64))]
pub struct SecurityHeadersPlugin {
    entries: Box<[(HeaderKey, Box<[u8]>)]>,
    id: Box<str>,
}

const _: () = assert!(std::mem::size_of::<SecurityHeadersPlugin>() == 64);

impl SecurityHeadersPlugin {
    pub fn new(id: impl Into<String>) -> Self {
        Self::from_validated(id.into(), SecurityHeadersConfig::default())
    }

    pub fn with_config(
        id: impl Into<String>,
        config: SecurityHeadersConfig,
    ) -> Result<Self, PluginError> {
        let id_str = id.into();
        let validated = validate_config_fields(&id_str, config)?;
        Ok(Self::from_validated(id_str, validated))
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let validated = validate_security_headers_config(&config.id, &config.config)?;
        Ok(Self::from_validated(config.id.clone(), validated))
    }

    fn from_validated(id: String, cfg: SecurityHeadersConfig) -> Self {
        let mut entries = Vec::with_capacity(11);

        if cfg.hsts.enable {
            let mut hsts = format!("max-age={}", cfg.hsts.max_age_secs);
            if cfg.hsts.include_subdomains {
                hsts.push_str("; includeSubDomains");
            }
            if cfg.hsts.preload {
                hsts.push_str("; preload");
            }
            entries.push((KEY_STRICT_TRANSPORT_SECURITY, hsts.into_bytes().into()));
        }

        if cfg.content_type_nosniff {
            entries.push((KEY_X_CONTENT_TYPE_OPTIONS, b"nosniff".as_slice().into()));
        }

        if cfg.frame_options != "none" {
            entries.push((KEY_X_FRAME_OPTIONS, cfg.frame_options.into_bytes().into()));
        }

        if cfg.referrer_policy != "none" {
            entries.push((KEY_REFERRER_POLICY, cfg.referrer_policy.into_bytes().into()));
        }

        let optional_skip_none: [(HeaderKey, Option<String>); 6] = [
            (KEY_CONTENT_SECURITY_POLICY, cfg.content_security_policy),
            (KEY_PERMISSIONS_POLICY, cfg.permissions_policy),
            (
                KEY_CROSS_ORIGIN_OPENER_POLICY,
                cfg.cross_origin_opener_policy,
            ),
            (
                KEY_CROSS_ORIGIN_EMBEDDER_POLICY,
                cfg.cross_origin_embedder_policy,
            ),
            (
                KEY_CROSS_ORIGIN_RESOURCE_POLICY,
                cfg.cross_origin_resource_policy,
            ),
            (KEY_X_XSS_PROTECTION, cfg.xss_protection),
        ];

        for (key, maybe_val) in optional_skip_none {
            if let Some(val) = maybe_val
                && !val.is_empty()
                && val != "none"
            {
                entries.push((key, val.into_bytes().into()));
            }
        }

        if let Some(xpd) = cfg.cross_domain_policies
            && !xpd.is_empty()
        {
            entries.push((KEY_X_PERMITTED_CROSS_DOMAIN_POLICIES, xpd.into_bytes().into()));
        }

        Self {
            entries: entries.into_boxed_slice(),
            id: id.into_boxed_str(),
        }
    }
}

impl PostResponsePlugin for SecurityHeadersPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline]
    fn on_response(
        &self,
        _req_state: &aurora_engine::RequestState,
        _req_headers: &aurora_engine::HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        for (key, value) in &self.entries {
            resp.headers.insert(key, value);
        }
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Write)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{HeaderView, RequestState};
    use serde_json::json;

    fn full_config_json() -> Value {
        json!({
            "hsts": {
                "enable": true,
                "max_age_secs": 31536000,
                "include_subdomains": true,
                "preload": true
            },
            "frame_options": "SAMEORIGIN",
            "content_type_nosniff": true,
            "referrer_policy": "no-referrer",
            "content_security_policy": "default-src 'self'",
            "permissions_policy": "geolocation=()",
            "cross_origin_opener_policy": "same-origin",
            "cross_origin_embedder_policy": "require-corp",
            "cross_origin_resource_policy": "same-site",
            "cross_domain_policies": "none",
            "xss_protection": "None"
        })
    }

    #[test]
    fn inject_configured_headers() {
        let cfg = PluginConfig {
            id: "sec-1".into(),
            kind: "security_headers".into(),
            config: full_config_json(),
        };
        let plugin = SecurityHeadersPlugin::from_config(&cfg).unwrap();
        let mut resp = L7Response::empty(200);
        plugin.on_response(&RequestState::default(), &HeaderView::empty(), &mut resp);

        assert_eq!(
            resp.headers.get(&KEY_STRICT_TRANSPORT_SECURITY),
            Some(b"max-age=31536000; includeSubDomains; preload".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_X_CONTENT_TYPE_OPTIONS),
            Some(b"nosniff".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_X_FRAME_OPTIONS),
            Some(b"SAMEORIGIN".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_REFERRER_POLICY),
            Some(b"no-referrer".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_CONTENT_SECURITY_POLICY),
            Some(b"default-src 'self'".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_PERMISSIONS_POLICY),
            Some(b"geolocation=()".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_CROSS_ORIGIN_OPENER_POLICY),
            Some(b"same-origin".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_CROSS_ORIGIN_EMBEDDER_POLICY),
            Some(b"require-corp".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_CROSS_ORIGIN_RESOURCE_POLICY),
            Some(b"same-site".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_X_PERMITTED_CROSS_DOMAIN_POLICIES),
            Some(b"none".as_slice())
        );
        assert_eq!(resp.headers.get(&KEY_X_XSS_PROTECTION), None);
    }

    #[test]
    fn validate_config() {
        let mut bad_frame = full_config_json();
        bad_frame["frame_options"] = json!("ALLOW-FROM");
        assert!(validate_security_headers_config("sec", &bad_frame).is_err());

        let mut bad_csp_short = full_config_json();
        bad_csp_short["content_security_policy"] = json!("a\r\nb: c");
        assert!(validate_security_headers_config("sec", &bad_csp_short).is_err());

        let mut bad_csp_long = full_config_json();
        bad_csp_long["content_security_policy"] = json!("default-src 'self'\r\nX-Injected: 1");
        assert!(validate_security_headers_config("sec", &bad_csp_long).is_err());

        let mut bad_pp = full_config_json();
        bad_pp["permissions_policy"] = json!("camera=()\x00");
        assert!(validate_security_headers_config("sec", &bad_pp).is_err());

        let mut unknown = full_config_json();
        unknown["extra_field"] = json!(true);
        assert!(validate_security_headers_config("sec", &unknown).is_err());

        let mut missing = full_config_json();
        missing.as_object_mut().unwrap().remove("xss_protection");
        assert!(validate_security_headers_config("sec", &missing).is_err());
    }
}
