//! External Third-Party (`aurora-etp`) declarative configuration, host/port resolution,
//! bincode JSON adapter, and deterministic 64-bit FNV-1a fingerprinting.
//!
//! ```text
//!   EtpEntryConfig::validate() / resolve_endpoint() / fingerprint()
//!         │
//!         ├─► [1] Validate id != "", pool_size > 0, connect_timeout_ms > 0
//!         ├─► [2] validate_security() ──► explicit plain | tls | mtls | start_tls invariants
//!         ├─► [3] resolve_endpoint()  ──► host (+ optional port) | brokers[] | seed_nodes[]
//!         └─► [4] fingerprint()       ──► 64-bit FNV-1a (64-bit block hash + canonical JSON)
//!
//!   FNV-1a Hash Input Stream & Config Layout:
//!   ┌──────────────────────────────────────────────────────────────────────────────┐
//!   │ [len+id] [len+kind] [sec:1B] [pool_size:8B] [conn_to:8B] [idle_to:8B]        │
//!   │ [tls_flag:1B] [ca_pem] [cli_cert] [cli_key] [sni] [insecure:1B] [ver:1B]     │
//!   │ [pin_sha256] [sorted canonical JSON]                                         │
//!   └──────────────────────────────────────────────────────────────────────────────┘
//! ```

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::EtpError;

// ============================================================================
// Transport Security & Declarative TLS Policy Schema (Zero Runtime TLS/IO)
// ============================================================================

/// Transport-level security mode for an ETP connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EtpTransportSecurity {
    Plain,
    Tls,
    Mtls,
    #[serde(alias = "starttls")]
    StartTls,
}

impl EtpTransportSecurity {
    /// Canonical lowercase snake_case name matching JSON schema.
    #[inline]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Tls => "tls",
            Self::Mtls => "mtls",
            Self::StartTls => "start_tls",
        }
    }
}

impl fmt::Display for EtpTransportSecurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Supported TLS protocol version policies for outbound ETP connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EtpTlsVersion {
    /// Negotiates TLS 1.3 or TLS 1.2 automatically (prefers TLS 1.3).
    #[default]
    #[serde(rename = "auto", alias = "all")]
    Auto,
    /// Restricts handshake strictly to TLS 1.2.
    #[serde(rename = "1.2", alias = "tls1.2", alias = "tls12")]
    Tls12,
    /// Restricts handshake strictly to TLS 1.3.
    #[serde(rename = "1.3", alias = "tls1.3", alias = "tls13")]
    Tls13,
}

/// Outbound TLS / mTLS configuration schema for an External Third-Party endpoint.
///
/// Certs are supplied via config fields (`ca_cert_pem`, `pinned_cert_sha256`,
/// `client_cert_pem`, `client_key_pem`); OS trust stores are never loaded.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EtpTlsConfig {
    /// Optional custom CA certificate bundle in PEM format.
    #[serde(default)]
    pub ca_cert_pem: Option<String>,

    /// Optional client leaf certificate chain in PEM format for mTLS.
    #[serde(default)]
    pub client_cert_pem: Option<String>,

    /// Optional client private key in PEM format for mTLS.
    #[serde(default)]
    pub client_key_pem: Option<String>,

    /// Optional explicit SNI server name override.
    #[serde(default)]
    pub server_name: Option<String>,

    /// Disables server certificate chain and hostname verification when true.
    #[serde(default)]
    pub insecure_skip_verify: bool,

    /// TLS protocol version policy (`auto`, `1.2`, or `1.3`).
    #[serde(default)]
    pub tls_version: EtpTlsVersion,

    /// Optional SHA-256 certificate pin (`"sha256:<64 hex>"` or `"<64 hex>"`,
    /// optional `:` / `-` separators) verified in constant time as `[u64; 4]`.
    #[serde(default)]
    pub pinned_cert_sha256: Option<String>,
}

