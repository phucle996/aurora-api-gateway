//! Oidc ETP connection pool (`aurora-etp::oidc`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Oidc)
//!         └──► OidcEtpConfig ──► OidcEtp ──► OidcLease (&mut OidcStream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::OidcEtpConfig;
pub use connect::OidcStream;
pub use lease::OidcLease;
pub use pool::OidcEtp;

