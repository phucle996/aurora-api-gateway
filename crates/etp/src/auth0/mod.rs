pub mod config;

pub use config::Auth0EtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type Auth0Stream = EtpStream;
pub type Auth0Etp = PlainPool<Auth0EtpConfig>;
pub type Auth0Lease = PlainLease<Auth0EtpConfig>;

impl Auth0Etp {
    pub fn from_compiled(config: Auth0EtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: Auth0EtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
