use std::hash::{Hash, Hasher};

use http::{HeaderName, HeaderValue};
use rustc_hash::{FxHashMap, FxHasher};
use serde::{Deserialize, Serialize, Serializer};

use super::store::MAX_WINDOWS_PER_TIER;
use crate::config::PluginConfig;
use crate::error::PluginError;

const DEFAULT_KEY_PREFIX: &str = "aurora";
const DEFAULT_SYNC_INTERVAL_MS: u64 = 1000;
const DEFAULT_TASK_WEIGHT: u32 = 35;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaAlgorithm {
    #[default]
    #[serde(alias = "sliding")]
    SlidingWindow,
    #[serde(alias = "fixed")]
    FixedWindow,
    #[serde(alias = "token")]
    TokenBucket,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindowConfig {
    pub name: String,
    pub window_seconds: u64,
    pub limit: u64,
    pub algorithm: QuotaAlgorithm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExhaustedAction {
    #[default]
    #[serde(
        rename = "reject_402",
        alias = "reject402",
        alias = "402",
        alias = "payment_required"
    )]
    Reject402,
    #[serde(
        rename = "reject_429",
        alias = "reject429",
        alias = "429",
        alias = "too_many_requests"
    )]
    Reject429,
    #[serde(alias = "allow", alias = "overage")]
    Passthrough,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierConfig {
    #[serde(skip_serializing, default)]
    pub name: String,
    pub windows: Vec<QuotaWindowConfig>,
    pub cost_per_req_micro_credits: u64,
    pub exhausted_action: ExhaustedAction,
    pub grace_enabled: bool,
    pub grace_requests: Option<u64>,
}

impl Default for TierConfig {
    fn default() -> Self {
        Self {
            name: "free".to_string(),
            windows: vec![QuotaWindowConfig {
                name: "monthly_cap".to_string(),
                window_seconds: 30 * 86_400,
                limit: 10_000,
                algorithm: QuotaAlgorithm::FixedWindow,
            }],
            cost_per_req_micro_credits: 0,
            exhausted_action: ExhaustedAction::Reject402,
            grace_enabled: false,
            grace_requests: None,
        }
    }
}

#[inline(always)]
pub const fn compute_node_grace(limit: u64, grace_enabled: bool, explicit: Option<u64>) -> u64 {
    if !grace_enabled && explicit.is_none() {
        return 0;
    }
    if let Some(n) = explicit {
        return n;
    }
    let pct = limit / 200;
    if pct < 2 {
        2
    } else if pct > 1000 {
        1000
    } else {
        pct
    }
}

#[derive(Debug, Clone)]
pub struct CompiledWindow {
    pub cfg: QuotaWindowConfig,
    pub name_header_val: Option<HeaderValue>,
    pub node_grace_limit: u64,
}

#[derive(Debug, Clone)]
pub struct CompiledTier {
    pub name: String,
    pub tier_header_val: Option<HeaderValue>,
    pub tier_fingerprint: u64,
    pub windows: Box<[CompiledWindow]>,
    pub cost_i64: i64,
    pub exhausted_action: ExhaustedAction,
    pub has_token_bucket: bool,
    pub node_grace_requests: u64,
}

impl CompiledTier {
    pub fn compile(cfg: &TierConfig) -> Self {
        let count = cfg.windows.len().min(MAX_WINDOWS_PER_TIER);
        let mut windows = Vec::with_capacity(count);
        let mut has_token_bucket = false;
        let mut fp = FxHasher::default();
        cfg.name.as_bytes().hash(&mut fp);
        count.hash(&mut fp);
        cfg.grace_enabled.hash(&mut fp);
        cfg.grace_requests.hash(&mut fp);

        for w in &cfg.windows[..count] {
            if matches!(w.algorithm, QuotaAlgorithm::TokenBucket) {
                has_token_bucket = true;
            }
            (w.algorithm as u8).hash(&mut fp);
            w.window_seconds.hash(&mut fp);
            w.limit.hash(&mut fp);
            windows.push(CompiledWindow {
                cfg: w.clone(),
                name_header_val: HeaderValue::from_str(&w.name).ok(),
                node_grace_limit: compute_node_grace(
                    w.limit,
                    cfg.grace_enabled,
                    cfg.grace_requests,
                ),
            });
        }

        let node_grace_requests = if let Some(explicit) = cfg.grace_requests {
            explicit
        } else if cfg.grace_enabled {
            windows
                .iter()
                .map(|w| w.node_grace_limit)
                .min()
                .unwrap_or_else(|| compute_node_grace(0, true, None))
        } else {
            0
        };

        Self {
            name: cfg.name.clone(),
            tier_header_val: HeaderValue::from_str(&cfg.name).ok(),
            tier_fingerprint: fp.finish(),
            windows: windows.into_boxed_slice(),
            cost_i64: i64::try_from(cfg.cost_per_req_micro_credits).unwrap_or(i64::MAX),
            exhausted_action: cfg.exhausted_action,
            has_token_bucket,
            node_grace_requests,
        }
    }
}