impl EtpTlsConfig {
    /// Validates pinned SHA-256 hex length, PEM block presence, client cert/key pairing,
    /// and SNI syntax without touching OS cert stores or compiling runtime `rustls` state.
    pub fn validate(&self) -> Result<(), EtpError> {
        self.parse_pinned_sha256_u64x4()?;

        if let Some(ca_pem) = &self.ca_cert_pem {
            let trimmed = ca_pem.trim();
            if trimmed.is_empty() {
                return Err(EtpError::Tls(
                    "ca_cert_pem cannot be empty when specified".to_string(),
                ));
            }
            if !trimmed.contains("-----BEGIN CERTIFICATE-----") {
                return Err(EtpError::Tls(
                    "ca_cert_pem does not contain a PEM certificate block".to_string(),
                ));
            }
        }

        match (&self.client_cert_pem, &self.client_key_pem) {
            (Some(cert_pem), Some(key_pem)) => {
                if !cert_pem.trim().contains("-----BEGIN CERTIFICATE-----") {
                    return Err(EtpError::Tls(
                        "client_cert_pem does not contain a PEM certificate block".to_string(),
                    ));
                }
                if !key_pem.trim().contains("-----BEGIN ") {
                    return Err(EtpError::Tls(
                        "client_key_pem does not contain a PEM private key block".to_string(),
                    ));
                }
            }
            (None, None) => {}
            (Some(_), None) => {
                return Err(EtpError::Tls(
                    "client_cert_pem was provided without client_key_pem".to_string(),
                ));
            }
            (None, Some(_)) => {
                return Err(EtpError::Tls(
                    "client_key_pem was provided without client_cert_pem".to_string(),
                ));
            }
        }

        if let Some(sni) = &self.server_name {
            let trimmed = sni.trim();
            if trimmed.is_empty()
                || trimmed.contains("://")
                || trimmed.contains('/')
                || trimmed.chars().any(char::is_whitespace)
            {
                return Err(EtpError::Tls(format!(
                    "Invalid TLS server_name '{trimmed}'"
                )));
            }
        }

        Ok(())
    }

    /// Parses and validates `pinned_cert_sha256` into `[u64; 4]` little-endian integer words.
    pub fn parse_pinned_sha256_u64x4(&self) -> Result<Option<[u64; 4]>, EtpError> {
        let Some(raw) = &self.pinned_cert_sha256 else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(EtpError::Tls(
                "pinned_cert_sha256 cannot be empty when specified".to_string(),
            ));
        }
        let hex_body = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("sha256:") {
            trimmed[7..].trim()
        } else {
            trimmed
        };

        let mut nibbles = Vec::with_capacity(64);
        for &b in hex_body.as_bytes() {
            if b == b':' || b == b'-' {
                continue;
            }
            let nibble = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => {
                    return Err(EtpError::Tls(format!(
                        "pinned_cert_sha256 contains non-hex character '{}'",
                        b as char
                    )));
                }
            };
            nibbles.push(nibble);
        }

        if nibbles.len() != 64 {
            return Err(EtpError::Tls(format!(
                "pinned_cert_sha256 must decode to 32 bytes (64 hex chars), got {} hex chars",
                nibbles.len()
            )));
        }

        let mut bytes = [0u8; 32];
        let (pairs, _) = nibbles.as_chunks::<2>();
        for (i, &[hi, lo]) in pairs.iter().enumerate() {
            bytes[i] = (hi << 4) | lo;
        }
        Ok(Some([
            u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
        ]))
    }
}

// ============================================================================
// ETP Kind & Pool Settings
// ============================================================================

/// Supported External Third-Party data source categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EtpKind {
    #[serde(rename = "redis")]
    Redis,
    #[serde(rename = "clickhouse")]
    ClickHouse,
    #[serde(rename = "s3")]
    S3,
    #[serde(rename = "loki")]
    Loki,
    #[serde(rename = "elasticsearch")]
    Elasticsearch,
    #[serde(rename = "otlp")]
    Otlp,
    #[serde(rename = "kafka")]
    Kafka,
    #[serde(rename = "statsd")]
    Statsd,
    #[serde(rename = "vault")]
    Vault,
    #[serde(rename = "aws_secrets_manager")]
    AwsSecretsManager,
    #[serde(rename = "keycloak")]
    Keycloak,
    #[serde(rename = "hydra")]
    Hydra,
    #[serde(rename = "authelia")]
    Authelia,
    #[serde(rename = "okta")]
    Okta,
    #[serde(rename = "auth0")]
    Auth0,
    #[serde(rename = "entra_id")]
    EntraId,
    #[serde(rename = "cognito")]
    Cognito,
    #[serde(rename = "oidc")]
    Oidc,
    #[serde(rename = "dynamodb")]
    DynamoDb,
    #[serde(rename = "memcached")]
    Memcached,
    #[serde(rename = "postgres")]
    Postgres,
    #[serde(rename = "mysql")]
    MySql,
    #[serde(rename = "nats")]
    Nats,
    #[serde(rename = "valkey")]
    Valkey,
    #[serde(rename = "dragonfly")]
    Dragonfly,
    #[serde(rename = "aws_elasticache")]
    AwsElastiCache,
    #[serde(rename = "gcp_memorystore")]
    GcpMemorystore,
    #[serde(rename = "upstash")]
    Upstash,
}

