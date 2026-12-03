use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, resolve_host_port, synthesize_endpoint_uri,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsSecretsManagerEtpConfig {
    pub id: String,
    pub endpoint: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl AwsSecretsManagerEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::AwsSecretsManager {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::AwsSecretsManager.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[
            EtpTransportSecurity::Plain,
            EtpTransportSecurity::Tls,
            EtpTransportSecurity::Mtls,
        ])?;

        let (host, port) = if let Some(hp) = resolve_host_port(entry, 443)? {
            hp
        } else if let Some(region) = entry.settings.as_object().and_then(|o| opt_trimmed_str(o, "region")) {
            (format!("secretsmanager.{region}.amazonaws.com"), 443)
        } else {
            return Err(EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            )));
        };

        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "AWS Secrets Manager ETP '{}' settings must be an object",
                entry.id
            ))
        })?;
        let region = opt_trimmed_str(obj, "region").unwrap_or_else(|| "us-east-1".to_string());
        let is_tls = entry.is_tls_transport();
        let scheme = if is_tls { "https" } else { "http" };
        let endpoint = synthesize_endpoint_uri(scheme, &host, port, "");
        let host_header = format_host_header(&host, port, is_tls);

        let access_key_id = opt_trimmed_str(obj, "access_key_id").ok_or_else(|| {
            EtpError::Config(format!(
                "AWS Secrets Manager ETP '{}' requires non-empty 'access_key_id'",
                entry.id
            ))
        })?;
        let secret_access_key = opt_trimmed_str(obj, "secret_access_key").ok_or_else(|| {
            EtpError::Config(format!(
                "AWS Secrets Manager ETP '{}' requires non-empty 'secret_access_key'",
                entry.id
            ))
        })?;

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            host,
            port,
            host_header,
            region,
            access_key_id,
            secret_access_key,
            session_token: opt_trimmed_str(obj, "session_token"),
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
