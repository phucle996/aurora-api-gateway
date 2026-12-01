//! Configuration schema for `api_key_auth` (`ingress`).
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────────────────────┐
//! │                     API KEY AUTH CONFIGURATION                                          │
//! ├─────────────────────────────────────────────────────────────────────────────────────────┤
//! │  mode: "local" | "external"                                                             │
//! │    ├── header_name / strip_prefix / query_param : credential extraction sources         │
//! │    ├── hide_credentials                         : strip matched credential header       │
//! │    ├── cache_ttl_secs / negative_ttl_secs       : Two-Tier Hot L3 + Cold DRAM TTLs      │
//! │    ├── cache_slots_per_core                     : L3 bucket sizing factor (>= 256)      │
//! │    ├── [local]    keys                          : [{ key, expires_at, inject_headers }] │
//! │    └── [external] etp_id, key_prefix, table_name, request_timeout_ms, fallback_behavior │
//! └─────────────────────────────────────────────────────────────────────────────────────────┘
//! ```

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Hard upper bound on inbound API key length in bytes before SHA-256 integer hashing.
pub const MAX_API_KEY_LEN: usize = 4096;

/// Operating mode for [`ApiKeyAuthConfig`].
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
    "velda:api_keys".to_string()
}

#[inline(always)]
fn default_table_name() -> String {
    "velda_api_keys".to_string()
}

#[inline(always)]
const fn default_request_timeout_ms() -> u64 {
    2000
}

#[inline(always)]
fn default_fallback_behavior() -> String {
    "reject".to_string()
}

/// Declarative entry mapping a static API key (`1..=4096` bytes) to optional expiration and headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiKeyEntryConfig {
    /// Secret API key (`1..=4096` UTF-8/ASCII bytes), hashed at compile time into SHA-256 words.
    pub key: String,

    /// Unix epoch expiration timestamp in seconds (`0` = never expires).
    #[serde(default)]
    pub expires_at: u64,

    /// Headers emitted (overwriting any client-supplied value) via `HeaderView` on match.
    #[serde(default)]
    pub inject_headers: HashMap<String, String>,
}

/// Declarative configuration for the `api_key_auth` ingress plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiKeyAuthConfig {
    /// Source mode: `"local"` (static compiled integer store) or `"external"` (unified ETP lookup).
    #[serde(default)]
    pub mode: ApiKeyMode,

    /// Request header name to inspect on `HeaderView` (shared across HTTP and gRPC).
    pub header_name: String,

    /// Optional case-insensitive scheme prefix stripped from the header value (e.g. `"Bearer "`).
    #[serde(default)]
    pub strip_prefix: Option<String>,

    /// Optional fallback query parameter name inspected when `header_name` is absent.
    #[serde(default)]
    pub query_param: Option<String>,

    /// Whether to remove `header_name` before forwarding the request upstream.
    #[serde(default)]
    pub hide_credentials: bool,

    /// Positive cache TTL in seconds (`1..=86400`), evaluated with `aurora_engine::clock::coarse_sec()`.
    #[serde(default = "default_cache_ttl_secs")]
    pub cache_ttl_secs: u64,

    /// Negative cache TTL in seconds (`0..=3600`, `0` disables negative caching).
    #[serde(default = "default_negative_ttl_secs")]
    pub negative_ttl_secs: u64,

    /// Per-core cache capacity baseline (`256..=65536`, rounded up to next power-of-two).
    #[serde(default = "default_cache_slots_per_core")]
    pub cache_slots_per_core: usize,

    /// Configured valid API keys when `mode == "local"`.
    #[serde(default)]
    pub keys: Vec<ApiKeyEntryConfig>,

    /// External Third-Party (`aurora-etp`) identifier when `mode == "external"`.
    #[serde(default)]
    pub etp_id: Option<String>,

    /// Namespace prefix / secret path prefix used by KV, DynamoDB, Vault, S3, and Secrets Manager.
    #[serde(default = "default_key_prefix")]
    pub key_prefix: String,

    /// SQL or DynamoDB table name holding API key records when `mode == "external"`.
    #[serde(default = "default_table_name")]
    pub table_name: String,

    /// Per-request ETP lookup timeout in milliseconds (`100..=30000`).
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,

    /// Fallback action when ETP is unreachable on a cold miss (`"reject"` or `"allow"`).
    #[serde(default = "default_fallback_behavior")]
    pub fallback_behavior: String,
}
