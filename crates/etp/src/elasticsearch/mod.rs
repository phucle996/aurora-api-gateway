pub mod config;

pub use config::ElasticsearchEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type ElasticsearchStream = EtpStream;
pub type ElasticsearchEtp = PlainPool<ElasticsearchEtpConfig>;
pub type ElasticsearchLease = PlainLease<ElasticsearchEtpConfig>;

impl ElasticsearchEtp {
    pub fn from_compiled(config: ElasticsearchEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: ElasticsearchEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
