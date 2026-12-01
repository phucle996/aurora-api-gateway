//! Keycloak ETP connection pool (`aurora-etp::keycloak`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Keycloak)
//!         └──► KeycloakEtpConfig ──► KeycloakEtp ──► KeycloakLease (&mut KeycloakStream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::KeycloakEtpConfig;
pub use connect::KeycloakStream;
pub use lease::KeycloakLease;
pub use pool::KeycloakEtp;

