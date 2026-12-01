//! Pure provider dispatcher for `api_metering` distributed SoT ETPs.
//!
//! ```text
//!   EtpInstance.kind ──► providers::<kind>::sync::run_shadow_sync
//!         ├─► Redis          ──► providers::redis::sync::run_shadow_sync
//!         ├─► Valkey         ──► providers::valkey::sync::run_shadow_sync
//!         ├─► Dragonfly      ──► providers::dragonfly::sync::run_shadow_sync
//!         ├─► AwsElastiCache ──► providers::aws_elasticache::sync::run_shadow_sync
//!         ├─► GcpMemorystore ──► providers::gcp_memorystore::sync::run_shadow_sync
//!         ├─► Upstash        ──► providers::upstash::sync::run_shadow_sync
//!         ├─► Postgres       ──► providers::postgres::sync::run_shadow_sync
//!         ├─► MySql          ──► providers::mysql::sync::run_shadow_sync
//!         └─► DynamoDb       ──► providers::dynamodb::sync::run_shadow_sync
//! ```

pub mod aws_elasticache;
pub mod dragonfly;
pub mod dynamodb;
pub mod gcp_memorystore;
pub mod mysql;
pub mod postgres;
pub mod redis;
pub mod upstash;
pub mod valkey;

use std::sync::Arc;

use aurora_etp::{EtpInstance, EtpKind};
use tokio::sync::watch;

use crate::error::PluginError;
use crate::ingress::api_metering::algorithm::ShardedMeteringState;

/// Validates that the supplied [`EtpInstance`] is one of the 9 supported atomic/durable SoT
/// backends for `api_metering`.
pub fn validate_etp_instance(
    plugin_id: &str,
    etp_id: Option<&str>,
    instance: &EtpInstance,
) -> Result<(), PluginError> {
    match instance.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore
        | EtpKind::Upstash
        | EtpKind::Postgres
        | EtpKind::MySql
        | EtpKind::DynamoDb => Ok(()),
        _ => Err(PluginError::Config(format!(
            "Plugin '{}' (api_metering) requires a supported SoT ETP (redis, valkey, dragonfly, aws_elasticache, gcp_memorystore, upstash, postgres, mysql, dynamodb) for etp_id '{}', got '{}'",
            plugin_id,
            etp_id.unwrap_or(""),
            instance.kind
        ))),
    }
}

/// Dispatches the Shadow Worker delta reconciliation loop to the resolved provider module.
pub async fn run_sync_loop(
    etp: Arc<EtpInstance>,
    state: Arc<ShardedMeteringState>,
    sync_interval_ms: u64,
    key_prefix: String,
    initial_balance: i64,
    shutdown: watch::Receiver<bool>,
) -> Result<(), PluginError> {
    match etp.kind {
        EtpKind::Redis => {
            redis::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::Valkey => {
            valkey::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::Dragonfly => {
            dragonfly::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::AwsElastiCache => {
            aws_elasticache::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::GcpMemorystore => {
            gcp_memorystore::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::Upstash => {
            upstash::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::Postgres => {
            postgres::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::MySql => {
            mysql::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        EtpKind::DynamoDb => {
            dynamodb::sync::run_shadow_sync(
                etp,
                state,
                sync_interval_ms,
                key_prefix,
                initial_balance,
                shutdown,
            )
            .await
        }
        other => Err(PluginError::Config(format!(
            "Unsupported ETP kind '{}' for api_metering ETP '{}'",
            other, etp.id
        ))),
    }
}
