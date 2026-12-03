pub mod config;

pub use config::HydraEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type HydraStream = EtpStream;
pub type HydraEtp = PlainPool<HydraEtpConfig>;
pub type HydraLease = PlainLease<HydraEtpConfig>;

impl HydraEtp {
    pub fn from_compiled(config: HydraEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: HydraEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
