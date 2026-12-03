pub mod config;

pub use config::DynamoDbEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type DynamoDbStream = EtpStream;
pub type DynamoDbEtp = PlainPool<DynamoDbEtpConfig>;
pub type DynamoDbLease = PlainLease<DynamoDbEtpConfig>;

impl DynamoDbEtp {
    pub fn from_compiled(config: DynamoDbEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: DynamoDbEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
