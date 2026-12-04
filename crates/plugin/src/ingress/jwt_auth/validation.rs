use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use http::header::HeaderName;
use serde::{Deserialize, Serialize};

use super::crypto::{JwtAlgorithm, VerifierKey};
use crate::error::PluginError;

pub const MODE_INTERNAL: u8 = 0;
pub const MODE_EXTERNAL: u8 = 1;
pub const MAX_CLOCK_SKEW_SECS: u64 = 3_600;
pub const MAX_CACHE_TTL_SECS: u64 = 86_400;
pub const MAX_CLAIMS_TO_HEADERS: usize = 64;
pub const DEFAULT_REFRESH_INTERVAL_SECS: u64 = 300;
pub const MIN_REFRESH_INTERVAL_SECS: u64 = 10;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_JWT_TASK_WEIGHT: u32 = 20;

fn default_mode() -> String {
    "internal".to_string()
}

const fn default_refresh_interval_secs() -> u64 {
    DEFAULT_REFRESH_INTERVAL_SECS
}

const fn default_request_timeout_secs() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_SECS
}

const fn default_true() -> bool {
    true
}

const fn default_task_weight() -> u32 {
    DEFAULT_JWT_TASK_WEIGHT
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum JwtTokenSourceConfig {
    #[serde(rename = "header")]
    Header {
        name: String,
        #[serde(default)]
        prefix: Option<String>,
    },
    #[serde(rename = "cookie")]
    Cookie { name: String },
    #[serde(rename = "query")]
    Query { param: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JwtAuthConfig {
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub algorithm: Option<String>,
    #[serde(default)]
    pub secret_key: Option<String>,
    #[serde(default)]
    pub public_key_pem: Option<String>,
    #[serde(default)]
    pub etp_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default = "default_refresh_interval_secs")]
    pub refresh_interval_secs: u64,
    #[serde(default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub preserve_static_key: bool,
    #[serde(default = "default_task_weight")]
    pub task_weight: u32,
    pub token_sources: Vec<JwtTokenSourceConfig>,
    pub validate_exp: bool,
    pub clock_skew_secs: u64,
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub audience: Option<String>,
    pub claims_to_headers: HashMap<String, String>,
    pub assert_claims: HashMap<String, String>,
    pub cache_ttl_secs: u64,
    #[serde(default)]
    pub hide_credentials: bool,
}

impl JwtAuthConfig {
    #[inline(always)]
    pub fn mode_bit(&self) -> u8 {
        if self.mode.eq_ignore_ascii_case("external") {
            MODE_EXTERNAL
        } else {
            MODE_INTERNAL
        }
    }
}

#[inline]
fn is_valid_claim_path(path: &str) -> bool {
    let trimmed = path.trim();
    !trimmed.is_empty() && trimmed.split('.').all(|seg| !seg.trim().is_empty())
}

#[inline]
fn is_valid_header_name(h: &str) -> bool {
    let trimmed = h.trim();
    !trimmed.is_empty() && HeaderName::from_str(trimmed).is_ok()
}

#[inline]
pub(crate) fn is_safe_http_path(path: &str) -> bool {
    !path.is_empty()
        && !path.bytes().any(|b| b <= 0x20 || b == 0x7F)
        && !path.chars().any(char::is_whitespace)
}

pub fn validate_jwt_auth_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<JwtAuthConfig, PluginError> {
    let mut cfg: JwtAuthConfig = serde_json::from_value(config_val.clone()).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has malformed or incomplete jwt_auth config: {e}"
        ))
    })?;

    let mode_norm = cfg.mode.trim().to_ascii_lowercase();
    let mode_bit = match mode_norm.as_str() {
        "internal" => MODE_INTERNAL,
        "external" => MODE_EXTERNAL,
        other => {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid jwt_auth mode '{other}'; expected 'internal' or 'external'"
            )));
        }
    };
    cfg.mode = mode_norm;

    let trimmed_etp = cfg
        .etp_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if cfg.etp_id.is_some() && trimmed_etp.is_none() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'etp_id' cannot be empty whitespace; omit or set null"
        )));
    }
    cfg.etp_id = trimmed_etp;

    if let Some(raw_path) = cfg.path.as_deref() {
        if raw_path.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'path' must not contain control bytes"
            )));
        }
        let p_trim = raw_path.trim();
        if p_trim.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'path' cannot be empty whitespace; omit or set null"
            )));
        }
        if !is_safe_http_path(p_trim) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'path' must not contain whitespace or control bytes"
            )));
        }
        cfg.path = Some(p_trim.to_string());
    }

    let raw_secret = cfg
        .secret_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if cfg.secret_key.is_some() && raw_secret.is_none() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'secret_key' cannot be empty whitespace; set null if unused"
        )));
    }
    cfg.secret_key = raw_secret;

    let raw_pem = cfg
        .public_key_pem
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if cfg.public_key_pem.is_some() && raw_pem.is_none() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'public_key_pem' cannot be empty whitespace; set null if unused"
        )));
    }
    cfg.public_key_pem = raw_pem;

    let has_static_secret = cfg.secret_key.is_some();
    let has_static_pem = cfg.public_key_pem.is_some();
    if has_static_secret && has_static_pem {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': cannot specify both 'secret_key' and 'public_key_pem'"
        )));
    }

    let parsed_alg = if let Some(alg_str) = cfg.algorithm.as_deref().map(str::trim) {
        if alg_str.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'algorithm' cannot be empty; omit or set null when using external ETP keys"
            )));
        }
        let alg = JwtAlgorithm::from_str(alg_str)
            .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}': {e}")))?;
        cfg.algorithm = Some(alg.as_str().to_string());
        Some(alg)
    } else {
        cfg.algorithm = None;
        None
    };

    if has_static_secret || has_static_pem {
        let alg = parsed_alg.ok_or_else(|| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}': static key ('secret_key' / 'public_key_pem') requires 'algorithm' to be pinned"
            ))
        })?;
        if has_static_secret && !alg.is_symmetric() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': asymmetric algorithm '{}' must not set 'secret_key'",
                alg.as_str()
            )));
        }
        if has_static_pem && alg.is_symmetric() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': symmetric algorithm '{}' must not set 'public_key_pem'",
                alg.as_str()
            )));
        }
        VerifierKey::new(
            alg,
            cfg.secret_key.as_deref(),
            cfg.public_key_pem.as_deref(),
        )
        .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}': {e}")))?;
    }

    if mode_bit == MODE_INTERNAL {
        if cfg.etp_id.is_some() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': mode 'internal' forbids 'etp_id'; use mode 'external' to fetch keys from ETP"
            )));
        }
        if cfg.path.is_some() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': mode 'internal' forbids 'path'"
            )));
        }
        if parsed_alg.is_none() || (!has_static_secret && !has_static_pem) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': mode 'internal' requires 'algorithm' and either 'secret_key' or 'public_key_pem'"
            )));
        }
        cfg.task_weight = 0;
    } else {
        if cfg.etp_id.is_none() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': mode 'external' requires non-empty 'etp_id'"
            )));
        }
        if cfg.refresh_interval_secs < MIN_REFRESH_INTERVAL_SECS {
            cfg.refresh_interval_secs = MIN_REFRESH_INTERVAL_SECS;
        }
        if cfg.request_timeout_secs == 0 {
            cfg.request_timeout_secs = DEFAULT_REQUEST_TIMEOUT_SECS;
        }
        cfg.task_weight = cfg.task_weight.clamp(1, 100);
    }

    if cfg.token_sources.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': token_sources list cannot be empty"
        )));
    }

    for (idx, src) in cfg.token_sources.iter_mut().enumerate() {
        match src {
            JwtTokenSourceConfig::Header { name, .. } => {
                let trimmed = name.trim();
                if !is_valid_header_name(trimmed) {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': token source at index {idx} has invalid header name '{name}'"
                    )));
                }
                *name = trimmed.to_ascii_lowercase();
            }
            JwtTokenSourceConfig::Cookie { name } => {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': token source at index {idx} has empty cookie name"
                    )));
                }
                *name = trimmed.to_string();
            }
            JwtTokenSourceConfig::Query { param } => {
                let trimmed = param.trim();
                if trimmed.is_empty() {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': token source at index {idx} has empty query parameter name"
                    )));
                }
                *param = trimmed.to_string();
            }
        }
    }

    if let Some(iss) = &cfg.issuer {
        let trimmed = iss.trim();
        if trimmed.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'issuer' cannot be empty; set null to disable issuer verification"
            )));
        }
        cfg.issuer = Some(trimmed.to_string());
    }
    if let Some(aud) = &cfg.audience {
        let trimmed = aud.trim();
        if trimmed.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'audience' cannot be empty; set null to disable audience verification"
            )));
        }
        cfg.audience = Some(trimmed.to_string());
    }

    if cfg.claims_to_headers.len() > MAX_CLAIMS_TO_HEADERS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': claims_to_headers exceeds maximum of {MAX_CLAIMS_TO_HEADERS} rules"
        )));
    }
    let mut normalized_claims = HashMap::with_capacity(cfg.claims_to_headers.len());
    let mut seen_headers = HashSet::with_capacity(cfg.claims_to_headers.len());
    for (claim, header) in &cfg.claims_to_headers {
        let c_trim = claim.trim();
        if !is_valid_claim_path(c_trim) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid claim path '{claim}' in claims_to_headers"
            )));
        }
        let h_trim = header.trim();
        if !is_valid_header_name(h_trim) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': target header name '{header}' in claims_to_headers is invalid"
            )));
        }
        let h_low = h_trim.to_ascii_lowercase();
        if !seen_headers.insert(h_low.clone()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate target header '{h_low}' in claims_to_headers"
            )));
        }
        normalized_claims.insert(c_trim.to_string(), h_low);
    }
    cfg.claims_to_headers = normalized_claims;

    let mut normalized_asserts = HashMap::with_capacity(cfg.assert_claims.len());
    for (claim, expected) in &cfg.assert_claims {
        let c_trim = claim.trim();
        if !is_valid_claim_path(c_trim) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid claim path '{claim}' in assert_claims"
            )));
        }
        normalized_asserts.insert(c_trim.to_string(), expected.clone());
    }
    cfg.assert_claims = normalized_asserts;

    if cfg.clock_skew_secs > MAX_CLOCK_SKEW_SECS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': clock_skew_secs ({}) exceeds maximum allowable {MAX_CLOCK_SKEW_SECS}s",
            cfg.clock_skew_secs
        )));
    }
    if cfg.cache_ttl_secs > MAX_CACHE_TTL_SECS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': cache_ttl_secs ({}) exceeds maximum allowable {MAX_CACHE_TTL_SECS}s",
            cfg.cache_ttl_secs
        )));
    }

    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_config() {
        let internal = json!({
            "mode": "internal",
            "algorithm": "HS256",
            "secret_key": "secret-key-material",
            "token_sources": [{ "type": "header", "name": "Authorization", "prefix": "Bearer " }],
            "validate_exp": true,
            "clock_skew_secs": 60,
            "issuer": "https://auth.aurora.local",
            "claims_to_headers": { "sub": "X-User-ID" },
            "assert_claims": {},
            "cache_ttl_secs": 300,
            "hide_credentials": true
        });
        let cfg = validate_jwt_auth_config("jwt", &internal).unwrap();
        assert_eq!(cfg.mode_bit(), MODE_INTERNAL);
        assert_eq!(cfg.task_weight, 0);
        assert!(cfg.hide_credentials);
        assert_eq!(cfg.claims_to_headers.get("sub").unwrap(), "x-user-id");

        let external = json!({
            "mode": "external",
            "etp_id": "vault-prod",
            "path": "/v1/secret/data/jwt",
            "refresh_interval_secs": 3,
            "token_sources": [{ "type": "header", "name": "authorization", "prefix": "Bearer " }],
            "validate_exp": true,
            "clock_skew_secs": 30,
            "claims_to_headers": {},
            "assert_claims": {},
            "cache_ttl_secs": 300
        });
        let ext_cfg = validate_jwt_auth_config("jwt", &external).unwrap();
        assert_eq!(ext_cfg.mode_bit(), MODE_EXTERNAL);
        assert_eq!(ext_cfg.refresh_interval_secs, MIN_REFRESH_INTERVAL_SECS);
        assert!(!ext_cfg.hide_credentials);
        assert!(ext_cfg.algorithm.is_none());

        let mut smuggled = external.clone();
        smuggled["path"] = json!("/jwks.json HTTP/1.1\r\nX-Injected: 1");
        assert!(validate_jwt_auth_config("jwt", &smuggled).is_err());

        let mut dup_hdr = internal;
        dup_hdr["claims_to_headers"] = json!({ "sub": "X-Id", "email": "x-id" });
        assert!(validate_jwt_auth_config("jwt", &dup_hdr).is_err());
    }
}
