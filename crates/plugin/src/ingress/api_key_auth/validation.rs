use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::PluginError;

pub const MAX_API_KEY_LEN: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyMode {
    #[default]
    Local,
    External,
}

#[inline(always)]
const fn default_cache_ttl_secs() -> u64 {
    300
}

#[inline(always)]
const fn default_negative_ttl_secs() -> u64 {
    30
}

#[inline(always)]
const fn default_cache_slots_per_core() -> usize {
    256
}

#[inline(always)]
fn default_key_prefix() -> String {
    "aurora:api_keys".to_string()
}

#[inline(always)]
fn default_table_name() -> String {
    "aurora_api_keys".to_string()
}

#[inline(always)]
const fn default_request_timeout_ms() -> u64 {
    2000
}

#[inline(always)]
fn default_fallback_behavior() -> String {
    "reject".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiKeyEntryConfig {
    pub key: String,
    #[serde(default)]
    pub expires_at: u64,
    #[serde(default)]
    pub inject_headers: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiKeyAuthConfig {
    #[serde(default)]
    pub mode: ApiKeyMode,
    pub header_name: String,
    #[serde(default)]
    pub strip_prefix: Option<String>,
    #[serde(default)]
    pub query_param: Option<String>,
    #[serde(default)]
    pub hide_credentials: bool,
    #[serde(default = "default_cache_ttl_secs")]
    pub cache_ttl_secs: u64,
    #[serde(default = "default_negative_ttl_secs")]
    pub negative_ttl_secs: u64,
    #[serde(default = "default_cache_slots_per_core")]
    pub cache_slots_per_core: usize,
    #[serde(default)]
    pub keys: Vec<ApiKeyEntryConfig>,
    #[serde(default)]
    pub etp_id: Option<String>,
    #[serde(default = "default_key_prefix")]
    pub key_prefix: String,
    #[serde(default = "default_table_name")]
    pub table_name: String,
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_fallback_behavior")]
    pub fallback_behavior: String,
}

const TCHAR_LUT: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric()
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
            );
        i += 1;
    }
    t
};

#[inline]
pub(crate) fn is_valid_header_name(h: &str) -> bool {
    let b = h.trim().as_bytes();
    !b.is_empty() && b.len() <= 255 && b.iter().all(|&c| TCHAR_LUT[c as usize])
}

#[inline]
pub(crate) fn is_forbidden_inject_header(lower: &str) -> bool {
    matches!(
        lower,
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "upgrade"
            | "proxy-connection"
            | "proxy-authenticate"
            | "proxy-authorization"
    )
}

#[inline]
pub(crate) fn is_valid_header_value(v: &str) -> bool {
    v.bytes().all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
}

