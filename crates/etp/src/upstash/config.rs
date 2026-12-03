use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, read_base_path, resolve_host_port,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstashEtpConfig {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub base_path: String,
    pub token: String,
    pub key_prefix: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl UpstashEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Upstash {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Upstash.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[
            EtpTransportSecurity::Plain,
            EtpTransportSecurity::Tls,
            EtpTransportSecurity::Mtls,
        ])?;

        let is_tls = entry.is_tls_transport();
        let default_port = if is_tls { 443 } else { 80 };
        let (host, port) = resolve_host_port(entry, default_port)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "Upstash ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let host_header = format_host_header(&host, port, is_tls);
        let base_path = read_base_path(obj, &entry.id)?;

        let token = opt_trimmed_str(obj, "token")
            .or_else(|| opt_trimmed_str(obj, "bearer_token"))
            .or_else(|| opt_trimmed_str(obj, "password"))
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "Upstash ETP '{}' requires a non-empty REST 'token'",
                    entry.id
                ))
            })?;

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            host,
            port,
            host_header,
            base_path,
            token,
            key_prefix: opt_trimmed_str(obj, "key_prefix"),
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
