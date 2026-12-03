use std::fmt;
use std::sync::Arc;

use tokio::net::UdpSocket;

use crate::arena::{ArenaSlot, ReadyAcquire};
use crate::error::EtpError;
use crate::pool::PoolCore;
use crate::statsd::config::StatsdEtpConfig;
use crate::statsd::lease::StatsdLease;
use crate::transport::{ColdTargetAddr, connect_udp_target};

const _: () = assert!(std::mem::size_of::<ArenaSlot<UdpSocket>>() == 64);

pub struct StatsdEtp {
    pub config: StatsdEtpConfig,
    target: ColdTargetAddr,
    pub(crate) core: PoolCore<UdpSocket>,
}

impl fmt::Debug for StatsdEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StatsdEtp")
            .field("id", &self.config.id)
            .field("endpoint", &self.config.endpoint)
            .field("flavor", &self.config.flavor)
            .field("baseline_slots", &self.core.baseline_slots())
            .field("total_slots", &self.core.total_slots())
            .field("page_count", &self.core.page_count())
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl StatsdEtp {
    pub fn from_compiled(config: StatsdEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: StatsdEtpConfig) -> Result<Self, EtpError> {
        let target = ColdTargetAddr::parse_with_seed(&config.host, config.port, config.seed_ip);
        let core = PoolCore::new(&config.pool);
        Ok(Self {
            config,
            target,
            core,
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_fresh(&self) -> Result<UdpSocket, EtpError> {
        connect_udp_target(&self.target, &self.config.id).await
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_fresh().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<StatsdLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(StatsdLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<StatsdLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_fresh())
            .await?;
        Ok(StatsdLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "StatsD",
            |p| async move { p.connect_fresh().await },
        );
    }
}