fn is_valid_sql_segment(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 63 {
        return false;
    }
    if !(b[0].is_ascii_alphabetic() || b[0] == b'_') {
        return false;
    }
    b[1..].iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

pub(crate) fn is_valid_sql_identifier(s: &str) -> bool {
    if s.is_empty() || s.len() > 128 {
        return false;
    }
    match s.split_once('.') {
        Some((schema, table)) => {
            !table.contains('.') && is_valid_sql_segment(schema) && is_valid_sql_segment(table)
        }
        None => is_valid_sql_segment(s),
    }
}

pub fn validate_api_key_auth_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<ApiKeyAuthConfig, PluginError> {
    let mut cfg: ApiKeyAuthConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid api_key_auth config: {e}"
        ))
    })?;

    cfg.header_name = cfg.header_name.trim().to_ascii_lowercase();
    if !is_valid_header_name(&cfg.header_name) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid header_name '{}'",
            cfg.header_name
        )));
    }

    if let Some(prefix) = cfg.strip_prefix.as_ref()
        && (prefix.trim().is_empty() || !is_valid_header_value(prefix))
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': strip_prefix must be non-empty without control bytes"
        )));
    }

    if let Some(qp) = cfg.query_param.as_mut() {
        let trimmed = qp.trim();
        if trimmed.is_empty()
            || trimmed
                .bytes()
                .any(|b| b <= 0x20 || b == 0x7F || b == b'=' || b == b'&' || b == b'#')
        {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid query_param '{qp}'"
            )));
        }
        *qp = trimmed.to_string();
    }

    if cfg.cache_ttl_secs == 0 || cfg.cache_ttl_secs > 86_400 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': cache_ttl_secs ({}) must be in 1..=86400",
            cfg.cache_ttl_secs
        )));
    }

    if cfg.negative_ttl_secs > 3600 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': negative_ttl_secs ({}) must be in 0..=3600",
            cfg.negative_ttl_secs
        )));
    }

    if cfg.cache_slots_per_core < 256 || cfg.cache_slots_per_core > 65_536 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': cache_slots_per_core ({}) must be in 256..=65536",
            cfg.cache_slots_per_core
        )));
    }
    cfg.cache_slots_per_core = cfg.cache_slots_per_core.next_power_of_two();

    match cfg.mode {
        ApiKeyMode::Local => {
            if cfg.etp_id.is_some() {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': etp_id is forbidden when mode is 'local'"
                )));
            }
            if cfg.keys.is_empty() {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': keys list cannot be empty in 'local' mode"
                )));
            }
            let mut seen_keys = HashSet::with_capacity(cfg.keys.len());
            for (idx, entry) in cfg.keys.iter_mut().enumerate() {
                let trimmed = entry.key.trim().to_string();
                if trimmed.is_empty() || trimmed.len() > MAX_API_KEY_LEN {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': key at index {idx} length {} must be within 1..={MAX_API_KEY_LEN} bytes",
                        trimmed.len()
                    )));
                }
                if !seen_keys.insert(trimmed.clone()) {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': duplicate key at index {idx}"
                    )));
                }
                entry.key = trimmed;

                let mut normalized = HashMap::with_capacity(entry.inject_headers.len());
                for (hname, hval) in &entry.inject_headers {
                    let lower = hname.trim().to_ascii_lowercase();
                    if !is_valid_header_name(&lower) || is_forbidden_inject_header(&lower) {
                        return Err(PluginError::Config(format!(
                            "Plugin '{plugin_id}': key at index {idx} has invalid or forbidden inject_headers name '{hname}'"
                        )));
                    }
                    if !is_valid_header_value(hval) {
                        return Err(PluginError::Config(format!(
                            "Plugin '{plugin_id}': inject_headers value for '{hname}' contains invalid bytes"
                        )));
                    }
                    normalized.insert(lower, hval.clone());
                }
                entry.inject_headers = normalized;
            }
        }
        ApiKeyMode::External => {
            let etp_id = cfg
                .etp_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    PluginError::Config(format!(
                        "Plugin '{plugin_id}': mode 'external' requires non-empty 'etp_id'"
                    ))
                })?
                .to_string();
            cfg.etp_id = Some(etp_id);

            if !cfg.keys.is_empty() {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': static 'keys' must be empty when mode is 'external'"
                )));
            }

            cfg.key_prefix = cfg.key_prefix.trim().to_string();
            if cfg.key_prefix.is_empty() || !is_valid_header_value(&cfg.key_prefix) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': key_prefix must be non-empty without control bytes"
                )));
            }

            cfg.table_name = cfg.table_name.trim().to_string();
            if !is_valid_sql_identifier(&cfg.table_name) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid table_name '{}'",
                    cfg.table_name
                )));
            }

            if !(100..=30_000).contains(&cfg.request_timeout_ms) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': request_timeout_ms ({}) must be in 100..=30000",
                    cfg.request_timeout_ms
                )));
            }

            cfg.fallback_behavior = cfg.fallback_behavior.trim().to_ascii_lowercase();
            if cfg.fallback_behavior != "reject" && cfg.fallback_behavior != "allow" {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': fallback_behavior must be 'reject' or 'allow', got '{}'",
                    cfg.fallback_behavior
                )));
            }
        }
    }

    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_local_and_external() {
        let local = json!({
            "header_name": "  X-API-Key ",
            "hide_credentials": true,
            "cache_slots_per_core": 300,
            "keys": [{"key": "sk-live-123456", "inject_headers": {"X-Tenant": "acme"}}]
        });
        let cfg = validate_api_key_auth_config("ak", &local).unwrap();
        assert_eq!(cfg.header_name, "x-api-key");
        assert_eq!(cfg.cache_slots_per_core, 512);
        assert_eq!(cfg.keys[0].inject_headers.get("x-tenant").unwrap(), "acme");

        let bad_sql = json!({
            "mode": "external",
            "header_name": "x-api-key",
            "etp_id": "pg-1",
            "table_name": "api_keys--drop"
        });
        assert!(validate_api_key_auth_config("ak", &bad_sql).is_err());

        let bad_hop = json!({
            "header_name": "x-api-key",
            "keys": [{"key": "sk-1", "inject_headers": {"Host": "evil.com"}}]
        });
        assert!(validate_api_key_auth_config("ak", &bad_hop).is_err());
    }
}
