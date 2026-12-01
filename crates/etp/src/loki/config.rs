//! Loki ETP configuration parser (`LokiEtpConfig`, `LokiProtocol`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Loki, security: Plain | Tls | Mtls)
//!         │
//!         ├─► protocol: Http | Grpc (explicit "protocol", default Http)
//!         ├─► resolve_endpoint() ──► (host, port) [HTTP: 3100/443 | gRPC: 9096/443]
//!         ├─► format_host_header() + read_base_path() ──► host_header, base_path
//!         ├─► extract tenant_id (X-Scope-OrgID), bearer_token, basic_auth, custom_headers
//!         └─► Ok(LokiEtpConfig)
//!
//!   Parsed Configuration Layout:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ id | protocol | endpoint | host | port | host_header | base_path           │
//!   │ tenant_id | bearer_token | basic_auth | custom_headers | pool | tls        │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings};
use crate::config::EtpTransportSecurity;
use crate::tls::{CompiledTlsConfig, compile_tls_config};
use crate::error::EtpError;

/// Transport protocol for Grafana Loki log push ETP pools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LokiProtocol {
    #[default]
    Http,
    Grpc,
}

/// Tailored configuration for a Grafana Loki log push endpoint.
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

    /// Validates and precompiles all configuration + TLS/target material for SHM.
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
        let (host, mut port) = resolve_local_endpoint(entry)?;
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

        let explicit_port = obj.get("port").is_some();
        let is_tls = entry.is_tls_transport();
        if protocol == LokiProtocol::Grpc && !explicit_port {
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

        let tenant_id = obj
            .get("tenant_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let bearer_token = obj
            .get("bearer_token")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let basic_auth = obj
            .get("basic_auth")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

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

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), if protocol == LokiProtocol::Grpc { &[b"h2"] } else { &[] })?;
        Ok(Self {
            id: entry.id.clone(),
            protocol,
            endpoint,
            http_scheme,
            host,
            port,
            host_header,
            base_path,
            tenant_id,
            bearer_token,
            basic_auth,
            custom_headers,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}


fn local_default_port(is_tls: bool) -> u16 {
    if is_tls { 443 } else { 3100 }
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
    use crate::config::{EtpPoolSettings, EtpTlsConfig};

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
