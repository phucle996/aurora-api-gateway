use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, opt_trimmed_str,
    resolve_host_port,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemcachedEtpConfig {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub key_prefix: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl MemcachedEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Memcached {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Memcached.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[
            EtpTransportSecurity::Plain,
            EtpTransportSecurity::Tls,
            EtpTransportSecurity::Mtls,
        ])?;

        let (host, port) = resolve_host_port(entry, 11211)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "Memcached ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            host,
            port,
            key_prefix: opt_trimmed_str(obj, "key_prefix"),
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
