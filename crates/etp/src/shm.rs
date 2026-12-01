//! Zero-parse `#[repr(C)]` flat offset-struct SHM image for compiled ETP registries (`aurora-etp::shm`).
//!
//! Eliminates runtime JSON/PEM/hex parsing from Dataplane hot reload:
//!
//! ```text
//!   control-worker (Process 1):
//!     &[EtpEntryConfig] ──► <kind>::compile() + optional async DNS seed_ip
//!                           └──► pack #[repr(C)] ShmEtpImageHeader + [ShmEtpSlot] + arena
//!                                                                              │
//!   crates/ffi (Process 2):                                                    ▼
//!     &[u8] SHM bank ──► ShmEtpImageReader (bounds check, 0 alloc, 0 JSON/PEM)
//!                           ├─ slot.fingerprint == existing ──► Arc::clone [0 decode]
//!                           └─ new / changed ──► Compiled<Kind>Config -> <Kind>Etp::from_compiled
//!
//!   SHM Binary Memory Layout:
//!   ┌─────────────────────────────────────────────────────────────────────────┐
//!   │ ShmEtpImageHeader (32B, #[repr(C)])                                     │
//!   ├─────────────────────────────────────────────────────────────────────────┤
//!   │ [ShmEtpSlot; slot_count] (144B/slot, #[repr(C)] inline ShmTlsHeader)    │
//!   ├─────────────────────────────────────────────────────────────────────────┤
//!   │ [ShmSliceRef; slice_count] (8B/ref: off + len into arena)               │
//!   ├─────────────────────────────────────────────────────────────────────────┤
//!   │ Arena bytes (id UTF-8, SNI, ALPN, DER certs/key, compact config fields) │
//!   └─────────────────────────────────────────────────────────────────────────┘
//! ```

use std::collections::{HashMap, HashSet};
use std::mem::{align_of, size_of};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;

use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTlsVersion};
use crate::error::EtpError;
use crate::registry::{EtpBackend, EtpInstance, EtpRegistry, warm_instance};
use crate::tls::{CompiledPrivateKeyKind, CompiledTlsConfig, CompiledTlsVerifyMode};

use crate::auth0::{Auth0Etp, Auth0EtpConfig};
use crate::authelia::{AutheliaEtp, AutheliaEtpConfig};
use crate::aws_elasticache::{AwsElastiCacheEtp, AwsElastiCacheEtpConfig};
use crate::aws_secrets_manager::{AwsSecretsManagerEtp, AwsSecretsManagerEtpConfig};
use crate::clickhouse::{ClickHouseEtp, ClickHouseEtpConfig};
use crate::cognito::{CognitoEtp, CognitoEtpConfig};
use crate::dragonfly::{DragonflyEtp, DragonflyEtpConfig};
use crate::dynamodb::{DynamoDbEtp, DynamoDbEtpConfig};
use crate::elasticsearch::{ElasticsearchEtp, ElasticsearchEtpConfig};
use crate::entra_id::{EntraIdEtp, EntraIdEtpConfig};
use crate::gcp_memorystore::{GcpMemorystoreEtp, GcpMemorystoreEtpConfig};
use crate::hydra::{HydraEtp, HydraEtpConfig};
use crate::kafka::{KafkaEtp, KafkaEtpConfig};
use crate::keycloak::{KeycloakEtp, KeycloakEtpConfig};
use crate::loki::{LokiEtp, LokiEtpConfig};
use crate::memcached::{MemcachedEtp, MemcachedEtpConfig};
use crate::mysql::{MysqlEtp, MysqlEtpConfig};
use crate::nats::{NatsEtp, NatsEtpConfig};
use crate::oidc::{OidcEtp, OidcEtpConfig};
use crate::okta::{OktaEtp, OktaEtpConfig};
use crate::otlp::{OtlpEtp, OtlpEtpConfig};
use crate::postgres::{PostgresEtp, PostgresEtpConfig};
use crate::redis::{RedisEtp, RedisEtpConfig};
use crate::s3::{S3Etp, S3EtpConfig};
use crate::statsd::{StatsdEtp, StatsdEtpConfig};
use crate::upstash::{UpstashEtp, UpstashEtpConfig};
use crate::valkey::{ValkeyEtp, ValkeyEtpConfig};
use crate::vault::{VaultEtp, VaultEtpConfig};

pub const SHM_ETP_MAGIC: u32 = 0x4554_5053; // "ETPS"
pub const SHM_ETP_VERSION: u32 = 1;

/// Relative offset+length slice inside the trailing SHM arena.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShmSliceRef {
    pub off: u32,
    pub len: u32,
}

const _: () = assert!(size_of::<ShmSliceRef>() == 8);
const _: () = assert!(align_of::<ShmSliceRef>() == 4);

/// Fixed `#[repr(C)]` precompiled TLS descriptor embedded directly in [`ShmEtpSlot`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ShmTlsHeader {
    pub pinned_sha256: [u64; 4],
    pub server_name: ShmSliceRef,
    pub client_key: ShmSliceRef,
    pub ca_slices_off: u32,
    pub ca_count: u32,
    pub client_cert_slices_off: u32,
    pub client_cert_count: u32,
    pub alpn_slices_off: u32,
    pub alpn_count: u32,
    pub enabled: u8,
    pub tls_version: u8,
    pub verify_mode: u8,
    pub key_kind: u8,
    pub server_name_is_override: u8,
    pub _pad: [u8; 3],
}

const _: () = assert!(size_of::<ShmTlsHeader>() == 80);
const _: () = assert!(align_of::<ShmTlsHeader>() == 8);

/// Fixed `#[repr(C)]` flat record describing one precompiled ETP inside SHM.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ShmEtpSlot {
    pub tls: ShmTlsHeader,
    pub fingerprint: u64,
    pub connect_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    pub seed_ip: [u8; 16],
    pub id: ShmSliceRef,
    pub payload: ShmSliceRef,
    pub pool_size: u32,
    pub kind: u8,
    pub has_seed_ip: u8,
    pub _pad0: [u8; 2],
}

const _: () = assert!(size_of::<ShmEtpSlot>() == 144);
const _: () = assert!(align_of::<ShmEtpSlot>() == 8);

/// File/bank header at byte 0 of a serialized [`ShmEtpSlot`] image.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ShmEtpImageHeader {
    pub magic: u32,
    pub version: u32,
    pub slot_count: u32,
    pub slice_count: u32,
    pub slots_off: u32,
    pub slices_off: u32,
    pub arena_off: u32,
    pub total_len: u32,
}

