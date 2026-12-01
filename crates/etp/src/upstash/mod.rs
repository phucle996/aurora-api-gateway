//! Upstash Redis HTTPS REST API ETP (`aurora-etp::upstash`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Upstash)
//!         └──► UpstashEtpConfig ──► UpstashEtp ──► UpstashLease
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::UpstashEtpConfig;
pub use connect::UpstashStream;
pub use lease::UpstashLease;
pub use pool::UpstashEtp;

