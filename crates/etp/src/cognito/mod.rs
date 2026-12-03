pub mod config;

pub use config::CognitoEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type CognitoStream = EtpStream;
pub type CognitoEtp = PlainPool<CognitoEtpConfig>;
pub type CognitoLease = PlainLease<CognitoEtpConfig>;

impl CognitoEtp {
    pub fn from_compiled(config: CognitoEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: CognitoEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
