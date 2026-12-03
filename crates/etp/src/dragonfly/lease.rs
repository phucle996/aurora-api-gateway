use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::dragonfly::config::DragonflyEtpConfig;
use crate::dragonfly::pool::DragonflyEtp;
use crate::error::EtpError;
use crate::pool::PoolCore;
use crate::transport::EtpStream;

pub struct DragonflyLease {
    pool: Arc<DragonflyEtp>,
    slot_idx: usize,
    broken: bool,
}

const _: () = assert!(std::mem::size_of::<DragonflyLease>() == 24);

impl fmt::Debug for DragonflyLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DragonflyLease")
            .field("id", &self.pool.config.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for DragonflyLease {
    type Target = EtpStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `DragonflyLease` exclusively owns initialized `self.slot_idx` until `Drop`.
        unsafe { self.pool.core.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for DragonflyLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: `&mut self` proves unique mutable access to exclusively owned `self.slot_idx`.
        unsafe { &mut *self.pool.core.slot_mut_ptr(self.slot_idx) }
    }
}

impl DragonflyLease {
    #[inline]
    pub(crate) fn new(pool: Arc<DragonflyEtp>, slot_idx: usize) -> Self {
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
    pub fn config(&self) -> &DragonflyEtpConfig {
        &self.pool.config
    }

    #[cold]
    #[inline(never)]
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        self.broken = true;
        let fresh = self.pool.connect_authenticated().await?;
        self.pool.core.replace_slot(self.slot_idx, fresh);
        self.broken = false;
        Ok(())
    }

    #[inline]
    pub fn recreate_in_background(&mut self) {
        self.broken = true;
    }
}

impl Drop for DragonflyLease {
    fn drop(&mut self) {
        if self.pool.core.release_on_drop(self.slot_idx, self.broken) {
            PoolCore::spawn_replenish(
                &self.pool,
                |p| &p.core,
                |p| &p.config.id,
                "Dragonfly",
                |p| async move { p.connect_authenticated().await },
            );
        }
    }
}