impl EtpKind {
    /// Returns the canonical lowercase string identifier for this ETP kind.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Redis => "redis",
            Self::ClickHouse => "clickhouse",
            Self::S3 => "s3",
            Self::Loki => "loki",
            Self::Elasticsearch => "elasticsearch",
            Self::Otlp => "otlp",
            Self::Kafka => "kafka",
            Self::Statsd => "statsd",
            Self::Vault => "vault",
            Self::AwsSecretsManager => "aws_secrets_manager",
            Self::Keycloak => "keycloak",
            Self::Hydra => "hydra",
            Self::Authelia => "authelia",
            Self::Okta => "okta",
            Self::Auth0 => "auth0",
            Self::EntraId => "entra_id",
            Self::Cognito => "cognito",
            Self::Oidc => "oidc",
            Self::DynamoDb => "dynamodb",
            Self::Memcached => "memcached",
            Self::Postgres => "postgres",
            Self::MySql => "mysql",
            Self::Nats => "nats",
            Self::Valkey => "valkey",
            Self::Dragonfly => "dragonfly",
            Self::AwsElastiCache => "aws_elasticache",
            Self::GcpMemorystore => "gcp_memorystore",
            Self::Upstash => "upstash",
        }
    }

    /// Parses an ETP kind identifier (case-insensitive).
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        let normalized = s.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "redis" => Some(Self::Redis),
            "clickhouse" | "click_house" => Some(Self::ClickHouse),
            "s3" => Some(Self::S3),
            "loki" => Some(Self::Loki),
            "elasticsearch" => Some(Self::Elasticsearch),
            "otlp" => Some(Self::Otlp),
            "kafka" => Some(Self::Kafka),
            "statsd" => Some(Self::Statsd),
            "vault" | "openbao" => Some(Self::Vault),
            "aws_secrets_manager" | "aws_secrets" => Some(Self::AwsSecretsManager),
            "keycloak" => Some(Self::Keycloak),
            "hydra" | "ory_hydra" => Some(Self::Hydra),
            "authelia" => Some(Self::Authelia),
            "okta" => Some(Self::Okta),
            "auth0" => Some(Self::Auth0),
            "entra_id" | "azure_ad" => Some(Self::EntraId),
            "cognito" | "aws_cognito" => Some(Self::Cognito),
            "oidc" => Some(Self::Oidc),
            "dynamodb" | "dynamo_db" => Some(Self::DynamoDb),
            "memcached" => Some(Self::Memcached),
            "postgres" | "postgresql" => Some(Self::Postgres),
            "mysql" | "mariadb" => Some(Self::MySql),
            "nats" => Some(Self::Nats),
            "valkey" => Some(Self::Valkey),
            "dragonfly" | "dragonflydb" => Some(Self::Dragonfly),
            "aws_elasticache" | "elasticache" => Some(Self::AwsElastiCache),
            "gcp_memorystore" | "memorystore" => Some(Self::GcpMemorystore),
            "upstash" => Some(Self::Upstash),
            _ => None,
        }
    }
}

impl fmt::Display for EtpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for EtpKind {
    type Err = EtpError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str(s).ok_or_else(|| EtpError::Config(format!("Unknown ETP kind '{s}'")))
    }
}

const fn default_pool_size() -> usize {
    4
}

