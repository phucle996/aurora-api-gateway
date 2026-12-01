//! GCP Memorystore session lease (`GcpMemorystoreLease`).
//!
//! ```text
//!   GcpMemorystoreLease (24 bytes) -> Deref/DerefMut(&mut GcpMemorystoreStream) | reconnect() | recreate_in_background()
//! ```

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::gcp_memorystore::connect::GcpMemorystoreStream;
use crate::error::EtpError;
use crate::gcp_memorystore::pool::GcpMemorystoreNodePool;

/// RAII lease to a GCP IAM-authenticated [`GcpMemorystoreStream`].
pub struct GcpMemorystoreLease {
    pub pool: Arc<GcpMemorystoreNodePool>,
    pub slot_idx: usize,
    pub broken: bool,
}

const _: () = assert!(std::mem::size_of::<GcpMemorystoreLease>() == 24);

impl fmt::Debug for GcpMemorystoreLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GcpMemorystoreLease")
            .field("id", &self.pool.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for GcpMemorystoreLease {
    type Target = GcpMemorystoreStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        unsafe { self.pool.arena.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for GcpMemorystoreLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { self.pool.arena.slot_mut(self.slot_idx) }
    }
}

impl GcpMemorystoreLease {
    pub(crate) fn new(pool: Arc<GcpMemorystoreNodePool>, slot_idx: usize) -> Self {
        Self {
            pool,
            slot_idx,
            broken: false,
        }
    }

    #[cold]
    #[inline(never)]
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        self.broken = true;
        let fresh = self.pool.connect_authenticated().await?;
        self.pool.arena.replace_leased_slot(self.slot_idx, fresh);
        self.broken = false;
        Ok(())
    }

    #[inline]
    pub fn recreate_in_background(&mut self) {
        self.broken = true;
    }
}

impl Drop for GcpMemorystoreLease {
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
