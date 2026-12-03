use std::fmt;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::arena::{ArenaSlot, EtpPageArena, ReadyAcquire};
use crate::config::EtpPoolSettings;
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, build_tls_target_for_host};
use crate::transport::{ColdConnectBlueprint, EtpStream};

const _: () = assert!(std::mem::size_of::<ArenaSlot<EtpStream>>() == 64);

pub(crate) struct PoolCore<C> {
    arena: EtpPageArena<C>,
    semaphore: Semaphore,
    connect_timeout: Duration,
    idle_timeout_secs: u64,
}

impl<C: Send + 'static> PoolCore<C> {
    pub fn new(settings: &EtpPoolSettings) -> Self {
        let arena = EtpPageArena::new(settings.pool_size);
        let semaphore = Semaphore::new(arena.total_slots);
        let connect_timeout = Duration::from_millis(settings.connect_timeout_ms.max(1));
        let idle_timeout_secs = settings.idle_timeout_ms.div_ceil(1000);
        Self {
            arena,
            semaphore,
            connect_timeout,
            idle_timeout_secs,
        }
    }

    #[inline(always)]
    pub fn baseline_slots(&self) -> usize {
        self.arena.baseline_slots
    }

    #[inline(always)]
    pub fn total_slots(&self) -> usize {
        self.arena.total_slots
    }

    #[inline(always)]
    pub fn page_count(&self) -> usize {
        self.arena.page_count
    }

    #[inline(always)]
    pub fn ready_count(&self) -> usize {
        self.arena.ready_count()
    }

    #[inline(always)]
    pub fn connect_timeout(&self) -> Duration {
        self.connect_timeout
    }

    #[inline]
    pub fn try_acquire_slot(&self) -> ReadyAcquire {
        let Ok(permit) = self.semaphore.try_acquire() else {
            return ReadyAcquire::Empty { discarded: false };
        };
        match self.arena.try_acquire_ready_slot(self.idle_timeout_secs) {
            ReadyAcquire::Hit(slot_idx) => {
                permit.forget();
                ReadyAcquire::Hit(slot_idx)
            }
            empty => {
                drop(permit);
                empty
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub async fn acquire_slow<F, Fut>(&self, id: &str, dial: F) -> Result<usize, EtpError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<C, EtpError>>,
    {
        let permit =
            match tokio::time::timeout(self.connect_timeout, self.semaphore.acquire()).await {
                Ok(Ok(permit)) => permit,
                _ => return Err(EtpError::PoolExhausted { id: id.to_string() }),
            };

        if let ReadyAcquire::Hit(slot_idx) =
            self.arena.try_acquire_ready_slot(self.idle_timeout_secs)
        {
            permit.forget();
            return Ok(slot_idx);
        }

        let Some(guard) = self.arena.claim_empty_slot(true) else {
            return Err(EtpError::PoolExhausted { id: id.to_string() });
        };

        let conn = dial().await?;
        let slot_idx = guard.commit_leased(conn);
        permit.forget();
        Ok(slot_idx)
    }

    pub async fn warm<P, F, Fut>(
        pool: &Arc<P>,
        core_of: fn(&P) -> &Self,
        count: usize,
        dial: F,
    ) -> Result<(), EtpError>
    where
        P: Send + Sync + 'static,
        F: Fn(Arc<P>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<C, EtpError>> + Send + 'static,
    {
        if count == 0 {
            return Ok(());
        }
        let core = core_of(pool);
        let needed = count
            .min(core.arena.baseline_slots)
            .saturating_sub(core.arena.baseline_active_count());
        if needed == 0 {
            return Ok(());
        }

        let mut permits = Vec::with_capacity(needed);
        let mut guards = Vec::with_capacity(needed);
        for _ in 0..needed {
            let Ok(permit) = core.semaphore.try_acquire() else {
                break;
            };
            let Some(guard) = core.arena.claim_empty_slot(false) else {
                drop(permit);
                break;
            };
            permits.push(permit);
            guards.push(Some(guard));
        }
        if guards.is_empty() {
            return Ok(());
        }

        let mut set = tokio::task::JoinSet::new();
        for idx in 0..guards.len() {
            let p = Arc::clone(pool);
            let fut = dial(p);
            set.spawn(async move { (idx, fut.await) });
        }

        let mut first_err: Option<EtpError> = None;
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((idx, Ok(conn))) => {
                    if let Some(guard) = guards[idx].take() {
                        guard.commit_warm(conn);
                    }
                }
                Ok((idx, Err(err))) => {
                    guards[idx].take();
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
                Err(join_err) => {
                    if first_err.is_none() {
                        first_err = Some(EtpError::Io(std::io::Error::other(format!(
                            "ETP warm task panicked: {join_err}"
                        ))));
                    }
                }
            }
        }
        drop(guards);
        drop(permits);

        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    #[inline]
    pub fn replace_slot(&self, slot_idx: usize, fresh: C) {
        self.arena.replace_leased_slot(slot_idx, fresh);
    }

    /// # Safety
    ///
    /// Caller must hold an exclusive lease owning initialized `idx`.
    #[inline(always)]
    pub(crate) unsafe fn slot_ref(&self, idx: usize) -> &C {
        // SAFETY: caller holds exclusive lease ownership for initialized `idx`.
        unsafe { self.arena.slot_ref(idx) }
    }

    /// # Safety
    ///
    /// Caller must hold unique mutable ownership of initialized `idx`.
    #[inline(always)]
    pub(crate) unsafe fn slot_mut_ptr(&self, idx: usize) -> *mut C {
        // SAFETY: caller holds exclusive `&mut` lease ownership for initialized `idx`.
        unsafe { self.arena.slot_mut_ptr(idx) }
    }

    #[inline]
    pub fn release_on_drop(&self, slot_idx: usize, broken: bool) -> bool {
        let should_replenish = if !broken {
            self.arena.release_healthy_slot(slot_idx);
            false
        } else {
            self.arena.discard_broken_slot(slot_idx);
            slot_idx < self.arena.baseline_slots
        };
        self.semaphore.add_permits(1);
        should_replenish
    }

    #[cold]
    #[inline(never)]
    pub fn spawn_replenish<P, F, Fut>(
        pool: &Arc<P>,
        core_of: fn(&P) -> &Self,
        id_of: fn(&P) -> &str,
        label: &'static str,
        dial: F,
    ) where
        P: Send + Sync + 'static,
        F: Fn(Arc<P>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<C, EtpError>> + Send + 'static,
    {
        if !core_of(pool).arena.try_begin_replenish() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            core_of(pool).arena.abort_replenish();
            return;
        };
        let weak = Arc::downgrade(pool);
        handle.spawn(async move {
            loop {
                let Some(pool) = weak.upgrade() else {
                    break;
                };
                let core = core_of(&pool);
                core.arena.clear_replenish_pending();
                let deficit = core
                    .arena
                    .baseline_slots
                    .saturating_sub(core.arena.baseline_active_count());
                for _ in 0..deficit {
                    let Ok(permit) = core.semaphore.try_acquire() else {
                        break;
                    };
                    let Some(guard) = core.arena.claim_empty_slot(false) else {
                        drop(permit);
                        break;
                    };
                    match dial(Arc::clone(&pool)).await {
                        Ok(conn) => {
                            guard.commit_warm(conn);
                            drop(permit);
                        }
                        Err(err) => {
                            drop(guard);
                            drop(permit);
                            tracing::warn!(
                                id = %id_of(&pool),
                                error = %err,
                                "{label} ETP background replenishment failed"
                            );
                            core.arena.abort_replenish();
                            return;
                        }
                    }
                }
                if core.arena.try_finish_replenish() {
                    break;
                }
            }
        });
    }
}

pub struct PlainPool<Cfg: Send + Sync + 'static> {
    pub config: Cfg,
    blueprint: ColdConnectBlueprint,
    core: PoolCore<EtpStream>,
}

impl<Cfg: Send + Sync + 'static> fmt::Debug for PlainPool<Cfg> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlainPool")
            .field("id", &self.blueprint.id)
            .field("baseline_slots", &self.core.baseline_slots())
            .field("total_slots", &self.core.total_slots())
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl<Cfg: Send + Sync + 'static> PlainPool<Cfg> {
    pub(crate) fn new_with<F>(config: Cfg, fields: F) -> Result<Self, EtpError>
    where
        F: FnOnce(
            &Cfg,
        ) -> (
            &str,
            &str,
            u16,
            Option<[u8; 16]>,
            Option<&CompiledTlsConfig>,
            &EtpPoolSettings,
        ),
    {
        let (blueprint, core) = {
            let (id, host, port, seed_ip, tls, pool) = fields(&config);
            let tls_target = tls
                .map(|c| build_tls_target_for_host(id, host, c))
                .transpose()?;
            let core = PoolCore::new(pool);
            let blueprint = ColdConnectBlueprint::new_with_seed(
                id,
                host,
                port,
                seed_ip,
                tls_target,
                core.connect_timeout(),
            );
            (blueprint, core)
        };
        Ok(Self {
            config,
            blueprint,
            core,
        })
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.blueprint.connect_stream().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<PlainLease<Cfg>> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(PlainLease {
                pool: Arc::clone(self),
                slot_idx,
                broken: false,
            }),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<PlainLease<Cfg>, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.blueprint.id, || self.blueprint.connect_stream())
            .await?;
        Ok(PlainLease {
            pool: Arc::clone(self),
            slot_idx,
            broken: false,
        })
    }

    #[cold]
    #[inline(never)]
    fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.blueprint.id,
            "Plain",
            |p| async move { p.blueprint.connect_stream().await },
        );
    }
}

