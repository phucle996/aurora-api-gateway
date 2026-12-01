//! External Third-Party instance registry (`EtpRegistry`), unified dispatcher (`EtpInstance`),
//! and Make-Before-Break hot reload.
//!
//! ```text
//!   Hot-Path Dispatch (Velda Edge Borrow / Return):
//!     EtpInstance::acquire() / acquire_for_slot(slot) ──► EtpLease
//!           └─► lease.vault()? / lease.redis()? / ... ──► &mut <Kind>Lease
//!           └─► Drop ──► Slot[idx] returned in-place to provider EtpPageArena
//!
//!   Sync Reload (etp.bin) calls registry::reconcile(&current, new_configs, prewarm)
//!         │
//!         ├─► unchanged fingerprint ──► Arc::clone(existing)  [Zero reconnect]
//!         └─► changed / new         ──► build_instance(cfg) -> warm_instance()
//! ```

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::auth0::Auth0Etp;
use crate::authelia::AutheliaEtp;
use crate::aws_elasticache::AwsElastiCacheEtp;
use crate::aws_secrets_manager::AwsSecretsManagerEtp;
use crate::clickhouse::ClickHouseEtp;
use crate::cognito::CognitoEtp;
use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings};
use crate::dragonfly::DragonflyEtp;
use crate::dynamodb::DynamoDbEtp;
use crate::elasticsearch::ElasticsearchEtp;
use crate::entra_id::EntraIdEtp;
use crate::error::EtpError;
use crate::gcp_memorystore::GcpMemorystoreEtp;
use crate::hydra::HydraEtp;
use crate::kafka::KafkaEtp;
use crate::keycloak::KeycloakEtp;
use crate::lease::EtpLease;
use crate::loki::LokiEtp;
use crate::memcached::MemcachedEtp;
use crate::mysql::MysqlEtp;
use crate::nats::NatsEtp;
use crate::oidc::OidcEtp;
use crate::okta::OktaEtp;
use crate::otlp::OtlpEtp;
use crate::postgres::PostgresEtp;
use crate::redis::RedisEtp;
use crate::s3::S3Etp;
use crate::statsd::StatsdEtp;
use crate::upstash::UpstashEtp;
use crate::valkey::ValkeyEtp;
use crate::vault::VaultEtp;

/// Concrete, flat enum of per-ETP data source pool engines stored inside [`EtpInstance`].
#[derive(Debug, Clone)]
pub(crate) enum EtpBackend {
    Redis(Arc<RedisEtp>),
    Valkey(Arc<ValkeyEtp>),
    Dragonfly(Arc<DragonflyEtp>),
    AwsElastiCache(Arc<AwsElastiCacheEtp>),
    GcpMemorystore(Arc<GcpMemorystoreEtp>),
    Upstash(Arc<UpstashEtp>),
    ClickHouse(Arc<ClickHouseEtp>),
    S3(Arc<S3Etp>),
    Loki(Arc<LokiEtp>),
    Elasticsearch(Arc<ElasticsearchEtp>),
    Otlp(Arc<OtlpEtp>),
    Kafka(Arc<KafkaEtp>),
    Statsd(Arc<StatsdEtp>),
    Vault(Arc<VaultEtp>),
    AwsSecretsManager(Arc<AwsSecretsManagerEtp>),
    Keycloak(Arc<KeycloakEtp>),
    Hydra(Arc<HydraEtp>),
    Authelia(Arc<AutheliaEtp>),
    Okta(Arc<OktaEtp>),
    Auth0(Arc<Auth0Etp>),
    EntraId(Arc<EntraIdEtp>),
    Cognito(Arc<CognitoEtp>),
    Oidc(Arc<OidcEtp>),
    DynamoDb(Arc<DynamoDbEtp>),
    Memcached(Arc<MemcachedEtp>),
    Postgres(Arc<PostgresEtp>),
    MySql(Arc<MysqlEtp>),
    Nats(Arc<NatsEtp>),
}