const _: () = assert!(size_of::<ShmEtpImageHeader>() == 32);
const _: () = assert!(align_of::<ShmEtpImageHeader>() == 4);

impl ShmSliceRef {
    #[inline(always)]
    const fn to_le(self) -> Self {
        Self {
            off: self.off.to_le(),
            len: self.len.to_le(),
        }
    }

    #[inline(always)]
    const fn from_le(self) -> Self {
        Self {
            off: u32::from_le(self.off),
            len: u32::from_le(self.len),
        }
    }
}

impl ShmTlsHeader {
    #[inline(always)]
    fn to_le(self) -> Self {
        Self {
            pinned_sha256: self.pinned_sha256.map(u64::to_le),
            server_name: self.server_name.to_le(),
            client_key: self.client_key.to_le(),
            ca_slices_off: self.ca_slices_off.to_le(),
            ca_count: self.ca_count.to_le(),
            client_cert_slices_off: self.client_cert_slices_off.to_le(),
            client_cert_count: self.client_cert_count.to_le(),
            alpn_slices_off: self.alpn_slices_off.to_le(),
            alpn_count: self.alpn_count.to_le(),
            ..self
        }
    }

    #[inline(always)]
    fn from_le(self) -> Self {
        Self {
            pinned_sha256: self.pinned_sha256.map(u64::from_le),
            server_name: self.server_name.from_le(),
            client_key: self.client_key.from_le(),
            ca_slices_off: u32::from_le(self.ca_slices_off),
            ca_count: u32::from_le(self.ca_count),
            client_cert_slices_off: u32::from_le(self.client_cert_slices_off),
            client_cert_count: u32::from_le(self.client_cert_count),
            alpn_slices_off: u32::from_le(self.alpn_slices_off),
            alpn_count: u32::from_le(self.alpn_count),
            ..self
        }
    }
}

impl ShmEtpSlot {
    #[inline(always)]
    fn to_le(self) -> Self {
        Self {
            tls: self.tls.to_le(),
            fingerprint: self.fingerprint.to_le(),
            connect_timeout_ms: self.connect_timeout_ms.to_le(),
            idle_timeout_ms: self.idle_timeout_ms.to_le(),
            id: self.id.to_le(),
            payload: self.payload.to_le(),
            pool_size: self.pool_size.to_le(),
            ..self
        }
    }

    #[inline(always)]
    fn from_le(self) -> Self {
        Self {
            tls: self.tls.from_le(),
            fingerprint: u64::from_le(self.fingerprint),
            connect_timeout_ms: u64::from_le(self.connect_timeout_ms),
            idle_timeout_ms: u64::from_le(self.idle_timeout_ms),
            id: self.id.from_le(),
            payload: self.payload.from_le(),
            pool_size: u32::from_le(self.pool_size),
            ..self
        }
    }
}

impl ShmEtpImageHeader {
    #[inline(always)]
    const fn to_le(self) -> Self {
        Self {
            magic: self.magic.to_le(),
            version: self.version.to_le(),
            slot_count: self.slot_count.to_le(),
            slice_count: self.slice_count.to_le(),
            slots_off: self.slots_off.to_le(),
            slices_off: self.slices_off.to_le(),
            arena_off: self.arena_off.to_le(),
            total_len: self.total_len.to_le(),
        }
    }

    #[inline(always)]
    const fn from_le(self) -> Self {
        Self {
            magic: u32::from_le(self.magic),
            version: u32::from_le(self.version),
            slot_count: u32::from_le(self.slot_count),
            slice_count: u32::from_le(self.slice_count),
            slots_off: u32::from_le(self.slots_off),
            slices_off: u32::from_le(self.slices_off),
            arena_off: u32::from_le(self.arena_off),
            total_len: u32::from_le(self.total_len),
        }
    }
}

const fn encode_kind(kind: EtpKind) -> u8 {
    match kind {
        EtpKind::Redis => 0,
        EtpKind::ClickHouse => 1,
        EtpKind::S3 => 2,
        EtpKind::Loki => 3,
        EtpKind::Elasticsearch => 4,
        EtpKind::Otlp => 5,
        EtpKind::Kafka => 6,
        EtpKind::Statsd => 7,
        EtpKind::Vault => 8,
        EtpKind::AwsSecretsManager => 9,
        EtpKind::Keycloak => 10,
        EtpKind::Hydra => 11,
        EtpKind::Authelia => 12,
        EtpKind::Okta => 13,
        EtpKind::Auth0 => 14,
        EtpKind::EntraId => 15,
        EtpKind::Cognito => 16,
        EtpKind::Oidc => 17,
        EtpKind::DynamoDb => 18,
        EtpKind::Memcached => 19,
        EtpKind::Postgres => 20,
        EtpKind::MySql => 21,
        EtpKind::Nats => 22,
        EtpKind::Valkey => 23,
        EtpKind::Dragonfly => 24,
        EtpKind::AwsElastiCache => 25,
        EtpKind::GcpMemorystore => 26,
        EtpKind::Upstash => 27,
    }
}

const fn decode_kind(tag: u8) -> Option<EtpKind> {
    match tag {
        0 => Some(EtpKind::Redis),
        1 => Some(EtpKind::ClickHouse),
        2 => Some(EtpKind::S3),
        3 => Some(EtpKind::Loki),
        4 => Some(EtpKind::Elasticsearch),
        5 => Some(EtpKind::Otlp),
        6 => Some(EtpKind::Kafka),
        7 => Some(EtpKind::Statsd),
        8 => Some(EtpKind::Vault),
        9 => Some(EtpKind::AwsSecretsManager),
        10 => Some(EtpKind::Keycloak),
        11 => Some(EtpKind::Hydra),
        12 => Some(EtpKind::Authelia),
        13 => Some(EtpKind::Okta),
        14 => Some(EtpKind::Auth0),
        15 => Some(EtpKind::EntraId),
        16 => Some(EtpKind::Cognito),
        17 => Some(EtpKind::Oidc),
        18 => Some(EtpKind::DynamoDb),
        19 => Some(EtpKind::Memcached),
        20 => Some(EtpKind::Postgres),
        21 => Some(EtpKind::MySql),
        22 => Some(EtpKind::Nats),
        23 => Some(EtpKind::Valkey),
        24 => Some(EtpKind::Dragonfly),
        25 => Some(EtpKind::AwsElastiCache),
        26 => Some(EtpKind::GcpMemorystore),
        27 => Some(EtpKind::Upstash),
        _ => None,
    }
}

