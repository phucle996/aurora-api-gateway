pub mod config;

pub use config::ClickHouseEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type ClickHouseStream = EtpStream;
pub type ClickHouseEtp = PlainPool<ClickHouseEtpConfig>;
pub type ClickHouseLease = PlainLease<ClickHouseEtpConfig>;

impl ClickHouseEtp {
    pub fn from_compiled(config: ClickHouseEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: ClickHouseEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
