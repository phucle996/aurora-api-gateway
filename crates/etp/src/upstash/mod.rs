pub mod config;

pub use config::UpstashEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type UpstashStream = EtpStream;
pub type UpstashEtp = PlainPool<UpstashEtpConfig>;
pub type UpstashLease = PlainLease<UpstashEtpConfig>;

impl UpstashEtp {
    pub fn from_compiled(config: UpstashEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: UpstashEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
