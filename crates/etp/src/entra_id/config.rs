use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, read_base_path, resolve_host_port, synthesize_endpoint_uri,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntraIdEtpConfig {
    pub id: String,
    pub endpoint: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub bearer_token: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub custom_headers: Vec<(String, String)>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl EntraIdEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::EntraId {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::EntraId.as_str(),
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
        } else if entry
            .settings
            .as_object()
            .and_then(|o| opt_trimmed_str(o, "tenant_id"))
            .is_some()
        {
            ("login.microsoftonline.com".to_string(), 443)
        } else {
            return Err(EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            )));
        };

        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "{} ETP '{}' settings must be an object",
                EtpKind::EntraId.as_str(),
                entry.id
            ))
        })?;
        let is_tls = entry.is_tls_transport();
        let base_path = read_base_path(obj, &entry.id)?;
        let scheme = if is_tls { "https" } else { "http" };
        let endpoint = synthesize_endpoint_uri(scheme, &host, port, &base_path);
        let host_header = format_host_header(&host, port, is_tls);

        let mut custom_headers = Vec::new();
        if let Some(hdrs) = obj.get("headers").and_then(|v| v.as_object()) {
            for (k, v) in hdrs {
                if let Some(vs) = v.as_str() {
                    custom_headers.push((k.clone(), vs.to_string()));
                }
            }
        }

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            host,
            port,
            host_header,
            bearer_token: opt_trimmed_str(obj, "bearer_token"),
            client_id: opt_trimmed_str(obj, "client_id"),
            client_secret: opt_trimmed_str(obj, "client_secret"),
            custom_headers,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
