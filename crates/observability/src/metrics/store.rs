//! Central Lock-Free Per-Core Metrics Store (`aurora_observability::metrics::store`).
//!
//! ```text
//!   GatewaySlot (1 per core)
//!         |
//!         '---> snapshot() (zero hot-path locks, mask-gated)
//!                 v
//!           MetricsSnapshot { gateway, global }
//! ```

use std::sync::atomic::Ordering;

use crate::worker_tls::{WORKER_TLS, init_auto_lane};

use super::counter::{GATEWAY_COUNTERS_LEN, add_gateway_counters};
use super::global::GlobalMetrics;
use super::slot::{
    GatewaySlot, IDX_BYTES_IN, IDX_BYTES_OUT, IDX_GW_DUR_BASE, IDX_REQ_DUR_BASE, IDX_UP_DUR_BASE,
};
use super::snapshot::{
    GatewaySnapshot, GlobalSnapshot, LatencyHistogramSnapshot, MetricsSnapshot,
};
use super::types::{HTTP_STATUS_ARRAY_LEN, RequestMetricsSample, ResponseSource, STATUS_MASK_WORDS};

/// Maximum number of hardware worker core shards supported (power of two).
pub const MAX_METRIC_WORKERS: usize = 128;

/// Sets the explicit zero-based metrics lane for the calling thread.
#[inline]
pub fn set_current_worker_lane(lane: usize) {
    WORKER_TLS.with(|tls| {
        tls.lane.set(lane);
        tls.lane_set.set(true);
    });
}

/// Returns the zero-based metrics lane for the calling thread.
/// Automatically self-allocates an incremental lane index if unconfigured.
#[inline(always)]
pub fn current_worker_lane() -> usize {
    WORKER_TLS.with(|tls| {
        if tls.lane_set.get() {
            tls.lane.get()
        } else {
            init_auto_lane(tls)
        }
    })
}

/// Contiguous, lock-free metrics store housing 1 `GatewaySlot` per active core and `GlobalMetrics`.
pub struct MetricsStore {
    slots: Box<[GatewaySlot]>,
    active_cores: usize,
    shard_mask: usize,
    single_writer: bool,
    global: GlobalMetrics,
}

impl Default for MetricsStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsStore {
    /// Creates a newly initialized metrics store sharded across detected hardware CPU cores.
    pub fn new() -> Self {
        let detected_cores = aurora_engine::hardware::global_hardware_topology()
            .cpu
            .available_cores;
        Self::with_cores(detected_cores)
    }

    /// Creates a single-worker metrics store for multi-process NGINX workers (SWMR, zero `lock` / zero `div` / zero TLS).
    pub fn single_worker() -> Self {
        Self {
            slots: vec![GatewaySlot::new()].into_boxed_slice(),
            active_cores: 1,
            shard_mask: 0,
            single_writer: true,
            global: GlobalMetrics::new(),
        }
    }

    /// Creates a metrics store explicitly bounded to a power-of-two shard count (1 `GatewaySlot` per shard).
    pub fn with_cores(active_cores: usize) -> Self {
        let cores = active_cores.clamp(1, MAX_METRIC_WORKERS).next_power_of_two();
        let shard_mask = cores - 1;
        let mut slots = Vec::with_capacity(cores);
        for _ in 0..cores {
            slots.push(GatewaySlot::new());
        }

        Self {
            slots: slots.into_boxed_slice(),
            active_cores: cores,
            shard_mask,
            single_writer: false,
            global: GlobalMetrics::new(),
        }
    }

    /// Returns `true` when this store was initialized for a single NGINX worker event-loop thread.
    #[inline(always)]
    pub fn is_single_writer(&self) -> bool {
        self.single_writer
    }

    /// Returns the active number of sharded core lanes.
    #[inline(always)]
    pub fn active_cores(&self) -> usize {
        self.active_cores
    }

    /// Returns a reference to the [`GatewaySlot`] bound to `core_id`.
    #[inline(always)]
    pub fn slot_on_core(&self, core_id: usize) -> &GatewaySlot {
        let core_idx = core_id & self.shard_mask;
        // SAFETY: `self.active_cores` is a power of two == `self.slots.len()` and `shard_mask == cores - 1`.
        unsafe { self.slots.get_unchecked(core_idx) }
    }

    /// Returns a reference to the [`GatewaySlot`] assigned to the current thread's core lane.
    #[inline(always)]
    pub fn slot(&self) -> &GatewaySlot {
        self.slot_on_core(current_worker_lane())
    }

    /// Returns a reference to the global process-wide metrics.
    #[inline(always)]
    pub fn global(&self) -> &GlobalMetrics {
        &self.global
    }

    /// Records a completed HTTP request using the single-writer fast path when possible,
    /// falling back to TLS-indexed atomic writes for multi-threaded stores.
    #[inline(always)]
    pub fn record_request(&self, sample: &RequestMetricsSample) {
        if self.single_writer {
            // SAFETY: `single_worker()` always constructs exactly 1 slot at index 0.
            unsafe { self.slots.get_unchecked(0) }.record_request_single_writer(sample);
        } else {
            self.slot().record_request(sample);
        }
    }

