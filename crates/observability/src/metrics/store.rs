use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use crate::worker_tls::{WORKER_TLS, init_auto_lane};

use super::counter::{GATEWAY_COUNTERS_LEN, add_gateway_counters};
use super::global::GlobalMetrics;
use super::shm::SharedMetricsArena;
use super::slot::{
    GatewaySlot, IDX_BYTES_IN, IDX_BYTES_OUT, IDX_COMPRESSION_BYTES_SAVED, IDX_GW_DUR_BASE,
    IDX_REQ_DUR_BASE, IDX_UP_DUR_BASE,
};
use super::snapshot::{
    GatewaySnapshot, GlobalSnapshot, LatencyHistogramSnapshot, MetricsSnapshot,
};
use super::types::{HTTP_STATUS_ARRAY_LEN, RequestMetricsSample, ResponseSource, STATUS_MASK_WORDS};

pub const MAX_METRIC_WORKERS: usize = 128;

#[inline]
pub fn set_current_worker_lane(lane: usize) {
    WORKER_TLS.with(|tls| {
        tls.lane.set(lane);
        tls.lane_set.set(true);
    });
}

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

enum MetricsStorage {
    Heap {
        slots_ptr: NonNull<GatewaySlot>,
        slots_len: usize,
        global_ptr: NonNull<GlobalMetrics>,
    },
    Shared {
        _arena: SharedMetricsArena,
    },
}

impl Drop for MetricsStorage {
    fn drop(&mut self) {
        if let Self::Heap {
            slots_ptr,
            slots_len,
            global_ptr,
        } = *self
        {
            // SAFETY: `slots_ptr` and `global_ptr` came from `Box::into_raw` with `slots_len`.
            unsafe {
                let slice_ptr = std::ptr::slice_from_raw_parts_mut(slots_ptr.as_ptr(), slots_len);
                drop(Box::from_raw(slice_ptr));
                drop(Box::from_raw(global_ptr.as_ptr()));
            }
        }
    }
}

pub struct MetricsStore {
    own_slot: *const GatewaySlot,
    slots_ptr: *const GatewaySlot,
    global_ptr: *const GlobalMetrics,
    active_cores: usize,
    shard_mask: usize,
    single_writer: bool,
    _storage: MetricsStorage,
}

// SAFETY: Pointers remain valid for `_storage`'s lifetime; mutations occur solely via atomics.
unsafe impl Send for MetricsStore {}
// SAFETY: Concurrent access uses atomics only; layout pointers are immutable after init.
unsafe impl Sync for MetricsStore {}

impl Default for MetricsStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsStore {
    fn from_heap_slots(slots: Box<[GatewaySlot]>, single_writer: bool) -> Self {
        let active_cores = slots.len();
        let shard_mask = if active_cores.is_power_of_two() {
            active_cores - 1
        } else {
            0
        };
        let raw_slots = Box::into_raw(slots);
        // SAFETY: `Box::into_raw` returns a non-null pointer covering `active_cores >= 1` slots.
        let slots_nn = unsafe { NonNull::new_unchecked(raw_slots.cast::<GatewaySlot>()) };
        // SAFETY: `Box::into_raw(Box::new(...))` is always non-null.
        let global_nn =
            unsafe { NonNull::new_unchecked(Box::into_raw(Box::new(GlobalMetrics::new()))) };

        let slots_ptr = slots_nn.as_ptr().cast_const();
        let global_ptr = global_nn.as_ptr().cast_const();

        Self {
            own_slot: slots_ptr,
            slots_ptr,
            global_ptr,
            active_cores,
            shard_mask,
            single_writer,
            _storage: MetricsStorage::Heap {
                slots_ptr: slots_nn,
                slots_len: active_cores,
                global_ptr: global_nn,
            },
        }
    }

    pub fn new() -> Self {
        let detected_cores = aurora_engine::hardware::global_hardware_topology()
            .cpu
            .available_cores;
        Self::with_cores(detected_cores)
    }

    pub fn single_worker() -> Self {
        Self::from_heap_slots(vec![GatewaySlot::new()].into_boxed_slice(), true)
    }

