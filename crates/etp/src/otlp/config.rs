//! OTLP ETP configuration parser (`OtlpEtpConfig`, `OtlpProtocol`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Otlp, security: Plain | Tls | Mtls)
//!         │
//!         ├─► protocol: explicit "protocol" ("http"|"http/protobuf"|"json"|"http/json"|"grpc")
//!         ├─► resolve_endpoint() ──► (host, port) [gRPC: 4317/443 | HTTP: 4318/443]
//!         ├─► format_host_header() + read_base_path() ──► host_header, base_path
//!         ├─► extract custom headers Vec<(String, String)>
//!         └─► Ok(OtlpEtpConfig)
//!
//!   Parsed Configuration Layout:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ id | endpoint | host | port | host_header | base_path                      │
//!   │ protocol: OtlpProtocol | headers: Vec<(String, String)> | pool | tls       │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings};
use crate::config::EtpTransportSecurity;
use crate::tls::{CompiledTlsConfig, compile_tls_config};
use crate::error::EtpError;

/// Wire transport/encoding protocol for OTLP telemetry export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtlpProtocol {
    #[default]
    HttpProtobuf,
    HttpJson,
    Grpc,
}

impl OtlpProtocol {
    pub fn parse(raw: &str) -> Result<Self, EtpError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "http" | "http/protobuf" | "http_protobuf" | "http-protobuf" => Ok(Self::HttpProtobuf),
            "json" | "http/json" | "http_json" | "http-json" => Ok(Self::HttpJson),
            "grpc" => Ok(Self::Grpc),
            other => Err(EtpError::Config(format!(
                "Unsupported OTLP protocol '{other}'; expected http, http/protobuf, http/json, json, or grpc"
            ))),
        }
    }
}

/// Tailored configuration for an OpenTelemetry Collector (OTLP) ETP pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtlpEtpConfig {
    pub id: String,
    pub endpoint: String,
    pub http_scheme: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub base_path: String,
    pub protocol: OtlpProtocol,
    pub headers: Vec<(String, String)>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl OtlpEtpConfig {

    /// Validates and precompiles all configuration + TLS/target material for SHM.
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Otlp {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Otlp.as_str(),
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
                "OTLP ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let protocol = match obj.get("protocol").and_then(|v| v.as_str()) {
            Some(p) => OtlpProtocol::parse(p)?,
            None => OtlpProtocol::HttpProtobuf,
        };

        let explicit_port = obj.get("port").is_some();
        let is_tls = entry.is_tls_transport();
        if !explicit_port {
            port = match (protocol, is_tls) {
                (_, true) => 443,
                (OtlpProtocol::Grpc, false) => 4317,
                (OtlpProtocol::HttpProtobuf | OtlpProtocol::HttpJson, false) => 4318,
            };
        }

        let base_path = read_base_path(obj, &entry.id)?;
        let http_scheme = if is_tls { "https" } else { "http" }.to_string();
        let scheme = match (protocol, is_tls) {
            (OtlpProtocol::Grpc, true) => "grpcs",
            (OtlpProtocol::Grpc, false) => "grpc",
            (_, true) => "https",
            (_, false) => "http",
        };
        let endpoint = synthesize_endpoint_uri(scheme, &host, port, &base_path);
        let host_header = format_host_header(&host, port, is_tls);

        let mut headers = Vec::new();
        if let Some(hdr_val) = obj.get("headers") {
            if let Some(map) = hdr_val.as_object() {
                for (k, v) in map {
                    if let Some(vs) = v.as_str() {
                        headers.push((k.clone(), vs.to_string()));
                    }
                }
            } else if let Some(arr) = hdr_val.as_array() {
                for item in arr {
                    if let Some(pair) = item.as_array()
                        && pair.len() == 2
                        && let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str())
                    {
                        headers.push((k.to_string(), v.to_string()));
                    }
                }
            }
        }

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), if protocol == OtlpProtocol::Grpc { &[b"h2"] } else { &[] })?;
        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            http_scheme,
            host,
            port,
            host_header,
            base_path,
            protocol,
            headers,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}


fn local_default_port(is_tls: bool) -> u16 {
    if is_tls { 4317 } else { 4317 }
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

    fn make_otlp_entry(
        security: EtpTransportSecurity,
        settings: serde_json::Value,
    ) -> EtpEntryConfig {
        EtpEntryConfig {
            id: "otlp-test".into(),
            kind: EtpKind::Otlp,
            security,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings,
        }
    }

    #[test]
    fn test_otlp_protocol_variants_scheme_inference_and_ports() {
        let http_proto = OtlpEtpConfig::compile(&make_otlp_entry(
            EtpTransportSecurity::Plain,
            serde_json::json!({
                "host": "otel.internal",
                "protocol": "http"
            }),
        ))
        .unwrap();
        assert_eq!(http_proto.protocol, OtlpProtocol::HttpProtobuf);
        assert_eq!(http_proto.port, 4318);
        assert_eq!(http_proto.endpoint, "http://otel.internal:4318");

        let http_json = OtlpEtpConfig::compile(&make_otlp_entry(
            EtpTransportSecurity::Plain,
            serde_json::json!({
                "host": "otel.internal",
                "port": 4318,
                "base_path": "/custom",
                "protocol": "http/json"
            }),
        ))
        .unwrap();
        assert_eq!(http_json.protocol, OtlpProtocol::HttpJson);
        assert_eq!(http_json.port, 4318);
        assert_eq!(http_json.base_path, "/custom");
        assert_eq!(http_json.endpoint, "http://otel.internal:4318/custom");

        let json_alias = OtlpEtpConfig::compile(&make_otlp_entry(
            EtpTransportSecurity::Tls,
            serde_json::json!({
                "host": "otel.example.com",
                "protocol": "json"
            }),
        ))
        .unwrap();
        assert_eq!(json_alias.protocol, OtlpProtocol::HttpJson);
        assert_eq!(json_alias.port, 443);
        assert!(json_alias.tls.is_some());
        assert_eq!(json_alias.endpoint, "https://otel.example.com:443");

        let grpc_tls = OtlpEtpConfig::compile(&make_otlp_entry(
            EtpTransportSecurity::Tls,
            serde_json::json!({
                "host": "otel-grpc.internal",
                "protocol": "grpc"
            }),
        ))
        .unwrap();
        assert_eq!(grpc_tls.protocol, OtlpProtocol::Grpc);
        assert_eq!(grpc_tls.port, 443);
        assert_eq!(grpc_tls.endpoint, "grpcs://otel-grpc.internal:443");

        let grpc_plain = OtlpEtpConfig::compile(&make_otlp_entry(
            EtpTransportSecurity::Plain,
            serde_json::json!({
                "host": "otel-grpc.internal",
                "protocol": "grpc"
            }),
        ))
        .unwrap();
        assert_eq!(grpc_plain.protocol, OtlpProtocol::Grpc);
        assert_eq!(grpc_plain.port, 4317);
        assert_eq!(grpc_plain.endpoint, "grpc://otel-grpc.internal:4317");
    }
}
