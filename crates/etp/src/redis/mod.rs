pub mod config;

pub use config::{RedisEtpConfig, RedisMode};
pub use crate::resp::{SlotMap, crc16_slot};

use std::fmt;
use std::sync::Arc;

use crate::error::EtpError;
use crate::resp::{
    RespBranch, RespClusterPool, RespClusterSpec, RespLease, RespNodePool, RespNodeSpec,
    build_static_auth,
};
use crate::transport::EtpStream;

pub type RedisStream = EtpStream;
pub type RedisLease = RespLease;
pub type RedisStandalonePool = RespNodePool;
pub type RedisClusterPool = RespClusterPool;

pub struct RedisEtp {
    pub config: RedisEtpConfig,
    branch: RespBranch,
}

impl fmt::Debug for RedisEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisEtp")
            .field("id", &self.config.id)
            .field("mode", &self.config.mode)
            .field("branch", &self.branch)
            .finish()
    }
}

impl RedisEtp {
    pub fn from_compiled(config: RedisEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: RedisEtpConfig) -> Result<Self, EtpError> {
        let branch = match config.mode {
            RedisMode::Standalone => {
                let auth = build_static_auth(
                    config.username.as_deref(),
                    config.password.as_deref(),
                    config.db,
                    "Redis",
                );
                let pool = RespNodePool::new(RespNodeSpec {
                    id: &config.id,
                    host: &config.host,
                    port: config.port,
                    seed_ip: config.seed_ip,
                    auth,
                    pool: &config.pool,
                    tls: config.tls.as_ref(),
                })?;
                RespBranch::Standalone(Arc::new(pool))
            }
            RedisMode::Cluster => {
                let auth = build_static_auth(
                    config.username.as_deref(),
                    config.password.as_deref(),
                    0,
                    "Redis",
                );
                let cluster = RespClusterPool::new(RespClusterSpec {
                    id: config.id.clone(),
                    default_port: config.port,
                    seed_nodes: config.seed_nodes.clone(),
                    pool: config.pool.clone(),
                    tls: config.tls.clone(),
                    auth,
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
    pub fn try_acquire(&self) -> Option<RedisLease> {
        self.branch.try_acquire()
    }

    #[inline]
    pub async fn acquire(&self) -> Result<RedisLease, EtpError> {
        self.branch.acquire().await
    }

    #[inline]
    pub fn cluster_node_for_slot(&self, slot: u16) -> Option<usize> {
        self.branch.cluster_node_for_slot(slot)
    }

    #[inline]
    pub async fn acquire_for_node(&self, node_idx: usize) -> Result<RedisLease, EtpError> {
        self.branch.acquire_for_node(node_idx).await
    }

    #[inline]
    pub async fn acquire_for_slot(&self, slot: u16) -> Result<RedisLease, EtpError> {
        self.branch.acquire_for_slot(slot).await
    }

    #[inline]
    pub async fn acquire_for_addr(&self, host_port: &str) -> Result<RedisLease, EtpError> {
        self.branch.acquire_for_addr(host_port).await
    }

    #[inline]
    pub fn report_moved(&self, slot: u16, target_host_port: &str) -> Result<usize, EtpError> {
        self.branch
            .report_moved(&self.config.id, "Redis", slot, target_host_port)
    }
}
