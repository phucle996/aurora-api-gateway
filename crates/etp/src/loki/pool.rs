use std::fmt;
use std::sync::Arc;

use crate::arena::{ArenaSlot, ReadyAcquire};
use crate::error::EtpError;
use crate::loki::config::{LokiEtpConfig, LokiProtocol};
use crate::loki::lease::LokiLease;
use crate::pool::PoolCore;
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream, connect_h2};

#[derive(Debug)]
pub enum LokiConn {
    Http(EtpStream),
    Grpc(h2::client::SendRequest<bytes::Bytes>),
}

const _: () = assert!(std::mem::size_of::<ArenaSlot<LokiConn>>() == 64);

pub struct LokiEtp {
    pub config: LokiEtpConfig,
    blueprint: ColdConnectBlueprint,
    pub(crate) core: PoolCore<LokiConn>,
}

impl fmt::Debug for LokiEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LokiEtp")
            .field("id", &self.config.id)
            .field("protocol", &self.config.protocol)
            .field("endpoint", &self.config.endpoint)
            .field("baseline_slots", &self.core.baseline_slots())
            .field("total_slots", &self.core.total_slots())
            .field("page_count", &self.core.page_count())
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl LokiEtp {
    pub fn from_compiled(config: LokiEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: LokiEtpConfig) -> Result<Self, EtpError> {
        let tls_target = config
            .tls
            .as_ref()
            .map(|c| build_tls_target_for_host(&config.id, &config.host, c))
            .transpose()?;
        let core = PoolCore::new(&config.pool);
        let blueprint = ColdConnectBlueprint::new_with_seed(
            &config.id,
            &config.host,
            config.port,
            config.seed_ip,
            tls_target,
            core.connect_timeout(),
        );
        Ok(Self {
            config,
            blueprint,
            core,
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_fresh(&self) -> Result<LokiConn, EtpError> {
        let stream = self.blueprint.connect_stream().await?;
        match self.config.protocol {
            LokiProtocol::Http => Ok(LokiConn::Http(stream)),
            LokiProtocol::Grpc => {
                let req =
                    connect_h2(stream, &self.config.id, "Loki", self.core.connect_timeout())
                        .await?;
                Ok(LokiConn::Grpc(req))
            }
        }
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_fresh().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<LokiLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(LokiLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<LokiLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_fresh())
            .await?;
        Ok(LokiLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "Loki",
            |p| async move { p.connect_fresh().await },
        );
    }
}
