//! Pure provider dispatcher for `openai_token_quota` distributed SoT ETPs.
//!
//! ```text
//!   EtpInstance.kind ──► providers::<kind>::sync::run_quota_sync
//!         ├─► Redis          ──► providers::redis::sync::run_quota_sync
//!         ├─► Valkey         ──► providers::valkey::sync::run_quota_sync
//!         ├─► Dragonfly      ──► providers::dragonfly::sync::run_quota_sync
//!         ├─► AwsElastiCache ──► providers::aws_elasticache::sync::run_quota_sync
//!         ├─► GcpMemorystore ──► providers::gcp_memorystore::sync::run_quota_sync
//!         ├─► Upstash        ──► providers::upstash::sync::run_quota_sync
//!         ├─► Postgres       ──► providers::postgres::sync::run_quota_sync
//!         ├─► MySql          ──► providers::mysql::sync::run_quota_sync
//!         └─► DynamoDb       ──► providers::dynamodb::sync::run_quota_sync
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
use std::sync::atomic::AtomicBool;

use aurora_etp::{EtpInstance, EtpKind};
use tokio::sync::{Notify, watch};

use crate::egress::openai_token_quota::local::SharedUsageArena;
use crate::error::PluginError;

/// Parameters required to execute the background quota lease loop on a Shadow Worker.
pub struct QuotaSyncParams {
    pub plugin_id: String,
    pub arena: Arc<SharedUsageArena>,
    pub notify: Arc<Notify>,
    pub connected: Arc<AtomicBool>,
    pub etp: Arc<EtpInstance>,
    pub micro_quota_batch: u64,
    pub batch_users: usize,
    pub sync_interval_ms: u64,
    pub task_weight: u32,
}

/// Validates that the supplied [`EtpInstance`] is one of the 9 supported atomic/durable SoT
/// backends for `openai_token_quota`.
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
            "Plugin '{}' (openai_token_quota) requires a supported SoT ETP (redis, valkey, dragonfly, aws_elasticache, gcp_memorystore, upstash, postgres, mysql, dynamodb) for etp_id '{}', got '{}'",
            plugin_id,
            etp_id.unwrap_or(""),
            instance.kind
        ))),
    }
}

/// Dispatches the cooperative micro-quota sync loop to the resolved provider module.
pub async fn run_sync_loop(
    params: QuotaSyncParams,
    shutdown: watch::Receiver<bool>,
) -> Result<(), PluginError> {
    let etp = params.etp;
    match etp.kind {
        EtpKind::Redis => {
            redis::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::Valkey => {
            valkey::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::Dragonfly => {
            dragonfly::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::AwsElastiCache => {
            aws_elasticache::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::GcpMemorystore => {
            gcp_memorystore::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::Upstash => {
            upstash::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::Postgres => {
            postgres::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::MySql => {
            mysql::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        EtpKind::DynamoDb => {
            dynamodb::sync::run_quota_sync(
                params.plugin_id,
                etp,
                params.arena,
                params.notify,
                params.connected,
                params.micro_quota_batch,
                params.batch_users,
                params.sync_interval_ms,
                params.task_weight,
                shutdown,
            )
            .await
        }
        other => Err(PluginError::Config(format!(
            "Unsupported ETP kind '{}' for openai_token_quota ETP '{}'",
            other, etp.id
        ))),
    }
}
