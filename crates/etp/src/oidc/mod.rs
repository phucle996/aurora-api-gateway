pub mod config;

pub use config::OidcEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type OidcStream = EtpStream;
pub type OidcEtp = PlainPool<OidcEtpConfig>;
pub type OidcLease = PlainLease<OidcEtpConfig>;

impl OidcEtp {
    pub fn from_compiled(config: OidcEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: OidcEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
