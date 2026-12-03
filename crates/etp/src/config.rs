use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::EtpError;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EtpTlsVersion {
    #[default]
    #[serde(rename = "auto", alias = "all")]
    Auto,
    #[serde(rename = "1.2", alias = "tls1.2", alias = "tls12")]
    Tls12,
    #[serde(rename = "1.3", alias = "tls1.3", alias = "tls13")]
    Tls13,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EtpTlsConfig {
    #[serde(default)]
    pub ca_cert_pem: Option<String>,
    #[serde(default)]
    pub client_cert_pem: Option<String>,
    #[serde(default)]
    pub client_key_pem: Option<String>,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default)]
    pub insecure_skip_verify: bool,
    #[serde(default)]
    pub tls_version: EtpTlsVersion,
    #[serde(default)]
    pub pinned_cert_sha256: Option<String>,
}

impl EtpTlsConfig {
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

        let mut nibbles = [0u8; 64];
        let mut count = 0usize;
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
            if count == 64 {
                count += 1;
                break;
            }
            nibbles[count] = nibble;
            count += 1;
        }

        if count != 64 {
            return Err(EtpError::Tls(format!(
                "pinned_cert_sha256 must decode to 32 bytes (64 hex chars), got {} hex chars",
                count
            )));
        }

        let mut bytes = [0u8; 32];
        for (i, dst) in bytes.iter_mut().enumerate() {
            *dst = (nibbles[i * 2] << 4) | nibbles[i * 2 + 1];
        }
        Ok(Some([
            u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
        ]))
    }
}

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
}

impl fmt::Display for EtpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for EtpKind {
    type Err = EtpError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() > 32 {
            return Err(EtpError::Config(format!("Unknown ETP kind '{s}'")));
        }
        let mut buf = [0u8; 32];
        for (i, &b) in bytes.iter().enumerate() {
            buf[i] = b.to_ascii_lowercase();
        }
        let lower = std::str::from_utf8(&buf[..bytes.len()])
            .map_err(|_| EtpError::Config(format!("Unknown ETP kind '{s}'")))?;
        match lower {
            "redis" => Ok(Self::Redis),
            "clickhouse" | "click_house" => Ok(Self::ClickHouse),
            "s3" => Ok(Self::S3),
            "loki" => Ok(Self::Loki),
            "elasticsearch" => Ok(Self::Elasticsearch),
            "otlp" => Ok(Self::Otlp),
            "kafka" => Ok(Self::Kafka),
            "statsd" => Ok(Self::Statsd),
            "vault" | "openbao" => Ok(Self::Vault),
            "aws_secrets_manager" | "aws_secrets" => Ok(Self::AwsSecretsManager),
            "keycloak" => Ok(Self::Keycloak),
            "hydra" | "ory_hydra" => Ok(Self::Hydra),
            "authelia" => Ok(Self::Authelia),
            "okta" => Ok(Self::Okta),
            "auth0" => Ok(Self::Auth0),
            "entra_id" | "azure_ad" => Ok(Self::EntraId),
            "cognito" | "aws_cognito" => Ok(Self::Cognito),
            "oidc" => Ok(Self::Oidc),
            "dynamodb" | "dynamo_db" => Ok(Self::DynamoDb),
            "memcached" => Ok(Self::Memcached),
            "postgres" | "postgresql" => Ok(Self::Postgres),
            "mysql" | "mariadb" => Ok(Self::MySql),
            "nats" => Ok(Self::Nats),
            "valkey" => Ok(Self::Valkey),
            "dragonfly" | "dragonflydb" => Ok(Self::Dragonfly),
            "aws_elasticache" | "elasticache" => Ok(Self::AwsElastiCache),
            "gcp_memorystore" | "memorystore" => Ok(Self::GcpMemorystore),
            "upstash" => Ok(Self::Upstash),
            _ => Err(EtpError::Config(format!("Unknown ETP kind '{s}'"))),
        }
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
    #[inline]
    pub const fn transport_security(&self) -> EtpTransportSecurity {
        self.security
    }

    #[inline]
    pub const fn is_tls_transport(&self) -> bool {
        !matches!(self.security, EtpTransportSecurity::Plain)
    }

    pub fn effective_tls(&self) -> Option<EtpTlsConfig> {
        match self.security {
            EtpTransportSecurity::Plain => None,
            EtpTransportSecurity::Tls | EtpTransportSecurity::StartTls => {
                Some(self.tls.clone().unwrap_or_default())
            }
            EtpTransportSecurity::Mtls => self.tls.clone(),
        }
    }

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

pub(crate) fn parse_host_only(raw: &str, id: &str) -> Result<String, EtpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EtpError::Config(format!("ETP '{id}' host cannot be empty")));
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(EtpError::Config(format!(
            "ETP '{id}' host '{trimmed}' must be a bare hostname or IP without scheme, path, or credentials"
        )));
    }
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some(inner) = after_open.strip_suffix(']') else {
            return Err(EtpError::Config(format!(
                "ETP '{id}' host '{trimmed}' must not embed ':port' (use 'port' field instead)"
            )));
        };
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(EtpError::Config(format!(
                "ETP '{id}' host '{trimmed}' has invalid bracketed IPv6 address"
            )));
        }
        return Ok(inner.to_string());
    }
    if trimmed.contains(':') && trimmed.parse::<std::net::Ipv6Addr>().is_err() {
        return Err(EtpError::Config(format!(
            "ETP '{id}' host '{trimmed}' must not embed ':port' (use 'port' field instead)"
        )));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn resolve_host_port(
    entry: &EtpEntryConfig,
    default_port: u16,
) -> Result<Option<(String, u16)>, EtpError> {
    let obj = entry.settings.as_object().ok_or_else(|| {
        EtpError::Config(format!("ETP '{}' settings must be a JSON object", entry.id))
    })?;
    let Some(host_val) = obj.get("host") else {
        return Ok(None);
    };
    let raw_host = host_val
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' setting 'host' must be a non-empty string",
                entry.id
            ))
        })?;
    let host = parse_host_only(raw_host, &entry.id)?;
    let port = if let Some(port_val) = obj.get("port") {
        let p = port_val.as_u64().ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' setting 'port' must be an integer",
                entry.id
            ))
        })?;
        let port = u16::try_from(p).map_err(|_| {
            EtpError::Config(format!(
                "ETP '{}' port {p} is outside valid u16 range",
                entry.id
            ))
        })?;
        if port == 0 {
            return Err(EtpError::Config(format!(
                "ETP '{}' port must be greater than 0",
                entry.id
            )));
        }
        port
    } else {
        default_port
    };
    Ok(Some((host, port)))
}