    pub fn with_cores(active_cores: usize) -> Self {
        let cores = active_cores.clamp(1, MAX_METRIC_WORKERS).next_power_of_two();
        let mut slots = Vec::with_capacity(cores);
        for _ in 0..cores {
            slots.push(GatewaySlot::new());
        }
        Self::from_heap_slots(slots.into_boxed_slice(), false)
    }

    pub fn from_shared_arena(arena: SharedMetricsArena, worker_id: usize) -> Self {
        let active_cores = arena.worker_count();
        let shard_mask = if active_cores.is_power_of_two() {
            active_cores - 1
        } else {
            0
        };
        let slots_ptr = arena.slots_ptr();
        let global_ptr = arena.global_ptr();
        let own_idx = worker_id % active_cores;
        // SAFETY: `own_idx < active_cores` within `arena`.
        let own_slot = unsafe { slots_ptr.add(own_idx) };

        Self {
            own_slot,
            slots_ptr,
            global_ptr,
            active_cores,
            shard_mask,
            single_writer: true,
            _storage: MetricsStorage::Shared { _arena: arena },
        }
    }

    #[inline(always)]
    fn slots_slice(&self) -> &[GatewaySlot] {
        // SAFETY: `slots_ptr` covers `active_cores` slots owned by `_storage`.
        unsafe { std::slice::from_raw_parts(self.slots_ptr, self.active_cores) }
    }

    #[inline(always)]
    pub fn is_single_writer(&self) -> bool {
        self.single_writer
    }

    #[inline(always)]
    pub fn active_cores(&self) -> usize {
        self.active_cores
    }

    #[inline(always)]
    pub fn slot_on_core(&self, core_id: usize) -> &GatewaySlot {
        let core_idx = if self.shard_mask != 0 || self.active_cores == 1 {
            core_id & self.shard_mask
        } else {
            core_id % self.active_cores
        };
        // SAFETY: `core_idx < active_cores`.
        unsafe { &*self.slots_ptr.add(core_idx) }
    }

    #[inline(always)]
    pub fn slot(&self) -> &GatewaySlot {
        self.slot_on_core(current_worker_lane())
    }

    #[inline(always)]
    pub fn own_slot(&self) -> &GatewaySlot {
        // SAFETY: `own_slot` points to a valid `GatewaySlot` in `_storage`.
        unsafe { &*self.own_slot }
    }

    #[inline(always)]
    pub fn global(&self) -> &GlobalMetrics {
        // SAFETY: `global_ptr` points to a valid `GlobalMetrics` in `_storage`.
        unsafe { &*self.global_ptr }
    }

    #[cold]
    #[inline(never)]
    fn record_request_multi(&self, sample: &RequestMetricsSample) {
        self.slot().record_request(sample);
    }

    #[inline(always)]
    pub fn record_request(&self, sample: &RequestMetricsSample) {
        if self.single_writer {
            // SAFETY: Single-writer worker exclusively mutates `own_slot`.
            unsafe { &*self.own_slot }.record_request_single_writer(sample);
        } else {
            self.record_request_multi(sample);
        }
    }

    #[inline(always)]
    pub fn record_request_on_core(&self, core_id: usize, sample: &RequestMetricsSample) {
        self.slot_on_core(core_id).record_request(sample);
    }

    #[cold]
    #[inline(never)]
    fn request_enter_multi(&self) {
        self.slot().request_enter();
    }

    #[inline(always)]
    pub fn request_enter(&self) {
        if self.single_writer {
            // SAFETY: Single-writer worker exclusively mutates `own_slot`.
            unsafe { &*self.own_slot }.request_enter_single_writer();
        } else {
            self.request_enter_multi();
        }
    }

    #[cold]
    #[inline(never)]
    fn request_leave_multi(&self) {
        self.slot().request_leave();
    }

    #[inline(always)]
    pub fn request_leave(&self) {
        if self.single_writer {
            // SAFETY: Single-writer worker exclusively mutates `own_slot`.
            unsafe { &*self.own_slot }.request_leave_single_writer();
        } else {
            self.request_leave_multi();
        }
    }

