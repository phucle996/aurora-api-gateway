//! AWS Secrets Manager External Third-Party (`aurora-etp::aws_secrets_manager`).
//!
//! ```text
//!   EtpEntryConfig ──► AwsSecretsManagerEtpConfig ──► AwsSecretsManagerEtp ──► AwsSecretsManagerLease
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::AwsSecretsManagerEtpConfig;
pub use connect::AwsSecretsManagerStream;
pub use lease::AwsSecretsManagerLease;
pub use pool::AwsSecretsManagerEtp;