const fn encode_tls_version(v: EtpTlsVersion) -> u8 {
    match v {
        EtpTlsVersion::Auto => 0,
        EtpTlsVersion::Tls12 => 1,
        EtpTlsVersion::Tls13 => 2,
    }
}

const fn decode_tls_version(v: u8) -> Option<EtpTlsVersion> {
    match v {
        0 => Some(EtpTlsVersion::Auto),
        1 => Some(EtpTlsVersion::Tls12),
        2 => Some(EtpTlsVersion::Tls13),
        _ => None,
    }
}

#[inline]
fn read_unaligned_struct<T: Copy>(bytes: &[u8], offset: usize) -> Result<T, EtpError> {
    let end = offset
        .checked_add(size_of::<T>())
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| EtpError::Config("SHM ETP image truncated".to_string()))?;
    // SAFETY: bounds verified above for `size_of::<T>()` bytes; `read_unaligned` handles arbitrary slice alignment.
    let val = unsafe { std::ptr::read_unaligned(bytes[offset..end].as_ptr().cast::<T>()) };
    Ok(val)
}

#[derive(Debug, Clone)]
pub enum CompiledEtpPayload {
    Redis(RedisEtpConfig),
    Valkey(ValkeyEtpConfig),
    Dragonfly(DragonflyEtpConfig),
    AwsElastiCache(AwsElastiCacheEtpConfig),
    GcpMemorystore(GcpMemorystoreEtpConfig),
    Upstash(UpstashEtpConfig),
    ClickHouse(ClickHouseEtpConfig),
    S3(S3EtpConfig),
    Loki(LokiEtpConfig),
    Elasticsearch(ElasticsearchEtpConfig),
    Otlp(OtlpEtpConfig),
    Kafka(KafkaEtpConfig),
    Statsd(StatsdEtpConfig),
    Vault(VaultEtpConfig),
    AwsSecretsManager(AwsSecretsManagerEtpConfig),
    Keycloak(KeycloakEtpConfig),
    Hydra(HydraEtpConfig),
    Authelia(AutheliaEtpConfig),
    Okta(OktaEtpConfig),
    Auth0(Auth0EtpConfig),
    EntraId(EntraIdEtpConfig),
    Cognito(CognitoEtpConfig),
    Oidc(OidcEtpConfig),
    DynamoDb(DynamoDbEtpConfig),
    Memcached(MemcachedEtpConfig),
    Postgres(PostgresEtpConfig),
    MySql(MysqlEtpConfig),
    Nats(NatsEtpConfig),
}

/// Complete compiled configuration produced by each provider's own `compile()` in `control-worker`.
#[derive(Debug, Clone)]
pub struct CompiledEtpEntry {
    pub id: String,
    pub kind: EtpKind,
    pub fingerprint: u64,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    pub seed_ip: Option<[u8; 16]>,
    pub payload: CompiledEtpPayload,
}

#[cold]
#[inline(never)]
fn compile_arm<Cfg>(
    entry: &EtpEntryConfig,
    compile: fn(&EtpEntryConfig) -> Result<Cfg, EtpError>,
    take_tls: fn(&mut Cfg) -> Option<CompiledTlsConfig>,
    wrap: fn(Cfg) -> CompiledEtpPayload,
) -> Result<(Option<CompiledTlsConfig>, CompiledEtpPayload), EtpError> {
    let mut cfg = compile(entry)?;
    let tls = take_tls(&mut cfg);
    Ok((tls, wrap(cfg)))
}

#[cold]
#[inline(never)]
fn instantiate_arm<Cfg: serde::de::DeserializeOwned, T>(
    payload: &[u8],
    id: &str,
    tls: Option<CompiledTlsConfig>,
    seed_ip: Option<[u8; 16]>,
    attach: fn(&mut Cfg, Option<CompiledTlsConfig>, Option<[u8; 16]>),
    from_compiled: fn(Cfg) -> Result<T, EtpError>,
) -> Result<Arc<T>, EtpError> {
    let mut cfg: Cfg = decode_payload(payload, id)?;
    attach(&mut cfg, tls, seed_ip);
    Ok(Arc::new(from_compiled(cfg)?))
}

impl CompiledEtpEntry {
    /// Compiles one [`EtpEntryConfig`] by dispatching strictly to the owning subfolder's `compile()`.
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        let fp = entry.fingerprint();
        let (tls, payload) = match entry.kind {
            EtpKind::Redis => compile_arm(entry, RedisEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Redis)?,
            EtpKind::Valkey => compile_arm(entry, ValkeyEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Valkey)?,
            EtpKind::Dragonfly => compile_arm(entry, DragonflyEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Dragonfly)?,
            EtpKind::AwsElastiCache => compile_arm(entry, AwsElastiCacheEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::AwsElastiCache)?,
            EtpKind::GcpMemorystore => compile_arm(entry, GcpMemorystoreEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::GcpMemorystore)?,
            EtpKind::Upstash => compile_arm(entry, UpstashEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Upstash)?,
            EtpKind::ClickHouse => compile_arm(entry, ClickHouseEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::ClickHouse)?,
            EtpKind::S3 => compile_arm(entry, S3EtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::S3)?,
            EtpKind::Loki => compile_arm(entry, LokiEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Loki)?,
            EtpKind::Elasticsearch => compile_arm(entry, ElasticsearchEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Elasticsearch)?,
            EtpKind::Otlp => compile_arm(entry, OtlpEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Otlp)?,
            EtpKind::Kafka => compile_arm(entry, KafkaEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Kafka)?,
            EtpKind::Statsd => compile_arm(entry, StatsdEtpConfig::compile, |_| None, CompiledEtpPayload::Statsd)?,
            EtpKind::Vault => compile_arm(entry, VaultEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Vault)?,
            EtpKind::AwsSecretsManager => compile_arm(entry, AwsSecretsManagerEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::AwsSecretsManager)?,
            EtpKind::Keycloak => compile_arm(entry, KeycloakEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Keycloak)?,
            EtpKind::Hydra => compile_arm(entry, HydraEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Hydra)?,
            EtpKind::Authelia => compile_arm(entry, AutheliaEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Authelia)?,
            EtpKind::Okta => compile_arm(entry, OktaEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Okta)?,
            EtpKind::Auth0 => compile_arm(entry, Auth0EtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Auth0)?,
            EtpKind::EntraId => compile_arm(entry, EntraIdEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::EntraId)?,
            EtpKind::Cognito => compile_arm(entry, CognitoEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Cognito)?,
            EtpKind::Oidc => compile_arm(entry, OidcEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Oidc)?,
            EtpKind::DynamoDb => compile_arm(entry, DynamoDbEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::DynamoDb)?,
            EtpKind::Memcached => compile_arm(entry, MemcachedEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Memcached)?,
            EtpKind::Postgres => compile_arm(entry, PostgresEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Postgres)?,
            EtpKind::MySql => compile_arm(entry, MysqlEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::MySql)?,
            EtpKind::Nats => compile_arm(entry, NatsEtpConfig::compile, |c| c.tls.take(), CompiledEtpPayload::Nats)?,
        };

