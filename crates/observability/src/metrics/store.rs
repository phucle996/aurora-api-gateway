//! Central Lock-Free Per-Core Metrics Store (`aurora_observability::metrics::store`).
//!
//! ```text
//!   Core 0                Core 1                Core C-1
//!   GatewaySlot (592 B)   GatewaySlot (592 B)   GatewaySlot (592 B)
//!         |                     |                     |
//!         '---------------------+---------------------'
//!                               |  snapshot() (zero heap alloc, mask-gated)
//!                               v
//!                        MetricsSnapshot
//!                          |-- gateway: GatewaySnapshot
//!                          '-- global:  GlobalSnapshot
//! ```

use std::sync::atomic::Ordering;

use aurora_engine::lut::InternalStatus;

use crate::worker_tls::{WORKER_TLS, init_auto_lane};

use super::counter::{GATEWAY_COUNTERS_LEN, add_gateway_counters};
use super::global::GlobalMetrics;
use super::slot::{
    GatewaySlot, IDX_BYTES_IN, IDX_BYTES_OUT, IDX_GW_DUR_BASE, IDX_HTTP_GW_2XX,
    IDX_HTTP_GW_3XX, IDX_HTTP_GW_4XX, IDX_HTTP_GW_5XX, IDX_HTTP_UP_2XX, IDX_HTTP_UP_3XX,
    IDX_HTTP_UP_4XX, IDX_HTTP_UP_5XX, IDX_REQ_DUR_BASE, IDX_UP_DUR_BASE,
};
use super::snapshot::{
    GatewaySnapshot, GlobalSnapshot, LatencyHistogramSnapshot, MetricsSnapshot,
};
use super::types::RequestMetricsSample;

/// Maximum number of hardware worker core shards supported.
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

    /// Creates a metrics store explicitly bounded to `active_cores` shards (1 `GatewaySlot` per core).
    pub fn with_cores(active_cores: usize) -> Self {
        let cores = active_cores.clamp(1, MAX_METRIC_WORKERS);
        let mut slots = Vec::with_capacity(cores);
        for _ in 0..cores {
            slots.push(GatewaySlot::new());
        }

        Self {
            slots: slots.into_boxed_slice(),
            active_cores: cores,
            global: GlobalMetrics::new(),
        }
    }

    /// Returns the active number of sharded core lanes.
    #[inline(always)]
    pub fn active_cores(&self) -> usize {
        self.active_cores
    }

    /// Returns a reference to the [`GatewaySlot`] bound to `core_id`.
    #[inline(always)]
    pub fn slot_on_core(&self, core_id: usize) -> &GatewaySlot {
        let core_idx = core_id % self.active_cores;
        // SAFETY: core_idx < self.active_cores == self.slots.len().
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

    /// Records a completed HTTP request onto the calling thread's core-local slot.
    #[inline(always)]
    pub fn record_request(&self, sample: &RequestMetricsSample) {
        self.slot().record_request(sample);
    }

    /// Records a completed HTTP request onto an explicit worker core slot.
    #[inline(always)]
    pub fn record_request_on_core(&self, core_id: usize, sample: &RequestMetricsSample) {
        self.slot_on_core(core_id).record_request(sample);
    }

    /// Captures a point-in-time pure snapshot across all per-core slots with zero heap allocations.
    pub fn snapshot(&self) -> MetricsSnapshot {
        let mut totals = [0u64; GATEWAY_COUNTERS_LEN];
        let mut status_mask = 0u64;
        let mut status_counts = [0u64; InternalStatus::COUNT];

        for slot in self.slots.iter() {
            let mask = slot.status_mask.load(Ordering::Acquire);
            if mask == 0 {
                continue;
            }
            status_mask |= mask;
            slot.accumulate_status_counts(mask, &mut status_counts);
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
            status_mask,
            status_counts,
            http_gateway_2xx: totals[IDX_HTTP_GW_2XX],
            http_gateway_3xx: totals[IDX_HTTP_GW_3XX],
            http_gateway_4xx: totals[IDX_HTTP_GW_4XX],
            http_gateway_5xx: totals[IDX_HTTP_GW_5XX],
            http_upstream_2xx: totals[IDX_HTTP_UP_2XX],
            http_upstream_3xx: totals[IDX_HTTP_UP_3XX],
            http_upstream_4xx: totals[IDX_HTTP_UP_4XX],
            http_upstream_5xx: totals[IDX_HTTP_UP_5XX],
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
