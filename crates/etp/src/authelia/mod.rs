pub mod config;

pub use config::AutheliaEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type AutheliaStream = EtpStream;
pub type AutheliaEtp = PlainPool<AutheliaEtpConfig>;
pub type AutheliaLease = PlainLease<AutheliaEtpConfig>;

impl AutheliaEtp {
    pub fn from_compiled(config: AutheliaEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: AutheliaEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
