use std::collections::HashSet;
use std::str::FromStr;

use http::header::HeaderName;
use serde::{Deserialize, Serialize};

use crate::error::PluginError;

pub const MAX_TTL_SECS: u64 = 86_400;
pub const MAX_TIMEOUT_MS: u64 = 60_000;
pub const MAX_CLAIMS_TO_HEADERS: usize = 64;

fn default_auth_method() -> String {
    "client_secret_basic".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimToHeaderConfig {
    pub claim: String,
    pub header: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Oauth2IntrospectionConfig {
    pub etp_id: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default = "default_auth_method")]
    pub auth_method: String,
    pub token_headers: Vec<String>,
    pub token_cookies: Vec<String>,
    pub token_query_params: Vec<String>,
    pub token_type_hint: String,
    pub cache_ttl_seconds: u64,
    pub negative_cache_ttl_seconds: u64,
    pub request_timeout_ms: u64,
    pub required_scopes: Vec<String>,
    pub claims_to_headers: Vec<ClaimToHeaderConfig>,
    pub hide_credentials: bool,
    pub fallback_behavior: String,
}

#[inline]
fn is_valid_header_name(h: &str) -> bool {
    let trimmed = h.trim();
    !trimmed.is_empty() && HeaderName::from_str(trimmed).is_ok()
}

#[inline]
fn is_valid_claim_path(path: &str) -> bool {
    let trimmed = path.trim();
    !trimmed.is_empty() && trimmed.split('.').all(|seg| !seg.trim().is_empty())
}