    #[cold]
    #[inline(never)]
    fn ingress_reject_multi(&self) {
        self.slot().ingress_reject();
    }

    #[inline(always)]
    pub fn ingress_reject(&self) {
        if self.single_writer {
            // SAFETY: Single-writer worker exclusively mutates `own_slot`.
            unsafe { &*self.own_slot }.ingress_reject_single_writer();
        } else {
            self.ingress_reject_multi();
        }
    }

    #[cold]
    #[inline(never)]
    fn cache_hit_multi(&self) {
        self.slot().cache_hit();
    }

    #[inline(always)]
    pub fn cache_hit(&self) {
        if self.single_writer {
            // SAFETY: Single-writer worker exclusively mutates `own_slot`.
            unsafe { &*self.own_slot }.cache_hit_single_writer();
        } else {
            self.cache_hit_multi();
        }
    }

    #[cold]
    #[inline(never)]
    fn ffi_error_multi(&self) {
        self.slot().ffi_error();
    }

    #[inline(always)]
    pub fn ffi_error(&self) {
        if self.single_writer {
            // SAFETY: Single-writer worker exclusively mutates `own_slot`.
            unsafe { &*self.own_slot }.ffi_error_single_writer();
        } else {
            self.ffi_error_multi();
        }
    }

    #[cold]
    #[inline(never)]
    fn compression_bytes_saved_multi(&self, bytes: u64) {
        self.slot().compression_bytes_saved(bytes);
    }

    #[inline(always)]
    pub fn compression_bytes_saved(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if self.single_writer {
            // SAFETY: Single-writer worker exclusively mutates `own_slot`.
            unsafe { &*self.own_slot }.compression_bytes_saved_single_writer(bytes);
        } else {
            self.compression_bytes_saved_multi(bytes);
        }
    }

