//! Auth0 session lease (`Auth0Lease`) borrowing `Slot[idx]` in-place inside
//! [`EtpPageArena`] with direct `Deref`/`DerefMut` to [`Auth0Stream`].
//!
//! ```text
//!   Auth0Lease (24B) -> Deref/DerefMut(&mut Auth0Stream at Slot[idx])
//!         ├─► config()                 -> &Auth0EtpConfig
//!         ├─► reconnect().await        -> connect_fresh -> replace_leased_slot(Slot[idx])
//!         ├─► recreate_in_background() -> sets broken = true
//!         └─► Drop -> healthy: ready_bitmap = 1 | broken: discard + trigger_replenish()
//! ```

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::error::EtpError;
use crate::auth0::config::Auth0EtpConfig;
use crate::auth0::connect::Auth0Stream;
use crate::auth0::pool::Auth0Etp;

/// Exclusive RAII lease borrowing a Auth0 [`Auth0Stream`] in-place at `Slot[idx]`.
pub struct Auth0Lease {
    pub pool: Arc<Auth0Etp>,
    pub slot_idx: usize,
    pub broken: bool,
}

const _: () = assert!(std::mem::size_of::<Auth0Lease>() == 24);

impl fmt::Debug for Auth0Lease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth0Lease")
            .field("id", &self.pool.config.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for Auth0Lease {
    type Target = Auth0Stream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        unsafe { self.pool.arena.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for Auth0Lease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { self.pool.arena.slot_mut(self.slot_idx) }
    }
}

impl Auth0Lease {
    #[inline]
    pub(crate) fn new(pool: Arc<Auth0Etp>, slot_idx: usize) -> Self {
        Self {
            pool,
            slot_idx,
            broken: false,
        }
    }

    #[inline(always)]
    pub fn config(&self) -> &Auth0EtpConfig {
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

impl Drop for Auth0Lease {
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
