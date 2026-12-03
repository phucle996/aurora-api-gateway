pub mod config;

pub use config::KeycloakEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type KeycloakStream = EtpStream;
pub type KeycloakEtp = PlainPool<KeycloakEtpConfig>;
pub type KeycloakLease = PlainLease<KeycloakEtpConfig>;

impl KeycloakEtp {
    pub fn from_compiled(config: KeycloakEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: KeycloakEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
