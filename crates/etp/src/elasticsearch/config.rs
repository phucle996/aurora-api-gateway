use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, read_base_path, resolve_host_port, synthesize_endpoint_uri,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElasticsearchEtpConfig {
    pub id: String,
    pub endpoint: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub base_path: String,
    pub index: Option<String>,
    pub api_key: Option<String>,
    pub basic_auth: Option<String>,
    pub bearer_token: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl ElasticsearchEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Elasticsearch {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Elasticsearch.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[
            EtpTransportSecurity::Plain,
            EtpTransportSecurity::Tls,
            EtpTransportSecurity::Mtls,
        ])?;

        let (host, port) = resolve_host_port(entry, 9200)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "Elasticsearch ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let is_tls = entry.is_tls_transport();
        let base_path = read_base_path(obj, &entry.id)?;
        let scheme = if is_tls { "https" } else { "http" };
        let endpoint = synthesize_endpoint_uri(scheme, &host, port, &base_path);
        let host_header = format_host_header(&host, port, is_tls);

        let basic_auth = opt_trimmed_str(obj, "basic_auth").or_else(|| {
            let user = opt_trimmed_str(obj, "username").or_else(|| opt_trimmed_str(obj, "user"))?;
            let pass = obj.get("password").and_then(|v| v.as_str())?;
            Some(format!("{user}:{pass}"))
        });

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            host,
            port,
            host_header,
            base_path,
            index: opt_trimmed_str(obj, "index"),
            api_key: opt_trimmed_str(obj, "api_key"),
            basic_auth,
            bearer_token: opt_trimmed_str(obj, "bearer_token").or_else(|| opt_trimmed_str(obj, "token")),
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EtpPoolSettings;

    fn entry_with_settings(settings: serde_json::Value) -> EtpEntryConfig {
        EtpEntryConfig {
            id: "es-unit".into(),
            kind: EtpKind::Elasticsearch,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings,
        }
    }

    #[test]
    fn test_es_etp_parses_bearer_token_and_basic_auth_variants() {
        let cfg1 = ElasticsearchEtpConfig::compile(&entry_with_settings(serde_json::json!({
            "host": "127.0.0.1",
            "port": 9200,
            "base_path": "/proxy",
            "bearer_token": "tok-primary",
            "username": "elastic",
            "password": "changeme"
        })))
        .unwrap();
        assert_eq!(cfg1.base_path, "/proxy");
        assert_eq!(cfg1.bearer_token.as_deref(), Some("tok-primary"));
        assert_eq!(cfg1.basic_auth.as_deref(), Some("elastic:changeme"));

        let cfg2 = ElasticsearchEtpConfig::compile(&entry_with_settings(serde_json::json!({
            "host": "127.0.0.1",
            "port": 9200,
            "token": "tok-alias",
            "user": "reader",
            "password": ""
        })))
        .unwrap();
        assert_eq!(cfg2.bearer_token.as_deref(), Some("tok-alias"));
        assert_eq!(cfg2.basic_auth.as_deref(), Some("reader:"));

        let cfg3 = ElasticsearchEtpConfig::compile(&entry_with_settings(serde_json::json!({
            "host": "127.0.0.1",
            "port": 9200,
            "basic_auth": "dXNlcjpwYXNz"
        })))
        .unwrap();
        assert_eq!(cfg3.basic_auth.as_deref(), Some("dXNlcjpwYXNz"));
        assert_eq!(cfg3.bearer_token, None);
    }
}