        Ok(Self {
            id: entry.id.clone(),
            kind: entry.kind,
            fingerprint: fp,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
            payload,
        })
    }

    /// Returns `(host, port)` target for optional control-worker DNS seed pre-resolution.
    pub fn primary_host_port(&self) -> Option<(&str, u16)> {
        match &self.payload {
            CompiledEtpPayload::Redis(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Valkey(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Dragonfly(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::AwsElastiCache(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::GcpMemorystore(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Upstash(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::ClickHouse(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::S3(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Loki(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Elasticsearch(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Otlp(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Kafka(c) => c
                .resolved_brokers
                .first()
                .map(|(h, p)| (h.as_str(), *p)),
            CompiledEtpPayload::Statsd(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Vault(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::AwsSecretsManager(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Keycloak(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Hydra(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Authelia(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Okta(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Auth0(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::EntraId(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Cognito(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Oidc(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::DynamoDb(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Memcached(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Postgres(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::MySql(c) => Some((&c.host, c.port)),
            CompiledEtpPayload::Nats(c) => Some((&c.host, c.port)),
        }
    }

    fn encode_payload_bytes(&self) -> Result<Vec<u8>, EtpError> {
        let encoded = match &self.payload {
            CompiledEtpPayload::Redis(c) => bincode::serialize(c),
            CompiledEtpPayload::Valkey(c) => bincode::serialize(c),
            CompiledEtpPayload::Dragonfly(c) => bincode::serialize(c),
            CompiledEtpPayload::AwsElastiCache(c) => bincode::serialize(c),
            CompiledEtpPayload::GcpMemorystore(c) => bincode::serialize(c),
            CompiledEtpPayload::Upstash(c) => bincode::serialize(c),
            CompiledEtpPayload::ClickHouse(c) => bincode::serialize(c),
            CompiledEtpPayload::S3(c) => bincode::serialize(c),
            CompiledEtpPayload::Loki(c) => bincode::serialize(c),
            CompiledEtpPayload::Elasticsearch(c) => bincode::serialize(c),
            CompiledEtpPayload::Otlp(c) => bincode::serialize(c),
            CompiledEtpPayload::Kafka(c) => bincode::serialize(c),
            CompiledEtpPayload::Statsd(c) => bincode::serialize(c),
            CompiledEtpPayload::Vault(c) => bincode::serialize(c),
            CompiledEtpPayload::AwsSecretsManager(c) => bincode::serialize(c),
            CompiledEtpPayload::Keycloak(c) => bincode::serialize(c),
            CompiledEtpPayload::Hydra(c) => bincode::serialize(c),
            CompiledEtpPayload::Authelia(c) => bincode::serialize(c),
            CompiledEtpPayload::Okta(c) => bincode::serialize(c),
            CompiledEtpPayload::Auth0(c) => bincode::serialize(c),
            CompiledEtpPayload::EntraId(c) => bincode::serialize(c),
            CompiledEtpPayload::Cognito(c) => bincode::serialize(c),
            CompiledEtpPayload::Oidc(c) => bincode::serialize(c),
            CompiledEtpPayload::DynamoDb(c) => bincode::serialize(c),
            CompiledEtpPayload::Memcached(c) => bincode::serialize(c),
            CompiledEtpPayload::Postgres(c) => bincode::serialize(c),
            CompiledEtpPayload::MySql(c) => bincode::serialize(c),
            CompiledEtpPayload::Nats(c) => bincode::serialize(c),
        };
        encoded.map_err(|e| EtpError::Config(format!("Failed to encode compiled ETP '{}': {e}", self.id)))
    }
}

/// Resolves a DNS hostname into a 16-byte LE encoded `aurora_engine::lut::ip` seed IP
/// with a strict timeout; IP literals skip lookup (`None`).
pub async fn resolve_dns_seed_ip(host: &str, port: u16) -> Option<[u8; 16]> {
    let clean = host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim());
    if clean.parse::<IpAddr>().is_ok() {
        return None;
    }
    let resolved = tokio::time::timeout(
        Duration::from_millis(500),
        tokio::net::lookup_host((clean, port)),
    )
    .await
    .ok()?
    .ok()?
    .next()?;
    let encoded = aurora_engine::lut::ip::encode_ip_u128(resolved.ip());
    Some(encoded.to_le_bytes())
}

/// Synchronously compiles `entries` (calling each provider's `compile()`) and packs them into
/// the flat `#[repr(C)]` SHM binary image (`seed_ip` unset).
pub fn compile_etps_to_shm(entries: &[EtpEntryConfig]) -> Result<Vec<u8>, EtpError> {
    let mut compiled = Vec::with_capacity(entries.len());
    let mut seen = HashSet::with_capacity(entries.len());
    for entry in entries {
        if !seen.insert(entry.id.as_str()) {
            return Err(EtpError::Config(format!(
                "Duplicate ETP entry id '{}'",
                entry.id
            )));
        }
        compiled.push(CompiledEtpEntry::compile(entry)?);
    }
    pack_compiled_etps(&compiled)
}

/// Asynchronously compiles `entries` AND pre-resolves hostname `seed_ip` values concurrently
/// inside `control-worker` before packing the flat `#[repr(C)]` SHM image.
pub async fn compile_etps_to_shm_with_dns(entries: &[EtpEntryConfig]) -> Result<Vec<u8>, EtpError> {
    let mut compiled = Vec::with_capacity(entries.len());
    let mut seen = HashSet::with_capacity(entries.len());
    for entry in entries {
        if !seen.insert(entry.id.as_str()) {
            return Err(EtpError::Config(format!(
                "Duplicate ETP entry id '{}'",
                entry.id
            )));
        }
        compiled.push(CompiledEtpEntry::compile(entry)?);
    }

    let mut set = JoinSet::new();
    for (idx, item) in compiled.iter().enumerate() {
        if let Some((host, port)) = item.primary_host_port() {
            let host_owned = host.to_string();
            set.spawn(async move { (idx, resolve_dns_seed_ip(&host_owned, port).await) });
        }
    }
    while let Some(joined) = set.join_next().await {
        if let Ok((idx, seed)) = joined {
            compiled[idx].seed_ip = seed;
        }
    }

    pack_compiled_etps(&compiled)
}

/// Packs precompiled [`CompiledEtpEntry`] items into the flat `#[repr(C)]` SHM image bytes.
pub fn pack_compiled_etps(entries: &[CompiledEtpEntry]) -> Result<Vec<u8>, EtpError> {
    let mut arena: Vec<u8> = Vec::with_capacity(entries.len() * 256);
    let mut slices: Vec<ShmSliceRef> = Vec::with_capacity(entries.len() * 4);
    let mut slots: Vec<ShmEtpSlot> = Vec::with_capacity(entries.len());

    let push_bytes = |arena: &mut Vec<u8>, bytes: &[u8]| -> Result<ShmSliceRef, EtpError> {
        let off = u32::try_from(arena.len())
            .map_err(|_| EtpError::Config("SHM ETP arena exceeds u32 offset".to_string()))?;
        let len = u32::try_from(bytes.len())
            .map_err(|_| EtpError::Config("SHM ETP item exceeds u32 length".to_string()))?;
        arena.extend_from_slice(bytes);
        Ok(ShmSliceRef { off, len })
    };

    for entry in entries {
        let id_ref = push_bytes(&mut arena, entry.id.as_bytes())?;
        let payload_bytes = entry.encode_payload_bytes()?;
        let payload_ref = push_bytes(&mut arena, &payload_bytes)?;

        let tls_hdr = if let Some(ref tls) = entry.tls {
            let server_name = push_bytes(&mut arena, tls.server_name.as_bytes())?;
            let (key_kind, client_key) = match &tls.client_key {
                Some((kind, bytes)) => (*kind as u8 + 1, push_bytes(&mut arena, bytes)?),
                None => (0u8, ShmSliceRef::default()),
            };

            let (verify_mode, pinned_sha256, ca_slices_off, ca_count) = match &tls.verify_mode {
                CompiledTlsVerifyMode::WebPkiDefaults => (0u8, [0u64; 4], 0u32, 0u32),
                CompiledTlsVerifyMode::CustomCaDer(certs) => {
                    let off = u32::try_from(slices.len())
                        .map_err(|_| EtpError::Config("SHM slice table overflow".to_string()))?;
                    for der in certs {
                        let s = push_bytes(&mut arena, der)?;
                        slices.push(s);
                    }
                    let cnt = u32::try_from(certs.len())
                        .map_err(|_| EtpError::Config("Too many CA certs in ETP".to_string()))?;
                    (1u8, [0u64; 4], off, cnt)
                }
                CompiledTlsVerifyMode::PinnedSha256(words) => (2u8, *words, 0u32, 0u32),
                CompiledTlsVerifyMode::InsecureSkipVerify => (3u8, [0u64; 4], 0u32, 0u32),
            };

            let client_cert_slices_off = u32::try_from(slices.len())
                .map_err(|_| EtpError::Config("SHM slice table overflow".to_string()))?;
            for der in &tls.client_certs_der {
                let s = push_bytes(&mut arena, der)?;
                slices.push(s);
            }
            let client_cert_count = u32::try_from(tls.client_certs_der.len())
                .map_err(|_| EtpError::Config("Too many client certs in ETP".to_string()))?;

            let alpn_slices_off = u32::try_from(slices.len())
                .map_err(|_| EtpError::Config("SHM slice table overflow".to_string()))?;
            for proto in &tls.alpn_protocols {
                let s = push_bytes(&mut arena, proto)?;
                slices.push(s);
            }
            let alpn_count = u32::try_from(tls.alpn_protocols.len())
                .map_err(|_| EtpError::Config("Too many ALPN protocols in ETP".to_string()))?;

            ShmTlsHeader {
                pinned_sha256,
                server_name,
                client_key,
                ca_slices_off,
                ca_count,
                client_cert_slices_off,
                client_cert_count,
                alpn_slices_off,
                alpn_count,
                enabled: 1,
                tls_version: encode_tls_version(tls.tls_version),
                verify_mode,
                key_kind,
                server_name_is_override: u8::from(tls.server_name_is_override),
                _pad: [0; 3],
            }
        } else {
            ShmTlsHeader::default()
        };

        slots.push(ShmEtpSlot {
            tls: tls_hdr,
            fingerprint: entry.fingerprint,
            connect_timeout_ms: entry.pool.connect_timeout_ms,
            idle_timeout_ms: entry.pool.idle_timeout_ms,
            seed_ip: entry.seed_ip.unwrap_or([0; 16]),
            id: id_ref,
            payload: payload_ref,
            pool_size: u32::try_from(entry.pool.pool_size).unwrap_or(u32::MAX),
            kind: encode_kind(entry.kind),
            has_seed_ip: u8::from(entry.seed_ip.is_some()),
            _pad0: [0; 2],
        });
    }

    let slots_off = size_of::<ShmEtpImageHeader>();
    let slices_off = slots_off + slots.len() * size_of::<ShmEtpSlot>();
    let arena_off = slices_off + slices.len() * size_of::<ShmSliceRef>();
    let total_len = arena_off + arena.len();

    let hdr = ShmEtpImageHeader {
        magic: SHM_ETP_MAGIC,
        version: SHM_ETP_VERSION,
        slot_count: u32::try_from(slots.len())
            .map_err(|_| EtpError::Config("Too many ETP slots".to_string()))?,
        slice_count: u32::try_from(slices.len())
            .map_err(|_| EtpError::Config("Too many ETP slices".to_string()))?,
        slots_off: u32::try_from(slots_off)
            .map_err(|_| EtpError::Config("SHM slots offset overflow".to_string()))?,
        slices_off: u32::try_from(slices_off)
            .map_err(|_| EtpError::Config("SHM slices offset overflow".to_string()))?,
        arena_off: u32::try_from(arena_off)
            .map_err(|_| EtpError::Config("SHM arena offset overflow".to_string()))?,
        total_len: u32::try_from(total_len)
            .map_err(|_| EtpError::Config("SHM image exceeds u32 size".to_string()))?,
    }
    .to_le();

    let mut out = Vec::with_capacity(total_len);
    // SAFETY: Plain `#[repr(C)]` POD header with canonical little-endian fields and zero padding.
    let hdr_bytes = unsafe {
        std::slice::from_raw_parts((&hdr as *const ShmEtpImageHeader).cast::<u8>(), size_of::<ShmEtpImageHeader>())
    };
    out.extend_from_slice(hdr_bytes);
    for slot in &slots {
        let slot_le = slot.to_le();
        // SAFETY: Plain `#[repr(C)]` POD slot struct; all fields including `_pad0` & `_pad` initialized.
        let slot_bytes = unsafe {
            std::slice::from_raw_parts((&slot_le as *const ShmEtpSlot).cast::<u8>(), size_of::<ShmEtpSlot>())
        };
        out.extend_from_slice(slot_bytes);
    }
    for sref in &slices {
        let sref_le = sref.to_le();
        // SAFETY: Plain `#[repr(C)]` POD slice descriptor with canonical LE fields.
        let ref_bytes = unsafe {
            std::slice::from_raw_parts((&sref_le as *const ShmSliceRef).cast::<u8>(), size_of::<ShmSliceRef>())
        };
        out.extend_from_slice(ref_bytes);
    }
    out.extend_from_slice(&arena);
    Ok(out)
}

/// Bounds-validated zero-copy reader over a flat `#[repr(C)]` ETP SHM byte image.
pub struct ShmEtpImageReader<'a> {
    bytes: &'a [u8],
    pub header: ShmEtpImageHeader,
}

impl<'a> ShmEtpImageReader<'a> {
    /// Validates image header and section offsets upfront without allocating.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, EtpError> {
        let header = read_unaligned_struct::<ShmEtpImageHeader>(bytes, 0)?.from_le();
        if header.magic != SHM_ETP_MAGIC {
            return Err(EtpError::Config(format!(
                "Invalid SHM ETP image magic: 0x{:08x}",
                header.magic
            )));
        }
        if header.version != SHM_ETP_VERSION {
            return Err(EtpError::Config(format!(
                "Unsupported SHM ETP image version: {}",
                header.version
            )));
        }
        if (header.total_len as usize) > bytes.len() {
            return Err(EtpError::Config("SHM ETP image truncated vs header total_len".to_string()));
        }
        let slots_end = (header.slots_off as usize)
            .checked_add((header.slot_count as usize) * size_of::<ShmEtpSlot>())
            .filter(|&e| e <= header.slices_off as usize)
            .ok_or_else(|| EtpError::Config("Invalid SHM ETP slots section bounds".to_string()))?;
        let _ = slots_end;
        let slices_end = (header.slices_off as usize)
            .checked_add((header.slice_count as usize) * size_of::<ShmSliceRef>())
            .filter(|&e| e <= header.arena_off as usize)
            .ok_or_else(|| EtpError::Config("Invalid SHM ETP slices section bounds".to_string()))?;
        let _ = slices_end;
        if (header.arena_off as usize) > (header.total_len as usize) {
            return Err(EtpError::Config("Invalid SHM ETP arena offset".to_string()));
        }
        Ok(Self { bytes, header })
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.header.slot_count as usize
    }

    pub fn slot(&self, idx: usize) -> Result<ShmEtpSlot, EtpError> {
        if idx >= self.slot_count() {
            return Err(EtpError::Config("SHM ETP slot index out of bounds".to_string()));
        }
        let off = (self.header.slots_off as usize) + idx * size_of::<ShmEtpSlot>();
        Ok(read_unaligned_struct::<ShmEtpSlot>(self.bytes, off)?.from_le())
    }

    #[inline]
    pub fn arena_slice(&self, sref: ShmSliceRef) -> Result<&'a [u8], EtpError> {
        let start = (self.header.arena_off as usize)
            .checked_add(sref.off as usize)
            .ok_or_else(|| EtpError::Config("SHM arena offset overflow".to_string()))?;
        let bound = self.bytes.len().min(self.header.total_len as usize);
        let end = start
            .checked_add(sref.len as usize)
            .filter(|&e| e <= bound)
            .ok_or_else(|| EtpError::Config("SHM arena slice out of bounds".to_string()))?;
        self.bytes
            .get(start..end)
            .ok_or_else(|| EtpError::Config("SHM arena slice out of bounds".to_string()))
    }

    pub fn slice_table_entry(&self, table_idx: u32) -> Result<ShmSliceRef, EtpError> {
        if table_idx >= self.header.slice_count {
            return Err(EtpError::Config("SHM slice table index out of bounds".to_string()));
        }
        let off = (self.header.slices_off as usize) + (table_idx as usize) * size_of::<ShmSliceRef>();
        Ok(read_unaligned_struct::<ShmSliceRef>(self.bytes, off)?.from_le())
    }

    pub fn slot_id(&self, slot: &ShmEtpSlot) -> Result<&'a str, EtpError> {
        let raw = self.arena_slice(slot.id)?;
        std::str::from_utf8(raw)
            .map_err(|e| EtpError::Config(format!("Invalid UTF-8 id in SHM ETP slot: {e}")))
    }

    fn decode_tls(&self, tls: &ShmTlsHeader) -> Result<Option<CompiledTlsConfig>, EtpError> {
        if tls.enabled == 0 {
            return Ok(None);
        }
        let tls_version = decode_tls_version(tls.tls_version)
            .ok_or_else(|| EtpError::Tls("Invalid TLS version tag in SHM".to_string()))?;
        let server_name_bytes = self.arena_slice(tls.server_name)?;
        let server_name = std::str::from_utf8(server_name_bytes)
            .map_err(|e| EtpError::Tls(format!("Invalid UTF-8 SNI in SHM: {e}")))?
            .to_string();

        let verify_mode = match tls.verify_mode {
            0 => CompiledTlsVerifyMode::WebPkiDefaults,
            1 => {
                let mut cas = Vec::with_capacity(tls.ca_count as usize);
                for i in 0..tls.ca_count {
                    let idx = tls.ca_slices_off.checked_add(i).ok_or_else(|| {
                        EtpError::Tls("CA slice index overflow in SHM".to_string())
                    })?;
                    let sref = self.slice_table_entry(idx)?;
                    cas.push(self.arena_slice(sref)?.to_vec());
                }
                CompiledTlsVerifyMode::CustomCaDer(cas)
            }
            2 => CompiledTlsVerifyMode::PinnedSha256(tls.pinned_sha256),
            3 => CompiledTlsVerifyMode::InsecureSkipVerify,
            other => {
                return Err(EtpError::Tls(format!(
                    "Invalid TLS verify_mode {other} in SHM"
                )));
            }
        };

        let mut client_certs_der = Vec::with_capacity(tls.client_cert_count as usize);
        for i in 0..tls.client_cert_count {
            let idx = tls
                .client_cert_slices_off
                .checked_add(i)
                .ok_or_else(|| EtpError::Tls("Client cert slice index overflow".to_string()))?;
            let sref = self.slice_table_entry(idx)?;
            client_certs_der.push(self.arena_slice(sref)?.to_vec());
        }

        let client_key = if tls.key_kind == 0 {
            None
        } else {
            let k = CompiledPrivateKeyKind::from_u8(tls.key_kind - 1)
                .ok_or_else(|| EtpError::Tls("Invalid client key kind tag in SHM".to_string()))?;
            let der = self.arena_slice(tls.client_key)?.to_vec();
            Some((k, der))
        };

        let mut alpn_protocols = Vec::with_capacity(tls.alpn_count as usize);
        for i in 0..tls.alpn_count {
            let idx = tls
                .alpn_slices_off
                .checked_add(i)
                .ok_or_else(|| EtpError::Tls("ALPN slice index overflow".to_string()))?;
            let sref = self.slice_table_entry(idx)?;
            alpn_protocols.push(self.arena_slice(sref)?.to_vec());
        }

        Ok(Some(CompiledTlsConfig {
            server_name,
            server_name_is_override: tls.server_name_is_override != 0,
            tls_version,
            verify_mode,
            client_certs_der,
            client_key,
            alpn_protocols,
        }))
    }

    /// Instantiates an [`EtpInstance`] directly from a SHM slot without JSON or PEM parsing.
    pub fn instantiate_slot(&self, slot: &ShmEtpSlot) -> Result<EtpInstance, EtpError> {
        let id = self.slot_id(slot)?.to_string();
        let kind = decode_kind(slot.kind)
            .ok_or_else(|| EtpError::Config(format!("Unknown SHM ETP kind tag {}", slot.kind)))?;
        let pool_settings = EtpPoolSettings {
            pool_size: slot.pool_size as usize,
            connect_timeout_ms: slot.connect_timeout_ms,
            idle_timeout_ms: slot.idle_timeout_ms,
        };
        let tls = self.decode_tls(&slot.tls)?;
        let seed_ip = if slot.has_seed_ip != 0 {
            Some(slot.seed_ip)
        } else {
            None
        };
        let payload = self.arena_slice(slot.payload)?;

        let backend = match kind {
            EtpKind::Redis => EtpBackend::Redis(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut RedisEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, RedisEtp::from_compiled)?),
            EtpKind::Valkey => EtpBackend::Valkey(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut ValkeyEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, ValkeyEtp::from_compiled)?),
            EtpKind::Dragonfly => EtpBackend::Dragonfly(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut DragonflyEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, DragonflyEtp::from_compiled)?),
            EtpKind::AwsElastiCache => EtpBackend::AwsElastiCache(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut AwsElastiCacheEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, AwsElastiCacheEtp::from_compiled)?),
            EtpKind::GcpMemorystore => EtpBackend::GcpMemorystore(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut GcpMemorystoreEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, GcpMemorystoreEtp::from_compiled)?),
            EtpKind::Upstash => EtpBackend::Upstash(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut UpstashEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, UpstashEtp::from_compiled)?),
            EtpKind::ClickHouse => EtpBackend::ClickHouse(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut ClickHouseEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, ClickHouseEtp::from_compiled)?),
            EtpKind::S3 => EtpBackend::S3(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut S3EtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, S3Etp::from_compiled)?),
            EtpKind::Loki => EtpBackend::Loki(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut LokiEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, LokiEtp::from_compiled)?),
            EtpKind::Elasticsearch => EtpBackend::Elasticsearch(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut ElasticsearchEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, ElasticsearchEtp::from_compiled)?),
            EtpKind::Otlp => EtpBackend::Otlp(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut OtlpEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, OtlpEtp::from_compiled)?),
            EtpKind::Kafka => EtpBackend::Kafka(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut KafkaEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, KafkaEtp::from_compiled)?),
            EtpKind::Statsd => EtpBackend::Statsd(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut StatsdEtpConfig, _, s| { c.seed_ip = s; }, StatsdEtp::from_compiled)?),
            EtpKind::Vault => EtpBackend::Vault(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut VaultEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, VaultEtp::from_compiled)?),
            EtpKind::AwsSecretsManager => EtpBackend::AwsSecretsManager(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut AwsSecretsManagerEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, AwsSecretsManagerEtp::from_compiled)?),
            EtpKind::Keycloak => EtpBackend::Keycloak(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut KeycloakEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, KeycloakEtp::from_compiled)?),
            EtpKind::Hydra => EtpBackend::Hydra(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut HydraEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, HydraEtp::from_compiled)?),
            EtpKind::Authelia => EtpBackend::Authelia(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut AutheliaEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, AutheliaEtp::from_compiled)?),
            EtpKind::Okta => EtpBackend::Okta(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut OktaEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, OktaEtp::from_compiled)?),
            EtpKind::Auth0 => EtpBackend::Auth0(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut Auth0EtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, Auth0Etp::from_compiled)?),
            EtpKind::EntraId => EtpBackend::EntraId(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut EntraIdEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, EntraIdEtp::from_compiled)?),
            EtpKind::Cognito => EtpBackend::Cognito(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut CognitoEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, CognitoEtp::from_compiled)?),
            EtpKind::Oidc => EtpBackend::Oidc(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut OidcEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, OidcEtp::from_compiled)?),
            EtpKind::DynamoDb => EtpBackend::DynamoDb(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut DynamoDbEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, DynamoDbEtp::from_compiled)?),
            EtpKind::Memcached => EtpBackend::Memcached(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut MemcachedEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, MemcachedEtp::from_compiled)?),
            EtpKind::Postgres => EtpBackend::Postgres(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut PostgresEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, PostgresEtp::from_compiled)?),
            EtpKind::MySql => EtpBackend::MySql(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut MysqlEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, MysqlEtp::from_compiled)?),
            EtpKind::Nats => EtpBackend::Nats(instantiate_arm(payload, &id, tls, seed_ip, |c: &mut NatsEtpConfig, t, s| { c.tls = t; c.seed_ip = s; }, NatsEtp::from_compiled)?),
        };

        Ok(EtpInstance {
            id,
            kind,
            fingerprint: slot.fingerprint,
            pool: pool_settings,
            backend,
        })
    }
}

