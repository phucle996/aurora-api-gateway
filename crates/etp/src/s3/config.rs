use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, resolve_host_port, synthesize_endpoint_uri,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3EtpConfig {
    pub id: String,
    pub endpoint: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub force_path_style: bool,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl S3EtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::S3 {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::S3.as_str(),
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
        let (base_host, port) = resolve_host_port(entry, default_port)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!("S3 ETP '{}' settings must be an object", entry.id))
        })?;

        let scheme = if is_tls { "https" } else { "http" };
        let endpoint = synthesize_endpoint_uri(scheme, &base_host, port, "");
        let region = opt_trimmed_str(obj, "region").unwrap_or_else(|| "us-east-1".to_string());
        let bucket = obj
            .get("bucket")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let access_key_id = obj
            .get("access_key_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let secret_access_key = obj
            .get("secret_access_key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let session_token = opt_trimmed_str(obj, "session_token");

        let force_path_style = if let Some(v) = obj.get("force_path_style").filter(|v| !v.is_null())
        {
            v.as_bool().ok_or_else(|| {
                EtpError::Config(format!(
                    "S3 ETP '{}' 'force_path_style' must be a boolean",
                    entry.id
                ))
            })?
        } else if let Some(v) = obj.get("addressing_style").filter(|v| !v.is_null()) {
            match v.as_str().map(str::trim) {
                Some(s) if s.eq_ignore_ascii_case("path") => true,
                Some(s) if s.eq_ignore_ascii_case("virtual_hosted") => false,
                _ => {
                    return Err(EtpError::Config(format!(
                        "S3 ETP '{}' 'addressing_style' must be 'path' or 'virtual_hosted'",
                        entry.id
                    )));
                }
            }
        } else {
            false
        };

        let host = if !force_path_style
            && !bucket.is_empty()
            && !base_host.starts_with(&format!("{bucket}."))
        {
            format!("{bucket}.{base_host}")
        } else {
            base_host
        };
        let host_header = format_host_header(&host, port, is_tls);

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            host,
            port,
            host_header,
            region,
            bucket,
            access_key_id,
            secret_access_key,
            session_token,
            force_path_style,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_s3_entry(
        security: EtpTransportSecurity,
        settings: serde_json::Value,
    ) -> EtpEntryConfig {
        EtpEntryConfig {
            id: "s3-test".into(),
            kind: EtpKind::S3,
            security,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings,
        }
    }

    #[test]
    fn test_s3_virtual_hosted_and_path_style_and_session_token() {
        let vh = S3EtpConfig::compile(&make_s3_entry(
            EtpTransportSecurity::Tls,
            serde_json::json!({
                "host": "s3.us-west-2.amazonaws.com",
                "bucket": "velda-prod",
                "region": "us-west-2",
                "access_key_id": "AKIA_VH",
                "secret_access_key": "SECRET_VH",
                "session_token": "STS_TOK_123",
                "addressing_style": "virtual_hosted"
            }),
        ))
        .unwrap();
        assert!(!vh.force_path_style);
        assert_eq!(vh.host, "velda-prod.s3.us-west-2.amazonaws.com");
        assert_eq!(vh.host_header, "velda-prod.s3.us-west-2.amazonaws.com");
        assert_eq!(vh.port, 443);
        assert!(vh.tls.is_some());
        assert_eq!(vh.access_key_id, "AKIA_VH");
        assert_eq!(vh.secret_access_key, "SECRET_VH");
        assert_eq!(vh.session_token.as_deref(), Some("STS_TOK_123"));

        let already_prefixed = S3EtpConfig::compile(&make_s3_entry(
            EtpTransportSecurity::Tls,
            serde_json::json!({
                "host": "velda-prod.s3.us-west-2.amazonaws.com",
                "bucket": "velda-prod"
            }),
        ))
        .unwrap();
        assert_eq!(
            already_prefixed.host,
            "velda-prod.s3.us-west-2.amazonaws.com"
        );

        let path_bool = S3EtpConfig::compile(&make_s3_entry(
            EtpTransportSecurity::Plain,
            serde_json::json!({
                "host": "127.0.0.1",
                "port": 9000,
                "bucket": "velda-local",
                "force_path_style": true,
                "session_token": "   "
            }),
        ))
        .unwrap();
        assert!(path_bool.force_path_style);
        assert_eq!(path_bool.host, "127.0.0.1");
        assert_eq!(path_bool.host_header, "127.0.0.1:9000");
        assert_eq!(path_bool.session_token, None);

        let path_str = S3EtpConfig::compile(&make_s3_entry(
            EtpTransportSecurity::Plain,
            serde_json::json!({
                "host": "127.0.0.1",
                "port": 9000,
                "bucket": "velda-local",
                "addressing_style": "path"
            }),
        ))
        .unwrap();
        assert!(path_str.force_path_style);
        assert_eq!(path_str.host, "127.0.0.1");

        assert!(
            S3EtpConfig::compile(&make_s3_entry(
                EtpTransportSecurity::Plain,
                serde_json::json!({
                    "host": "127.0.0.1",
                    "port": 9000,
                    "addressing_style": "unknown"
                }),
            ))
            .is_err()
        );
    }
}