const fn default_connect_timeout_ms() -> u64 {
    3000
}

const fn default_idle_timeout_ms() -> u64 {
    60_000
}

fn default_settings() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

/// Connection pool tuning parameters for an ETP entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EtpPoolSettings {
    #[serde(default = "default_pool_size")]
    pub pool_size: usize,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_idle_timeout_ms")]
    pub idle_timeout_ms: u64,
}

impl Default for EtpPoolSettings {
    fn default() -> Self {
        Self {
            pool_size: default_pool_size(),
            connect_timeout_ms: default_connect_timeout_ms(),
            idle_timeout_ms: default_idle_timeout_ms(),
        }
    }
}

/// Custom serde adapter allowing `serde_json::Value` to roundtrip cleanly through
/// non-self-describing binary encoders such as `bincode` while staying native JSON in
/// human-readable formats.
pub mod json_value_bincode {
    use super::*;

    pub fn serialize<S>(value: &serde_json::Value, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            value.serialize(serializer)
        } else {
            serializer.serialize_str(&value.to_string())
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<serde_json::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            serde_json::Value::deserialize(deserializer)
        } else {
            let s = String::deserialize(deserializer)?;
            serde_json::from_str(&s).map_err(serde::de::Error::custom)
        }
    }
}

// ============================================================================
// Declarative Entry Config & Validation
// ============================================================================

/// Legacy URL-style keys rejected cleanly in favor of explicit `host` + `port` (+ `base_path`).
const FORBIDDEN_URL_SETTING_KEYS: &[&str] = &[
    "endpoint",
    "url",
    "addr",
    "address",
    "endpoints",
    "directory_url",
    "jwks_uri",
    "introspection_url",
];

/// Declarative configuration for a single External Third-Party dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EtpEntryConfig {
    pub id: String,
    pub kind: EtpKind,
    pub security: EtpTransportSecurity,
    #[serde(default)]
    pub pool: EtpPoolSettings,
    #[serde(default)]
    pub tls: Option<EtpTlsConfig>,
    #[serde(default = "default_settings", with = "json_value_bincode")]
    pub settings: serde_json::Value,
}

impl EtpEntryConfig {
    /// Returns the declared transport security mode for this ETP entry.
    #[inline]
    pub const fn transport_security(&self) -> EtpTransportSecurity {
        self.security
    }

    /// Returns `true` when traffic is protected by TLS (`tls`, `mtls`, or `start_tls`).
    #[inline]
    pub const fn is_tls_transport(&self) -> bool {
        !matches!(self.security, EtpTransportSecurity::Plain)
    }

    /// Returns the compiled TLS settings implied by `self.security` and `self.tls`.
    ///
    /// - `Plain` yields `None`.
    /// - `Tls` and `StartTls` fall back to `EtpTlsConfig::default()` (WebPKI root CAs, TLS 1.3/1.2)
    ///   when `self.tls` is `None`.
    /// - `Mtls` returns `self.tls.clone()` (validated to contain `client_cert_pem` + `client_key_pem`).
    pub fn effective_tls(&self) -> Option<EtpTlsConfig> {
        match self.security {
            EtpTransportSecurity::Plain => None,
            EtpTransportSecurity::Tls | EtpTransportSecurity::StartTls => {
                Some(self.tls.clone().unwrap_or_default())
            }
            EtpTransportSecurity::Mtls => self.tls.clone(),
        }
    }

    /// Enforces that `self.security` is among the modes supported by a specific ETP provider.
    pub fn require_security(&self, allowed: &[EtpTransportSecurity]) -> Result<(), EtpError> {
        if allowed.contains(&self.security) {
            return Ok(());
        }
        let supported: Vec<&str> = allowed.iter().map(EtpTransportSecurity::as_str).collect();
        Err(EtpError::Config(format!(
            "ETP '{}' (kind '{}') does not support security '{}'; supported: [{}]",
            self.id,
            self.kind.as_str(),
            self.security.as_str(),
            supported.join(", ")
        )))
    }

