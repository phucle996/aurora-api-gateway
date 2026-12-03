use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, opt_trimmed_str,
    resolve_host_port,
};
use crate::error::EtpError;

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
        let (host, port) = resolve_host_port(entry, 8125)?.ok_or_else(|| {
            EtpError::Config(format!(
                "StatsD ETP '{}' setting 'host' must be a non-empty string",
                entry.id
            ))
        })?;

        let endpoint = format!("{host}:{port}");
        let flavor = match obj
            .get("flavor")
            .or_else(|| obj.get("dialect"))
            .and_then(|v| v.as_str())
        {
            Some(raw) => StatsdFlavor::parse(raw)?,
            None => StatsdFlavor::Standard,
        };

        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            host,
            port,
            flavor,
            prefix: opt_trimmed_str(obj, "prefix"),
            pool: entry.pool.clone(),
            seed_ip: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
