//! Global Gateway Process Metrics (`aurora_observability::metrics::global`).
//!
//! ```text
//!   GlobalMetrics (#[repr(C, align(64))], 128 B = 2 cache lines)
//!     |-- Line 0 (0..64)  : requests_in_flight (AtomicU64) + _pad_l7 [u8; 56]
//!     '-- Line 1 (64..128): ingress_rejected_total | cache_hits_total
//!                           config_reloads_total   | config_reload_errors
//!                           active_generation      | _pad_meta [u8; 24]
//! ```

use std::sync::atomic::{AtomicU64, Ordering};

/// Cacheline-isolated global metrics structure for process-wide L7 lifecycle and control-plane counters.
#[repr(C, align(64))]
pub struct GlobalMetrics {
    /// Instantaneous number of HTTP requests between Phase 1 ingress and Phase 3 log.
    pub requests_in_flight: AtomicU64,
    _pad_l7: [u8; 56],

    /// Requests terminated by Phase 1 ingress plugins (non-`Allow` action).
    pub ingress_rejected_total: AtomicU64,
    /// Phase 1 responses served from the HTTP cache.
    pub cache_hits_total: AtomicU64,
    /// Total configuration reload events applied.
    pub config_reloads_total: AtomicU64,
    /// Failed configuration reload attempts.
    pub config_reload_errors: AtomicU64,
    /// Generation of the currently installed compiled gateway space.
    pub active_generation: AtomicU64,
    _pad_meta: [u8; 24],
}

const _: () = assert!(std::mem::size_of::<GlobalMetrics>() == 128);
const _: () = assert!(std::mem::align_of::<GlobalMetrics>() == 64);

impl Default for GlobalMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobalMetrics {
    /// Creates a zeroed global metrics instance.
    pub const fn new() -> Self {
        Self {
            requests_in_flight: AtomicU64::new(0),
            _pad_l7: [0; 56],
            ingress_rejected_total: AtomicU64::new(0),
            cache_hits_total: AtomicU64::new(0),
            config_reloads_total: AtomicU64::new(0),
            config_reload_errors: AtomicU64::new(0),
            active_generation: AtomicU64::new(0),
            _pad_meta: [0; 24],
        }
    }

    /// Marks a request entering Phase 1 ingress (multi-writer atomic RMW).
    #[inline(always)]
    pub fn request_enter(&self) {
        self.requests_in_flight.fetch_add(1, Ordering::Relaxed);
    }

    /// Marks a request leaving Phase 3 log (multi-writer atomic CAS, saturating at zero).
    #[inline(always)]
    pub fn request_leave(&self) {
        let _ = self
            .requests_in_flight
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
    }

    /// Marks a request entering Phase 1 ingress on a single-writer NGINX worker process (zero `lock` prefix).
    #[inline(always)]
    pub fn request_enter_local(&self) {
        let cur = self.requests_in_flight.load(Ordering::Relaxed);
        self.requests_in_flight
            .store(cur.wrapping_add(1), Ordering::Relaxed);
    }

    /// Marks a request leaving Phase 3 log on a single-writer NGINX worker process (zero `lock` prefix).
    #[inline(always)]
    pub fn request_leave_local(&self) {
        let cur = self.requests_in_flight.load(Ordering::Relaxed);
        self.requests_in_flight
            .store(cur.saturating_sub(1), Ordering::Relaxed);
    }

    /// Records a request terminated by an ingress plugin.
    #[inline(always)]
    pub fn ingress_reject(&self) {
        self.ingress_rejected_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a Phase 1 HTTP cache hit.
    #[inline(always)]
    pub fn cache_hit(&self) {
        self.cache_hits_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a successful configuration reload event.
    #[inline(always)]
    pub fn config_reload(&self) {
        self.config_reloads_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a failed configuration reload attempt.
    #[inline(always)]
    pub fn config_reload_error(&self) {
        self.config_reload_errors.fetch_add(1, Ordering::Relaxed);
    }

    /// Publishes the active compiled-space generation.
    #[inline(always)]
    pub fn set_active_generation(&self, generation: u64) {
        self.active_generation.store(generation, Ordering::Release);
    }
}