/// Instantiated External Third-Party provider entry holding its identifier, kind,
/// fingerprint, pool settings, and concrete per-ETP [`EtpBackend`] pool handle.
#[derive(Debug, Clone)]
pub struct EtpInstance {
    pub id: String,
    pub kind: EtpKind,
    pub fingerprint: u64,
    pub pool: EtpPoolSettings,
    pub(crate) backend: EtpBackend,
}

/// Snapshot-immutable registry of active External Third-Party instances keyed by `id`.
#[derive(Debug, Clone, Default)]
pub struct EtpRegistry {
    pub entries: HashMap<String, Arc<EtpInstance>>,
}

impl EtpInstance {
    /// Pre-warms `count` connections in the underlying provider pool in parallel.
    pub async fn warm(&self, count: usize) -> Result<(), EtpError> {
        warm_instance(self, count).await
    }

    /// Acquires an exclusive connection lease wrapped in [`EtpLease`].
    pub async fn acquire(&self) -> Result<EtpLease, EtpError> {
        match &self.backend {
            EtpBackend::Redis(p) => p.acquire().await.map(EtpLease::Redis),
            EtpBackend::Valkey(p) => p.acquire().await.map(EtpLease::Valkey),
            EtpBackend::Dragonfly(p) => p.acquire().await.map(EtpLease::Dragonfly),
            EtpBackend::AwsElastiCache(p) => p.acquire().await.map(EtpLease::AwsElastiCache),
            EtpBackend::GcpMemorystore(p) => p.acquire().await.map(EtpLease::GcpMemorystore),
            EtpBackend::Upstash(p) => p.acquire().await.map(EtpLease::Upstash),
            EtpBackend::ClickHouse(p) => p.acquire().await.map(EtpLease::ClickHouse),
            EtpBackend::S3(p) => p.acquire().await.map(EtpLease::S3),
            EtpBackend::Loki(p) => p.acquire().await.map(EtpLease::Loki),
            EtpBackend::Elasticsearch(p) => p.acquire().await.map(EtpLease::Elasticsearch),
            EtpBackend::Otlp(p) => p.acquire().await.map(EtpLease::Otlp),
            EtpBackend::Kafka(p) => p.acquire().await.map(EtpLease::Kafka),
            EtpBackend::Statsd(p) => p.acquire().await.map(EtpLease::Statsd),
            EtpBackend::Vault(p) => p.acquire().await.map(EtpLease::Vault),
            EtpBackend::AwsSecretsManager(p) => {
                p.acquire().await.map(EtpLease::AwsSecretsManager)
            }
            EtpBackend::Keycloak(p) => p.acquire().await.map(EtpLease::Keycloak),
            EtpBackend::Hydra(p) => p.acquire().await.map(EtpLease::Hydra),
            EtpBackend::Authelia(p) => p.acquire().await.map(EtpLease::Authelia),
            EtpBackend::Okta(p) => p.acquire().await.map(EtpLease::Okta),
            EtpBackend::Auth0(p) => p.acquire().await.map(EtpLease::Auth0),
            EtpBackend::EntraId(p) => p.acquire().await.map(EtpLease::EntraId),
            EtpBackend::Cognito(p) => p.acquire().await.map(EtpLease::Cognito),
            EtpBackend::Oidc(p) => p.acquire().await.map(EtpLease::Oidc),
            EtpBackend::DynamoDb(p) => p.acquire().await.map(EtpLease::DynamoDb),
            EtpBackend::Memcached(p) => p.acquire().await.map(EtpLease::Memcached),
            EtpBackend::Postgres(p) => p.acquire().await.map(EtpLease::Postgres),
            EtpBackend::MySql(p) => p.acquire().await.map(EtpLease::MySql),
            EtpBackend::Nats(p) => p.acquire().await.map(EtpLease::Nats),
        }
    }

