use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, opt_trimmed_str};
use crate::error::EtpError;
use crate::resp::resolve_resp_endpoint_and_seeds;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

pub const DEFAULT_GCP_OAUTH_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_GCP_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GcpMemorystoreMode {
    #[default]
    Standalone,
    Cluster,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GcpIamAuthSource {
    MetadataEndpoint { endpoint: String },
    ServiceAccount {
        client_email: String,
        private_key_pem: String,
        token_uri: String,
    },
}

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
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "GcpMemorystore ETP '{}' settings must be an object",
                entry.id
            ))
        })?;
        let (host, port, seed_nodes) = resolve_resp_endpoint_and_seeds(entry, obj)?;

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

        let username = opt_trimmed_str(obj, "username").unwrap_or_else(|| "default".to_string());
        let auth_source = if let Some(endpoint) = opt_trimmed_str(obj, "iam_token_endpoint") {
            GcpIamAuthSource::MetadataEndpoint { endpoint }
        } else if let (Some(client_email), Some(private_key_pem)) = (
            opt_trimmed_str(obj, "client_email"),
            opt_trimmed_str(obj, "private_key_pem"),
        ) {
            let token_uri = opt_trimmed_str(obj, "token_uri")
                .unwrap_or_else(|| DEFAULT_GCP_OAUTH_TOKEN_URI.to_string());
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
            key_prefix: opt_trimmed_str(obj, "key_prefix"),
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
