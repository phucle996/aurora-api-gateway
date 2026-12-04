use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const FLAG_LIVE: u8 = 1 << 0;
const FLAG_READY: u8 = 1 << 1;
const FLAG_DRAINING: u8 = 1 << 2;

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
    pub fn new() -> Self {
        Self {
            bits: Arc::new(AtomicU8::new(FLAG_LIVE)),
        }
    }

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

    #[inline]
    pub fn set_ready(&self, ready: bool) {
        self.set_flag(FLAG_READY, ready);
    }

    #[inline]
    pub fn set_live(&self, live: bool) {
        self.set_flag(FLAG_LIVE, live);
    }

    #[inline]
    pub fn set_draining(&self, draining: bool) {
        self.set_flag(FLAG_DRAINING, draining);
    }

    #[inline(always)]
    pub fn bits(&self) -> u8 {
        self.bits.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_live(&self) -> bool {
        self.bits() & FLAG_LIVE != 0
    }

    #[inline]
    pub fn is_ready(&self) -> bool {
        self.bits() & FLAG_READY != 0
    }

    #[inline]
    pub fn is_draining(&self) -> bool {
        self.bits() & FLAG_DRAINING != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_flags() {
        let state = HealthState::new();
        assert!(state.is_live());
        assert!(!state.is_ready());
        assert!(!state.is_draining());

        let alias = state.clone();
        alias.set_ready(true);
        alias.set_draining(true);
        assert_eq!(state.bits(), 0b111);

        state.set_ready(false);
        state.set_live(false);
        assert!(!alias.is_live());
        assert!(!alias.is_ready());
        assert!(alias.is_draining());

        let ready = HealthState::live_and_ready();
        assert!(ready.is_live() && ready.is_ready() && !ready.is_draining());
    }
}
