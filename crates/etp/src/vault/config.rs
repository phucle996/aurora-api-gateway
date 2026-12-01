//! HashiCorp Vault / OpenBao ETP configuration parser (`VaultEtpConfig`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Vault)
//!         ├──► endpoint / host / port / host_header
//!         ├──► namespace (X-Vault-Namespace)
//!         └──► auth: None | Token | AppRole { role_id, secret_id, auth_mount }
//! ```

use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};
use crate::tls::{CompiledTlsConfig, compile_tls_config};
use crate::error::EtpError;

fn default_approle_mount() -> String {
    "approle".to_string()
}

/// Connection-layer authentication configuration for Vault / OpenBao.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VaultAuthConfig {
    #[default]
    None,
    Token {
        token: String,
    },
    AppRole {
        role_id: String,
        secret_id: String,
        auth_mount: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RawVaultAuthJson {
    None,
    Token {
        token: String,
    },
    AppRole {
        role_id: String,
        secret_id: String,
        #[serde(default = "default_approle_mount")]
        auth_mount: String,
    },
}

/// Tailored connection configuration for a HashiCorp Vault / OpenBao cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultEtpConfig {
    pub id: String,
    pub endpoint: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub namespace: Option<String>,
    pub auth: VaultAuthConfig,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl VaultEtpConfig {

    /// Validates and precompiles all configuration + TLS/target material for SHM.
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Vault {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Vault.as_str(),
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
                "Vault ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let is_tls = entry.is_tls_transport();
        let scheme = if is_tls { "https" } else { "http" };
        let raw_endpoint = synthesize_endpoint_uri(scheme, &host, port, "");
        let host_header = format_host_header(&host, port, is_tls);

        let namespace = obj
            .get("namespace")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let auth = parse_vault_auth(obj, &entry.id)?;

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            endpoint: raw_endpoint,
            host,
            port,
            host_header,
            namespace,
            auth,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}

fn parse_vault_auth(
    obj: &serde_json::Map<String, serde_json::Value>,
    id: &str,
) -> Result<VaultAuthConfig, EtpError> {
    if let Some(auth_val) = obj.get("auth") {
        let raw_auth: RawVaultAuthJson = serde_json::from_value(auth_val.clone())
            .map_err(|e| EtpError::Config(format!("Vault ETP '{id}' invalid auth: {e}")))?;
        let auth = match raw_auth {
            RawVaultAuthJson::None => VaultAuthConfig::None,
            RawVaultAuthJson::Token { token } => VaultAuthConfig::Token { token },
            RawVaultAuthJson::AppRole {
                role_id,
                secret_id,
                auth_mount,
            } => VaultAuthConfig::AppRole {
                role_id,
                secret_id,
                auth_mount,
            },
        };
        match &auth {
            VaultAuthConfig::Token { token } if token.trim().is_empty() => {
                return Err(EtpError::Config(format!(
                    "Vault ETP '{id}' auth token cannot be empty"
                )));
            }
            VaultAuthConfig::AppRole {
                role_id,
                secret_id,
                auth_mount,
            } if role_id.trim().is_empty()
                || secret_id.trim().is_empty()
                || auth_mount.trim().is_empty() =>
            {
                return Err(EtpError::Config(format!(
                    "Vault ETP '{id}' AppRole auth requires non-empty role_id, secret_id, auth_mount"
                )));
            }
            _ => {}
        }
        return Ok(auth);
    }

    if let Some(tok) = obj.get("token").and_then(|v| v.as_str()) {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            return Err(EtpError::Config(format!(
                "Vault ETP '{id}' 'token' cannot be empty"
            )));
        }
        return Ok(VaultAuthConfig::Token {
            token: trimmed.to_string(),
        });
    }

    if let (Some(role_id), Some(secret_id)) = (
        obj.get("role_id").and_then(|v| v.as_str()),
        obj.get("secret_id").and_then(|v| v.as_str()),
    ) {
        let mount = obj
            .get("auth_mount")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("approle");
        if role_id.trim().is_empty() || secret_id.trim().is_empty() {
            return Err(EtpError::Config(format!(
                "Vault ETP '{id}' role_id and secret_id cannot be empty"
            )));
        }
        return Ok(VaultAuthConfig::AppRole {
            role_id: role_id.trim().to_string(),
            secret_id: secret_id.trim().to_string(),
            auth_mount: mount.to_string(),
        });
    }

    Ok(VaultAuthConfig::None)
}

fn local_default_port(is_tls: bool) -> u16 {
    if is_tls { 8200 } else { 8200 }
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

#[allow(dead_code)]
fn read_base_path(
    obj: &serde_json::Map<String, serde_json::Value>,
    id: &str,
) -> Result<String, EtpError> {
    match obj.get("base_path").and_then(|v| v.as_str()) {
        Some(raw) => {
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
        None => Ok(String::new()),
    }
}
