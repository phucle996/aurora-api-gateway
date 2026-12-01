//! Kafka ETP configuration parser (`KafkaEtpConfig`, `KafkaSaslMechanism`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Kafka)
//!         │
//!         ├─► settings.brokers[] -> parse_endpoint_target() [default 9092]
//!         ├─► fallback: resolve_endpoint() if brokers[] omitted
//!         ├─► extract client_id (default "aurora-gateway")
//!         ├─► parse sasl_mechanism ("none" | "plain" | "scram_sha_256" | "scram_sha_512")
//!         │     └─► if != None: require non-empty sasl_username & sasl_password
//!         └─► Ok(KafkaEtpConfig)
//!
//!   Parsed Configuration Layout:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ id | brokers | resolved_brokers | client_id                                │
//!   │ sasl_mechanism | sasl_username | sasl_password | pool | tls                │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings};
use crate::config::EtpTransportSecurity;
use crate::tls::{CompiledTlsConfig, compile_tls_config};
use crate::error::EtpError;

/// SASL authentication mechanism negotiated when opening a Kafka broker socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KafkaSaslMechanism {
    #[default]
    None,
    Plain,
    ScramSha256,
    ScramSha512,
}

impl KafkaSaslMechanism {
    /// Strictly parses a SASL mechanism identifier.
    pub fn parse(raw: &str) -> Result<Self, EtpError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "plain" => Ok(Self::Plain),
            "scram_sha_256" | "scram-sha-256" => Ok(Self::ScramSha256),
            "scram_sha_512" | "scram-sha-512" => Ok(Self::ScramSha512),
            other => Err(EtpError::Config(format!(
                "Unsupported Kafka sasl_mechanism '{other}'; expected 'none', 'plain', 'scram_sha_256', or 'scram_sha_512'"
            ))),
        }
    }

    /// Canonical Kafka protocol SASL mechanism string.
    #[inline]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Plain => "PLAIN",
            Self::ScramSha256 => "SCRAM-SHA-256",
            Self::ScramSha512 => "SCRAM-SHA-512",
        }
    }
}

/// Tailored configuration for an Apache Kafka broker pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KafkaEtpConfig {
    pub id: String,
    pub brokers: Vec<String>,
    pub resolved_brokers: Vec<(String, u16)>,
    pub client_id: String,
    pub sasl_mechanism: KafkaSaslMechanism,
    pub sasl_username: String,
    pub sasl_password: String,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl KafkaEtpConfig {

    /// Validates and precompiles all configuration + TLS/target material for SHM.
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Kafka {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Kafka.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[
            EtpTransportSecurity::Plain,
            EtpTransportSecurity::Tls,
            EtpTransportSecurity::Mtls,
        ])?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "Kafka ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let is_tls = entry.is_tls_transport();
        let mut brokers = Vec::new();
        let mut resolved_brokers = Vec::new();

        if let Some(arr) = obj.get("brokers").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(raw) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let target = parse_host_port_target(raw, EtpKind::Kafka, is_tls, &entry.id)?;
                    brokers.push(raw.to_string());
                    resolved_brokers.push(target);
                }
            }
        }

        if resolved_brokers.is_empty() {
            let (host, port) = resolve_local_endpoint(entry)?;
            brokers.push(format!("{host}:{port}"));
            resolved_brokers.push((host, port));
        }

        let client_id = obj
            .get("client_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("velda-edge")
            .to_string();

        let sasl_mechanism = match obj
            .get("sasl_mechanism")
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_str())
        {
            Some(raw) => KafkaSaslMechanism::parse(raw)?,
            None => match obj.get("sasl_mechanism").filter(|v| !v.is_null()) {
                Some(_) => {
                    return Err(EtpError::Config(format!(
                        "Kafka ETP '{}' 'sasl_mechanism' must be a string",
                        entry.id
                    )));
                }
                None => KafkaSaslMechanism::None,
            },
        };

        let sasl_username = obj
            .get("sasl_username")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        let sasl_password = obj
            .get("sasl_password")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if sasl_mechanism != KafkaSaslMechanism::None
            && (sasl_username.is_empty() || sasl_password.is_empty())
        {
            return Err(EtpError::Config(format!(
                "Kafka ETP '{}' requires non-empty 'sasl_username' and 'sasl_password' when sasl_mechanism is '{}'",
                entry.id,
                sasl_mechanism.as_str()
            )));
        }

        let tls = compile_tls_config(&entry.id, &resolved_brokers[0].0, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            brokers,
            resolved_brokers,
            client_id,
            sasl_mechanism,
            sasl_username,
            sasl_password,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}


fn local_default_port(is_tls: bool) -> u16 {
    if is_tls { 9092 } else { 9092 }
}

