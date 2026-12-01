//! Unified outer ETP connection lease (`EtpLease`) for dispatcher borrow/return.
//!
//! ```text
//!   EtpInstance::acquire() / try_acquire() / acquire_for_slot()
//!         │
//!         ▼
//!   EtpLease (32B enum wrapping provider's 24B Slot[idx] RAII Lease)
//!         │
//!         ├─► lease.vault()?   ──► &mut VaultLease   (DerefMut -> &mut VaultStream)
//!         ├─► lease.redis()?   ──► &mut RedisLease   (DerefMut -> &mut RedisStream)
//!         ├─► lease.postgres()?──► &mut PostgresLease
//!         ├─► ... (all 28 ETP kinds; mismatched kind returns EtpError::KindMismatch)
//!         └─► Drop ──► returns Slot[idx] in-place to provider's EtpPageArena
//! ```

use std::fmt;

use crate::auth0::Auth0Lease;
use crate::authelia::AutheliaLease;
use crate::aws_elasticache::AwsElastiCacheLease;
use crate::aws_secrets_manager::AwsSecretsManagerLease;
use crate::clickhouse::ClickHouseLease;
use crate::cognito::CognitoLease;
use crate::config::EtpKind;
use crate::dragonfly::DragonflyLease;
use crate::dynamodb::DynamoDbLease;
use crate::elasticsearch::ElasticsearchLease;
use crate::entra_id::EntraIdLease;
use crate::error::EtpError;
use crate::gcp_memorystore::GcpMemorystoreLease;
use crate::hydra::HydraLease;
use crate::kafka::KafkaLease;
use crate::keycloak::KeycloakLease;
use crate::loki::LokiLease;
use crate::memcached::MemcachedLease;
use crate::mysql::MysqlLease;
use crate::nats::NatsLease;
use crate::oidc::OidcLease;
use crate::okta::OktaLease;
use crate::otlp::OtlpLease;
use crate::postgres::PostgresLease;
use crate::redis::RedisLease;
use crate::s3::S3Lease;
use crate::statsd::StatsdLease;
use crate::upstash::UpstashLease;
use crate::valkey::ValkeyLease;
use crate::vault::VaultLease;

/// Uniform outer borrow handle returned by [`crate::EtpInstance::acquire`] and friends.
pub enum EtpLease {
    Redis(RedisLease),
    Valkey(ValkeyLease),
    Dragonfly(DragonflyLease),
    AwsElastiCache(AwsElastiCacheLease),
    GcpMemorystore(GcpMemorystoreLease),
    Upstash(UpstashLease),
    ClickHouse(ClickHouseLease),
    S3(S3Lease),
    Loki(LokiLease),
    Elasticsearch(ElasticsearchLease),
    Otlp(OtlpLease),
    Kafka(KafkaLease),
    Statsd(StatsdLease),
    Vault(VaultLease),
    AwsSecretsManager(AwsSecretsManagerLease),
    Keycloak(KeycloakLease),
    Hydra(HydraLease),
    Authelia(AutheliaLease),
    Okta(OktaLease),
    Auth0(Auth0Lease),
    EntraId(EntraIdLease),
    Cognito(CognitoLease),
    Oidc(OidcLease),
    DynamoDb(DynamoDbLease),
    Memcached(MemcachedLease),
    Postgres(PostgresLease),
    MySql(MysqlLease),
    Nats(NatsLease),
}

const _: () = assert!(std::mem::size_of::<EtpLease>() <= 32);

macro_rules! dispatch_lease {
    ($self:expr, $inner:ident => $body:expr) => {
        match $self {
            EtpLease::Redis($inner) => $body,
            EtpLease::Valkey($inner) => $body,
            EtpLease::Dragonfly($inner) => $body,
            EtpLease::AwsElastiCache($inner) => $body,
            EtpLease::GcpMemorystore($inner) => $body,
            EtpLease::Upstash($inner) => $body,
            EtpLease::ClickHouse($inner) => $body,
            EtpLease::S3($inner) => $body,
            EtpLease::Loki($inner) => $body,
            EtpLease::Elasticsearch($inner) => $body,
            EtpLease::Otlp($inner) => $body,
            EtpLease::Kafka($inner) => $body,
            EtpLease::Statsd($inner) => $body,
            EtpLease::Vault($inner) => $body,
            EtpLease::AwsSecretsManager($inner) => $body,
            EtpLease::Keycloak($inner) => $body,
            EtpLease::Hydra($inner) => $body,
            EtpLease::Authelia($inner) => $body,
            EtpLease::Okta($inner) => $body,
            EtpLease::Auth0($inner) => $body,
            EtpLease::EntraId($inner) => $body,
            EtpLease::Cognito($inner) => $body,
            EtpLease::Oidc($inner) => $body,
            EtpLease::DynamoDb($inner) => $body,
            EtpLease::Memcached($inner) => $body,
            EtpLease::Postgres($inner) => $body,
            EtpLease::MySql($inner) => $body,
            EtpLease::Nats($inner) => $body,
        }
    };
}