fn serialize_header_name<S: Serializer>(name: &HeaderName, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(name.as_str())
}

fn serialize_header_names<S: Serializer>(names: &[HeaderName], s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq;
    let mut seq = s.serialize_seq(Some(names.len()))?;
    for name in names {
        seq.serialize_element(name.as_str())?;
    }
    seq.end()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiMeteringConfig {
    #[serde(serialize_with = "serialize_header_names")]
    pub account_headers: Vec<HeaderName>,
    #[serde(serialize_with = "serialize_header_name")]
    pub tier_header: HeaderName,
    pub default_tier: String,
    pub initial_balance_micro_credits: i64,
    pub tiers: FxHashMap<String, TierConfig>,
    pub etp_id: Option<String>,
    pub sync_interval_ms: u64,
    pub key_prefix: String,
    pub task_weight: u32,
}

impl Default for ApiMeteringConfig {
    fn default() -> Self {
        let mut tiers = FxHashMap::default();
        tiers.insert("free".to_string(), TierConfig::default());
        tiers.insert(
            "pro".to_string(),
            TierConfig {
                name: "pro".to_string(),
                windows: vec![QuotaWindowConfig {
                    name: "monthly_cap".to_string(),
                    window_seconds: 30 * 86_400,
                    limit: 1_000_000,
                    algorithm: QuotaAlgorithm::SlidingWindow,
                }],
                cost_per_req_micro_credits: 0,
                exhausted_action: ExhaustedAction::Reject429,
                grace_enabled: false,
                grace_requests: None,
            },
        );
        tiers.insert(
            "enterprise".to_string(),
            TierConfig {
                name: "enterprise".to_string(),
                windows: vec![QuotaWindowConfig {
                    name: "monthly_cap".to_string(),
                    window_seconds: 30 * 86_400,
                    limit: 10_000_000,
                    algorithm: QuotaAlgorithm::SlidingWindow,
                }],
                cost_per_req_micro_credits: 0,
                exhausted_action: ExhaustedAction::Passthrough,
                grace_enabled: false,
                grace_requests: None,
            },
        );

        Self {
            account_headers: vec![
                HeaderName::from_static("x-tenant-id"),
                HeaderName::from_static("x-org-id"),
                HeaderName::from_static("x-account-id"),
            ],
            tier_header: HeaderName::from_static("x-plan-tier"),
            default_tier: "free".to_string(),
            initial_balance_micro_credits: 0,
            tiers,
            etp_id: None,
            sync_interval_ms: DEFAULT_SYNC_INTERVAL_MS,
            key_prefix: DEFAULT_KEY_PREFIX.to_string(),
            task_weight: 0,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawApiMeteringConfig {
    #[serde(default)]
    account_headers: Option<Vec<String>>,
    #[serde(default)]
    account_header: Option<String>,
    #[serde(default)]
    tier_header: Option<String>,
    #[serde(default)]
    default_tier: Option<String>,
    #[serde(default)]
    initial_balance_micro_credits: Option<i64>,
    #[serde(default)]
    tiers: Option<FxHashMap<String, RawTierConfig>>,
    #[serde(default)]
    etp_id: Option<String>,
    #[serde(default)]
    sync_interval_ms: Option<u64>,
    #[serde(default)]
    key_prefix: Option<String>,
    #[serde(default)]
    task_weight: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTierConfig {
    #[serde(default)]
    windows: Vec<RawQuotaWindowConfig>,
    #[serde(default)]
    cost_per_req_micro_credits: u64,
    #[serde(default)]
    exhausted_action: ExhaustedAction,
    #[serde(default)]
    grace_enabled: bool,
    #[serde(default)]
    grace_requests: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuotaWindowConfig {
    #[serde(default)]
    name: Option<String>,
    #[serde(default = "default_window_seconds")]
    window_seconds: u64,
    #[serde(default = "default_window_limit")]
    limit: u64,
    #[serde(default = "default_window_algorithm")]
    algorithm: QuotaAlgorithm,
}

fn default_window_seconds() -> u64 {
    30 * 86_400
}

fn default_window_limit() -> u64 {
    10_000
}

fn default_window_algorithm() -> QuotaAlgorithm {
    QuotaAlgorithm::FixedWindow
}

fn has_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

pub fn validate_api_metering_config(
    plugin_id: &str,
    raw_config: &serde_json::Value,
) -> Result<ApiMeteringConfig, PluginError> {
    let raw: RawApiMeteringConfig = if raw_config.is_null() {
        RawApiMeteringConfig::default()
    } else {
        serde_json::from_value(raw_config.clone()).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}' (api_metering) invalid config: {e}"
            ))
        })?
    };

    if raw.account_headers.is_some() && raw.account_header.is_some() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': specify either 'account_headers' or 'account_header', not both"
        )));
    }

    let account_headers = if let Some(arr) = raw.account_headers {
        if arr.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'account_headers' must not be empty"
            )));
        }
        let mut parsed = Vec::with_capacity(arr.len());
        for s in arr {
            let name = HeaderName::from_bytes(s.as_bytes()).map_err(|e| {
                PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid account_headers entry '{s}': {e}"
                ))
            })?;
            parsed.push(name);
        }
        parsed
    } else if let Some(single) = raw.account_header {
        let name = HeaderName::from_bytes(single.as_bytes()).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid account_header '{single}': {e}"
            ))
        })?;
        vec![name]
    } else {
        vec![
            HeaderName::from_static("x-tenant-id"),
            HeaderName::from_static("x-org-id"),
            HeaderName::from_static("x-account-id"),
        ]
    };

    let tier_header = match raw.tier_header {
        Some(s) => HeaderName::from_bytes(s.as_bytes()).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid tier_header '{s}': {e}"
            ))
        })?,
        None => HeaderName::from_static("x-plan-tier"),
    };

    let default_tier = raw
        .default_tier
        .as_deref()
        .unwrap_or("free")
        .trim()
        .to_ascii_lowercase();
    if default_tier.is_empty() || has_control_chars(&default_tier) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'default_tier' must be non-empty without control characters"
        )));
    }

    let key_prefix = raw
        .key_prefix
        .unwrap_or_else(|| DEFAULT_KEY_PREFIX.to_string());
    if key_prefix.is_empty() || has_control_chars(&key_prefix) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'key_prefix' must be non-empty without control characters"
        )));
    }

    let etp_id = match raw.etp_id {
        None => None,
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || has_control_chars(trimmed) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': 'etp_id' must be a non-empty string or omitted"
                )));
            }
            Some(trimmed.to_string())
        }
    };

    let sync_interval_ms = raw.sync_interval_ms.unwrap_or(DEFAULT_SYNC_INTERVAL_MS);
    if sync_interval_ms == 0 || sync_interval_ms > 60_000 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'sync_interval_ms' ({sync_interval_ms}) must be in 1..=60000"
        )));
    }

    let task_weight = match (etp_id.is_some(), raw.task_weight) {
        (false, _) => 0,
        (true, None) => DEFAULT_TASK_WEIGHT,
        (true, Some(w)) => {
            if w > 100 {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': 'task_weight' ({w}) must be in 1..=100"
                )));
            }
            w.max(1)
        }
    };

    let mut tiers = FxHashMap::default();
    if let Some(raw_tiers) = raw.tiers {
        for (raw_name, raw_tier) in raw_tiers {
            let name = raw_name.trim().to_ascii_lowercase();
            if name.is_empty() || has_control_chars(&name) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': tier name '{raw_name}' is invalid"
                )));
            }
            if tiers.contains_key(&name) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': duplicate tier '{name}'"
                )));
            }
            if raw_tier.windows.len() > MAX_WINDOWS_PER_TIER {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': tier '{name}' defines {} windows, exceeding MAX_WINDOWS_PER_TIER ({MAX_WINDOWS_PER_TIER})",
                    raw_tier.windows.len()
                )));
            }

            let mut windows = Vec::with_capacity(raw_tier.windows.len());
            for (idx, w) in raw_tier.windows.into_iter().enumerate() {
                if w.window_seconds == 0 {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': tier '{name}' window {idx} has window_seconds == 0"
                    )));
                }
                let w_name = match w.name {
                    Some(ref s) if !s.trim().is_empty() => {
                        let trimmed = s.trim();
                        if has_control_chars(trimmed) {
                            return Err(PluginError::Config(format!(
                                "Plugin '{plugin_id}': tier '{name}' window {idx} name contains control characters"
                            )));
                        }
                        trimmed.to_string()
                    }
                    _ => format!("window_{idx}"),
                };
                windows.push(QuotaWindowConfig {
                    name: w_name,
                    window_seconds: w.window_seconds,
                    limit: w.limit,
                    algorithm: w.algorithm,
                });
            }

            tiers.insert(
                name.clone(),
                TierConfig {
                    name,
                    windows,
                    cost_per_req_micro_credits: raw_tier.cost_per_req_micro_credits,
                    exhausted_action: raw_tier.exhausted_action,
                    grace_enabled: raw_tier.grace_enabled,
                    grace_requests: raw_tier.grace_requests,
                },
            );
        }
    }

    if tiers.is_empty() {
        tiers = ApiMeteringConfig::default().tiers;
    }

    Ok(ApiMeteringConfig {
        account_headers,
        tier_header,
        default_tier,
        initial_balance_micro_credits: raw.initial_balance_micro_credits.unwrap_or(0),
        tiers,
        etp_id,
        sync_interval_ms,
        key_prefix,
        task_weight,
    })
}

