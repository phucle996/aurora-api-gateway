//! EntraId ETP connection pool (`aurora-etp::entra_id`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::EntraId)
//!         └──► EntraIdEtpConfig ──► EntraIdEtp ──► EntraIdLease (&mut EntraIdStream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::EntraIdEtpConfig;
pub use connect::EntraIdStream;
pub use lease::EntraIdLease;
pub use pool::EntraIdEtp;