    /// Non-blocking attempt to borrow an already-warm connection lease.
    pub fn try_acquire(&self) -> Option<EtpLease> {
        match &self.backend {
            EtpBackend::Redis(p) => p.try_acquire().map(EtpLease::Redis),
            EtpBackend::Valkey(p) => p.try_acquire().map(EtpLease::Valkey),
            EtpBackend::Dragonfly(p) => p.try_acquire().map(EtpLease::Dragonfly),
            EtpBackend::AwsElastiCache(p) => p.try_acquire().map(EtpLease::AwsElastiCache),
            EtpBackend::GcpMemorystore(p) => p.try_acquire().map(EtpLease::GcpMemorystore),
            EtpBackend::Upstash(p) => p.try_acquire().map(EtpLease::Upstash),
            EtpBackend::ClickHouse(p) => p.try_acquire().map(EtpLease::ClickHouse),
            EtpBackend::S3(p) => p.try_acquire().map(EtpLease::S3),
            EtpBackend::Loki(p) => p.try_acquire().map(EtpLease::Loki),
            EtpBackend::Elasticsearch(p) => p.try_acquire().map(EtpLease::Elasticsearch),
            EtpBackend::Otlp(p) => p.try_acquire().map(EtpLease::Otlp),
            EtpBackend::Kafka(p) => p.try_acquire().map(EtpLease::Kafka),
            EtpBackend::Statsd(p) => p.try_acquire().map(EtpLease::Statsd),
            EtpBackend::Vault(p) => p.try_acquire().map(EtpLease::Vault),
            EtpBackend::AwsSecretsManager(p) => p.try_acquire().map(EtpLease::AwsSecretsManager),
            EtpBackend::Keycloak(p) => p.try_acquire().map(EtpLease::Keycloak),
            EtpBackend::Hydra(p) => p.try_acquire().map(EtpLease::Hydra),
            EtpBackend::Authelia(p) => p.try_acquire().map(EtpLease::Authelia),
            EtpBackend::Okta(p) => p.try_acquire().map(EtpLease::Okta),
            EtpBackend::Auth0(p) => p.try_acquire().map(EtpLease::Auth0),
            EtpBackend::EntraId(p) => p.try_acquire().map(EtpLease::EntraId),
            EtpBackend::Cognito(p) => p.try_acquire().map(EtpLease::Cognito),
            EtpBackend::Oidc(p) => p.try_acquire().map(EtpLease::Oidc),
            EtpBackend::DynamoDb(p) => p.try_acquire().map(EtpLease::DynamoDb),
            EtpBackend::Memcached(p) => p.try_acquire().map(EtpLease::Memcached),
            EtpBackend::Postgres(p) => p.try_acquire().map(EtpLease::Postgres),
            EtpBackend::MySql(p) => p.try_acquire().map(EtpLease::MySql),
            EtpBackend::Nats(p) => p.try_acquire().map(EtpLease::Nats),
        }
    }

    /// Returns `true` if this instance runs a sharded Cluster topology.
    #[inline]
    pub fn is_cluster(&self) -> bool {
        match &self.backend {
            EtpBackend::Redis(p) => p.is_cluster(),
            EtpBackend::Valkey(p) => p.is_cluster(),
            EtpBackend::AwsElastiCache(p) => p.is_cluster(),
            EtpBackend::GcpMemorystore(p) => p.is_cluster(),
            _ => false,
        }
    }