    /// Validates consistency between declared `security` mode and `tls` configuration.
    pub fn validate_security(&self) -> Result<(), EtpError> {
        match self.security {
            EtpTransportSecurity::Plain => {
                if self.tls.is_some() {
                    return Err(EtpError::Config(format!(
                        "ETP '{}' has security='plain' and must not configure 'tls'",
                        self.id
                    )));
                }
            }
            EtpTransportSecurity::Tls => {
                if let Some(tls) = &self.tls {
                    tls.validate()?;
                    if tls.client_cert_pem.is_some() || tls.client_key_pem.is_some() {
                        return Err(EtpError::Config(format!(
                            "ETP '{}' has security='tls' and must not specify client_cert_pem/client_key_pem (use security='mtls')",
                            self.id
                        )));
                    }
                }
            }
            EtpTransportSecurity::Mtls => {
                let Some(tls) = &self.tls else {
                    return Err(EtpError::Config(format!(
                        "ETP '{}' has security='mtls' and requires 'tls' with client_cert_pem and client_key_pem",
                        self.id
                    )));
                };
                tls.validate()?;
                if tls.client_cert_pem.is_none() || tls.client_key_pem.is_none() {
                    return Err(EtpError::Config(format!(
                        "ETP '{}' has security='mtls' and requires both client_cert_pem and client_key_pem",
                        self.id
                    )));
                }
            }
            EtpTransportSecurity::StartTls => {
                if let Some(tls) = &self.tls {
                    tls.validate()?;
                }
            }
        }
        Ok(())
    }

    /// Validates configuration invariants, security policy, TLS syntax, and host/port settings.
    pub fn validate(&self) -> Result<(), EtpError> {
        if self.id.trim().is_empty() {
            return Err(EtpError::Config("ETP entry 'id' cannot be empty".into()));
        }
        if self.pool.pool_size == 0 || self.pool.pool_size > crate::arena::MAX_BASELINE_SLOTS {
            return Err(EtpError::Config(format!(
                "ETP '{}' pool_size ({}) must be in 1..={}",
                self.id,
                self.pool.pool_size,
                crate::arena::MAX_BASELINE_SLOTS
            )));
        }
        if self.pool.connect_timeout_ms == 0 {
            return Err(EtpError::Config(format!(
                "ETP '{}' connect_timeout_ms must be greater than 0",
                self.id
            )));
        }
        self.validate_security()?;

        let obj = self.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!("ETP '{}' settings must be a JSON object", self.id))
        })?;

        for &forbidden in FORBIDDEN_URL_SETTING_KEYS {
            if let Some(val) = obj.get(forbidden)
                && !val.is_null()
            {
                return Err(EtpError::Config(format!(
                    "ETP '{}' setting '{}' is not allowed; configure explicit 'host' + optional 'port' (plus 'base_path' for HTTP) and 'security' instead of URLs",
                    self.id, forbidden
                )));
            }
        }

        if let Some(bp_val) = obj.get("base_path")
            && !bp_val.is_null()
        {
            let bp = bp_val.as_str().ok_or_else(|| {
                EtpError::Config(format!(
                    "ETP '{}' setting 'base_path' must be a string",
                    self.id
                ))
            })?;
            let trimmed = bp.trim();
            if trimmed.contains("://") || trimmed.contains('?') || trimmed.contains('#') {
                return Err(EtpError::Config(format!(
                    "ETP '{}' base_path '{trimmed}' must be a path prefix, not a URL or query",
                    self.id
                )));
            }
        }

        if let Some(bucket) = obj.get("bucket").and_then(|v| v.as_str())
            && bucket.trim().is_empty()
        {
            return Err(EtpError::Config(format!(
                "ETP '{}' setting 'bucket' cannot be empty",
                self.id
            )));
        }

        Ok(())
    }

    /// Computes a deterministic 64-bit FNV-1a fingerprint across all fields of this entry.
    ///
    /// Used by `crate::registry::reconcile` for O(1) equality checks on hot reload.
    pub fn fingerprint(&self) -> u64 {
        let mut hash: u64 = FNV1A_OFFSET_BASIS;
        fnv1a_write_str(&mut hash, &self.id);
        fnv1a_write_str(&mut hash, self.kind.as_str());
        let sec_byte = match self.security {
            EtpTransportSecurity::Plain => 0u8,
            EtpTransportSecurity::Tls => 1u8,
            EtpTransportSecurity::Mtls => 2u8,
            EtpTransportSecurity::StartTls => 3u8,
        };
        fnv1a_write_u8(&mut hash, sec_byte);
        fnv1a_write_u64(&mut hash, self.pool.pool_size as u64);
        fnv1a_write_u64(&mut hash, self.pool.connect_timeout_ms);
        fnv1a_write_u64(&mut hash, self.pool.idle_timeout_ms);

        match &self.tls {
            None => fnv1a_write_u8(&mut hash, 0),
            Some(tls) => {
                fnv1a_write_u8(&mut hash, 1);
                fnv1a_write_opt_str(&mut hash, tls.ca_cert_pem.as_deref());
                fnv1a_write_opt_str(&mut hash, tls.client_cert_pem.as_deref());
                fnv1a_write_opt_str(&mut hash, tls.client_key_pem.as_deref());
                fnv1a_write_opt_str(&mut hash, tls.server_name.as_deref());
                fnv1a_write_u8(&mut hash, u8::from(tls.insecure_skip_verify));
                let ver_byte = match tls.tls_version {
                    EtpTlsVersion::Auto => 0u8,
                    EtpTlsVersion::Tls12 => 1u8,
                    EtpTlsVersion::Tls13 => 2u8,
                };
                fnv1a_write_u8(&mut hash, ver_byte);
                fnv1a_write_opt_str(&mut hash, tls.pinned_cert_sha256.as_deref());
            }
        }

        fnv1a_write_canonical_json(&mut hash, &self.settings);
        hash
    }
}

