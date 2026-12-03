use std::sync::atomic::{AtomicU64, Ordering};

#[repr(C, align(64))]
pub struct GlobalMetrics {
    pub config_reloads_total: AtomicU64,
    pub config_reload_errors: AtomicU64,
    pub active_generation: AtomicU64,
    _pad: [u8; 40],
}

const _: () = assert!(std::mem::size_of::<GlobalMetrics>() == 64);
const _: () = assert!(std::mem::align_of::<GlobalMetrics>() == 64);

impl Default for GlobalMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobalMetrics {
    pub const fn new() -> Self {
        Self {
            config_reloads_total: AtomicU64::new(0),
            config_reload_errors: AtomicU64::new(0),
            active_generation: AtomicU64::new(0),
            _pad: [0; 40],
        }
    }

    #[inline(always)]
    pub fn config_reload(&self) {
        self.config_reloads_total.fetch_add(1, Ordering::Relaxed);
    }

    #[inline(always)]
    pub fn config_reload_error(&self) {
        self.config_reload_errors.fetch_add(1, Ordering::Relaxed);
    }

    #[inline(always)]
    pub fn set_active_generation(&self, generation: u64) {
        self.active_generation.store(generation, Ordering::Release);
    }
}