fn decode_payload<T: serde::de::DeserializeOwned>(bytes: &[u8], id: &str) -> Result<T, EtpError> {
    bincode::deserialize(bytes)
        .map_err(|e| EtpError::Config(format!("Failed to decode SHM ETP '{id}' payload: {e}")))
}

/// Builds an [`EtpRegistry`] synchronously from a precompiled `#[repr(C)]` SHM ETP image.
pub fn build_registry_from_shm(image_bytes: &[u8]) -> Result<EtpRegistry, EtpError> {
    reconcile_sync_from_shm(&EtpRegistry::default(), image_bytes)
}

/// Synchronously reconciles `current` directly against a precompiled `#[repr(C)]` SHM ETP image.
///
/// Unchanged entries inspect `slot.fingerprint` + `id` slice directly in SHM without
/// decoding TLS DER or provider payloads.
pub fn reconcile_sync_from_shm(
    current: &EtpRegistry,
    image_bytes: &[u8],
) -> Result<EtpRegistry, EtpError> {
    let reader = ShmEtpImageReader::parse(image_bytes)?;
    let mut new_entries = HashMap::with_capacity(reader.slot_count());
    let mut seen = HashSet::with_capacity(reader.slot_count());

    for idx in 0..reader.slot_count() {
        let slot = reader.slot(idx)?;
        let id = reader.slot_id(&slot)?;
        if !seen.insert(id.to_string()) {
            return Err(EtpError::Config(format!(
                "Duplicate ETP entry id '{id}' in SHM image"
            )));
        }

        if let Some(existing) = current.entries.get(id)
            && existing.fingerprint == slot.fingerprint
        {
            new_entries.insert(id.to_string(), Arc::clone(existing));
            continue;
        }

        let instance = Arc::new(reader.instantiate_slot(&slot)?);
        new_entries.insert(id.to_string(), instance);
    }

    Ok(EtpRegistry {
        entries: new_entries,
    })
}