macro_rules! lease_accessors {
    ($(($variant:ident, $kind:expr, $lease_ty:ty, $ref_fn:ident, $into_fn:ident)),* $(,)?) => {
        $(
            /// Unwraps a mutable reference to the underlying provider lease.
            #[inline]
            pub fn $ref_fn(&mut self) -> Result<&mut $lease_ty, EtpError> {
                let actual = self.kind().as_str();
                match self {
                    Self::$variant(inner) => Ok(inner),
                    _ => Err(EtpError::KindMismatch {
                        id: self.id().to_string(),
                        expected: $kind.as_str(),
                        actual,
                    }),
                }
            }

            /// Consumes this outer [`EtpLease`] and unwraps the owned provider lease.
            #[inline]
            pub fn $into_fn(self) -> Result<$lease_ty, EtpError> {
                let actual = self.kind().as_str();
                match self {
                    Self::$variant(inner) => Ok(inner),
                    other => Err(EtpError::KindMismatch {
                        id: other.id().to_string(),
                        expected: $kind.as_str(),
                        actual,
                    }),
                }
            }
        )*
    };
}

impl fmt::Debug for EtpLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        dispatch_lease!(self, inner => fmt::Debug::fmt(inner, f))
    }
}

impl EtpLease {
    /// Returns the provider [`EtpKind`] that owns this lease.
    #[inline]
    pub const fn kind(&self) -> EtpKind {
        match self {
            Self::Redis(_) => EtpKind::Redis,
            Self::Valkey(_) => EtpKind::Valkey,
            Self::Dragonfly(_) => EtpKind::Dragonfly,
            Self::AwsElastiCache(_) => EtpKind::AwsElastiCache,
            Self::GcpMemorystore(_) => EtpKind::GcpMemorystore,
            Self::Upstash(_) => EtpKind::Upstash,
            Self::ClickHouse(_) => EtpKind::ClickHouse,
            Self::S3(_) => EtpKind::S3,
            Self::Loki(_) => EtpKind::Loki,
            Self::Elasticsearch(_) => EtpKind::Elasticsearch,
            Self::Otlp(_) => EtpKind::Otlp,
            Self::Kafka(_) => EtpKind::Kafka,
            Self::Statsd(_) => EtpKind::Statsd,
            Self::Vault(_) => EtpKind::Vault,
            Self::AwsSecretsManager(_) => EtpKind::AwsSecretsManager,
            Self::Keycloak(_) => EtpKind::Keycloak,
            Self::Hydra(_) => EtpKind::Hydra,
            Self::Authelia(_) => EtpKind::Authelia,
            Self::Okta(_) => EtpKind::Okta,
            Self::Auth0(_) => EtpKind::Auth0,
            Self::EntraId(_) => EtpKind::EntraId,
            Self::Cognito(_) => EtpKind::Cognito,
            Self::Oidc(_) => EtpKind::Oidc,
            Self::DynamoDb(_) => EtpKind::DynamoDb,
            Self::Memcached(_) => EtpKind::Memcached,
            Self::Postgres(_) => EtpKind::Postgres,
            Self::MySql(_) => EtpKind::MySql,
            Self::Nats(_) => EtpKind::Nats,
        }
    }