fn local_parse_host_only(raw: &str, id: &str) -> Result<String, EtpError> {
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

fn parse_nonzero_port(port_str: &str, id: &str, raw: &str) -> Result<u16, EtpError> {
    let port: u16 = port_str.parse().map_err(|_| {
        EtpError::Config(format!(
            "ETP '{id}' target '{raw}' has invalid port '{port_str}'"
        ))
    })?;
    if port == 0 {
        return Err(EtpError::Config(format!(
            "ETP '{id}' target '{raw}' port must be greater than 0"
        )));
    }
    Ok(port)
}

#[allow(dead_code)]
fn parse_host_port_target(
    raw: &str,
    _kind: EtpKind,
    is_tls: bool,
    id: &str,
) -> Result<(String, u16), EtpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EtpError::Config(format!("ETP '{id}' node target cannot be empty")));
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
            local_default_port(is_tls)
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
    Ok((trimmed.to_string(), local_default_port(is_tls)))
}

fn resolve_local_endpoint(entry: &EtpEntryConfig) -> Result<(String, u16), EtpError> {
    let obj = entry.settings.as_object().ok_or_else(|| {
        EtpError::Config(format!("ETP '{}' settings must be a JSON object", entry.id))
    })?;
    let is_tls = entry.is_tls_transport();
    if let Some(host_val) = obj.get("host") {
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
        let host = local_parse_host_only(raw_host, &entry.id)?;
        let port = if let Some(port_val) = obj.get("port") {
            let p = port_val.as_u64().ok_or_else(|| {
                EtpError::Config(format!("ETP '{}' setting 'port' must be an integer", entry.id))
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
            local_default_port(is_tls)
        };
        return Ok((host, port));
    }
    if let Some(val) = obj.get("brokers") {
        let arr = val.as_array().ok_or_else(|| {
            EtpError::Config(format!("ETP '{}' setting 'brokers' must be a JSON array", entry.id))
        })?;
        let first = arr
            .first()
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "ETP '{}' setting 'brokers' must contain at least one non-empty host[:port] string",
                    entry.id
                ))
            })?;
        return parse_host_port_target(first, entry.kind, is_tls, &entry.id);
    }
    Err(EtpError::Config(format!(
        "ETP '{}' settings missing host/port target specification",
        entry.id
    )))
}

#[allow(dead_code)]
fn normalize_base_path(raw: &str, id: &str) -> Result<String, EtpError> {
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

#[allow(dead_code)]
fn read_base_path(
    obj: &serde_json::Map<String, serde_json::Value>,
    id: &str,
) -> Result<String, EtpError> {
    match obj.get("base_path").and_then(|v| v.as_str()) {
        Some(raw) => normalize_base_path(raw, id),
        None => Ok(String::new()),
    }
}

#[allow(dead_code)]
fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[allow(dead_code)]
fn synthesize_endpoint_uri(scheme: &str, host: &str, port: u16, base_path: &str) -> String {
    format!("{scheme}://{}{base_path}", format_host_port(host, port))
}

#[allow(dead_code)]
fn format_host_header(host: &str, port: u16, is_tls: bool) -> String {
    let is_default = (is_tls && port == 443) || (!is_tls && port == 80);
    if is_default {
        host.to_string()
    } else if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EtpPoolSettings;

    fn make_kafka_entry(settings: serde_json::Value) -> EtpEntryConfig {
        EtpEntryConfig {
            id: "kafka-test".into(),
            kind: EtpKind::Kafka,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings,
        }
    }

    #[test]
    fn test_kafka_etp_sasl_config_parsing_and_validation() {
        let plain = KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
            "brokers": ["127.0.0.1:9092"],
            "client_id": "velda-edge-01",
            "sasl_mechanism": "plain",
            "sasl_username": "alice",
            "sasl_password": "secret"
        })))
        .unwrap();
        assert_eq!(plain.sasl_mechanism, KafkaSaslMechanism::Plain);
        assert_eq!(plain.sasl_username, "alice");
        assert_eq!(plain.sasl_password, "secret");
        assert_eq!(plain.client_id, "velda-edge-01");

        // Missing credentials rejected when SASL is enabled
        assert!(
            KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
                "brokers": ["127.0.0.1:9092"],
                "sasl_mechanism": "plain",
                "sasl_username": "",
                "sasl_password": "secret"
            })))
            .is_err()
        );
        assert!(
            KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
                "brokers": ["127.0.0.1:9092"],
                "sasl_mechanism": "scram_sha_256",
                "sasl_username": "alice"
            })))
            .is_err()
        );

        // Invalid mechanism rejected
        assert!(
            KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
                "brokers": ["127.0.0.1:9092"],
                "sasl_mechanism": "kerberos"
            })))
            .is_err()
        );
    }
}
