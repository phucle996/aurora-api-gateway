pub mod config;
pub mod iam;

pub use config::{AwsElastiCacheEtpConfig, AwsElastiCacheMode};
pub use iam::AwsIamSigner;
pub use crate::resp::{SlotMap, crc16_slot};

use std::fmt;
use std::sync::Arc;

use crate::error::EtpError;
use crate::resp::{
    RespAuth, RespBranch, RespClusterPool, RespClusterSpec, RespLease, RespNodePool, RespNodeSpec,
};
use crate::transport::EtpStream;

pub type AwsElastiCacheStream = EtpStream;
pub type AwsElastiCacheLease = RespLease;

pub struct AwsElastiCacheEtp {
    pub config: AwsElastiCacheEtpConfig,
    branch: RespBranch,
}

impl fmt::Debug for AwsElastiCacheEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AwsElastiCacheEtp")
            .field("id", &self.config.id)
            .field("mode", &self.config.mode)
            .field("branch", &self.branch)
            .finish()
    }
}

impl AwsElastiCacheEtp {
    pub fn from_compiled(config: AwsElastiCacheEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: AwsElastiCacheEtpConfig) -> Result<Self, EtpError> {
        let signer = AwsIamSigner {
            region: config.region.clone(),
            replication_group_id: config.replication_group_id.clone(),
            username: config.username.clone(),
            access_key_id: config.access_key_id.clone(),
            secret_access_key: config.secret_access_key.clone(),
            session_token: config.session_token.clone(),
        };
        let branch = match config.mode {
            AwsElastiCacheMode::Standalone => {
                let pool = RespNodePool::new(RespNodeSpec {
                    id: &config.id,
                    host: &config.host,
                    port: config.port,
                    seed_ip: config.seed_ip,
                    auth: RespAuth::AwsIam {
                        signer,
                        db: config.db,
                    },
                    pool: &config.pool,
                    tls: config.tls.as_ref(),
                })?;
                RespBranch::Standalone(Arc::new(pool))
            }
            AwsElastiCacheMode::Cluster => {
                let cluster = RespClusterPool::new(RespClusterSpec {
                    id: config.id.clone(),
                    default_port: config.port,
                    seed_nodes: config.seed_nodes.clone(),
                    pool: config.pool.clone(),
                    tls: config.tls.clone(),
                    auth: RespAuth::AwsIam { signer, db: 0 },
                });
                RespBranch::Cluster(Arc::new(cluster))
            }
        };
        Ok(Self { config, branch })
    }

    #[inline(always)]
    pub const fn is_cluster(&self) -> bool {
        self.branch.is_cluster()
    }

    pub async fn ensure_cluster_initialized(&self) -> Result<(), EtpError> {
        self.branch.ensure_initialized().await
    }

    pub async fn warm(&self, count: usize) -> Result<(), EtpError> {
        self.branch.warm(count).await
    }

    #[inline]
    pub fn try_acquire(&self) -> Option<AwsElastiCacheLease> {
        self.branch.try_acquire()
    }

    #[inline]
    pub async fn acquire(&self) -> Result<AwsElastiCacheLease, EtpError> {
        self.branch.acquire().await
    }

    #[inline]
    pub fn cluster_node_for_slot(&self, slot: u16) -> Option<usize> {
        self.branch.cluster_node_for_slot(slot)
    }

    #[inline]
    pub async fn acquire_for_node(&self, node_idx: usize) -> Result<AwsElastiCacheLease, EtpError> {
        self.branch.acquire_for_node(node_idx).await
    }

    #[inline]
    pub async fn acquire_for_slot(&self, slot: u16) -> Result<AwsElastiCacheLease, EtpError> {
        self.branch.acquire_for_slot(slot).await
    }

    #[inline]
    pub async fn acquire_for_addr(&self, host_port: &str) -> Result<AwsElastiCacheLease, EtpError> {
        self.branch.acquire_for_addr(host_port).await
    }

    #[inline]
    pub fn report_moved(&self, slot: u16, target_host_port: &str) -> Result<usize, EtpError> {
        self.branch
            .report_moved(&self.config.id, "AwsElastiCache", slot, target_host_port)
    }
}
