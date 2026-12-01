//! Okta ETP connection pool (`aurora-etp::okta`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Okta)
//!         └──► OktaEtpConfig ──► OktaEtp ──► OktaLease (&mut OktaStream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::OktaEtpConfig;
pub use connect::OktaStream;
pub use lease::OktaLease;
pub use pool::OktaEtp;

