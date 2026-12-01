//! AwsSecretsManager session lease (`AwsSecretsManagerLease`) borrowing `Slot[idx]` in-place inside
//! [`EtpPageArena`] with direct `Deref`/`DerefMut` to [`AwsSecretsManagerStream`].
//!
//! ```text
//!   AwsSecretsManagerLease (24B) -> Deref/DerefMut(&mut AwsSecretsManagerStream at Slot[idx])
//!         ├─► config()                 -> &AwsSecretsManagerEtpConfig
//!         ├─► reconnect().await        -> connect_fresh -> replace_leased_slot(Slot[idx])
//!         ├─► recreate_in_background() -> sets broken = true
//!         └─► Drop -> healthy: ready_bitmap = 1 | broken: discard + trigger_replenish()
//! ```

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::error::EtpError;
use crate::aws_secrets_manager::config::AwsSecretsManagerEtpConfig;
use crate::aws_secrets_manager::connect::AwsSecretsManagerStream;
use crate::aws_secrets_manager::pool::AwsSecretsManagerEtp;

/// Exclusive RAII lease borrowing a AwsSecretsManager [`AwsSecretsManagerStream`] in-place at `Slot[idx]`.
pub struct AwsSecretsManagerLease {
    pub pool: Arc<AwsSecretsManagerEtp>,
    pub slot_idx: usize,
    pub broken: bool,
}

const _: () = assert!(std::mem::size_of::<AwsSecretsManagerLease>() == 24);

impl fmt::Debug for AwsSecretsManagerLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AwsSecretsManagerLease")
            .field("id", &self.pool.config.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for AwsSecretsManagerLease {
    type Target = AwsSecretsManagerStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        unsafe { self.pool.arena.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for AwsSecretsManagerLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { self.pool.arena.slot_mut(self.slot_idx) }
    }
}

impl AwsSecretsManagerLease {
    #[inline]
    pub(crate) fn new(pool: Arc<AwsSecretsManagerEtp>, slot_idx: usize) -> Self {
        Self {
            pool,
            slot_idx,
            broken: false,
        }
    }

    #[inline(always)]
    pub fn config(&self) -> &AwsSecretsManagerEtpConfig {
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

impl Drop for AwsSecretsManagerLease {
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
