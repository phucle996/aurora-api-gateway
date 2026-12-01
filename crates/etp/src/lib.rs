//! Aurora External Third-Party (`aurora-etp`) Connection & Lifecycle Engine.
//!
//! ```text
//!   Velda Edge Root Dispatcher (Zero direct backend enum exposure):
//!     EtpInstance::acquire() / acquire_for_slot() / ... ──► EtpLease
//!           │
//!           ├─► lease.<kind>()? / lease.into_<kind>()? ──► &mut <Kind>Lease
//!           └─► Drop ──► returns Slot[idx] in-place to subfolder EtpPageArena
//!
//!   registry::build_registry() / reconcile(&current, new_cfgs, prewarm)
//!         ├─ unchanged fingerprint ──► Arc::clone(existing) [0 reconnect]
//!         └─ changed / new         ──► build_instance() -> warm_instance()
//!
//!   Crate Ownership & Memory Architecture:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ Root Lifecycle: error.rs | config.rs | arena.rs | lease.rs | registry.rs   │
//!   ├────────────────────────────────────────────────────────────────────────────┤
//!   │ 28 Isolated Per-ETP Subfolders (each owns config, connect, pool, lease):  │
//!   │   redis/ | valkey/ | dragonfly/ | aws_elasticache/ | gcp_memorystore/ |    │
//!   │   upstash/ | memcached/ | dynamodb/ | postgres/ | mysql/ | nats/ |         │
//!   │   clickhouse/ | s3/ | loki/ | elasticsearch/ | otlp/ | kafka/ | statsd/ |  │
//!   │   vault/ | aws_secrets_manager/ | keycloak/ | hydra/ | authelia/ | okta/ | │
//!   │   auth0/ | entra_id/ | cognito/ | oidc/                                    │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

pub mod arena;
pub mod config;
pub mod error;
pub mod lease;
pub mod registry;
pub mod shm;
pub mod tls;

pub mod auth0;
pub mod authelia;
pub mod aws_elasticache;
pub mod aws_secrets_manager;
pub mod clickhouse;
pub mod cognito;
pub mod dragonfly;
pub mod dynamodb;
pub mod elasticsearch;
pub mod entra_id;
pub mod gcp_memorystore;
pub mod hydra;
pub mod kafka;
pub mod keycloak;
pub mod loki;
pub mod memcached;
pub mod mysql;
pub mod nats;
pub mod oidc;
pub mod okta;
pub mod otlp;
pub mod postgres;
pub mod redis;
pub mod s3;
pub mod statsd;
pub mod upstash;
pub mod valkey;
pub mod vault;

pub use config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTlsConfig, EtpTlsVersion, EtpTransportSecurity,
};
pub use error::EtpError;
pub use lease::EtpLease;
pub use registry::{EtpInstance, EtpRegistry};