// ============================================================================
// Deterministic 64-bit FNV-1a Helpers
// ============================================================================

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

#[inline]
fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        h = (h ^ word).wrapping_mul(FNV1A_PRIME);
    }
    for &b in remainder {
        h = (h ^ u64::from(b)).wrapping_mul(FNV1A_PRIME);
    }
    h
}

#[inline]
fn fnv1a_write_u8(hash: &mut u64, byte: u8) {
    *hash = (*hash ^ u64::from(byte)).wrapping_mul(FNV1A_PRIME);
}

#[inline]
fn fnv1a_write_bytes(hash: &mut u64, bytes: &[u8]) {
    *hash = fnv1a_update(*hash, bytes);
}

#[inline]
fn fnv1a_write_u64(hash: &mut u64, val: u64) {
    *hash = (*hash ^ val).wrapping_mul(FNV1A_PRIME);
}

#[inline]
fn fnv1a_write_str(hash: &mut u64, s: &str) {
    fnv1a_write_u64(hash, s.len() as u64);
    fnv1a_write_bytes(hash, s.as_bytes());
}

#[inline]
fn fnv1a_write_opt_str(hash: &mut u64, s: Option<&str>) {
    match s {
        None => fnv1a_write_u8(hash, 0),
        Some(inner) => {
            fnv1a_write_u8(hash, 1);
            fnv1a_write_str(hash, inner);
        }
    }
}

fn fnv1a_write_canonical_json(hash: &mut u64, val: &serde_json::Value) {
    match val {
        serde_json::Value::Null => fnv1a_write_u8(hash, 0x10),
        serde_json::Value::Bool(b) => {
            fnv1a_write_u8(hash, 0x11);
            fnv1a_write_u8(hash, u8::from(*b));
        }
        serde_json::Value::Number(n) => {
            fnv1a_write_u8(hash, 0x12);
            fnv1a_write_str(hash, &n.to_string());
        }
        serde_json::Value::String(s) => {
            fnv1a_write_u8(hash, 0x13);
            fnv1a_write_str(hash, s);
        }
        serde_json::Value::Array(items) => {
            fnv1a_write_u8(hash, 0x14);
            fnv1a_write_u64(hash, items.len() as u64);
            for item in items {
                fnv1a_write_canonical_json(hash, item);
            }
        }
        serde_json::Value::Object(map) => {
            fnv1a_write_u8(hash, 0x15);
            fnv1a_write_u64(hash, map.len() as u64);
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            for (k, v) in entries {
                fnv1a_write_str(hash, k);
                fnv1a_write_canonical_json(hash, v);
            }
        }
    }
}
