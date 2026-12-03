use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, opt_trimmed_str};
use crate::error::EtpError;
use crate::resp::resolve_resp_endpoint_and_seeds;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValkeyMode {
    #[default]
    Standalone,
    Cluster,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValkeyEtpConfig {
    pub id: String,
    pub mode: ValkeyMode,
    pub host: String,
    pub port: u16,
    pub seed_nodes: Vec<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub db: u16,
    pub key_prefix: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl ValkeyEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::Valkey {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::Valkey.as_str(),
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
                "Valkey ETP '{}' settings must be an object",
                entry.id
            ))
        })?;
        let (host, port, seed_nodes) = resolve_resp_endpoint_and_seeds(entry, obj)?;

        let mode = match obj.get("mode").and_then(|v| v.as_str()) {
            None => ValkeyMode::Standalone,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "standalone" | "" => ValkeyMode::Standalone,
                "cluster" => ValkeyMode::Cluster,
                other => {
                    return Err(EtpError::Config(format!(
                        "Valkey ETP '{}' invalid mode '{other}' (expected 'standalone' or 'cluster')",
                        entry.id
                    )));
                }
            },
        };

        let username = opt_trimmed_str(obj, "username");
        let password = obj
            .get("password")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let db = match obj.get("db") {
            Some(val) => {
                let raw = val.as_u64().ok_or_else(|| {
                    EtpError::Config(format!(
                        "Valkey ETP '{}' setting 'db' must be a non-negative integer",
                        entry.id
                    ))
                })?;
                u16::try_from(raw).map_err(|_| {
                    EtpError::Config(format!(
                        "Valkey ETP '{}' setting 'db' ({raw}) exceeds u16 range",
                        entry.id
                    ))
                })?
            }
            None => 0,
        };

        if mode == ValkeyMode::Cluster && db > 0 {
            return Err(EtpError::Config(format!(
                "Valkey ETP '{}' cannot configure db={db} when mode='cluster' (Cluster supports db 0 only)",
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
            password,
            db,
            key_prefix: opt_trimmed_str(obj, "key_prefix"),
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
