use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::error::PluginError;

pub const MAX_PAYLOAD_HASH_LIMIT: u64 = 128 * 1024 * 1024;
pub const MAX_CREDENTIALS: usize = u16::MAX as usize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HmacCredentialConfig {
    pub access_key_id: String,
    pub secret_key: String,
    pub consumer_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HmacAuthConfig {
    pub access_key_header: String,
    pub signature_header: String,
    pub signature_algorithm: String,
    pub signature_encoding: String,
    pub timestamp_header: String,
    pub clock_skew_seconds: u64,
    pub signed_headers: Vec<String>,
    pub max_payload_hash: u64,
    pub content_sha256_header: String,
    pub nonce_header: String,
    pub enforce_nonce: bool,
    #[serde(default)]
    pub hide_credentials: bool,
    pub credentials: Vec<HmacCredentialConfig>,
}

pub(crate) fn is_valid_header_name(h: &str) -> bool {
    if h.is_empty() || h.len() > 256 || h.starts_with(':') {
        return false;
    }
    if h.starts_with(' ') || h.ends_with(' ') || h.starts_with('\t') || h.ends_with('\t') {
        return false;
    }
    h.bytes().all(|b| {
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
    })
}

fn is_valid_consumer_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 512 {
        return false;
    }
    if bytes[0] == b' '
        || bytes[0] == b'\t'
        || bytes[bytes.len() - 1] == b' '
        || bytes[bytes.len() - 1] == b'\t'
    {
        return false;
    }
    bytes.iter().all(|&b| b == b'\t' || (0x20..=0x7E).contains(&b))
}

pub(crate) fn validate_and_normalize(
    plugin_id: &str,
    mut cfg: HmacAuthConfig,
) -> Result<HmacAuthConfig, PluginError> {
    let header_fields = [
        ("access_key_header", &mut cfg.access_key_header),
        ("signature_header", &mut cfg.signature_header),
        ("timestamp_header", &mut cfg.timestamp_header),
        ("content_sha256_header", &mut cfg.content_sha256_header),
        ("nonce_header", &mut cfg.nonce_header),
    ];

    for (field, hname) in header_fields {
        if !is_valid_header_name(hname) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': field '{field}' contains invalid RFC 9110 header name '{hname}'"
            )));
        }
        hname.make_ascii_lowercase();
    }

    let algo = cfg.signature_algorithm.trim().to_ascii_lowercase();
    if algo != "hmac-sha256" && algo != "hmac-sha512" {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': signature_algorithm '{}' is invalid; strictly 'hmac-sha256' or 'hmac-sha512' are supported",
            cfg.signature_algorithm
        )));
    }
    cfg.signature_algorithm = algo;

    let enc = cfg.signature_encoding.trim().to_ascii_lowercase();
    if enc != "hex" && enc != "base64" {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': signature_encoding '{}' is invalid; strictly 'hex' or 'base64' are supported",
            cfg.signature_encoding
        )));
    }
    cfg.signature_encoding = enc;

    if cfg.clock_skew_seconds == 0 || cfg.clock_skew_seconds > 86400 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': clock_skew_seconds must be between 1 and 86400 (got {})",
            cfg.clock_skew_seconds
        )));
    }

    if cfg.max_payload_hash > MAX_PAYLOAD_HASH_LIMIT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_payload_hash {} exceeds limit {}",
            cfg.max_payload_hash, MAX_PAYLOAD_HASH_LIMIT
        )));
    }

    if cfg.signed_headers.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': signed_headers list cannot be empty (must at least include timestamp_header)"
        )));
    }

    let mut signed_set = HashSet::with_capacity(cfg.signed_headers.len());
    for (idx, h) in cfg.signed_headers.iter_mut().enumerate() {
        let lower = h.trim().to_ascii_lowercase();
        if !is_valid_header_name(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': signed_headers at index {idx} contains invalid header name '{h}'"
            )));
        }
        if lower == cfg.signature_header {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': signature_header '{}' cannot be included in signed_headers",
                cfg.signature_header
            )));
        }
        if !signed_set.insert(lower.clone()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate header '{h}' detected in signed_headers"
            )));
        }
        *h = lower;
    }

    if !signed_set.contains(&cfg.timestamp_header) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': timestamp_header '{}' must be included in signed_headers to prevent replay attacks",
            cfg.timestamp_header
        )));
    }

    if cfg.enforce_nonce && !signed_set.contains(&cfg.nonce_header) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': nonce_header '{}' must be included in signed_headers when enforce_nonce is true",
            cfg.nonce_header
        )));
    }

    if cfg.credentials.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': credentials list cannot be empty (at least one credential pair is required)"
        )));
    }

    if cfg.credentials.len() > MAX_CREDENTIALS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': credentials count {} exceeds limit {MAX_CREDENTIALS}",
            cfg.credentials.len()
        )));
    }

    let mut key_ids = HashSet::with_capacity(cfg.credentials.len());
    for (idx, cred) in cfg.credentials.iter_mut().enumerate() {
        let kid = cred.access_key_id.trim().to_string();
        if kid.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': credentials at index {idx} has empty access_key_id"
            )));
        }
        if !key_ids.insert(kid.clone()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate access_key_id '{kid}' in credentials at index {idx}"
            )));
        }
        if cred.access_key_id.len() != kid.len() {
            cred.access_key_id = kid.clone();
        }

        if cred.secret_key.len() < 16 || cred.secret_key.trim().len() < 16 {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': secret_key for access_key_id '{kid}' must be at least 16 characters for cryptographic safety"
            )));
        }

        if let Some(ref cid) = cred.consumer_id
            && !is_valid_consumer_id(cid)
        {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid consumer_id for access_key_id '{kid}'"
            )));
        }
    }

    Ok(cfg)
}

