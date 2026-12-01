//! Pure provider dispatcher for `rate_limit` distributed State-of-Truth (SoT) storage ETPs.
//!
//! ```text
//!   EtpInstance.kind ──► providers::<kind>::sync::run_sot_sync_loop
//!         │
//!         ├─► Redis          ──► providers::redis::sync::run_sot_sync_loop
//!         ├─► Valkey         ──► providers::valkey::sync::run_sot_sync_loop
//!         ├─► Dragonfly      ──► providers::dragonfly::sync::run_sot_sync_loop
//!         ├─► AwsElastiCache ──► providers::aws_elasticache::sync::run_sot_sync_loop
//!         ├─► GcpMemorystore ──► providers::gcp_memorystore::sync::run_sot_sync_loop
//!         ├─► Upstash        ──► providers::upstash::sync::run_sot_sync_loop
//!         ├─► Memcached      ──► providers::memcached::sync::run_sot_sync_loop
//!         ├─► DynamoDb       ──► providers::dynamodb::sync::run_sot_sync_loop
//!         ├─► Postgres       ──► providers::postgres::sync::run_sot_sync_loop
//!         ├─► MySql          ──► providers::mysql::sync::run_sot_sync_loop
//!         ├─► Nats           ──► providers::nats::sync::run_sot_sync_loop
//!         ├─► ClickHouse     ──► providers::clickhouse::sync::run_sot_sync_loop
//!         ├─► Elasticsearch  ──► providers::elasticsearch::sync::run_sot_sync_loop
//!         ├─► S3             ──► providers::s3::sync::run_sot_sync_loop
//!         └─► Any other kind (e.g. Kafka, Loki, IdPs) ──► Err(PluginError::Config)
//! ```

pub mod aws_elasticache;
pub mod clickhouse;
pub mod dragonfly;
pub mod dynamodb;
pub mod elasticsearch;
pub mod gcp_memorystore;
pub mod memcached;
pub mod mysql;
pub mod nats;
pub mod postgres;
pub mod redis;
pub mod s3;
pub mod upstash;
pub mod valkey;

use std::sync::Arc;

use aurora_etp::{EtpInstance, EtpKind};
use tokio::sync::watch;

use crate::error::PluginError;
use crate::ingress::rate_limit::arena::RateLimitArena;
use crate::ingress::rate_limit::validation::RateLimitConfig;

/// Validates that the supplied [`EtpInstance`] is one of the 14 supported
/// State-of-Truth storage ETPs for `rate_limit`.
pub fn validate_etp_instance(instance: &EtpInstance) -> Result<(), PluginError> {
    match instance.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore
        | EtpKind::Upstash
        | EtpKind::Memcached
        | EtpKind::DynamoDb
        | EtpKind::Postgres
        | EtpKind::MySql
        | EtpKind::Nats
        | EtpKind::ClickHouse
        | EtpKind::Elasticsearch
        | EtpKind::S3 => Ok(()),
        other => Err(PluginError::Config(format!(
            "Plugin 'rate_limit' does not support ETP '{}' of non-SoT kind {:?}; \
             supported SoT ETPs: redis, valkey, dragonfly, aws_elasticache, gcp_memorystore, \
             upstash, memcached, dynamodb, postgres, mysql, nats, clickhouse, elasticsearch, s3",
            instance.id, other
        ))),
    }
}

/// Dispatches the Shadow Worker SoT sync loop directly to the resolved provider module.
pub async fn run_sync_loop(
    etp: Arc<EtpInstance>,
    arena: Arc<RateLimitArena>,
    config: RateLimitConfig,
    shutdown: watch::Receiver<bool>,
) {
    match etp.kind {
        EtpKind::Redis => {
            redis::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::Valkey => {
            valkey::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::Dragonfly => {
            dragonfly::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::AwsElastiCache => {
            aws_elasticache::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::GcpMemorystore => {
            gcp_memorystore::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::Upstash => {
            upstash::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::Memcached => {
            memcached::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::DynamoDb => {
            dynamodb::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::Postgres => {
            postgres::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::MySql => {
            mysql::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::Nats => {
            nats::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::ClickHouse => {
            clickhouse::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::Elasticsearch => {
            elasticsearch::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        EtpKind::S3 => {
            s3::sync::run_sot_sync_loop(etp, arena, config, shutdown).await;
        }
        other => {
            tracing::error!(
                etp_id = %etp.id,
                kind = ?other,
                "Unsupported ETP kind in rate_limit Shadow sync loop"
            );
        }
    }
}
