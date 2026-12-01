//! Loki External Third-Party (`aurora-etp::loki`) connection pool and lease.
//!
//! ```text
//!   EtpEntryConfig ──► LokiEtpConfig::compile() ──► LokiEtp::new()
//!         │
//!         ▼
//!   warm() / acquire() / try_acquire() ──► EtpPageArena<LokiConn> (TZCNT Slot[idx])
//!         │
//!         ▼
//!   LokiLease ──► Deref/DerefMut(&mut LokiConn) | reconnect() | recreate_in_background()
//!
//!   Module & Memory Ownership:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ config.rs (LokiEtpConfig, LokiProtocol) | pool.rs (Blueprint + PageArena)  │
//!   │ lease.rs  (LokiLease borrowing Slot[idx] in-place inside LokiEtp arena)    │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::{LokiEtpConfig, LokiProtocol};
pub use connect::LokiStream;
pub use lease::LokiLease;
pub use pool::{LokiConn, LokiEtp};