/// Async Make-Before-Break reconciliation from SHM image with optional parallel `warm(warm_count)`.
pub async fn reconcile_from_shm(
    current: &EtpRegistry,
    image_bytes: &[u8],
    warm_count: usize,
) -> Result<EtpRegistry, EtpError> {
    let registry = reconcile_sync_from_shm(current, image_bytes)?;
    if warm_count > 0 {
        let mut set = JoinSet::new();
        for (id, inst) in &registry.entries {
            let reused = current
                .entries
                .get(id)
                .is_some_and(|prev| Arc::ptr_eq(prev, inst));
            if !reused {
                let inst_c = Arc::clone(inst);
                set.spawn(async move { warm_instance(&inst_c, warm_count).await });
            }
        }
        while let Some(joined) = set.join_next().await {
            joined.map_err(|e| {
                EtpError::Io(std::io::Error::other(format!("ETP warm task panicked: {e}")))
            })??;
        }
    }
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EtpTlsConfig, EtpTransportSecurity};

    #[test]
    fn test_shm_etp_compile_pack_and_reconcile_zero_pem_json() {
        let mut params = rcgen::CertificateParams::new(vec!["vault.local".into()]).unwrap();
        params.distinguished_name = rcgen::DistinguishedName::new();
        let kp = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&kp).unwrap();
        let cert_pem = cert.pem();
        let key_pem = kp.serialize_pem();

        let d = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, cert.der().as_ref());
        let hex_pin: String = d.as_ref().iter().map(|b| format!("{b:02x}")).collect();

        let entries = vec![
            EtpEntryConfig {
                id: "vault-pin".into(),
                kind: EtpKind::Vault,
                security: EtpTransportSecurity::Mtls,
                pool: EtpPoolSettings {
                    pool_size: 4,
                    connect_timeout_ms: 1500,
                    idle_timeout_ms: 30_000,
                },
                tls: Some(EtpTlsConfig {
                    ca_cert_pem: None,
                    client_cert_pem: Some(cert_pem.clone()),
                    client_key_pem: Some(key_pem.clone()),
                    server_name: Some("vault.local".into()),
                    insecure_skip_verify: false,
                    tls_version: EtpTlsVersion::Tls13,
                    pinned_cert_sha256: Some(hex_pin.clone()),
                }),
                settings: serde_json::json!({
                    "host": "127.0.0.1",
                    "port": 8200,
                    "auth": { "type": "token", "token": "root-tok" }
                }),
            },
            EtpEntryConfig {
                id: "otlp-h2".into(),
                kind: EtpKind::Otlp,
                security: EtpTransportSecurity::Tls,
                pool: EtpPoolSettings::default(),
                tls: Some(EtpTlsConfig {
                    ca_cert_pem: Some(cert_pem),
                    ..Default::default()
                }),
                settings: serde_json::json!({
                    "host": "127.0.0.1",
                    "protocol": "grpc"
                }),
            },
        ];

        let image = compile_etps_to_shm(&entries).unwrap();
        // Raw PEM headers must never appear inside the compiled SHM binary image.
        assert!(!image.windows(11).any(|w| w == b"-----BEGIN "));

        let reader = ShmEtpImageReader::parse(&image).unwrap();
        assert_eq!(reader.slot_count(), 2);
        let slot0 = reader.slot(0).unwrap();
        assert_eq!(reader.slot_id(&slot0).unwrap(), "vault-pin");
        assert_eq!(slot0.tls.verify_mode, 2); // PinnedSha256
        assert_eq!(slot0.tls.client_cert_count, 1);
        assert!(slot0.tls.key_kind > 0);
        let slot1 = reader.slot(1).unwrap();
        assert_eq!(slot1.tls.ca_count, 1);
        assert_eq!(slot1.tls.alpn_count, 1); // ["h2"]

        let reg1 = build_registry_from_shm(&image).unwrap();
        assert_eq!(reg1.entries.len(), 2);
        let vault_inst = reg1.entries.get("vault-pin").unwrap();
        assert_eq!(vault_inst.vault_config().unwrap().port, 8200);
        let otlp_cfg = reg1.entries.get("otlp-h2").unwrap().otlp_config().unwrap();
        assert_eq!(
            otlp_cfg.tls.as_ref().unwrap().alpn_protocols,
            vec![b"h2".to_vec()]
        );

        // Reconcile unchanged SHM -> exact pointer reuse (`Arc::ptr_eq`)
        let reg2 = reconcile_sync_from_shm(&reg1, &image).unwrap();
        assert!(Arc::ptr_eq(
            reg1.entries.get("vault-pin").unwrap(),
            reg2.entries.get("vault-pin").unwrap()
        ));
        assert!(Arc::ptr_eq(
            reg1.entries.get("otlp-h2").unwrap(),
            reg2.entries.get("otlp-h2").unwrap()
        ));
    }
}
