//! Memcached session lease (`MemcachedLease`) borrowing `Slot[idx]` in-place inside
//! [`EtpPageArena`] with direct `Deref`/`DerefMut` to [`MemcachedStream`].
//!
//! ```text
//!   MemcachedLease (24B) -> Deref/DerefMut(&mut MemcachedStream at Slot[idx])
//!         ├─► config()                 -> &MemcachedEtpConfig
//!         ├─► reconnect().await        -> connect_fresh -> replace_leased_slot(Slot[idx])
//!         ├─► recreate_in_background() -> sets broken = true
//!         └─► Drop -> healthy: ready_bitmap = 1 | broken: discard + trigger_replenish()
//! ```

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::error::EtpError;
use crate::memcached::config::MemcachedEtpConfig;
use crate::memcached::connect::MemcachedStream;
use crate::memcached::pool::MemcachedEtp;

/// Exclusive RAII lease borrowing a Memcached [`MemcachedStream`] in-place at `Slot[idx]`.
pub struct MemcachedLease {
    pub pool: Arc<MemcachedEtp>,
    pub slot_idx: usize,
    pub broken: bool,
}

const _: () = assert!(std::mem::size_of::<MemcachedLease>() == 24);

impl fmt::Debug for MemcachedLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemcachedLease")
            .field("id", &self.pool.config.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for MemcachedLease {
    type Target = MemcachedStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        unsafe { self.pool.arena.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for MemcachedLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { self.pool.arena.slot_mut(self.slot_idx) }
    }
}

impl MemcachedLease {
    #[inline]
    pub(crate) fn new(pool: Arc<MemcachedEtp>, slot_idx: usize) -> Self {
        Self {
            pool,
            slot_idx,
            broken: false,
        }
    }

    #[inline(always)]
    pub fn config(&self) -> &MemcachedEtpConfig {
        &self.pool.config
    }

    /// Re-establishes a fresh connection and replaces `Slot[idx]` in-place.
    #[cold]
    #[inline(never)]
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        self.broken = true;
        let fresh = self.pool.connect_fresh().await?;
        self.pool.arena.replace_leased_slot(self.slot_idx, fresh);
        self.broken = false;
        Ok(())
    }

    /// Flags this connection as broken so `Drop` discards it and triggers replenishment.
    #[inline]
    pub fn recreate_in_background(&mut self) {
        self.broken = true;
    }
}

impl Drop for MemcachedLease {
    fn drop(&mut self) {
        if !self.broken {
            self.pool.arena.release_healthy_slot(self.slot_idx);
        } else {
            self.pool.arena.discard_broken_slot(self.slot_idx);
            if self.slot_idx < self.pool.arena.baseline_slots {
                self.pool.trigger_replenish();
            }
        }
        self.pool.semaphore.add_permits(1);
    }
}
