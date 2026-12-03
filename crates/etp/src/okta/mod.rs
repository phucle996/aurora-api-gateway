pub mod config;

pub use config::OktaEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type OktaStream = EtpStream;
pub type OktaEtp = PlainPool<OktaEtpConfig>;
pub type OktaLease = PlainLease<OktaEtpConfig>;

impl OktaEtp {
    pub fn from_compiled(config: OktaEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: OktaEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
