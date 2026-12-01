//! Auth0 ETP connection pool (`aurora-etp::auth0`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Auth0)
//!         └──► Auth0EtpConfig ──► Auth0Etp ──► Auth0Lease (&mut Auth0Stream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::Auth0EtpConfig;
pub use connect::Auth0Stream;
pub use lease::Auth0Lease;
pub use pool::Auth0Etp;

