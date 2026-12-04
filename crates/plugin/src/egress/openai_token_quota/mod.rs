pub mod arena;
pub mod plugin;
pub mod providers;
pub mod scanner;
pub mod sync;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::PluginError;

pub use arena::SharedUsageArena;
pub use plugin::OpenAiTokenQuotaPlugin;
pub use scanner::{TokenUsage, scan_token_usage};

pub mod validation {
    pub use super::validate_openai_token_quota_config;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QuotaMode {
    #[default]
    Local,
    Distributed,
}

const fn default_ledger_slots() -> usize {
    4096
}

const fn default_local_quota() -> i64 {
    0
}

const fn default_micro_quota_batch() -> u64 {
    5_000
}

const fn default_refill_watermark() -> i64 {
    1_000
}

const fn default_sync_interval_ms() -> u64 {
    500
}

const fn default_shadow_weight() -> u32 {
    25
}

const fn default_batch_users() -> usize {
    64
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenAiTokenQuotaConfig {
    #[serde(default)]
    pub mode: QuotaMode,
    pub consumer_id_headers: Vec<String>,
    #[serde(default = "default_ledger_slots")]
    pub ledger_slots: usize,
    #[serde(default = "default_local_quota")]
    pub local_default_quota: i64,
    #[serde(default)]
    pub etp_id: Option<String>,
    #[serde(default = "default_micro_quota_batch")]
    pub micro_quota_batch: u64,
    #[serde(default = "default_batch_users")]
    pub batch_users: usize,
    #[serde(default = "default_refill_watermark")]
    pub refill_watermark: i64,
    #[serde(default = "default_sync_interval_ms")]
    pub sync_interval_ms: u64,
    #[serde(default = "default_shadow_weight")]
    pub shadow_weight: u32,
}

fn is_valid_header_name(h: &str) -> bool {
    let trimmed = h.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.bytes().all(|b| {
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

pub fn validate_openai_token_quota_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<OpenAiTokenQuotaConfig, PluginError> {
    let mut cfg: OpenAiTokenQuotaConfig =
        serde_json::from_value(raw_config.clone()).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}' has invalid openai_token_quota config: {e}"
            ))
        })?;

    if cfg.consumer_id_headers.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': consumer_id_headers cannot be empty"
        )));
    }
    for h in &mut cfg.consumer_id_headers {
        let lower = h.trim().to_ascii_lowercase();
        if !is_valid_header_name(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid consumer_id_header '{h}'"
            )));
        }
        *h = lower;
    }

    if cfg.ledger_slots < 64 || cfg.ledger_slots > 1_048_576 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': ledger_slots ({}) must be in 64..=1048576",
            cfg.ledger_slots
        )));
    }
    cfg.ledger_slots = cfg.ledger_slots.next_power_of_two();

    if cfg.mode == QuotaMode::Distributed {
        let etp_id = cfg
            .etp_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PluginError::Config(format!(
                    "Plugin '{plugin_id}': etp_id is required when mode is 'distributed'"
                ))
            })?;
        cfg.etp_id = Some(etp_id.to_string());

        if cfg.micro_quota_batch == 0 {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': micro_quota_batch must be > 0"
            )));
        }
        if cfg.batch_users == 0 || cfg.batch_users > 512 {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': batch_users ({}) must be in 1..=512",
                cfg.batch_users
            )));
        }
        if cfg.sync_interval_ms < 50 {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': sync_interval_ms ({}) must be >= 50",
                cfg.sync_interval_ms
            )));
        }
    }

    if cfg.shadow_weight == 0 || cfg.shadow_weight > 100 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': shadow_weight ({}) must be in 1..=100",
            cfg.shadow_weight
        )));
    }

    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn validate_config() {
        let cfg = validate_openai_token_quota_config(
            "openai_token_quota",
            &json!({
                "consumer_id_headers": [" X-Tenant-ID ", " X-User-ID "],
                "ledger_slots": 100
            }),
        )
        .unwrap();
        assert_eq!(cfg.mode, QuotaMode::Local);
        assert_eq!(cfg.consumer_id_headers, vec!["x-tenant-id", "x-user-id"]);
        assert_eq!(cfg.ledger_slots, 128);

        assert!(validate_openai_token_quota_config("ai", &json!({})).is_err());
        assert!(
            validate_openai_token_quota_config(
                "ai",
                &json!({ "mode": "distributed", "consumer_id_headers": ["x-tenant-id"] })
            )
            .is_err()
        );
        assert!(
            validate_openai_token_quota_config(
                "ai",
                &json!({
                    "mode": "distributed",
                    "consumer_id_headers": ["x-tenant-id"],
                    "etp_id": "redis-quota",
                    "micro_quota_batch": 5000
                })
            )
            .is_ok()
        );
    }
}