    #[inline]
    pub fn in_flight_count(&self) -> u64 {
        let mut total = 0u64;
        for slot in self.slots_slice() {
            total = total.saturating_add(slot.requests_in_flight.load(Ordering::Relaxed));
        }
        total
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        let mut totals = [0u64; GATEWAY_COUNTERS_LEN];
        let mut gw_mask = [0u64; STATUS_MASK_WORDS];
        let mut up_mask = [0u64; STATUS_MASK_WORDS];
        let mut gw_counts = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);
        let mut up_counts = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);

        let mut requests_in_flight = 0u64;
        let mut ingress_rejected_total = 0u64;
        let mut cache_hits_total = 0u64;
        let mut ffi_errors_total = 0u64;
        let mut upstream_retries = 0u64;
        let mut req_sum_ns = 0u128;
        let mut gw_sum_ns = 0u128;
        let mut up_sum_ns = 0u128;

        for slot in self.slots_slice() {
            requests_in_flight =
                requests_in_flight.saturating_add(slot.requests_in_flight.load(Ordering::Relaxed));
            ingress_rejected_total = ingress_rejected_total
                .saturating_add(slot.ingress_rejected_total.load(Ordering::Relaxed));
            cache_hits_total =
                cache_hits_total.saturating_add(slot.cache_hits_total.load(Ordering::Relaxed));
            upstream_retries =
                upstream_retries.saturating_add(slot.upstream_retries_total.load(Ordering::Relaxed));
            ffi_errors_total =
                ffi_errors_total.saturating_add(slot.ffi_errors_total.load(Ordering::Relaxed));

            let (slot_gw_mask, slot_up_mask) = slot.load_masks();
            let has_gw = GatewaySlot::has_any_bit(&slot_gw_mask);
            let has_up = GatewaySlot::has_any_bit(&slot_up_mask);
            if !has_gw && !has_up {
                totals[IDX_COMPRESSION_BYTES_SAVED] = totals[IDX_COMPRESSION_BYTES_SAVED]
                    .saturating_add(slot.counters[IDX_COMPRESSION_BYTES_SAVED].load(Ordering::Relaxed));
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
            req_sum_ns = req_sum_ns
                .saturating_add(u128::from(slot.request_duration_sum_ns.load(Ordering::Relaxed)));
            gw_sum_ns = gw_sum_ns
                .saturating_add(u128::from(slot.gateway_duration_sum_ns.load(Ordering::Relaxed)));
            up_sum_ns = up_sum_ns
                .saturating_add(u128::from(slot.upstream_duration_sum_ns.load(Ordering::Relaxed)));
        }

        let req_buckets = [
            totals[IDX_REQ_DUR_BASE],
            totals[IDX_REQ_DUR_BASE + 1],
            totals[IDX_REQ_DUR_BASE + 2],
            totals[IDX_REQ_DUR_BASE + 3],
            totals[IDX_REQ_DUR_BASE + 4],
            totals[IDX_REQ_DUR_BASE + 5],
            totals[IDX_REQ_DUR_BASE + 6],
        ];
        let gw_buckets = [
            totals[IDX_GW_DUR_BASE],
            totals[IDX_GW_DUR_BASE + 1],
            totals[IDX_GW_DUR_BASE + 2],
            totals[IDX_GW_DUR_BASE + 3],
            totals[IDX_GW_DUR_BASE + 4],
            totals[IDX_GW_DUR_BASE + 5],
            totals[IDX_GW_DUR_BASE + 6],
        ];
        let up_buckets = [
            totals[IDX_UP_DUR_BASE],
            totals[IDX_UP_DUR_BASE + 1],
            totals[IDX_UP_DUR_BASE + 2],
            totals[IDX_UP_DUR_BASE + 3],
            totals[IDX_UP_DUR_BASE + 4],
            totals[IDX_UP_DUR_BASE + 5],
            totals[IDX_UP_DUR_BASE + 6],
        ];

        let global_ref = self.global();
        MetricsSnapshot {
            captured_at_nanos: aurora_engine::clock::now_unix_nanos(),
            gateway: GatewaySnapshot {
                gateway_status_mask: gw_mask,
                upstream_status_mask: up_mask,
                gateway_status_counts: gw_counts,
                upstream_status_counts: up_counts,
                bytes_in: totals[IDX_BYTES_IN],
                bytes_out: totals[IDX_BYTES_OUT],
                compression_bytes_saved: totals[IDX_COMPRESSION_BYTES_SAVED],
                upstream_retries,
                request_duration: LatencyHistogramSnapshot::from_disjoint(&req_buckets, req_sum_ns),
                gateway_duration: LatencyHistogramSnapshot::from_disjoint(&gw_buckets, gw_sum_ns),
                upstream_duration: LatencyHistogramSnapshot::from_disjoint(&up_buckets, up_sum_ns),
            },
            global: GlobalSnapshot {
                requests_in_flight,
                ingress_rejected_total,
                cache_hits_total,
                ffi_errors_total,
                config_reloads_total: global_ref.config_reloads_total.load(Ordering::Relaxed),
                config_reload_errors: global_ref.config_reload_errors.load(Ordering::Relaxed),
                active_generation: global_ref.active_generation.load(Ordering::Acquire),
            },
        }
    }
}

static GLOBAL_METRICS: std::sync::OnceLock<std::sync::Arc<MetricsStore>> =
    std::sync::OnceLock::new();

#[cold]
#[inline(never)]
fn init_default_metrics() -> &'static std::sync::Arc<MetricsStore> {
    GLOBAL_METRICS.get_or_init(|| std::sync::Arc::new(MetricsStore::new()))
}

pub fn global_metrics() -> std::sync::Arc<MetricsStore> {
    match GLOBAL_METRICS.get() {
        Some(m) => m.clone(),
        None => init_default_metrics().clone(),
    }
}

#[inline(always)]
pub fn global_metrics_ref() -> &'static MetricsStore {
    match GLOBAL_METRICS.get() {
        Some(m) => m,
        None => init_default_metrics(),
    }
}

pub fn init_global_metrics(
    metrics: std::sync::Arc<MetricsStore>,
) -> Result<(), std::sync::Arc<MetricsStore>> {
    GLOBAL_METRICS.set(metrics)
}
