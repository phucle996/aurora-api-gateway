pub mod config;

pub use config::EntraIdEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type EntraIdStream = EtpStream;
pub type EntraIdEtp = PlainPool<EntraIdEtpConfig>;
pub type EntraIdLease = PlainLease<EntraIdEtpConfig>;

impl EntraIdEtp {
    pub fn from_compiled(config: EntraIdEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: EntraIdEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
