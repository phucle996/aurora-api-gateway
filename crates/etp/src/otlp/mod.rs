//! OTLP External Third-Party (`aurora-etp::otlp`) connection pool and lease.
//!
//! ```text
//!   EtpEntryConfig ──► OtlpEtpConfig::compile() ──► OtlpEtp::new()
//!         │
//!         ▼
//!   warm() / acquire() / try_acquire() ──► EtpPageArena<OtlpConn> (TZCNT Slot[idx])
//!         │
//!         ▼
//!   OtlpLease ──► Deref/DerefMut(&mut OtlpConn) | reconnect() | recreate_in_background()
//!
//!   Module & Memory Ownership:
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ config.rs (OtlpEtpConfig, OtlpProtocol) | pool.rs (Blueprint + PageArena)  │
//!   │ lease.rs  (OtlpLease borrowing Slot[idx] in-place inside OtlpEtp arena)    │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::{OtlpEtpConfig, OtlpProtocol};
pub use connect::OtlpStream;
pub use lease::OtlpLease;
pub use pool::{OtlpConn, OtlpEtp};

