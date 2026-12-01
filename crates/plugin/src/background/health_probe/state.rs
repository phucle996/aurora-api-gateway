//! Lock-Free Atomic Health & Readiness State Entity.
//!
//! Tracks Data Plane lifecycle states (`is_live`, `is_ready`, `is_draining`) as three bits of a
//! single shared `AtomicU8`. One `Acquire` load yields a consistent view of all three flags, so
//! the probe hot path performs a single memory read instead of one pointer-chased read per flag.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const FLAG_LIVE: u8 = 1 << 0;
const FLAG_READY: u8 = 1 << 1;
const FLAG_DRAINING: u8 = 1 << 2;

/// Shared lock-free health and readiness state of the Aurora Edge Data Plane.
///
/// Clones share the same underlying atomic word.
#[derive(Debug, Clone)]
pub struct HealthState {
    bits: Arc<AtomicU8>,
}

impl Default for HealthState {
    fn default() -> Self {
        Self::new()
    }
}

impl HealthState {
    /// Creates a new health state with liveness enabled and readiness pending.
    pub fn new() -> Self {
        Self {
            bits: Arc::new(AtomicU8::new(FLAG_LIVE)),
        }
    }

    /// Creates a health state with both liveness and readiness initialized to `true`.
    pub fn live_and_ready() -> Self {
        let state = Self::new();
        state.set_ready(true);
        state
    }

    #[inline]
    fn set_flag(&self, flag: u8, on: bool) {
        if on {
            self.bits.fetch_or(flag, Ordering::Release);
        } else {
            self.bits.fetch_and(!flag, Ordering::Release);
        }
    }

    /// Marks the Data Plane readiness state.
    #[inline]
    pub fn set_ready(&self, ready: bool) {
        self.set_flag(FLAG_READY, ready);
    }

    /// Marks the Data Plane liveness state.
    #[inline]
    pub fn set_live(&self, live: bool) {
        self.set_flag(FLAG_LIVE, live);
    }

    /// Marks whether the Data Plane has entered the graceful draining phase.
    #[inline]
    pub fn set_draining(&self, draining: bool) {
        self.set_flag(FLAG_DRAINING, draining);
    }

    /// Returns all flags in one atomic load (bit 0 = live, bit 1 = ready, bit 2 = draining).
    #[inline(always)]
    pub fn bits(&self) -> u8 {
        self.bits.load(Ordering::Acquire)
    }

    /// Returns `true` if the process is live (event loop responsive, not deadlocked).
    #[inline]
    pub fn is_live(&self) -> bool {
        self.bits() & FLAG_LIVE != 0
    }

    /// Returns `true` if the Data Plane is ready to accept incoming user traffic.
    #[inline]
    pub fn is_ready(&self) -> bool {
        self.bits() & FLAG_READY != 0
    }

    /// Returns `true` if the process has received a shutdown signal and is actively draining connections.
    #[inline]
    pub fn is_draining(&self) -> bool {
        self.bits() & FLAG_DRAINING != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_health_state_transitions() {
        let state = HealthState::new();
        assert!(state.is_live());
        assert!(!state.is_ready());
        assert!(!state.is_draining());

        state.set_ready(true);
        assert!(state.is_ready());

        state.set_draining(true);
        assert!(state.is_draining());
    }

    #[test]
    fn test_live_and_ready_constructor() {
        let state = HealthState::live_and_ready();
        assert!(state.is_live());
        assert!(state.is_ready());
        assert!(!state.is_draining());
    }

    #[test]
    fn test_flags_are_independent_and_shared_across_clones() {
        let state = HealthState::new();
        let alias = state.clone();

        alias.set_ready(true);
        alias.set_draining(true);
        assert_eq!(state.bits(), 0b111);

        state.set_ready(false);
        assert_eq!(alias.bits(), 0b101);

        state.set_live(false);
        assert!(!alias.is_live());
        assert!(alias.is_draining());
        assert_eq!(alias.bits(), 0b100);
    }
}