pub struct PlainLease<Cfg: Send + Sync + 'static> {
    pool: Arc<PlainPool<Cfg>>,
    slot_idx: usize,
    broken: bool,
}

const _: () = assert!(std::mem::size_of::<PlainLease<()>>() == 24);

impl<Cfg: Send + Sync + 'static> fmt::Debug for PlainLease<Cfg> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlainLease")
            .field("id", &self.pool.blueprint.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl<Cfg: Send + Sync + 'static> Deref for PlainLease<Cfg> {
    type Target = EtpStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `PlainLease` exclusively owns initialized `self.slot_idx` until `Drop`.
        unsafe { self.pool.core.slot_ref(self.slot_idx) }
    }
}

impl<Cfg: Send + Sync + 'static> DerefMut for PlainLease<Cfg> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: `&mut self` proves unique mutable access to exclusively owned `self.slot_idx`.
        unsafe { &mut *self.pool.core.slot_mut_ptr(self.slot_idx) }
    }
}

impl<Cfg: Send + Sync + 'static> PlainLease<Cfg> {
    #[inline(always)]
    pub fn id(&self) -> &str {
        &self.pool.blueprint.id
    }

    #[inline(always)]
    pub fn config(&self) -> &Cfg {
        &self.pool.config
    }

    #[cold]
    #[inline(never)]
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        self.broken = true;
        let fresh = self.pool.blueprint.connect_stream().await?;
        self.pool.core.replace_slot(self.slot_idx, fresh);
        self.broken = false;
        Ok(())
    }

    #[inline]
    pub fn recreate_in_background(&mut self) {
        self.broken = true;
    }
}

impl<Cfg: Send + Sync + 'static> Drop for PlainLease<Cfg> {
    fn drop(&mut self) {
        if self.pool.core.release_on_drop(self.slot_idx, self.broken) {
            PoolCore::spawn_replenish(
                &self.pool,
                |p| &p.core,
                |p| &p.blueprint.id,
                "Plain",
                |p| async move { p.blueprint.connect_stream().await },
            );
        }
    }
}
