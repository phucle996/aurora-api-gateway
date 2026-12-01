//! AWS DynamoDB ETP Connection Pool (`aurora-etp::dynamodb`).
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::DynamoDb)
//!         └──► DynamoDbEtpConfig ──► DynamoDbEtp ──► DynamoDbLease
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::DynamoDbEtpConfig;
pub use connect::DynamoDbStream;
pub use lease::DynamoDbLease;
pub use pool::DynamoDbEtp;

