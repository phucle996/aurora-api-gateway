//! Ingress API Key Authentication Plugin (`api_key_auth`).
//!
//! ```text
//!   api_key_auth/
//!     ├─► config.rs     -> Local | External config schema (`MAX_API_KEY_LEN = 4096`)
//!     ├─► validation.rs -> Mode-specific semantic & SQL/header invariant checks
//!     ├─► arena.rs      -> SHA-256 -> `[u64; 4]` / `u128`, `ct_eq_u256`, `ContiguousKeyStore`
//!     ├─► cache.rs      -> Two-tier per-core SIMD cache (Hot L3 <= 4 MiB, Cold DRAM <= 2%)
//!     ├─► inflight.rs   -> 64x64 sharded single-flight coalescer + shadow revalidation
//!     ├─► providers/    -> Unified 12-backend ETP adapters (RESP, SQL, REST, SigV4, Vault)
//!     └─► plugin.rs     -> Sync hot path (`try_on_upstream_request`) + cold async dispatch
//! ```

pub mod arena;
pub mod cache;
pub mod config;
pub mod inflight;
pub mod plugin;
pub mod providers;
pub mod validation;

pub use config::{ApiKeyAuthConfig, ApiKeyEntryConfig, ApiKeyMode, MAX_API_KEY_LEN};
pub use plugin::ApiKeyAuthPlugin;
