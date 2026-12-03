pub mod config;

pub use config::S3EtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type S3Stream = EtpStream;
pub type S3Etp = PlainPool<S3EtpConfig>;
pub type S3Lease = PlainLease<S3EtpConfig>;

impl S3Etp {
    pub fn from_compiled(config: S3EtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: S3EtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
