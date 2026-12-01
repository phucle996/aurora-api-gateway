//! Authelia ETP connection pool (`aurora-etp::authelia`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Authelia)
//!         └──► AutheliaEtpConfig ──► AutheliaEtp ──► AutheliaLease (&mut AutheliaStream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::AutheliaEtpConfig;
pub use connect::AutheliaStream;
pub use lease::AutheliaLease;
pub use pool::AutheliaEtp;

