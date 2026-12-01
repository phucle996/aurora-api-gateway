//! S3 ETP configuration parser (`S3EtpConfig`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::S3)
//!         │
//!         ├─► resolve_endpoint() ──► (base_host, port) [default 80 plain / 443 tls]
//!         ├─► parse force_path_style | addressing_style ("path" | "virtual_hosted")
//!         ├─► if !force_path_style && !bucket.is_empty(): host = {bucket}.{base_host}
//!         ├─► format_host_header(&host, port, is_tls) ──► host_header
//!         ├─► extract region (default "us-east-1"), bucket, keys, session_token
//!         └─► Ok(S3EtpConfig)
//!
//!   Parsed Configuration Layout:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ id | endpoint | host | port | host_header | region | bucket                │
//!   │ access_key_id | secret_access_key | session_token | force_path_style | tls │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings};
use crate::config::EtpTransportSecurity;
use crate::tls::{CompiledTlsConfig, compile_tls_config};
use crate::error::EtpError;

/// Tailored configuration for an S3-compatible object storage ETP pool.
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

    /// Validates and precompiles all configuration + TLS/target material for SHM.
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
        let (base_host, port) = resolve_local_endpoint(entry)?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!("S3 ETP '{}' settings must be an object", entry.id))
        })?;

        let is_tls = entry.is_tls_transport();
        let scheme = if is_tls { "https" } else { "http" };
        let raw_endpoint = synthesize_endpoint_uri(scheme, &base_host, port, "");

        let region = obj
            .get("region")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("us-east-1")
            .to_string();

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

        let session_token = obj
            .get("session_token")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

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
            endpoint: raw_endpoint,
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


fn local_default_port(is_tls: bool) -> u16 {
    if is_tls { 443 } else { 80 }
}

fn local_parse_host_only(raw: &str, id: &str) -> Result<String, EtpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EtpError::Config(format!("ETP '{id}' host cannot be empty")));
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(EtpError::Config(format!(
            "ETP '{id}' host '{trimmed}' must be a bare hostname or IP without scheme, path, or credentials"
        )));
    }
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some(inner) = after_open.strip_suffix(']') else {
            return Err(EtpError::Config(format!(
                "ETP '{id}' host '{trimmed}' must not embed ':port' (use 'port' field instead)"
            )));
        };
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(EtpError::Config(format!(
                "ETP '{id}' host '{trimmed}' has invalid bracketed IPv6 address"
            )));
        }
        return Ok(inner.to_string());
    }
    if trimmed.contains(':') && trimmed.parse::<std::net::Ipv6Addr>().is_err() {
        return Err(EtpError::Config(format!(
            "ETP '{id}' host '{trimmed}' must not embed ':port' (use 'port' field instead)"
        )));
    }
    Ok(trimmed.to_string())
}

fn parse_nonzero_port(port_str: &str, id: &str, raw: &str) -> Result<u16, EtpError> {
    let port: u16 = port_str.parse().map_err(|_| {
        EtpError::Config(format!(
            "ETP '{id}' target '{raw}' has invalid port '{port_str}'"
        ))
    })?;
    if port == 0 {
        return Err(EtpError::Config(format!(
            "ETP '{id}' target '{raw}' port must be greater than 0"
        )));
    }
    Ok(port)
}

#[allow(dead_code)]
fn parse_host_port_target(
    raw: &str,
    _kind: EtpKind,
    is_tls: bool,
    id: &str,
) -> Result<(String, u16), EtpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EtpError::Config(format!("ETP '{id}' node target cannot be empty")));
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(EtpError::Config(format!(
            "ETP '{id}' target '{trimmed}' must be 'host' or 'host:port' without URL schemes or paths"
        )));
    }
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let (addr, rest) = after_open.split_once(']').ok_or_else(|| {
            EtpError::Config(format!("ETP '{id}' target '{trimmed}' has unclosed '['"))
        })?;
        if addr.is_empty() || addr.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(EtpError::Config(format!(
                "ETP '{id}' target '{trimmed}' has invalid IPv6 host"
            )));
        }
        let port = if rest.is_empty() {
            local_default_port(is_tls)
        } else if let Some(port_str) = rest.strip_prefix(':') {
            parse_nonzero_port(port_str, id, trimmed)?
        } else {
            return Err(EtpError::Config(format!(
                "ETP '{id}' target '{trimmed}' has invalid authority suffix '{rest}'"
            )));
        };
        return Ok((addr.to_string(), port));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && !host.contains(':')
    {
        if host.is_empty() {
            return Err(EtpError::Config(format!(
                "ETP '{id}' target '{trimmed}' has empty host"
            )));
        }
        let port = parse_nonzero_port(port_str, id, trimmed)?;
        return Ok((host.to_string(), port));
    }
    Ok((trimmed.to_string(), local_default_port(is_tls)))
}

fn resolve_local_endpoint(entry: &EtpEntryConfig) -> Result<(String, u16), EtpError> {
    let obj = entry.settings.as_object().ok_or_else(|| {
        EtpError::Config(format!("ETP '{}' settings must be a JSON object", entry.id))
    })?;
    let is_tls = entry.is_tls_transport();
    if let Some(host_val) = obj.get("host") {
        let raw_host = host_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "ETP '{}' setting 'host' must be a non-empty string",
                    entry.id
                ))
            })?;
        let host = local_parse_host_only(raw_host, &entry.id)?;
        let port = if let Some(port_val) = obj.get("port") {
            let p = port_val.as_u64().ok_or_else(|| {
                EtpError::Config(format!("ETP '{}' setting 'port' must be an integer", entry.id))
            })?;
            let port = u16::try_from(p).map_err(|_| {
                EtpError::Config(format!(
                    "ETP '{}' port {p} is outside valid u16 range",
                    entry.id
                ))
            })?;
            if port == 0 {
                return Err(EtpError::Config(format!(
                    "ETP '{}' port must be greater than 0",
                    entry.id
                )));
            }
            port
        } else {
            local_default_port(is_tls)
        };
        return Ok((host, port));
    }
    
    Err(EtpError::Config(format!(
        "ETP '{}' settings missing host/port target specification",
        entry.id
    )))
}

#[allow(dead_code)]
fn normalize_base_path(raw: &str, id: &str) -> Result<String, EtpError> {
    let trimmed = raw.trim();
    if trimmed.contains("://") || trimmed.contains('?') || trimmed.contains('#') {
        return Err(EtpError::Config(format!(
            "ETP '{id}' base_path '{trimmed}' must be a path prefix, not a URL or query"
        )));
    }
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() {
        Ok(String::new())
    } else if trimmed.starts_with('/') {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("/{trimmed}"))
    }
}

#[allow(dead_code)]
fn read_base_path(
    obj: &serde_json::Map<String, serde_json::Value>,
    id: &str,
) -> Result<String, EtpError> {
    match obj.get("base_path").and_then(|v| v.as_str()) {
        Some(raw) => normalize_base_path(raw, id),
        None => Ok(String::new()),
    }
}

#[allow(dead_code)]
fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[allow(dead_code)]
fn synthesize_endpoint_uri(scheme: &str, host: &str, port: u16, base_path: &str) -> String {
    format!("{scheme}://{}{base_path}", format_host_port(host, port))
}

#[allow(dead_code)]
fn format_host_header(host: &str, port: u16, is_tls: bool) -> String {
    let is_default = (is_tls && port == 443) || (!is_tls && port == 80);
    if is_default {
        host.to_string()
    } else if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EtpPoolSettings;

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

        // Does not double-prefix bucket when host already starts with "{bucket}."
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
