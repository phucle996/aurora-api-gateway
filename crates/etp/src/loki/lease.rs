use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::error::EtpError;
use crate::loki::config::LokiEtpConfig;
use crate::loki::pool::{LokiConn, LokiEtp};
use crate::pool::PoolCore;

pub struct LokiLease {
    pool: Arc<LokiEtp>,
    slot_idx: usize,
    broken: bool,
}

const _: () = assert!(std::mem::size_of::<LokiLease>() == 24);

impl fmt::Debug for LokiLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LokiLease")
            .field("id", &self.pool.config.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for LokiLease {
    type Target = LokiConn;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `LokiLease` exclusively owns initialized `self.slot_idx` until `Drop`.
        unsafe { self.pool.core.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for LokiLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: `&mut self` proves unique mutable access to exclusively owned `self.slot_idx`.
        unsafe { &mut *self.pool.core.slot_mut_ptr(self.slot_idx) }
    }
}

impl LokiLease {
    #[inline]
    pub(crate) fn new(pool: Arc<LokiEtp>, slot_idx: usize) -> Self {
        Self {
            pool,
            slot_idx,
            broken: false,
        }
    }

    #[inline(always)]
    pub fn id(&self) -> &str {
        &self.pool.config.id
    }

    #[inline(always)]
    pub fn config(&self) -> &LokiEtpConfig {
        &self.pool.config
    }

    #[cold]
    #[inline(never)]
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        self.broken = true;
        let fresh = self.pool.connect_fresh().await?;
        self.pool.core.replace_slot(self.slot_idx, fresh);
        self.broken = false;
        Ok(())
    }

    #[inline]
    pub fn recreate_in_background(&mut self) {
        self.broken = true;
    }
}

impl Drop for LokiLease {
    fn drop(&mut self) {
        if self.pool.core.release_on_drop(self.slot_idx, self.broken) {
            PoolCore::spawn_replenish(
                &self.pool,
                |p| &p.core,
                |p| &p.config.id,
                "Loki",
                |p| async move { p.connect_fresh().await },
            );
        }
    }
}