    /// Lazily initializes Cluster slot discovery when running in Cluster mode (no-op otherwise).
    pub async fn ensure_cluster_initialized(&self) -> Result<(), EtpError> {
        match &self.backend {
            EtpBackend::Redis(p) => {
                if let Some(c) = p.cluster() {
                    c.ensure_initialized().await?;
                }
                Ok(())
            }
            EtpBackend::Valkey(p) => {
                if let Some(c) = p.cluster() {
                    c.ensure_initialized().await?;
                }
                Ok(())
            }
            EtpBackend::AwsElastiCache(p) => {
                if let Some(c) = p.cluster() {
                    c.ensure_initialized().await?;
                }
                Ok(())
            }
            EtpBackend::GcpMemorystore(p) => {
                if let Some(c) = p.cluster() {
                    c.ensure_initialized().await?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Resolves Cluster Master `node_idx` owning `slot` (`None` if standalone or non-clusterable).
    #[inline]
    pub fn cluster_node_for_slot(&self, slot: u16) -> Option<usize> {
        match &self.backend {
            EtpBackend::Redis(p) => p.cluster_node_for_slot(slot),
            EtpBackend::Valkey(p) => p.cluster_node_for_slot(slot),
            EtpBackend::AwsElastiCache(p) => p.cluster_node_for_slot(slot),
            EtpBackend::GcpMemorystore(p) => p.cluster_node_for_slot(slot),
            _ => None,
        }
    }

    /// Acquires a connection lease targeting the shard owning hash `slot` (or single endpoint fallback).
    pub async fn acquire_for_slot(&self, slot: u16) -> Result<EtpLease, EtpError> {
        match &self.backend {
            EtpBackend::Redis(p) => p.acquire_for_slot(slot).await.map(EtpLease::Redis),
            EtpBackend::Valkey(p) => p.acquire_for_slot(slot).await.map(EtpLease::Valkey),
            EtpBackend::AwsElastiCache(p) => {
                p.acquire_for_slot(slot).await.map(EtpLease::AwsElastiCache)
            }
            EtpBackend::GcpMemorystore(p) => {
                p.acquire_for_slot(slot).await.map(EtpLease::GcpMemorystore)
            }
            _ => self.acquire().await,
        }
    }

    /// Acquires a connection lease for a resolved Cluster Master `node_idx`.
    pub async fn acquire_for_node(&self, node_idx: usize) -> Result<EtpLease, EtpError> {
        match &self.backend {
            EtpBackend::Redis(p) => p.acquire_for_node(node_idx).await.map(EtpLease::Redis),
            EtpBackend::Valkey(p) => p.acquire_for_node(node_idx).await.map(EtpLease::Valkey),
            EtpBackend::AwsElastiCache(p) => p
                .acquire_for_node(node_idx)
                .await
                .map(EtpLease::AwsElastiCache),
            EtpBackend::GcpMemorystore(p) => p
                .acquire_for_node(node_idx)
                .await
                .map(EtpLease::GcpMemorystore),
            _ => self.acquire().await,
        }
    }

    /// Acquires a connection lease targeting an explicit `host:port` (e.g. `-ASK` redirect).
    pub async fn acquire_for_addr(&self, host_port: &str) -> Result<EtpLease, EtpError> {
        match &self.backend {
            EtpBackend::Redis(p) => p.acquire_for_addr(host_port).await.map(EtpLease::Redis),
            EtpBackend::Valkey(p) => p.acquire_for_addr(host_port).await.map(EtpLease::Valkey),
            EtpBackend::AwsElastiCache(p) => p
                .acquire_for_addr(host_port)
                .await
                .map(EtpLease::AwsElastiCache),
            EtpBackend::GcpMemorystore(p) => p
                .acquire_for_addr(host_port)
                .await
                .map(EtpLease::GcpMemorystore),
            _ => Err(EtpError::KindMismatch {
                id: self.id.clone(),
                expected: "redis|valkey|aws_elasticache|gcp_memorystore",
                actual: self.kind.as_str(),
            }),
        }
    }

    /// Updates Cluster topology after a plugin observes `-MOVED <slot> <target_host_port>`.
    pub fn report_moved(&self, slot: u16, target_host_port: &str) -> Result<usize, EtpError> {
        match &self.backend {
            EtpBackend::Redis(p) => p.report_moved(slot, target_host_port),
            EtpBackend::Valkey(p) => p.report_moved(slot, target_host_port),
            EtpBackend::AwsElastiCache(p) => p.report_moved(slot, target_host_port),
            EtpBackend::GcpMemorystore(p) => p.report_moved(slot, target_host_port),
            _ => Err(EtpError::KindMismatch {
                id: self.id.clone(),
                expected: "redis|valkey|aws_elasticache|gcp_memorystore",
                actual: self.kind.as_str(),
            }),
        }
    }

    /// Resolves active `X-Vault-Token` (static token or cached/refreshed AppRole login) for Vault.
    pub async fn vault_resolve_token(&self) -> Result<Option<String>, EtpError> {
        match &self.backend {
            EtpBackend::Vault(p) => p.resolve_token().await,
            _ => Err(EtpError::KindMismatch {
                id: self.id.clone(),
                expected: EtpKind::Vault.as_str(),
                actual: self.kind.as_str(),
            }),
        }
    }

    /// Invalidates cached AppRole token for Vault so the next `vault_resolve_token` re-logs in.
    pub async fn vault_invalidate_token(&self) -> Result<(), EtpError> {
        match &self.backend {
            EtpBackend::Vault(p) => {
                p.invalidate_token().await;
                Ok(())
            }
            _ => Err(EtpError::KindMismatch {
                id: self.id.clone(),
                expected: EtpKind::Vault.as_str(),
                actual: self.kind.as_str(),
            }),
        }
    }

    /// Exposes precompiled [`crate::vault::VaultEtpConfig`] when this instance is `EtpKind::Vault`.
    pub fn vault_config(&self) -> Result<&crate::vault::VaultEtpConfig, EtpError> {
        match &self.backend {
            EtpBackend::Vault(p) => Ok(&p.config),
            _ => Err(EtpError::KindMismatch {
                id: self.id.clone(),
                expected: EtpKind::Vault.as_str(),
                actual: self.kind.as_str(),
            }),
        }
    }
}

macro_rules! config_getters {
    ($(($fn_name:ident, $variant:ident, $kind:expr, $cfg_ty:ty)),* $(,)?) => {
        impl EtpInstance {
            $(
                /// Exposes the precompiled provider configuration without re-parsing JSON/PEM.
                #[inline]
                pub fn $fn_name(&self) -> Result<&$cfg_ty, EtpError> {
                    match &self.backend {
                        EtpBackend::$variant(p) => Ok(&p.config),
                        _ => Err(EtpError::KindMismatch {
                            id: self.id.clone(),
                            expected: $kind.as_str(),
                            actual: self.kind.as_str(),
                        }),
                    }
                }
            )*
        }
    };
}

config_getters!(
    (redis_config, Redis, EtpKind::Redis, crate::redis::RedisEtpConfig),
    (valkey_config, Valkey, EtpKind::Valkey, crate::valkey::ValkeyEtpConfig),
    (dragonfly_config, Dragonfly, EtpKind::Dragonfly, crate::dragonfly::DragonflyEtpConfig),
    (aws_elasticache_config, AwsElastiCache, EtpKind::AwsElastiCache, crate::aws_elasticache::AwsElastiCacheEtpConfig),
    (gcp_memorystore_config, GcpMemorystore, EtpKind::GcpMemorystore, crate::gcp_memorystore::GcpMemorystoreEtpConfig),
    (upstash_config, Upstash, EtpKind::Upstash, crate::upstash::UpstashEtpConfig),
    (clickhouse_config, ClickHouse, EtpKind::ClickHouse, crate::clickhouse::ClickHouseEtpConfig),
    (s3_config, S3, EtpKind::S3, crate::s3::S3EtpConfig),
    (loki_config, Loki, EtpKind::Loki, crate::loki::LokiEtpConfig),
    (elasticsearch_config, Elasticsearch, EtpKind::Elasticsearch, crate::elasticsearch::ElasticsearchEtpConfig),
    (otlp_config, Otlp, EtpKind::Otlp, crate::otlp::OtlpEtpConfig),
    (kafka_config, Kafka, EtpKind::Kafka, crate::kafka::KafkaEtpConfig),
    (statsd_config, Statsd, EtpKind::Statsd, crate::statsd::StatsdEtpConfig),
    (aws_secrets_manager_config, AwsSecretsManager, EtpKind::AwsSecretsManager, crate::aws_secrets_manager::AwsSecretsManagerEtpConfig),
    (keycloak_config, Keycloak, EtpKind::Keycloak, crate::keycloak::KeycloakEtpConfig),
    (hydra_config, Hydra, EtpKind::Hydra, crate::hydra::HydraEtpConfig),
    (authelia_config, Authelia, EtpKind::Authelia, crate::authelia::AutheliaEtpConfig),
    (okta_config, Okta, EtpKind::Okta, crate::okta::OktaEtpConfig),
    (auth0_config, Auth0, EtpKind::Auth0, crate::auth0::Auth0EtpConfig),
    (entra_id_config, EntraId, EtpKind::EntraId, crate::entra_id::EntraIdEtpConfig),
    (cognito_config, Cognito, EtpKind::Cognito, crate::cognito::CognitoEtpConfig),
    (oidc_config, Oidc, EtpKind::Oidc, crate::oidc::OidcEtpConfig),
    (dynamodb_config, DynamoDb, EtpKind::DynamoDb, crate::dynamodb::DynamoDbEtpConfig),
    (memcached_config, Memcached, EtpKind::Memcached, crate::memcached::MemcachedEtpConfig),
    (postgres_config, Postgres, EtpKind::Postgres, crate::postgres::PostgresEtpConfig),
    (mysql_config, MySql, EtpKind::MySql, crate::mysql::MysqlEtpConfig),
    (nats_config, Nats, EtpKind::Nats, crate::nats::NatsEtpConfig),
);

#[cold]
#[inline(never)]
fn build_arm<Cfg, T>(
    config: &EtpEntryConfig,
    compile: fn(&EtpEntryConfig) -> Result<Cfg, EtpError>,
    from_compiled: fn(Cfg) -> Result<T, EtpError>,
) -> Result<Arc<T>, EtpError> {
    Ok(Arc::new(from_compiled(compile(config)?)?))
}

/// Instantiates a single [`EtpInstance`] directly from [`EtpEntryConfig`] via `compile -> from_compiled`.
pub fn build_instance(config: &EtpEntryConfig) -> Result<EtpInstance, EtpError> {
    config.validate()?;
    let backend = match config.kind {
        EtpKind::Redis => EtpBackend::Redis(build_arm(config, crate::redis::RedisEtpConfig::compile, RedisEtp::from_compiled)?),
        EtpKind::ClickHouse => EtpBackend::ClickHouse(build_arm(config, crate::clickhouse::ClickHouseEtpConfig::compile, ClickHouseEtp::from_compiled)?),
        EtpKind::S3 => EtpBackend::S3(build_arm(config, crate::s3::S3EtpConfig::compile, S3Etp::from_compiled)?),
        EtpKind::Loki => EtpBackend::Loki(build_arm(config, crate::loki::LokiEtpConfig::compile, LokiEtp::from_compiled)?),
        EtpKind::Elasticsearch => EtpBackend::Elasticsearch(build_arm(config, crate::elasticsearch::ElasticsearchEtpConfig::compile, ElasticsearchEtp::from_compiled)?),
        EtpKind::Otlp => EtpBackend::Otlp(build_arm(config, crate::otlp::OtlpEtpConfig::compile, OtlpEtp::from_compiled)?),
        EtpKind::Kafka => EtpBackend::Kafka(build_arm(config, crate::kafka::KafkaEtpConfig::compile, KafkaEtp::from_compiled)?),
        EtpKind::Statsd => EtpBackend::Statsd(build_arm(config, crate::statsd::StatsdEtpConfig::compile, StatsdEtp::from_compiled)?),
        EtpKind::Vault => EtpBackend::Vault(build_arm(config, crate::vault::VaultEtpConfig::compile, VaultEtp::from_compiled)?),
        EtpKind::AwsSecretsManager => EtpBackend::AwsSecretsManager(build_arm(config, crate::aws_secrets_manager::AwsSecretsManagerEtpConfig::compile, AwsSecretsManagerEtp::from_compiled)?),
        EtpKind::Keycloak => EtpBackend::Keycloak(build_arm(config, crate::keycloak::KeycloakEtpConfig::compile, KeycloakEtp::from_compiled)?),
        EtpKind::Hydra => EtpBackend::Hydra(build_arm(config, crate::hydra::HydraEtpConfig::compile, HydraEtp::from_compiled)?),
        EtpKind::Authelia => EtpBackend::Authelia(build_arm(config, crate::authelia::AutheliaEtpConfig::compile, AutheliaEtp::from_compiled)?),
        EtpKind::Okta => EtpBackend::Okta(build_arm(config, crate::okta::OktaEtpConfig::compile, OktaEtp::from_compiled)?),
        EtpKind::Auth0 => EtpBackend::Auth0(build_arm(config, crate::auth0::Auth0EtpConfig::compile, Auth0Etp::from_compiled)?),
        EtpKind::EntraId => EtpBackend::EntraId(build_arm(config, crate::entra_id::EntraIdEtpConfig::compile, EntraIdEtp::from_compiled)?),
        EtpKind::Cognito => EtpBackend::Cognito(build_arm(config, crate::cognito::CognitoEtpConfig::compile, CognitoEtp::from_compiled)?),
        EtpKind::Oidc => EtpBackend::Oidc(build_arm(config, crate::oidc::OidcEtpConfig::compile, OidcEtp::from_compiled)?),
        EtpKind::DynamoDb => EtpBackend::DynamoDb(build_arm(config, crate::dynamodb::DynamoDbEtpConfig::compile, DynamoDbEtp::from_compiled)?),
        EtpKind::Memcached => EtpBackend::Memcached(build_arm(config, crate::memcached::MemcachedEtpConfig::compile, MemcachedEtp::from_compiled)?),
        EtpKind::Postgres => EtpBackend::Postgres(build_arm(config, crate::postgres::PostgresEtpConfig::compile, PostgresEtp::from_compiled)?),
        EtpKind::MySql => EtpBackend::MySql(build_arm(config, crate::mysql::MysqlEtpConfig::compile, MysqlEtp::from_compiled)?),
        EtpKind::Nats => EtpBackend::Nats(build_arm(config, crate::nats::NatsEtpConfig::compile, NatsEtp::from_compiled)?),
        EtpKind::Valkey => EtpBackend::Valkey(build_arm(config, crate::valkey::ValkeyEtpConfig::compile, ValkeyEtp::from_compiled)?),
        EtpKind::Dragonfly => EtpBackend::Dragonfly(build_arm(config, crate::dragonfly::DragonflyEtpConfig::compile, DragonflyEtp::from_compiled)?),
        EtpKind::AwsElastiCache => EtpBackend::AwsElastiCache(build_arm(config, crate::aws_elasticache::AwsElastiCacheEtpConfig::compile, AwsElastiCacheEtp::from_compiled)?),
        EtpKind::GcpMemorystore => EtpBackend::GcpMemorystore(build_arm(config, crate::gcp_memorystore::GcpMemorystoreEtpConfig::compile, GcpMemorystoreEtp::from_compiled)?),
        EtpKind::Upstash => EtpBackend::Upstash(build_arm(config, crate::upstash::UpstashEtpConfig::compile, UpstashEtp::from_compiled)?),
    };

    Ok(EtpInstance {
        id: config.id.clone(),
        kind: config.kind,
        fingerprint: config.fingerprint(),
        pool: config.pool.clone(),
        backend,
    })
}

/// Builds an [`EtpRegistry`] synchronously without pre-warming network connections.
///
/// Suitable for cold-start bootstrap paths executed before an async runtime starts.
pub fn build_registry(configs: &[EtpEntryConfig]) -> Result<EtpRegistry, EtpError> {
    let mut entries = HashMap::with_capacity(configs.len());
    let mut seen = HashSet::with_capacity(configs.len());

    for cfg in configs {
        if !seen.insert(cfg.id.clone()) {
            return Err(EtpError::Config(format!(
                "Duplicate ETP entry id '{}'",
                cfg.id
            )));
        }
        let instance = Arc::new(build_instance(cfg)?);
        entries.insert(cfg.id.clone(), instance);
    }

    Ok(EtpRegistry { entries })
}

/// Pre-warms `count` connections in a single [`EtpInstance`]'s underlying connection pool.
pub async fn warm_instance(inst: &EtpInstance, count: usize) -> Result<(), EtpError> {
    if count == 0 {
        return Ok(());
    }
    match &inst.backend {
        EtpBackend::Redis(pool) => pool.warm(count).await,
        EtpBackend::ClickHouse(pool) => pool.warm(count).await,
        EtpBackend::S3(pool) => pool.warm(count).await,
        EtpBackend::Loki(pool) => pool.warm(count).await,
        EtpBackend::Elasticsearch(pool) => pool.warm(count).await,
        EtpBackend::Otlp(pool) => pool.warm(count).await,
        EtpBackend::Kafka(pool) => pool.warm(count).await,
        EtpBackend::Statsd(pool) => pool.warm(count).await,
        EtpBackend::Vault(pool) => pool.warm(count).await,
        EtpBackend::AwsSecretsManager(pool) => pool.warm(count).await,
        EtpBackend::Keycloak(pool) => pool.warm(count).await,
        EtpBackend::Hydra(pool) => pool.warm(count).await,
        EtpBackend::Authelia(pool) => pool.warm(count).await,
        EtpBackend::Okta(pool) => pool.warm(count).await,
        EtpBackend::Auth0(pool) => pool.warm(count).await,
        EtpBackend::EntraId(pool) => pool.warm(count).await,
        EtpBackend::Cognito(pool) => pool.warm(count).await,
        EtpBackend::Oidc(pool) => pool.warm(count).await,
        EtpBackend::DynamoDb(pool) => pool.warm(count).await,
        EtpBackend::Memcached(pool) => pool.warm(count).await,
        EtpBackend::Postgres(pool) => pool.warm(count).await,
        EtpBackend::MySql(pool) => pool.warm(count).await,
        EtpBackend::Nats(pool) => pool.warm(count).await,
        EtpBackend::Valkey(pool) => pool.warm(count).await,
        EtpBackend::Dragonfly(pool) => pool.warm(count).await,
        EtpBackend::AwsElastiCache(pool) => pool.warm(count).await,
        EtpBackend::GcpMemorystore(pool) => pool.warm(count).await,
        EtpBackend::Upstash(pool) => pool.warm(count).await,
    }
}

/// Reconciles `current` against `new_configs` using Make-Before-Break semantics:
///
/// 1. Unchanged entries (`existing.fingerprint == cfg.fingerprint()`) are reused via
///    `Arc::clone` with zero reconnection or downtime.
/// 2. New or modified entries are instantiated and (when `warm_count > 0`) pre-warmed
///    via `warm_instance(&instance, warm_count).await?` before returning the candidate `EtpRegistry`.
/// 3. Removed or replaced `Arc<EtpInstance>` handles stay alive until all active
///    typed leases referencing them drop.
pub async fn reconcile(
    current: &EtpRegistry,
    new_configs: &[EtpEntryConfig],
    warm_count: usize,
) -> Result<EtpRegistry, EtpError> {
    let mut new_entries = HashMap::with_capacity(new_configs.len());
    let mut seen = HashSet::with_capacity(new_configs.len());

    for cfg in new_configs {
        if !seen.insert(cfg.id.clone()) {
            return Err(EtpError::Config(format!(
                "Duplicate ETP entry id '{}'",
                cfg.id
            )));
        }

        let fp = cfg.fingerprint();
        if let Some(existing) = current.entries.get(&cfg.id)
            && existing.fingerprint == fp
        {
            new_entries.insert(cfg.id.clone(), Arc::clone(existing));
            continue;
        }

        let instance = Arc::new(build_instance(cfg)?);
        if warm_count > 0 {
            warm_instance(&instance, warm_count).await?;
        }
        new_entries.insert(cfg.id.clone(), instance);
    }

    Ok(EtpRegistry {
        entries: new_entries,
    })
}

/// Synchronously reconciles `current` against `new_configs` without async socket warming,
/// reusing unchanged `Arc<EtpInstance>` pools by `fingerprint`.
pub fn reconcile_sync(
    current: &EtpRegistry,
    new_configs: &[EtpEntryConfig],
) -> Result<EtpRegistry, EtpError> {
    let mut new_entries = HashMap::with_capacity(new_configs.len());
    let mut seen = HashSet::with_capacity(new_configs.len());

    for cfg in new_configs {
        if !seen.insert(cfg.id.clone()) {
            return Err(EtpError::Config(format!(
                "Duplicate ETP entry id '{}'",
                cfg.id
            )));
        }

        let fp = cfg.fingerprint();
        if let Some(existing) = current.entries.get(&cfg.id)
            && existing.fingerprint == fp
        {
            new_entries.insert(cfg.id.clone(), Arc::clone(existing));
            continue;
        }

        let instance = Arc::new(build_instance(cfg)?);
        new_entries.insert(cfg.id.clone(), instance);
    }

    Ok(EtpRegistry {
        entries: new_entries,
    })
}
