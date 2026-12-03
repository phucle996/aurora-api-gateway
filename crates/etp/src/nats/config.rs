use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, opt_trimmed_str,
    resolve_host_port,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatsEtpConfig {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub token: Option<String>,
    pub bucket: String,
    pub security: EtpTransportSecurity,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl NatsEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Nats {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Nats.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[EtpTransportSecurity::Plain, EtpTransportSecurity::StartTls])?;

        let (host, port) = resolve_host_port(entry, 4222)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "NATS ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let username = opt_trimmed_str(obj, "username");
        let password = obj
            .get("password")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let token = opt_trimmed_str(obj, "token");
        let bucket = opt_trimmed_str(obj, "bucket")
            .unwrap_or_else(|| "velda_rate_limits".to_string());

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            host,
            port,
            username,
            password,
            token,
            bucket,
            security: entry.security,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
