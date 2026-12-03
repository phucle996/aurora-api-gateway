use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, resolve_host_port, synthesize_endpoint_uri,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

fn default_approle_mount() -> String {
    "approle".to_string()
}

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

        let (host, port) = resolve_host_port(entry, 8200)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "Vault ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let is_tls = entry.is_tls_transport();
        let scheme = if is_tls { "https" } else { "http" };
        let endpoint = synthesize_endpoint_uri(scheme, &host, port, "");
        let host_header = format_host_header(&host, port, is_tls);
        let auth = parse_vault_auth(obj, &entry.id)?;
        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;

        Ok(Self {
            id: entry.id.clone(),
            endpoint,
            host,
            port,
            host_header,
            namespace: opt_trimmed_str(obj, "namespace"),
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
        let mount = opt_trimmed_str(obj, "auth_mount").unwrap_or_else(|| "approle".to_string());
        if role_id.trim().is_empty() || secret_id.trim().is_empty() {
            return Err(EtpError::Config(format!(
                "Vault ETP '{id}' role_id and secret_id cannot be empty"
            )));
        }
        return Ok(VaultAuthConfig::AppRole {
            role_id: role_id.trim().to_string(),
            secret_id: secret_id.trim().to_string(),
            auth_mount: mount,
        });
    }

    Ok(VaultAuthConfig::None)
}