pub fn validate_oauth2_introspection_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<Oauth2IntrospectionConfig, PluginError> {
    let mut cfg: Oauth2IntrospectionConfig =
        serde_json::from_value(config_val.clone()).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}' has malformed or incomplete oauth2_introspection config: {e}"
            ))
        })?;

    cfg.etp_id = cfg.etp_id.trim().to_string();
    if cfg.etp_id.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': etp_id cannot be empty"
        )));
    }
    if let Some(ref mut path) = cfg.path {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path cannot be empty when specified"
            )));
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path must be a relative endpoint path, not a full URL ('{trimmed}')"
            )));
        }
        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path '{trimmed}' contains invalid whitespace or control characters"
            )));
        }
        *path = trimmed.to_string();
    }

    if let Some(ref mut cid) = cfg.client_id {
        let trimmed = cid.trim();
        if trimmed.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': client_id cannot be empty when specified"
            )));
        }
        *cid = trimmed.to_string();
    }
    if let Some(ref csec) = cfg.client_secret
        && csec.trim().is_empty()
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': client_secret cannot be empty when specified"
        )));
    }

    let method = cfg.auth_method.trim().to_ascii_lowercase();
    if method != "client_secret_basic" && method != "client_secret_post" && method != "none" {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': auth_method '{}' is invalid; strictly 'client_secret_basic', 'client_secret_post', or 'none' are supported",
            cfg.auth_method
        )));
    }
    cfg.auth_method = method;

    if cfg.token_headers.is_empty()
        && cfg.token_cookies.is_empty()
        && cfg.token_query_params.is_empty()
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': at least one token extraction source (token_headers, token_cookies, or token_query_params) must be defined"
        )));
    }

    for (idx, hname) in cfg.token_headers.iter_mut().enumerate() {
        let trimmed = hname.trim();
        if !is_valid_header_name(trimmed) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': token_headers[{idx}] contains invalid header name '{hname}'"
            )));
        }
        *hname = trimmed.to_ascii_lowercase();
    }
    for (idx, cname) in cfg.token_cookies.iter_mut().enumerate() {
        let trimmed = cname.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x20 || b == b'=' || b == b';') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': token_cookies[{idx}] contains invalid cookie name '{cname}'"
            )));
        }
        *cname = trimmed.to_string();
    }
    for (idx, qname) in cfg.token_query_params.iter_mut().enumerate() {
        let trimmed = qname.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x20 || b == b'=' || b == b'&') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': token_query_params[{idx}] contains invalid query parameter '{qname}'"
            )));
        }
        *qname = trimmed.to_string();
    }

    let hint = cfg.token_type_hint.trim().to_ascii_lowercase();
    if hint != "access_token" && hint != "refresh_token" && hint != "none" {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': token_type_hint '{}' is invalid; strictly 'access_token', 'refresh_token', or 'none' are supported",
            cfg.token_type_hint
        )));
    }
    cfg.token_type_hint = hint;

    if cfg.cache_ttl_seconds > MAX_TTL_SECS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': cache_ttl_seconds must be 0..={MAX_TTL_SECS} (got {})",
            cfg.cache_ttl_seconds
        )));
    }
    if cfg.negative_cache_ttl_seconds > MAX_TTL_SECS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': negative_cache_ttl_seconds must be 0..={MAX_TTL_SECS} (got {})",
            cfg.negative_cache_ttl_seconds
        )));
    }
    if cfg.request_timeout_ms == 0 || cfg.request_timeout_ms > MAX_TIMEOUT_MS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': request_timeout_ms must be 1..={MAX_TIMEOUT_MS} (got {})",
            cfg.request_timeout_ms
        )));
    }

    for (idx, scope) in cfg.required_scopes.iter_mut().enumerate() {
        let trimmed = scope.trim();
        if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': required_scopes[{idx}] must be a non-empty single scope token"
            )));
        }
        *scope = trimmed.to_string();
    }

    if cfg.claims_to_headers.len() > MAX_CLAIMS_TO_HEADERS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': claims_to_headers exceeds maximum of {MAX_CLAIMS_TO_HEADERS} rules"
        )));
    }
    let mut seen_headers = HashSet::with_capacity(cfg.claims_to_headers.len());
    for (idx, rule) in cfg.claims_to_headers.iter_mut().enumerate() {
        if !is_valid_claim_path(&rule.claim) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': claims_to_headers[{idx}].claim '{}' is invalid",
                rule.claim
            )));
        }
        if !is_valid_header_name(&rule.header) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': claims_to_headers[{idx}].header '{}' is invalid",
                rule.header
            )));
        }
        rule.claim = rule.claim.trim().to_string();
        rule.header = rule.header.trim().to_ascii_lowercase();
        if !seen_headers.insert(rule.header.clone()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate target header '{}' in claims_to_headers",
                rule.header
            )));
        }
    }

    let fb = cfg.fallback_behavior.trim().to_ascii_lowercase();
    if fb != "reject" && fb != "allow" {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': fallback_behavior '{}' must be 'reject' or 'allow'",
            cfg.fallback_behavior
        )));
    }
    cfg.fallback_behavior = fb;

    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_config() {
        let raw = json!({
            "etp_id": "kc-prod",
            "token_headers": ["Authorization"],
            "token_cookies": [],
            "token_query_params": [],
            "token_type_hint": "access_token",
            "cache_ttl_seconds": 60,
            "negative_cache_ttl_seconds": 5,
            "request_timeout_ms": 2000,
            "required_scopes": ["read"],
            "claims_to_headers": [{"claim": "sub", "header": "X-User-Id"}],
            "hide_credentials": true,
            "fallback_behavior": "reject"
        });
        let cfg = validate_oauth2_introspection_config("oauth", &raw).unwrap();
        assert_eq!(cfg.token_headers, vec!["authorization"]);
        assert_eq!(cfg.claims_to_headers[0].header, "x-user-id");
        assert_eq!(cfg.auth_method, "client_secret_basic");

        let mut bad = raw.clone();
        bad["fallback_behavior"] = json!("bypass");
        assert!(validate_oauth2_introspection_config("oauth", &bad).is_err());

        let mut dup = raw;
        dup["claims_to_headers"] = json!([
            {"claim": "sub", "header": "X-User"},
            {"claim": "cid", "header": "x-user"}
        ]);
        assert!(validate_oauth2_introspection_config("oauth", &dup).is_err());
    }
}
