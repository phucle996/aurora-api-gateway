use std::fmt;
use std::sync::Arc;

use crate::arena::ReadyAcquire;
use crate::dragonfly::config::DragonflyEtpConfig;
use crate::dragonfly::lease::DragonflyLease;
use crate::error::EtpError;
use crate::pool::PoolCore;
use crate::resp::{build_auth_command, build_select_command, read_resp_line};
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream};

pub struct DragonflyEtp {
    pub config: DragonflyEtpConfig,
    blueprint: ColdConnectBlueprint,
    prebaked_handshake: Option<Box<[u8]>>,
    handshake_replies: u8,
    pub(crate) core: PoolCore<EtpStream>,
}

impl fmt::Debug for DragonflyEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DragonflyEtp")
            .field("id", &self.config.id)
            .field("host", &self.config.host)
            .field("port", &self.config.port)
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl DragonflyEtp {
    pub fn from_compiled(config: DragonflyEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: DragonflyEtpConfig) -> Result<Self, EtpError> {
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

        let mut handshake = Vec::new();
        let mut handshake_replies = 0u8;
        if let Some(pw) = &config.password {
            handshake.extend_from_slice(&build_auth_command(config.username.as_deref(), pw));
            handshake_replies += 1;
        }
        if config.db > 0 {
            handshake.extend_from_slice(&build_select_command(config.db));
            handshake_replies += 1;
        }
        let prebaked_handshake = if handshake.is_empty() {
            None
        } else {
            Some(handshake.into_boxed_slice())
        };

        Ok(Self {
            config,
            blueprint,
            prebaked_handshake,
            handshake_replies,
            core,
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_authenticated(&self) -> Result<EtpStream, EtpError> {
        let mut stream = self.blueprint.connect_stream().await?;
        let Some(ref frame) = self.prebaked_handshake else {
            return Ok(stream);
        };

        let handshake = async {
            stream.write_all(frame).await?;
            stream.flush().await?;
            for step in 0..self.handshake_replies {
                let reply = read_resp_line(&mut stream).await?;
                if !reply.starts_with("+OK") {
                    return Err(EtpError::Config(format!(
                        "Dragonfly '{}' handshake step {step} failed: {reply}",
                        self.config.id
                    )));
                }
            }
            Ok(stream)
        };

        let timeout_ms = u64::try_from(self.core.connect_timeout().as_millis()).unwrap_or(u64::MAX);
        tokio::time::timeout(self.core.connect_timeout(), handshake)
            .await
            .map_err(|_| EtpError::Timeout {
                id: self.config.id.clone(),
                timeout_ms,
            })?
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_authenticated().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<DragonflyLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(DragonflyLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<DragonflyLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_authenticated())
            .await?;
        Ok(DragonflyLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "Dragonfly",
            |p| async move { p.connect_authenticated().await },
        );
    }
}
