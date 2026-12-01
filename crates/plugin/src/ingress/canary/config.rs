//! Canary Compiled Configuration Types (`canary::config`).
//!
//! ```text
//! CanarySchemaConfig ──► schema_to_config() ──► CanaryConfig
//!   ├─ canary_upstream : String
//!   ├─ ratio           : u32 (1..=999)
//!   ├─ rules           : Vec<HeaderRule>
//!   └─ hash_headers    : Vec<HeaderName> (non-empty)
//! ```

use http::HeaderName;

use super::validation::CanarySchemaConfig;
use crate::error::PluginError;

/// Exact read-only rule matching a single header key + value inside `HeaderView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderRule {
    pub header: HeaderName,
    pub value: Box<[u8]>,
}

/// Programmatic Canary configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanaryConfig {
    pub canary_upstream: String,
    /// Traffic share routed to canary in permille (`1..=999`, e.g. `5` = `0.5%`, `250` = `25%`).
    pub ratio: u32,
    pub rules: Vec<HeaderRule>,
    /// Ordered headers folded jointly for deterministic sticky hashing.
    pub hash_headers: Vec<HeaderName>,
}

pub(crate) fn schema_to_config(schema: CanarySchemaConfig) -> Result<CanaryConfig, PluginError> {
    let mut rules = Vec::with_capacity(schema.rules.len());
    for r in &schema.rules {
        let header = HeaderName::from_bytes(r.name.trim().as_bytes()).map_err(|e| {
            PluginError::Config(format!("Invalid header rule name '{}': {e}", r.name))
        })?;
        let trimmed = r.value.trim();
        if trimmed.is_empty() {
            return Err(PluginError::Config(format!(
                "Header rule '{}' requires non-empty value",
                r.name
            )));
        }
        rules.push(HeaderRule {
            header,
            value: trimmed.as_bytes().into(),
        });
    }

    let mut hash_headers = Vec::with_capacity(schema.hash_headers.len());
    for hdr in &schema.hash_headers {
        let name = HeaderName::from_bytes(hdr.trim().as_bytes())
            .map_err(|e| PluginError::Config(format!("Invalid hash header '{hdr}': {e}")))?;
        hash_headers.push(name);
    }

    Ok(CanaryConfig {
        canary_upstream: schema.canary_upstream.trim().to_string(),
        ratio: schema.ratio,
        rules,
        hash_headers,
    })
}
