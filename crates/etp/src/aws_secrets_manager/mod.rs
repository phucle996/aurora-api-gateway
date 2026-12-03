pub mod config;

pub use config::AwsSecretsManagerEtpConfig;

use crate::error::EtpError;
use crate::pool::{PlainLease, PlainPool};
use crate::transport::EtpStream;

pub type AwsSecretsManagerStream = EtpStream;
pub type AwsSecretsManagerEtp = PlainPool<AwsSecretsManagerEtpConfig>;
pub type AwsSecretsManagerLease = PlainLease<AwsSecretsManagerEtpConfig>;

impl AwsSecretsManagerEtp {
    pub fn from_compiled(config: AwsSecretsManagerEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: AwsSecretsManagerEtpConfig) -> Result<Self, EtpError> {
        Self::new_with(config, |c| {
            (&c.id, &c.host, c.port, c.seed_ip, c.tls.as_ref(), &c.pool)
        })
    }
}