    /// Returns the owning ETP entry `id` string.
    #[inline]
    pub fn id(&self) -> &str {
        match self {
            Self::Redis(l) => &l.pool.id,
            Self::Valkey(l) => &l.pool.id,
            Self::Dragonfly(l) => &l.pool.config.id,
            Self::AwsElastiCache(l) => &l.pool.id,
            Self::GcpMemorystore(l) => &l.pool.id,
            Self::Upstash(l) => &l.pool.config.id,
            Self::ClickHouse(l) => &l.pool.config.id,
            Self::S3(l) => &l.pool.config.id,
            Self::Loki(l) => &l.pool.config.id,
            Self::Elasticsearch(l) => &l.pool.config.id,
            Self::Otlp(l) => &l.pool.config.id,
            Self::Kafka(l) => &l.pool.config.id,
            Self::Statsd(l) => &l.pool.config.id,
            Self::Vault(l) => &l.pool.config.id,
            Self::AwsSecretsManager(l) => &l.pool.config.id,
            Self::Keycloak(l) => &l.pool.config.id,
            Self::Hydra(l) => &l.pool.config.id,
            Self::Authelia(l) => &l.pool.config.id,
            Self::Okta(l) => &l.pool.config.id,
            Self::Auth0(l) => &l.pool.config.id,
            Self::EntraId(l) => &l.pool.config.id,
            Self::Cognito(l) => &l.pool.config.id,
            Self::Oidc(l) => &l.pool.config.id,
            Self::DynamoDb(l) => &l.pool.config.id,
            Self::Memcached(l) => &l.pool.config.id,
            Self::Postgres(l) => &l.pool.config.id,
            Self::MySql(l) => &l.pool.config.id,
            Self::Nats(l) => &l.pool.config.id,
        }
    }

    /// Re-establishes a fresh underlying provider connection in-place at the borrowed slot.
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        dispatch_lease!(self, inner => inner.reconnect().await)
    }

    /// Marks the leased slot broken so `Drop` discards it and triggers background replenish.
    #[inline]
    pub fn recreate_in_background(&mut self) {
        dispatch_lease!(self, inner => inner.recreate_in_background());
    }

    lease_accessors!(
        (Redis, EtpKind::Redis, RedisLease, redis, into_redis),
        (Valkey, EtpKind::Valkey, ValkeyLease, valkey, into_valkey),
        (Dragonfly, EtpKind::Dragonfly, DragonflyLease, dragonfly, into_dragonfly),
        (AwsElastiCache, EtpKind::AwsElastiCache, AwsElastiCacheLease, aws_elasticache, into_aws_elasticache),
        (GcpMemorystore, EtpKind::GcpMemorystore, GcpMemorystoreLease, gcp_memorystore, into_gcp_memorystore),
        (Upstash, EtpKind::Upstash, UpstashLease, upstash, into_upstash),
        (ClickHouse, EtpKind::ClickHouse, ClickHouseLease, clickhouse, into_clickhouse),
        (S3, EtpKind::S3, S3Lease, s3, into_s3),
        (Loki, EtpKind::Loki, LokiLease, loki, into_loki),
        (Elasticsearch, EtpKind::Elasticsearch, ElasticsearchLease, elasticsearch, into_elasticsearch),
        (Otlp, EtpKind::Otlp, OtlpLease, otlp, into_otlp),
        (Kafka, EtpKind::Kafka, KafkaLease, kafka, into_kafka),
        (Statsd, EtpKind::Statsd, StatsdLease, statsd, into_statsd),
        (Vault, EtpKind::Vault, VaultLease, vault, into_vault),
        (AwsSecretsManager, EtpKind::AwsSecretsManager, AwsSecretsManagerLease, aws_secrets_manager, into_aws_secrets_manager),
        (Keycloak, EtpKind::Keycloak, KeycloakLease, keycloak, into_keycloak),
        (Hydra, EtpKind::Hydra, HydraLease, hydra, into_hydra),
        (Authelia, EtpKind::Authelia, AutheliaLease, authelia, into_authelia),
        (Okta, EtpKind::Okta, OktaLease, okta, into_okta),
        (Auth0, EtpKind::Auth0, Auth0Lease, auth0, into_auth0),
        (EntraId, EtpKind::EntraId, EntraIdLease, entra_id, into_entra_id),
        (Cognito, EtpKind::Cognito, CognitoLease, cognito, into_cognito),
        (Oidc, EtpKind::Oidc, OidcLease, oidc, into_oidc),
        (DynamoDb, EtpKind::DynamoDb, DynamoDbLease, dynamodb, into_dynamodb),
        (Memcached, EtpKind::Memcached, MemcachedLease, memcached, into_memcached),
        (Postgres, EtpKind::Postgres, PostgresLease, postgres, into_postgres),
        (MySql, EtpKind::MySql, MysqlLease, mysql, into_mysql),
        (Nats, EtpKind::Nats, NatsLease, nats, into_nats),
    );
}