    /// Records a completed HTTP request onto an explicit worker core slot.
    #[inline(always)]
    pub fn record_request_on_core(&self, core_id: usize, sample: &RequestMetricsSample) {
        self.slot_on_core(core_id).record_request(sample);
    }

    /// Captures a point-in-time pure snapshot across all active per-core slots.
    pub fn snapshot(&self) -> MetricsSnapshot {
        let mut totals = [0u64; GATEWAY_COUNTERS_LEN];
        let mut gw_mask = [0u64; STATUS_MASK_WORDS];
        let mut up_mask = [0u64; STATUS_MASK_WORDS];
        let mut gw_counts = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);
        let mut up_counts = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);

        for slot in self.slots.iter() {
            let (slot_gw_mask, slot_up_mask) = slot.load_masks();
            let has_gw = GatewaySlot::has_any_bit(&slot_gw_mask);
            let has_up = GatewaySlot::has_any_bit(&slot_up_mask);
            if !has_gw && !has_up {
                continue;
            }
            if has_gw {
                for w in 0..STATUS_MASK_WORDS {
                    gw_mask[w] |= slot_gw_mask[w];
                }
                slot.accumulate_status_counts(ResponseSource::Gateway, &slot_gw_mask, &mut gw_counts);
            }
            if has_up {
                for w in 0..STATUS_MASK_WORDS {
                    up_mask[w] |= slot_up_mask[w];
                }
                slot.accumulate_status_counts(ResponseSource::Upstream, &slot_up_mask, &mut up_counts);
            }
            let mut temp = [0u64; GATEWAY_COUNTERS_LEN];
            slot.load_counters(&mut temp);
            add_gateway_counters(&mut totals, &temp);
        }

        let req_buckets: [u64; 7] = [
            totals[IDX_REQ_DUR_BASE],
            totals[IDX_REQ_DUR_BASE + 1],
            totals[IDX_REQ_DUR_BASE + 2],
            totals[IDX_REQ_DUR_BASE + 3],
            totals[IDX_REQ_DUR_BASE + 4],
            totals[IDX_REQ_DUR_BASE + 5],
            totals[IDX_REQ_DUR_BASE + 6],
        ];
        let gw_buckets: [u64; 7] = [
            totals[IDX_GW_DUR_BASE],
            totals[IDX_GW_DUR_BASE + 1],
            totals[IDX_GW_DUR_BASE + 2],
            totals[IDX_GW_DUR_BASE + 3],
            totals[IDX_GW_DUR_BASE + 4],
            totals[IDX_GW_DUR_BASE + 5],
            totals[IDX_GW_DUR_BASE + 6],
        ];
        let up_buckets: [u64; 7] = [
            totals[IDX_UP_DUR_BASE],
            totals[IDX_UP_DUR_BASE + 1],
            totals[IDX_UP_DUR_BASE + 2],
            totals[IDX_UP_DUR_BASE + 3],
            totals[IDX_UP_DUR_BASE + 4],
            totals[IDX_UP_DUR_BASE + 5],
            totals[IDX_UP_DUR_BASE + 6],
        ];

        let gateway = GatewaySnapshot {
            gateway_status_mask: gw_mask,
            upstream_status_mask: up_mask,
            gateway_status_counts: gw_counts,
            upstream_status_counts: up_counts,
            bytes_in: totals[IDX_BYTES_IN],
            bytes_out: totals[IDX_BYTES_OUT],
            request_duration: LatencyHistogramSnapshot::from_disjoint(&req_buckets),
            gateway_duration: LatencyHistogramSnapshot::from_disjoint(&gw_buckets),
            upstream_duration: LatencyHistogramSnapshot::from_disjoint(&up_buckets),
        };

        let global = GlobalSnapshot {
            requests_in_flight: self.global.requests_in_flight.load(Ordering::Relaxed),
            ingress_rejected_total: self.global.ingress_rejected_total.load(Ordering::Relaxed),
            cache_hits_total: self.global.cache_hits_total.load(Ordering::Relaxed),
            config_reloads_total: self.global.config_reloads_total.load(Ordering::Relaxed),
            config_reload_errors: self.global.config_reload_errors.load(Ordering::Relaxed),
            active_generation: self.global.active_generation.load(Ordering::Acquire),
        };

        MetricsSnapshot {
            captured_at_nanos: aurora_engine::clock::now_unix_nanos(),
            gateway,
            global,
        }
    }
}

static GLOBAL_METRICS: std::sync::OnceLock<std::sync::Arc<MetricsStore>> =
    std::sync::OnceLock::new();

/// Returns the globally shared in-memory metrics store.
pub fn global_metrics() -> std::sync::Arc<MetricsStore> {
    GLOBAL_METRICS
        .get_or_init(|| std::sync::Arc::new(MetricsStore::new()))
        .clone()
}

/// Borrowed accessor for hot paths (no `Arc` refcount traffic per request).
#[inline(always)]
pub fn global_metrics_ref() -> &'static MetricsStore {
    GLOBAL_METRICS.get_or_init(|| std::sync::Arc::new(MetricsStore::new()))
}

/// Initializes the globally shared in-memory metrics store during cold-start bootstrap.
pub fn init_global_metrics(
    metrics: std::sync::Arc<MetricsStore>,
) -> Result<(), std::sync::Arc<MetricsStore>> {
    GLOBAL_METRICS.set(metrics)
}
