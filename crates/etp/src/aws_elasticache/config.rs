use serde::{Deserialize, Serialize};

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, opt_trimmed_str};
use crate::error::EtpError;
use crate::resp::resolve_resp_endpoint_and_seeds;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsElastiCacheMode {
    #[default]
    Standalone,
    Cluster,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsElastiCacheEtpConfig {
    pub id: String,
    pub mode: AwsElastiCacheMode,
    pub host: String,
    pub port: u16,
    pub seed_nodes: Vec<String>,
    pub region: String,
    pub replication_group_id: String,
    pub username: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub db: u16,
    pub key_prefix: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl AwsElastiCacheEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::AwsElastiCache {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::AwsElastiCache.as_str(),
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
                "AwsElastiCache ETP '{}' settings must be an object",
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
                "AwsElastiCache ETP '{}' enforces AWS IAM Auth only; static 'password' is rejected (use 'redis' or 'valkey' for static auth)",
                entry.id
            )));
        }

        let mode = match obj.get("mode").and_then(|v| v.as_str()) {
            None => AwsElastiCacheMode::Standalone,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "standalone" | "" => AwsElastiCacheMode::Standalone,
                "cluster" => AwsElastiCacheMode::Cluster,
                other => {
                    return Err(EtpError::Config(format!(
                        "AwsElastiCache ETP '{}' invalid mode '{other}'",
                        entry.id
                    )));
                }
            },
        };

        let req_str = |k: &str| -> Result<String, EtpError> {
            opt_trimmed_str(obj, k).ok_or_else(|| {
                EtpError::Config(format!(
                    "AwsElastiCache ETP '{}' requires AWS IAM setting '{k}'",
                    entry.id
                ))
            })
        };

        let region = req_str("region")?;
        let username = req_str("username")?;
        let access_key_id = req_str("access_key_id")?;
        let secret_access_key = req_str("secret_access_key")?;
        let replication_group_id = opt_trimmed_str(obj, "replication_group_id")
            .or_else(|| opt_trimmed_str(obj, "serverless_cache_name"))
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "AwsElastiCache ETP '{}' requires 'replication_group_id' or 'serverless_cache_name'",
                    entry.id
                ))
            })?;

        let db = match obj.get("db") {
            Some(val) => {
                let raw = val.as_u64().ok_or_else(|| {
                    EtpError::Config(format!(
                        "AwsElastiCache ETP '{}' setting 'db' must be an integer",
                        entry.id
                    ))
                })?;
                u16::try_from(raw).map_err(|_| {
                    EtpError::Config(format!(
                        "AwsElastiCache ETP '{}' setting 'db' exceeds u16 range",
                        entry.id
                    ))
                })?
            }
            None => 0,
        };
        if mode == AwsElastiCacheMode::Cluster && db > 0 {
            return Err(EtpError::Config(format!(
                "AwsElastiCache ETP '{}' cannot set db={db} when mode='cluster'",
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
            region,
            replication_group_id,
            username,
            access_key_id,
            secret_access_key,
            session_token: opt_trimmed_str(obj, "session_token"),
            db,
            key_prefix: opt_trimmed_str(obj, "key_prefix"),
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}
