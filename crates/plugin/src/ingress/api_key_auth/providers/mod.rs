//! Unified ETP Dispatcher across all 12 external API key backends (`api_key_auth::providers`).
//!
//! ```text
//!   validate_attached_etp(plugin_id, backend)
//!     └─► Accepts: Redis, Valkey, Dragonfly, AwsElastiCache, GcpMemorystore,
//!                  Upstash, DynamoDb, Postgres, MySql, Vault, AwsSecretsManager, S3
//!
//!   lookup_api_key(backend, params, &sha256_hex64) -> (Option<u64>, ColdOutcome)
//! ```

use std::time::Duration;

use aurora_etp::{EtpInstance, EtpKind};

use super::cache::ColdOutcome;
use crate::error::PluginError;

pub mod aws_elasticache;
pub mod aws_secrets_manager;
pub mod dragonfly;
pub mod dynamodb;
pub mod gcp_memorystore;
pub mod http;
pub mod mysql;
pub mod postgres;
pub mod record;
pub mod redis;
pub mod resp_kv;
pub mod s3;
pub mod upstash;
pub mod valkey;
pub mod vault;

/// Immutable runtime parameters controlling external ETP lookup behavior.
#[derive(Debug, Clone)]
pub struct ApiKeyCallParams {
    pub key_prefix: Box<str>,
    pub table_name: Box<str>,
    pub request_timeout: Duration,
}

/// Verifies at config sync / boot time that the attached [`EtpInstance`] is one of the
/// 12 supported API key storage providers.
pub fn validate_attached_etp(plugin_id: &str, instance: &EtpInstance) -> Result<(), PluginError> {
    match instance.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore
        | EtpKind::Upstash
        | EtpKind::DynamoDb
        | EtpKind::Postgres
        | EtpKind::MySql
        | EtpKind::Vault
        | EtpKind::AwsSecretsManager
        | EtpKind::S3 => Ok(()),
        _ => Err(PluginError::Config(format!(
            "Plugin '{plugin_id}' (api_key_auth) attached unsupported ETP '{}' of kind '{}'",
            instance.id, instance.kind
        ))),
    }
}

/// Dispatches a cold-miss or stale-revalidation key lookup against the attached [`EtpInstance`].
pub async fn lookup_api_key(
    instance: &EtpInstance,
    params: &ApiKeyCallParams,
    key_hex: &[u8; 64],
) -> (Option<u64>, ColdOutcome) {
    let timeout = params.request_timeout;
    match instance.kind {
        EtpKind::Redis => redis::lookup(instance, &params.key_prefix, key_hex, timeout).await,
        EtpKind::Valkey => valkey::lookup(instance, &params.key_prefix, key_hex, timeout).await,
        EtpKind::Dragonfly => {
            dragonfly::lookup(instance, &params.key_prefix, key_hex, timeout).await
        }
        EtpKind::AwsElastiCache => {
            aws_elasticache::lookup(instance, &params.key_prefix, key_hex, timeout).await
        }
        EtpKind::GcpMemorystore => {
            gcp_memorystore::lookup(instance, &params.key_prefix, key_hex, timeout).await
        }
        EtpKind::Upstash => {
            upstash::lookup(instance, &params.key_prefix, key_hex, timeout).await
        }
        EtpKind::DynamoDb => {
            dynamodb::lookup(
                instance,
                &params.key_prefix,
                &params.table_name,
                key_hex,
                timeout,
            )
            .await
        }
        EtpKind::Postgres => {
            postgres::lookup(instance, &params.table_name, key_hex, timeout).await
        }
        EtpKind::MySql => mysql::lookup(instance, &params.table_name, key_hex, timeout).await,
        EtpKind::Vault => vault::lookup(instance, &params.key_prefix, key_hex, timeout).await,
        EtpKind::AwsSecretsManager => {
            aws_secrets_manager::lookup(instance, &params.key_prefix, key_hex, timeout).await
        }
        EtpKind::S3 => s3::lookup(instance, &params.key_prefix, key_hex, timeout).await,
        _ => {
            tracing::error!(
                target: "velda_plugin::api_key_auth",
                "api_key_auth received unsupported ETP kind '{}'",
                instance.kind
            );
            (None, ColdOutcome::Unavailable)
        }
    }
}