pub fn validate_hmac_auth_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<HmacAuthConfig, PluginError> {
    let cfg: HmacAuthConfig = serde_json::from_value(config_val.clone()).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has malformed or incomplete hmac_auth config: {e}"
        ))
    })?;
    validate_and_normalize(plugin_id, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_config() -> serde_json::Value {
        json!({
            "access_key_header": "X-Access-Key-Id",
            "signature_header": "X-Signature",
            "signature_algorithm": "HMAC-SHA512",
            "signature_encoding": "BASE64",
            "timestamp_header": "X-Timestamp",
            "clock_skew_seconds": 60,
            "signed_headers": ["Host", "X-Timestamp", "X-Nonce"],
            "max_payload_hash": 4096,
            "content_sha256_header": "X-Content-Sha256",
            "nonce_header": "X-Nonce",
            "enforce_nonce": true,
            "credentials": [
                {
                    "access_key_id": "client_01",
                    "secret_key": "sec_0123456789abcdef0123456789",
                    "consumer_id": "partner-01"
                }
            ]
        })
    }

    #[test]
    fn validate_config() {
        let cfg = validate_hmac_auth_config("hmac", &base_config()).unwrap();
        assert_eq!(cfg.signature_algorithm, "hmac-sha512");
        assert_eq!(cfg.signature_encoding, "base64");
        assert_eq!(cfg.access_key_header, "x-access-key-id");
        assert_eq!(cfg.signed_headers, vec!["host", "x-timestamp", "x-nonce"]);
        assert!(!cfg.hide_credentials);

        let mut bad_sig_hdr = base_config();
        bad_sig_hdr["signed_headers"] = json!(["host", "x-timestamp", "x-nonce", "x-signature"]);
        assert!(validate_hmac_auth_config("hmac", &bad_sig_hdr).is_err());

        let mut bad_limit = base_config();
        bad_limit["max_payload_hash"] = json!(MAX_PAYLOAD_HASH_LIMIT + 1);
        assert!(validate_hmac_auth_config("hmac", &bad_limit).is_err());

        let mut bad_consumer = base_config();
        bad_consumer["credentials"][0]["consumer_id"] = json!("bad\r\nheader");
        assert!(validate_hmac_auth_config("hmac", &bad_consumer).is_err());

        let mut bad_secret = base_config();
        bad_secret["credentials"][0]["secret_key"] = json!("short");
        assert!(validate_hmac_auth_config("hmac", &bad_secret).is_err());

        let mut bad_unknown = base_config();
        bad_unknown["unexpected"] = json!(true);
        assert!(validate_hmac_auth_config("hmac", &bad_unknown).is_err());
    }
}
