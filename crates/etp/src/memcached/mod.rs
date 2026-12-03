pub mod config;

pub use config::MemcachedEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type MemcachedStream = EtpStream;
pub type MemcachedEtp = PlainPool<MemcachedEtpConfig>;
pub type MemcachedLease = PlainLease<MemcachedEtpConfig>;

impl MemcachedEtp {
    pub fn from_compiled(config: MemcachedEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: MemcachedEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
