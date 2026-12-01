//! Upstash session lease (`UpstashLease`) borrowing `Slot[idx]` in-place inside
//! [`EtpPageArena`] with direct `Deref`/`DerefMut` to [`UpstashStream`].
//!
//! ```text
//!   UpstashLease (24B) -> Deref/DerefMut(&mut UpstashStream at Slot[idx])
//!         ├─► config()                 -> &UpstashEtpConfig
//!         ├─► reconnect().await        -> connect_fresh -> replace_leased_slot(Slot[idx])
//!         ├─► recreate_in_background() -> sets broken = true
//!         └─► Drop -> healthy: ready_bitmap = 1 | broken: discard + trigger_replenish()
//! ```

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::error::EtpError;
use crate::upstash::config::UpstashEtpConfig;
use crate::upstash::connect::UpstashStream;
use crate::upstash::pool::UpstashEtp;

/// Exclusive RAII lease borrowing a Upstash [`UpstashStream`] in-place at `Slot[idx]`.
pub struct UpstashLease {
    pub pool: Arc<UpstashEtp>,
    pub slot_idx: usize,
    pub broken: bool,
}

const _: () = assert!(std::mem::size_of::<UpstashLease>() == 24);

impl fmt::Debug for UpstashLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstashLease")
            .field("id", &self.pool.config.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for UpstashLease {
    type Target = UpstashStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        unsafe { self.pool.arena.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for UpstashLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { self.pool.arena.slot_mut(self.slot_idx) }
    }
}

impl UpstashLease {
    #[inline]
    pub(crate) fn new(pool: Arc<UpstashEtp>, slot_idx: usize) -> Self {
        Self {
            pool,
            slot_idx,
            broken: false,
        }
    }

    #[inline(always)]
    pub fn config(&self) -> &UpstashEtpConfig {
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

impl Drop for UpstashLease {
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
