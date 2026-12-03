pub mod config;
pub mod iam;

pub use config::{GcpIamAuthSource, GcpMemorystoreEtpConfig, GcpMemorystoreMode};
pub use iam::GcpTokenProvider;
pub use crate::resp::{SlotMap, crc16_slot};

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::error::EtpError;
use crate::resp::{
    RespAuth, RespBranch, RespClusterPool, RespClusterSpec, RespLease, RespNodePool, RespNodeSpec,
};
use crate::transport::EtpStream;

pub type GcpMemorystoreStream = EtpStream;
pub type GcpMemorystoreLease = RespLease;

pub struct GcpMemorystoreEtp {
    pub config: GcpMemorystoreEtpConfig,
    branch: RespBranch,
}

impl fmt::Debug for GcpMemorystoreEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GcpMemorystoreEtp")
            .field("id", &self.config.id)
            .field("mode", &self.config.mode)
            .field("branch", &self.branch)
            .finish()
    }
}

impl GcpMemorystoreEtp {
    pub fn from_compiled(config: GcpMemorystoreEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: GcpMemorystoreEtpConfig) -> Result<Self, EtpError> {
        let timeout = Duration::from_millis(config.pool.connect_timeout_ms.max(1));
        let tokens = Arc::new(GcpTokenProvider::new(
            &config.id,
            config.username.clone(),
            &config.auth_source,
            config.tls.as_ref(),
            timeout,
        )?);
        let branch = match config.mode {
            GcpMemorystoreMode::Standalone => {
                let pool = RespNodePool::new(RespNodeSpec {
                    id: &config.id,
                    host: &config.host,
                    port: config.port,
                    seed_ip: config.seed_ip,
                    auth: RespAuth::GcpIam {
                        tokens,
                        db: config.db,
                    },
                    pool: &config.pool,
                    tls: config.tls.as_ref(),
                })?;
                RespBranch::Standalone(Arc::new(pool))
            }
            GcpMemorystoreMode::Cluster => {
                let cluster = RespClusterPool::new(RespClusterSpec {
                    id: config.id.clone(),
                    default_port: config.port,
                    seed_nodes: config.seed_nodes.clone(),
                    pool: config.pool.clone(),
                    tls: config.tls.clone(),
                    auth: RespAuth::GcpIam { tokens, db: 0 },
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
    pub fn try_acquire(&self) -> Option<GcpMemorystoreLease> {
        self.branch.try_acquire()
    }

    #[inline]
    pub async fn acquire(&self) -> Result<GcpMemorystoreLease, EtpError> {
        self.branch.acquire().await
    }

    #[inline]
    pub fn cluster_node_for_slot(&self, slot: u16) -> Option<usize> {
        self.branch.cluster_node_for_slot(slot)
    }

    #[inline]
    pub async fn acquire_for_node(&self, node_idx: usize) -> Result<GcpMemorystoreLease, EtpError> {
        self.branch.acquire_for_node(node_idx).await
    }

    #[inline]
    pub async fn acquire_for_slot(&self, slot: u16) -> Result<GcpMemorystoreLease, EtpError> {
        self.branch.acquire_for_slot(slot).await
    }

    #[inline]
    pub async fn acquire_for_addr(&self, host_port: &str) -> Result<GcpMemorystoreLease, EtpError> {
        self.branch.acquire_for_addr(host_port).await
    }

    #[inline]
    pub fn report_moved(&self, slot: u16, target_host_port: &str) -> Result<usize, EtpError> {
        self.branch
            .report_moved(&self.config.id, "GcpMemorystore", slot, target_host_port)
    }
}