pub(crate) fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn split_host_port(
    raw: &str,
    default_port: u16,
    id: &str,
) -> Result<(String, u16), EtpError> {
    let s = raw.trim();
    if let Some(after_open) = s.strip_prefix('[') {
        let Some((host, rest)) = after_open.split_once(']') else {
            return Err(EtpError::Config(format!(
                "ETP '{id}' invalid IPv6 target '{raw}'"
            )));
        };
        let port = if let Some(p_str) = rest.strip_prefix(':') {
            p_str.parse::<u16>().map_err(|_| {
                EtpError::Config(format!("ETP '{id}' invalid port in '{raw}'"))
            })?
        } else {
            default_port
        };
        return Ok((host.to_string(), port));
    }
    if let Some((host, port_str)) = s.rsplit_once(':')
        && !host.is_empty()
        && !host.contains(':')
        && let Ok(port) = port_str.parse::<u16>()
        && port > 0
    {
        return Ok((host.to_string(), port));
    }
    Ok((s.to_string(), default_port))
}

fn parse_nonzero_port(raw: &str, id: &str, context: &str) -> Result<u16, EtpError> {
    let port = raw.parse::<u16>().map_err(|_| {
        EtpError::Config(format!(
            "ETP '{id}' target '{context}' has invalid port '{raw}'"
        ))
    })?;
    if port == 0 {
        return Err(EtpError::Config(format!(
            "ETP '{id}' port must be greater than 0 in '{context}'"
        )));
    }
    Ok(port)
}

pub(crate) fn parse_host_port_target(
    raw: &str,
    default_port: u16,
    id: &str,
) -> Result<(String, u16), EtpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EtpError::Config(format!(
            "ETP '{id}' target host[:port] cannot be empty"
        )));
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(EtpError::Config(format!(
            "ETP '{id}' target '{trimmed}' must be 'host' or 'host:port' without URL schemes or paths"
        )));
    }
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let (addr, rest) = after_open.split_once(']').ok_or_else(|| {
            EtpError::Config(format!("ETP '{id}' target '{trimmed}' has unclosed '['"))
        })?;
        if addr.is_empty() || addr.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(EtpError::Config(format!(
                "ETP '{id}' target '{trimmed}' has invalid IPv6 host"
            )));
        }
        let port = if rest.is_empty() {
            default_port
        } else if let Some(port_str) = rest.strip_prefix(':') {
            parse_nonzero_port(port_str, id, trimmed)?
        } else {
            return Err(EtpError::Config(format!(
                "ETP '{id}' target '{trimmed}' has invalid authority suffix '{rest}'"
            )));
        };
        return Ok((addr.to_string(), port));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && !host.contains(':')
    {
        if host.is_empty() {
            return Err(EtpError::Config(format!(
                "ETP '{id}' target '{trimmed}' has empty host"
            )));
        }
        let port = parse_nonzero_port(port_str, id, trimmed)?;
        return Ok((host.to_string(), port));
    }
    let host = parse_host_only(trimmed, id)?;
    Ok((host, default_port))
}

pub(crate) fn synthesize_endpoint_uri(
    scheme: &str,
    host: &str,
    port: u16,
    base_path: &str,
) -> String {
    format!("{scheme}://{}{base_path}", format_host_port(host, port))
}

pub(crate) fn format_host_header(host: &str, port: u16, is_tls: bool) -> String {
    let is_default = (is_tls && port == 443) || (!is_tls && port == 80);
    if is_default {
        host.to_string()
    } else {
        format_host_port(host, port)
    }
}

pub(crate) fn read_base_path(
    obj: &serde_json::Map<String, serde_json::Value>,
    id: &str,
) -> Result<String, EtpError> {
    match obj.get("base_path").and_then(|v| v.as_str()) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.contains("://") || trimmed.contains('?') || trimmed.contains('#') {
                return Err(EtpError::Config(format!(
                    "ETP '{id}' base_path '{trimmed}' must be a path prefix, not a URL or query"
                )));
            }
            let trimmed = trimmed.trim_end_matches('/');
            if trimmed.is_empty() {
                Ok(String::new())
            } else if trimmed.starts_with('/') {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("/{trimmed}"))
            }
        }
        None => Ok(String::new()),
    }
}

#[inline]
pub(crate) fn opt_trimmed_str(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<String> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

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
