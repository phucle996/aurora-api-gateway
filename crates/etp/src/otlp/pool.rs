use std::fmt;
use std::sync::Arc;

use crate::arena::{ArenaSlot, ReadyAcquire};
use crate::error::EtpError;
use crate::otlp::config::{OtlpEtpConfig, OtlpProtocol};
use crate::otlp::lease::OtlpLease;
use crate::pool::PoolCore;
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream, connect_h2};

pub enum OtlpConn {
    Http(EtpStream),
    Grpc(h2::client::SendRequest<bytes::Bytes>),
}

const _: () = assert!(std::mem::size_of::<ArenaSlot<OtlpConn>>() == 64);

pub struct OtlpEtp {
    pub config: OtlpEtpConfig,
    blueprint: ColdConnectBlueprint,
    pub(crate) core: PoolCore<OtlpConn>,
}

impl fmt::Debug for OtlpEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtlpEtp")
            .field("id", &self.config.id)
            .field("endpoint", &self.config.endpoint)
            .field("protocol", &self.config.protocol)
            .field("baseline_slots", &self.core.baseline_slots())
            .field("total_slots", &self.core.total_slots())
            .field("page_count", &self.core.page_count())
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl OtlpEtp {
    pub fn from_compiled(config: OtlpEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: OtlpEtpConfig) -> Result<Self, EtpError> {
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
    pub(crate) async fn connect_fresh(&self) -> Result<OtlpConn, EtpError> {
        let stream = self.blueprint.connect_stream().await?;
        match self.config.protocol {
            OtlpProtocol::HttpProtobuf | OtlpProtocol::HttpJson => Ok(OtlpConn::Http(stream)),
            OtlpProtocol::Grpc => {
                let req =
                    connect_h2(stream, &self.config.id, "OTLP", self.core.connect_timeout())
                        .await?;
                Ok(OtlpConn::Grpc(req))
            }
        }
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_fresh().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<OtlpLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(OtlpLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<OtlpLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_fresh())
            .await?;
        Ok(OtlpLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "OTLP",
            |p| async move { p.connect_fresh().await },
        );
    }
}
