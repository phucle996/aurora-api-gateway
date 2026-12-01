//! Hydra ETP connection pool (`aurora-etp::hydra`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Hydra)
//!         └──► HydraEtpConfig ──► HydraEtp ──► HydraLease (&mut HydraStream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::HydraEtpConfig;
pub use connect::HydraStream;
pub use lease::HydraLease;
pub use pool::HydraEtp;

