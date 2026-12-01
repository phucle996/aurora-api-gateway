//! StatsD ETP configuration parser (`StatsdEtpConfig`, `StatsdFlavor`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Statsd)
//!         │
//!         ├─► resolve_endpoint() ──► (host, port) [default 8125 UDP]
//!         ├─► StatsdFlavor::parse(flavor) ──► Standard | DogStatsd
//!         ├─► extract optional metric prefix
//!         └─► Ok(StatsdEtpConfig)
//!
//!   Parsed Configuration Layout:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ id | endpoint | host | port | flavor: StatsdFlavor | prefix: Option<String>│
//!   │ pool: EtpPoolSettings                                                      │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};
use crate::error::EtpError;

/// StatsD metric line format flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatsdFlavor {
    #[default]
    Standard,
    DogStatsd,
}

impl StatsdFlavor {
    pub fn parse(raw: &str) -> Result<Self, EtpError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "statsd" => Ok(Self::Standard),
            "dogstatsd" | "dog_statsd" | "datadog" => Ok(Self::DogStatsd),
            other => Err(EtpError::Config(format!(
                "Unsupported StatsD flavor '{other}'; expected standard or dogstatsd"
            ))),
        }
    }
}

/// Tailored configuration for a UDP StatsD / DogStatsD exporter pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsdEtpConfig {
    pub id: String,
    pub endpoint: String,
    pub host: String,
    pub port: u16,
    pub flavor: StatsdFlavor,
    pub prefix: Option<String>,
    pub pool: EtpPoolSettings,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl StatsdEtpConfig {

    /// Validates and precompiles all configuration + TLS/target material for SHM.
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Statsd {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Statsd.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[EtpTransportSecurity::Plain])?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "StatsD ETP '{}' settings must be an object",
                entry.id
            ))
        })?;
        let (host, port) = resolve_statsd_host_port(obj, &entry.id)?;

        let endpoint = format!("{host}:{port}");

        let flavor = match obj
            .get("flavor")
            .or_else(|| obj.get("dialect"))
            .and_then(|v| v.as_str())
        {
            Some(raw) => StatsdFlavor::parse(raw)?,
            None => StatsdFlavor::Standard,
        };

        let prefix = obj
            .get("prefix")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            host,
            port,
            flavor,
            prefix,
            pool: entry.pool.clone(),
            seed_ip: None,
        })
    }
}

fn resolve_statsd_host_port(
    obj: &serde_json::Map<String, serde_json::Value>,
    id: &str,
) -> Result<(String, u16), EtpError> {
    let raw_host = obj
        .get("host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            EtpError::Config(format!(
                "StatsD ETP '{id}' setting 'host' must be a non-empty string"
            ))
        })?;
    if raw_host.contains("://")
        || raw_host.contains('/')
        || raw_host.contains('?')
        || raw_host.contains('#')
        || raw_host.contains('@')
        || raw_host.chars().any(char::is_whitespace)
    {
        return Err(EtpError::Config(format!(
            "StatsD ETP '{id}' host '{raw_host}' must be a bare hostname or IP"
        )));
    }
    let host = if let Some(inner) = raw_host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(EtpError::Config(format!(
                "StatsD ETP '{id}' host '{raw_host}' has invalid bracketed IPv6 address"
            )));
        }
        inner.to_string()
    } else if raw_host.contains(':') && raw_host.parse::<std::net::Ipv6Addr>().is_err() {
        return Err(EtpError::Config(format!(
            "StatsD ETP '{id}' host '{raw_host}' must not embed ':port' (use 'port' field instead)"
        )));
    } else {
        raw_host.to_string()
    };

    let port = if let Some(port_val) = obj.get("port") {
        let p = port_val.as_u64().ok_or_else(|| {
            EtpError::Config(format!("StatsD ETP '{id}' setting 'port' must be an integer"))
        })?;
        let port = u16::try_from(p).map_err(|_| {
            EtpError::Config(format!("StatsD ETP '{id}' port {p} exceeds u16 range"))
        })?;
        if port == 0 {
            return Err(EtpError::Config(format!(
                "StatsD ETP '{id}' port must be greater than 0"
            )));
        }
        port
    } else {
        8125
    };
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EtpPoolSettings;

    #[test]
    fn test_statsd_etp_parses_flavor_and_dialect_aliases() {
        let with_flavor = StatsdEtpConfig::compile(&EtpEntryConfig {
            id: "sd-flavor".into(),
            kind: EtpKind::Statsd,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings: serde_json::json!({
                "host": "127.0.0.1",
                "port": 8125,
                "flavor": "dogstatsd",
                "prefix": "velda"
            }),
        })
        .unwrap();
        assert_eq!(with_flavor.flavor, StatsdFlavor::DogStatsd);
        assert_eq!(with_flavor.prefix.as_deref(), Some("velda"));

        let with_dialect = StatsdEtpConfig::compile(&EtpEntryConfig {
            id: "sd-dialect".into(),
            kind: EtpKind::Statsd,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings: serde_json::json!({
                "host": "127.0.0.1",
                "port": 9125,
                "dialect": "dogstatsd"
            }),
        })
        .unwrap();
        assert_eq!(with_dialect.flavor, StatsdFlavor::DogStatsd);
        assert_eq!(with_dialect.port, 9125);
        assert_eq!(with_dialect.prefix, None);

        // StatsD UDP rejects non-plain transport security.
        assert!(
            StatsdEtpConfig::compile(&EtpEntryConfig {
                id: "sd-tls".into(),
                kind: EtpKind::Statsd,
                security: EtpTransportSecurity::Tls,
                pool: EtpPoolSettings::default(),
                tls: None,
                settings: serde_json::json!({ "host": "127.0.0.1" }),
            })
            .is_err()
        );
    }
}
