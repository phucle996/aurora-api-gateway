//! Cognito ETP connection pool (`aurora-etp::cognito`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Cognito)
//!         └──► CognitoEtpConfig ──► CognitoEtp ──► CognitoLease (&mut CognitoStream)
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::CognitoEtpConfig;
pub use connect::CognitoStream;
pub use lease::CognitoLease;
pub use pool::CognitoEtp;

