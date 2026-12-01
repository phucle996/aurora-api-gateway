//! GCP Memorystore (`aurora-etp::gcp_memorystore`) IAM-authenticated ETP configuration parser.
//! Static passwords are rejected cleanly (`use 'redis' or 'valkey' for static auth`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::GcpMemorystore)
//!         ├──► Reject non-empty settings.password
//!         ├──► mode: "standalone" (default) | "cluster" (rejects db > 0)
//!         └──► AuthSource:
//!                ├─ MetadataEndpoint { url }         (iam_token_endpoint GET)
//!                └─ ServiceAccount { client_email, private_key_pem, token_uri }
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings};
use crate::config::EtpTransportSecurity;
use crate::tls::{CompiledTlsConfig, compile_tls_config};
use crate::error::EtpError;
use crate::gcp_memorystore::slots::format_host_port;

pub const DEFAULT_GCP_OAUTH_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_GCP_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

/// Explicit GCP Memorystore topology branch selected by `settings.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GcpMemorystoreMode {
    #[default]
    Standalone,
    Cluster,
}

/// IAM OAuth2 token acquisition mechanism for GCP Memorystore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GcpIamAuthSource {
    /// Fetches short-lived OAuth2 access tokens from GCE metadata or local IAM proxy.
    MetadataEndpoint { endpoint: String },
    /// Mints an RS256 JWT assertion locally and exchanges it at Google OAuth2 `token_uri`.
    ServiceAccount {
        client_email: String,
        private_key_pem: String,
        token_uri: String,
    },
}

/// Validated GCP Memorystore ETP configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcpMemorystoreEtpConfig {
    pub id: String,
    pub mode: GcpMemorystoreMode,
    pub host: String,
    pub port: u16,
    pub seed_nodes: Vec<String>,
    pub username: String,
    pub auth_source: GcpIamAuthSource,
    pub db: u16,
    pub key_prefix: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl GcpMemorystoreEtpConfig {

    /// Validates and precompiles all configuration + TLS/target material for SHM.
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::GcpMemorystore {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::GcpMemorystore.as_str(),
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
        let is_tls = entry.is_tls_transport();
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "GcpMemorystore ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        if obj
            .get("password")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(EtpError::Config(format!(
                "GcpMemorystore ETP '{}' enforces GCP IAM Auth only; static 'password' is rejected (use 'redis' or 'valkey' for static auth)",
                entry.id
            )));
        }

        let mode = match obj.get("mode").and_then(|v| v.as_str()) {
            None => GcpMemorystoreMode::Standalone,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "standalone" | "" => GcpMemorystoreMode::Standalone,
                "cluster" => GcpMemorystoreMode::Cluster,
                other => {
                    return Err(EtpError::Config(format!(
                        "GcpMemorystore ETP '{}' invalid mode '{other}' (expected 'standalone' or 'cluster')",
                        entry.id
                    )));
                }
            },
        };

        let mut seed_nodes = Vec::new();
        if let Some(arr) = obj.get("seed_nodes").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let (sh, sp) =
                        parse_host_port_target(s, EtpKind::GcpMemorystore, is_tls, &entry.id)?;
                    seed_nodes.push(format_host_port(&sh, sp));
                }
            }
        }
        if seed_nodes.is_empty() {
            seed_nodes.push(format_host_port(&host, port));
        }

        let username = obj
            .get("username")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string();

        let non_empty = |k: &str| -> Option<String> {
            obj.get(k)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        };

        let auth_source = if let Some(endpoint) = non_empty("iam_token_endpoint") {
            GcpIamAuthSource::MetadataEndpoint { endpoint }
        } else if let (Some(client_email), Some(private_key_pem)) =
            (non_empty("client_email"), non_empty("private_key_pem"))
        {
            let token_uri =
                non_empty("token_uri").unwrap_or_else(|| DEFAULT_GCP_OAUTH_TOKEN_URI.to_string());
            GcpIamAuthSource::ServiceAccount {
                client_email,
                private_key_pem,
                token_uri,
            }
        } else {
            return Err(EtpError::Config(format!(
                "GcpMemorystore ETP '{}' requires GCP IAM credentials ('iam_token_endpoint' or 'client_email' + 'private_key_pem')",
                entry.id
            )));
        };

        let db = match obj.get("db") {
            Some(val) => {
                let raw = val.as_u64().ok_or_else(|| {
                    EtpError::Config(format!(
                        "GcpMemorystore ETP '{}' setting 'db' must be a non-negative integer",
                        entry.id
                    ))
                })?;
                u16::try_from(raw).map_err(|_| {
                    EtpError::Config(format!(
                        "GcpMemorystore ETP '{}' setting 'db' ({raw}) exceeds u16 range",
                        entry.id
                    ))
                })?
            }
            None => 0,
        };
        if mode == GcpMemorystoreMode::Cluster && db > 0 {
            return Err(EtpError::Config(format!(
                "GcpMemorystore ETP '{}' cannot configure db={db} when mode='cluster' (Cluster supports db 0 only)",
                entry.id
            )));
        }

        let key_prefix = non_empty("key_prefix");

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            mode,
            host,
            port,
            seed_nodes,
            username,
            auth_source,
            db,
            key_prefix,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}


fn local_default_port(is_tls: bool) -> u16 {
    if is_tls { 6380 } else { 6379 }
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
    if let Some(val) = obj.get("seed_nodes") {
        let arr = val.as_array().ok_or_else(|| {
            EtpError::Config(format!("ETP '{}' setting 'seed_nodes' must be a JSON array", entry.id))
        })?;
        let first = arr
            .first()
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "ETP '{}' setting 'seed_nodes' must contain at least one non-empty host[:port] string",
                    entry.id
                ))
            })?;
        return parse_host_port_target(first, entry.kind, is_tls, &entry.id);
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
fn synthesize_endpoint_uri(scheme: &str, host: &str, port: u16, base_path: &str) -> String {
    format!("{scheme}://{}{base_path}", super::slots::format_host_port(host, port))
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
