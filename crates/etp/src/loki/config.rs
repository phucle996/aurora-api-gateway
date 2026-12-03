use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, read_base_path, resolve_host_port, synthesize_endpoint_uri,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LokiProtocol {
    #[default]
    Http,
    Grpc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LokiEtpConfig {
    pub id: String,
    pub protocol: LokiProtocol,
    pub endpoint: String,
    pub http_scheme: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub base_path: String,
    pub tenant_id: Option<String>,
    pub bearer_token: Option<String>,
    pub basic_auth: Option<String>,
    pub custom_headers: Vec<(String, String)>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl LokiEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Loki {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Loki.as_str(),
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
        let default_port = if is_tls { 443 } else { 3100 };
        let (host, mut port) = resolve_host_port(entry, default_port)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "Loki ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let protocol = match obj.get("protocol").and_then(|v| v.as_str()) {
            Some(p) => match p.trim().to_ascii_lowercase().as_str() {
                "http" => LokiProtocol::Http,
                "grpc" => LokiProtocol::Grpc,
                other => {
                    return Err(EtpError::Config(format!(
                        "Loki ETP '{}' unsupported protocol '{other}'; expected 'http' or 'grpc'",
                        entry.id
                    )));
                }
            },
            None => LokiProtocol::Http,
        };

        if protocol == LokiProtocol::Grpc && obj.get("port").is_none() {
            port = if is_tls { 443 } else { 9096 };
        }

        let base_path = read_base_path(obj, &entry.id)?;
        let http_scheme = if is_tls { "https" } else { "http" }.to_string();
        let scheme = match (protocol, is_tls) {
            (LokiProtocol::Grpc, true) => "grpcs",
            (LokiProtocol::Grpc, false) => "grpc",
            (LokiProtocol::Http, true) => "https",
            (LokiProtocol::Http, false) => "http",
        };
        let endpoint = synthesize_endpoint_uri(scheme, &host, port, &base_path);
        let host_header = format_host_header(&host, port, is_tls);

        let mut custom_headers = Vec::new();
        if let Some(hdr_val) = obj.get("headers") {
            let map = hdr_val.as_object().ok_or_else(|| {
                EtpError::Config(format!(
                    "Loki ETP '{}' setting 'headers' must be a JSON object",
                    entry.id
                ))
            })?;
            for (k, v) in map {
                let name = k.trim();
                let val = v.as_str().map(str::trim).ok_or_else(|| {
                    EtpError::Config(format!(
                        "Loki ETP '{}' header '{k}' value must be a string",
                        entry.id
                    ))
                })?;
                if name.is_empty() || name.contains([':', '\r', '\n']) || val.contains(['\r', '\n'])
                {
                    return Err(EtpError::Config(format!(
                        "Loki ETP '{}' has invalid custom header '{k}'",
                        entry.id
                    )));
                }
                custom_headers.push((name.to_string(), val.to_string()));
            }
        }

        let alpn: &[&[u8]] = if protocol == LokiProtocol::Grpc {
            &[b"h2"]
        } else {
            &[]
        };
        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), alpn)?;
        Ok(Self {
            id: entry.id.clone(),
            protocol,
            endpoint,
            http_scheme,
            host,
            port,
            host_header,
            base_path,
            tenant_id: opt_trimmed_str(obj, "tenant_id"),
            bearer_token: opt_trimmed_str(obj, "bearer_token"),
            basic_auth: opt_trimmed_str(obj, "basic_auth"),
            custom_headers,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EtpTlsConfig;

    fn loki_entry(
        security: EtpTransportSecurity,
        settings: serde_json::Value,
        tls: Option<EtpTlsConfig>,
    ) -> EtpEntryConfig {
        EtpEntryConfig {
            id: "loki-cfg-test".into(),
            kind: EtpKind::Loki,
            security,
            pool: EtpPoolSettings::default(),
            tls,
            settings,
        }
    }

    #[test]
    fn test_loki_protocol_and_default_ports_and_headers() {
        let http_cfg = LokiEtpConfig::compile(&loki_entry(
            EtpTransportSecurity::Plain,
            serde_json::json!({
                "host": "loki.local",
                "headers": { "X-Custom": "abc" }
            }),
            None,
        ))
        .unwrap();
        assert_eq!(http_cfg.protocol, LokiProtocol::Http);
        assert_eq!(http_cfg.port, 3100);
        assert_eq!(
            http_cfg.custom_headers,
            vec![("X-Custom".to_string(), "abc".to_string())]
        );

        let grpc_plain = LokiEtpConfig::compile(&loki_entry(
            EtpTransportSecurity::Plain,
            serde_json::json!({ "host": "loki.local", "protocol": "grpc" }),
            None,
        ))
        .unwrap();
        assert_eq!(grpc_plain.protocol, LokiProtocol::Grpc);
        assert_eq!(grpc_plain.port, 9096);
        assert_eq!(grpc_plain.endpoint, "grpc://loki.local:9096");

        let grpcs_tls = LokiEtpConfig::compile(&loki_entry(
            EtpTransportSecurity::Tls,
            serde_json::json!({ "host": "loki.local", "protocol": "grpc" }),
            None,
        ))
        .unwrap();
        assert_eq!(grpcs_tls.protocol, LokiProtocol::Grpc);
        assert_eq!(grpcs_tls.port, 443);
        assert!(grpcs_tls.tls.is_some());
        assert_eq!(grpcs_tls.endpoint, "grpcs://loki.local:443");

        let host_grpc = LokiEtpConfig::compile(&loki_entry(
            EtpTransportSecurity::Tls,
            serde_json::json!({ "host": "loki.local", "protocol": "grpc" }),
            Some(EtpTlsConfig {
                insecure_skip_verify: true,
                ..Default::default()
            }),
        ))
        .unwrap();
        assert_eq!(host_grpc.protocol, LokiProtocol::Grpc);
        assert_eq!(host_grpc.port, 443);
        assert_eq!(host_grpc.endpoint, "grpcs://loki.local:443");
    }
}
