//! NATS session lease (`NatsLease`) borrowing `Slot[idx]` in-place inside [`EtpPageArena`]
//! with direct `Deref`/`DerefMut` to [`NatsStream`], in-place `reconnect()`, and
//! `recreate_in_background()`.
//!
//! ```text
//!   Plugin uses NatsLease (Deref / DerefMut -> &mut NatsStream at Slot[idx])
//!         │
//!         ├─► Error -> reconnect().await ──► connect_authenticated -> replace_leased_slot(idx)
//!         ├─► Error -> recreate_in_background() ──► sets broken = true
//!         └─► Drop:
//!               ├─ !broken && idx < baseline  ──► L2 prefetch + ready_bitmap[idx] = 1
//!               ├─ !broken && idx >= baseline ──► auto-decay burst slot
//!               └─  broken                    ──► discard + trigger_replenish()
//!               └─  semaphore.add_permits(1)  ──► return semaphore permit
//! ```

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::nats::connect::NatsStream;
use crate::error::EtpError;
use crate::nats::pool::NatsEtp;

/// Exclusive RAII lease borrowing an authenticated NATS [`NatsStream`] at `Slot[idx]`.
pub struct NatsLease {
    pub pool: Arc<NatsEtp>,
    pub slot_idx: usize,
    pub broken: bool,
}

const _: () = assert!(std::mem::size_of::<NatsLease>() == 24);

impl fmt::Debug for NatsLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NatsLease")
            .field("id", &self.pool.config.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for NatsLease {
    type Target = NatsStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        unsafe { self.pool.arena.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for NatsLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { self.pool.arena.slot_mut(self.slot_idx) }
    }
}

impl NatsLease {
    pub(crate) fn new(pool: Arc<NatsEtp>, slot_idx: usize) -> Self {
        Self {
            pool,
            slot_idx,
            broken: false,
        }
    }

    /// Establishes and authenticates a fresh NATS connection and replaces `Slot[idx]`
    /// in-place while retaining the semaphore permit.
    #[cold]
    #[inline(never)]
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        self.broken = true;
        let fresh = self.pool.connect_authenticated().await?;
        self.pool.arena.replace_leased_slot(self.slot_idx, fresh);
        self.broken = false;
        Ok(())
    }

    /// Flags this connection as broken so `Drop` discards it and triggers replenishment.
    #[inline(always)]
    pub fn config(&self) -> &crate::nats::config::NatsEtpConfig {
        &self.pool.config
    }

    #[inline]
    pub fn recreate_in_background(&mut self) {
        self.broken = true;
    }
}

impl Drop for NatsLease {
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