pub(crate) fn parse_metering_config(
    config: &PluginConfig,
) -> Result<ApiMeteringConfig, PluginError> {
    validate_api_metering_config(&config.id, &config.config)
}

pub(crate) fn compile_tiers(config: &ApiMeteringConfig) -> (Box<[CompiledTier]>, usize) {
    let default_lower = config.default_tier.trim().to_ascii_lowercase();
    let mut list: Vec<CompiledTier> = config.tiers.values().map(CompiledTier::compile).collect();

    if let Some(pos) = list.iter().position(|t| t.name == default_lower) {
        return (list.into_boxed_slice(), pos);
    }

    if let Some(entry) = config.tiers.get(&default_lower) {
        list.push(CompiledTier::compile(entry));
        let idx = list.len() - 1;
        return (list.into_boxed_slice(), idx);
    }

    let mut fallback = TierConfig::default();
    if !default_lower.is_empty() {
        fallback.name = default_lower;
    }
    list.push(CompiledTier::compile(&fallback));
    let idx = list.len() - 1;
    (list.into_boxed_slice(), idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_defaults_and_roundtrip() {
        let cfg = validate_api_metering_config("m1", &json!({})).unwrap();
        assert_eq!(cfg.key_prefix, "aurora");
        assert_eq!(cfg.account_headers.len(), 3);
        assert_eq!(cfg.task_weight, 0);

        let serialized = serde_json::to_value(&cfg).unwrap();
        let reparsed = validate_api_metering_config("m1", &serialized).unwrap();
        assert_eq!(cfg, reparsed);
    }

    #[test]
    fn validate_rejects_invalid_inputs() {
        assert!(validate_api_metering_config("m", &json!({"bogus_field": 1})).is_err());
        assert!(validate_api_metering_config("m", &json!({"account_headers": []})).is_err());
        assert!(
            validate_api_metering_config("m", &json!({"account_headers": ["bad header"]})).is_err()
        );
        assert!(
            validate_api_metering_config("m", &json!({"key_prefix": "aurora\r\nflush"})).is_err()
        );
        assert!(
            validate_api_metering_config(
                "m",
                &json!({"tiers": {"free": {"exhausted_action": "unknown"}}})
            )
            .is_err()
        );
        assert!(
            validate_api_metering_config(
                "m",
                &json!({"tiers": {"free": {"windows": [{"window_seconds": 60, "limit": 10, "algorithm": "bogus"}]}}})
            )
            .is_err()
        );
        assert!(
            validate_api_metering_config(
                "m",
                &json!({"tiers": {"free": {"windows": [{"window_seconds": 0, "limit": 10}]}}})
            )
            .is_err()
        );
        assert!(
            validate_api_metering_config(
                "m",
                &json!({"tiers": {"free": {"windows": [
                    {"window_seconds": 1, "limit": 1},
                    {"window_seconds": 2, "limit": 2},
                    {"window_seconds": 3, "limit": 3},
                    {"window_seconds": 4, "limit": 4},
                    {"window_seconds": 5, "limit": 5}
                ]}}})
            )
            .is_err()
        );
    }

    #[test]
    fn validate_account_header_compat_and_grace() {
        let cfg = validate_api_metering_config(
            "m",
            &json!({
                "account_header": "X-Customer-Id",
                "tiers": {
                    "pro": {
                        "grace_enabled": true,
                        "windows": [{"name": "daily", "window_seconds": 86400, "limit": 100000}]
                    }
                }
            }),
        )
        .unwrap();
        assert_eq!(cfg.account_headers, vec![HeaderName::from_static("x-customer-id")]);
        let compiled = CompiledTier::compile(cfg.tiers.get("pro").unwrap());
        assert_eq!(compiled.node_grace_requests, 500);
    }
}
