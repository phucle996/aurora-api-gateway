//! Memcached ETP Connection Pool (`aurora-etp::memcached`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Memcached)
//!         └──► MemcachedEtpConfig ──► MemcachedEtp ──► MemcachedLease
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::MemcachedEtpConfig;
pub use connect::MemcachedStream;
pub use lease::MemcachedLease;
pub use pool::MemcachedEtp;

