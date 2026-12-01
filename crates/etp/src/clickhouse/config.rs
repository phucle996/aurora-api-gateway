//! ClickHouse ETP configuration parser (`ClickHouseEtpConfig`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::ClickHouse)
//!         │
//!         ├─► resolve_endpoint() ──► (host, port) [default 8123 plain / 8443 tls]
//!         ├─► format_host_header() + extract_endpoint_path() ──► host_header, base_path
//!         ├─► extract database (default "default"), user, password/key
//!         └─► Ok(ClickHouseEtpConfig)
//!
//!   Parsed Configuration Layout:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ id | host | port | host_header | base_path | database | user | password    │
//!   │ pool: EtpPoolSettings | tls: Option<EtpTlsConfig>                          │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings};
use crate::config::EtpTransportSecurity;
use crate::tls::{CompiledTlsConfig, compile_tls_config};
use crate::error::EtpError;

/// Tailored configuration for a ClickHouse HTTP/HTTPS external third-party pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClickHouseEtpConfig {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub base_path: String,
    pub database: String,
    pub user: Option<String>,
    pub password: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl ClickHouseEtpConfig {

    /// Validates and precompiles all configuration + TLS/target material for SHM.
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::ClickHouse {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::ClickHouse.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[
            EtpTransportSecurity::Plain,
            EtpTransportSecurity::Tls,
            EtpTransportSecurity::Mtls,
        ])?;
        let (host, port) = resolve_local_endpoint(entry)?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "ClickHouse ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let is_tls = entry.is_tls_transport();
        let host_header = format_host_header(&host, port, is_tls);
        let base_path = read_base_path(obj, &entry.id)?;

        let database = obj
            .get("database")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string();

        let user = obj
            .get("user")
            .or_else(|| obj.get("username"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let password = obj
            .get("password")
            .or_else(|| obj.get("key"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            host,
            port,
            host_header,
            base_path,
            database,
            user,
            password,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}


fn local_default_port(is_tls: bool) -> u16 {
    if is_tls { 8443 } else { 8123 }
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
