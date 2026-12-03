use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, opt_trimmed_str,
    parse_host_port_target, resolve_host_port,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

const DEFAULT_KAFKA_PORT: u16 = 9092;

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

        let mut brokers = Vec::new();
        let mut resolved_brokers = Vec::new();

        if let Some(val) = obj.get("brokers") {
            let arr = val.as_array().ok_or_else(|| {
                EtpError::Config(format!(
                    "ETP '{}' setting 'brokers' must be a JSON array",
                    entry.id
                ))
            })?;
            for item in arr {
                let raw = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        EtpError::Config(format!(
                            "ETP '{}' setting 'brokers' entries must be non-empty host[:port] strings",
                            entry.id
                        ))
                    })?;
                let target = parse_host_port_target(raw, DEFAULT_KAFKA_PORT, &entry.id)?;
                brokers.push(raw.to_string());
                resolved_brokers.push(target);
            }
            if resolved_brokers.is_empty() {
                return Err(EtpError::Config(format!(
                    "ETP '{}' setting 'brokers' must contain at least one non-empty host[:port] string",
                    entry.id
                )));
            }
        } else {
            let (host, port) = resolve_host_port(entry, DEFAULT_KAFKA_PORT)?.ok_or_else(|| {
                EtpError::Config(format!(
                    "Kafka ETP '{}' requires 'brokers' array or 'host' target",
                    entry.id
                ))
            })?;
            brokers.push(format!("{host}:{port}"));
            resolved_brokers.push((host, port));
        }

        let client_id =
            opt_trimmed_str(obj, "client_id").unwrap_or_else(|| "aurora-edge".to_string());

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

        if matches!(
            sasl_mechanism,
            KafkaSaslMechanism::ScramSha256 | KafkaSaslMechanism::ScramSha512
        ) {
            return Err(EtpError::Config(format!(
                "Kafka ETP '{}': SASL mechanism '{}' requires SCRAM challenge-response (unsupported in connect handshake; use 'none', 'plain', or TLS client auth)",
                entry.id,
                sasl_mechanism.as_str()
            )));
        }

        let sasl_username = opt_trimmed_str(obj, "sasl_username").unwrap_or_default();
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

        let tls = compile_tls_config(
            &entry.id,
            &resolved_brokers[0].0,
            entry.effective_tls().as_ref(),
            &[],
        )?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
            "client_id": "aurora-edge-01",
            "sasl_mechanism": "plain",
            "sasl_username": "alice",
            "sasl_password": "secret"
        })))
        .unwrap();
        assert_eq!(plain.sasl_mechanism, KafkaSaslMechanism::Plain);
        assert_eq!(plain.sasl_username, "alice");
        assert_eq!(plain.sasl_password, "secret");
        assert_eq!(plain.client_id, "aurora-edge-01");

        let def = KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
            "brokers": ["127.0.0.1:9092"]
        })))
        .unwrap();
        assert_eq!(def.client_id, "aurora-edge");

        assert!(
            KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
                "brokers": ["127.0.0.1:9092"],
                "sasl_mechanism": "plain",
                "sasl_username": "",
                "sasl_password": "secret"
            })))
            .is_err()
        );

        let scram_err = KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
            "brokers": ["127.0.0.1:9092"],
            "sasl_mechanism": "scram_sha_256",
            "sasl_username": "alice",
            "sasl_password": "secret"
        })))
        .unwrap_err();
        assert!(scram_err.to_string().contains("SCRAM"));

        assert!(
            KafkaEtpConfig::compile(&make_kafka_entry(serde_json::json!({
                "brokers": ["127.0.0.1:9092"],
                "sasl_mechanism": "kerberos"
            })))
            .is_err()
        );
    }
}
