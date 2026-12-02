//! Cacheline-Aligned Per-Core Gateway Metrics Slot (`aurora_observability::metrics::slot`).
//!
//! ```text
//!   GatewaySlot (#[repr(C, align(64))], 0x2180 = 8,576 B = 134 cache lines)
//!     |-- 0x0000..0x0040 : gateway_status_mask    ([AtomicU64; 8],   64 B =  1 CL)
//!     |-- 0x0040..0x0080 : upstream_status_mask   ([AtomicU64; 8],   64 B =  1 CL)
//!     |-- 0x0080..0x0140 : counters               ([AtomicU64; 24], 192 B =  3 CL)
//!     |                      |-- [ 0..2  ] bytes_in, bytes_out
//!     |                      |-- [ 2..9  ] request_dur  (<=1ms..>1000ms)
//!     |                      |-- [ 9..16 ] gateway_dur  (<=100us..>50ms)
//!     |                      |-- [16..23 ] upstream_dur (<=1ms..>1000ms; Upstream only)
//!     |                      '-- [  23   ] compression_bytes_saved_total
//!     |-- 0x0140..0x0180 : lifecycle & dur sums   (64 B = 1 CL, 0 B padding)
//!     |                      |-- requests_in_flight
//!     |                      |-- ingress_rejected_total
//!     |                      |-- cache_hits_total
//!     |                      |-- {request,gateway,upstream}_duration_sum_ns
//!     |                      |-- upstream_retries_total
//!     |                      '-- ffi_errors_total
//!     |-- 0x0180..0x1180 : gateway_status_counts  ([AtomicU64; 512], 4 KiB = 64 CL)
//!     '-- 0x1180..0x2180 : upstream_status_counts ([AtomicU64; 512], 4 KiB = 64 CL)
//!
//!   record_request(&sample) / record_request_single_writer(&sample)
//!     |-- branchless predicate-sum latency buckets (zero jb ladders)
//!     |-- exact HTTP slot (http_status_to_slot(http_status))
//!     '-- single-writer worker path emits zero `lock` prefixes (SWMR safe with Relaxed loads/stores)
//! ```

use std::sync::atomic::{AtomicU64, Ordering};

use super::counter::GATEWAY_COUNTERS_LEN;
use super::types::{
    HTTP_STATUS_ARRAY_LEN, HTTP_STATUS_SLOTS, RequestMetricsSample, ResponseSource,
    STATUS_MASK_WORDS, http_status_to_slot,
};

// Compile-time guard: 8 x 64-bit mask words accommodate all 501 active slots inside 512 aligned slots.
const _: () = assert!(STATUS_MASK_WORDS * 64 == HTTP_STATUS_ARRAY_LEN);
const _: () = assert!(HTTP_STATUS_ARRAY_LEN >= HTTP_STATUS_SLOTS);

pub const IDX_BYTES_IN: usize = 0;
pub const IDX_BYTES_OUT: usize = 1;

pub const IDX_REQ_DUR_BASE: usize = 2;
pub const IDX_GW_DUR_BASE: usize = 9;
pub const IDX_UP_DUR_BASE: usize = 16;
pub const IDX_COMPRESSION_BYTES_SAVED: usize = 23;

#[inline(always)]
pub(crate) const fn ms_latency_bucket_offset(ns: u64) -> usize {
    (ns > 1_000_000) as usize
        + (ns > 5_000_000) as usize
        + (ns > 10_000_000) as usize
        + (ns > 50_000_000) as usize
        + (ns > 250_000_000) as usize
        + (ns > 1_000_000_000) as usize
}

#[inline(always)]
pub(crate) const fn gw_latency_bucket_offset(ns: u64) -> usize {
    (ns > 100_000) as usize
        + (ns > 500_000) as usize
        + (ns > 1_000_000) as usize
        + (ns > 5_000_000) as usize
        + (ns > 10_000_000) as usize
        + (ns > 50_000_000) as usize
}

#[inline(always)]
fn add_slot_u64<const ATOMIC_RMW: bool>(slot: &AtomicU64, delta: u64) {
    if ATOMIC_RMW {
        slot.fetch_add(delta, Ordering::Relaxed);
    } else {
        slot.store(slot.load(Ordering::Relaxed).wrapping_add(delta), Ordering::Relaxed);
    }
}

/// Cacheline-aligned per-core atomic metrics slot for exact HTTP status and 3-layer latency telemetry.
#[repr(C, align(64))]
pub struct GatewaySlot {
    /// Occupancy bitmap for `gateway_status_counts` (`1` bit per observed status slot).
    pub gateway_status_mask: [AtomicU64; STATUS_MASK_WORDS],
    /// Occupancy bitmap for `upstream_status_counts` (`1` bit per observed status slot).
    pub upstream_status_mask: [AtomicU64; STATUS_MASK_WORDS],
    /// Contiguous bandwidth and 3-layer latency histogram counters (starts at offset 128, 3 CLs).
    pub counters: [AtomicU64; GATEWAY_COUNTERS_LEN],
    /// Instantaneous number of HTTP requests currently in flight on this worker slot (offset 320, 1 CL).
    pub requests_in_flight: AtomicU64,
    /// Requests terminated by Phase 1 ingress plugins on this worker slot.
    pub ingress_rejected_total: AtomicU64,
    /// Phase 1 responses served from the HTTP cache on this worker slot.
    pub cache_hits_total: AtomicU64,
    /// Cumulative end-to-end request duration sum in nanoseconds on this worker slot.
    pub request_duration_sum_ns: AtomicU64,
    /// Cumulative gateway-only processing overhead sum in nanoseconds on this worker slot.
    pub gateway_duration_sum_ns: AtomicU64,
    /// Cumulative upstream response duration sum in nanoseconds on this worker slot (`Upstream` only).
    pub upstream_duration_sum_ns: AtomicU64,
    /// Cumulative upstream peer retry attempts (`attempts - 1`) on this worker slot.
    pub upstream_retries_total: AtomicU64,
    /// Cumulative FFI boundary errors and caught panics on this worker slot.
    pub ffi_errors_total: AtomicU64,
    /// Exact per-status monotonic request counters for gateway-originated responses (4 KiB = 64 CLs).
    pub gateway_status_counts: [AtomicU64; HTTP_STATUS_ARRAY_LEN],
    /// Exact per-status monotonic request counters for upstream-originated responses (4 KiB = 64 CLs).
    pub upstream_status_counts: [AtomicU64; HTTP_STATUS_ARRAY_LEN],
}

const _: () = assert!(std::mem::align_of::<GatewaySlot>() == 64);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, gateway_status_mask) == 0);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, upstream_status_mask) == 64);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, counters) == 128);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, requests_in_flight) == 320);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, request_duration_sum_ns) == 344);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, gateway_duration_sum_ns) == 352);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, upstream_duration_sum_ns) == 360);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, upstream_retries_total) == 368);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, ffi_errors_total) == 376);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, gateway_status_counts) == 384);
const _: () = assert!(std::mem::offset_of!(GatewaySlot, upstream_status_counts) == 4480);
const _: () = assert!(std::mem::size_of::<GatewaySlot>() == 8576);

impl Default for GatewaySlot {
    fn default() -> Self {
        Self::new()
    }
}

impl GatewaySlot {
    /// Creates a new zeroed gateway metrics slot.
    pub const fn new() -> Self {
        Self {
            gateway_status_mask: [const { AtomicU64::new(0) }; STATUS_MASK_WORDS],
            upstream_status_mask: [const { AtomicU64::new(0) }; STATUS_MASK_WORDS],
            counters: [const { AtomicU64::new(0) }; GATEWAY_COUNTERS_LEN],
            requests_in_flight: AtomicU64::new(0),
            ingress_rejected_total: AtomicU64::new(0),
            cache_hits_total: AtomicU64::new(0),
            request_duration_sum_ns: AtomicU64::new(0),
            gateway_duration_sum_ns: AtomicU64::new(0),
            upstream_duration_sum_ns: AtomicU64::new(0),
            upstream_retries_total: AtomicU64::new(0),
            ffi_errors_total: AtomicU64::new(0),
            gateway_status_counts: [const { AtomicU64::new(0) }; HTTP_STATUS_ARRAY_LEN],
            upstream_status_counts: [const { AtomicU64::new(0) }; HTTP_STATUS_ARRAY_LEN],
        }
    }

    #[inline(always)]
    fn record_request_inner<const ATOMIC_RMW: bool>(&self, sample: &RequestMetricsSample) {
        if sample.bytes_in > 0 {
            add_slot_u64::<ATOMIC_RMW>(&self.counters[IDX_BYTES_IN], sample.bytes_in);
        }
        if sample.bytes_out > 0 {
            add_slot_u64::<ATOMIC_RMW>(&self.counters[IDX_BYTES_OUT], sample.bytes_out);
        }

        let idx = http_status_to_slot(sample.http_status);
        let word = idx >> 6;
        let bit = 1u64 << (idx & 63);
        let (masks, counts) = match sample.source {
            ResponseSource::Gateway => (&self.gateway_status_mask, &self.gateway_status_counts),
            ResponseSource::Upstream => (&self.upstream_status_mask, &self.upstream_status_counts),
        };
        add_slot_u64::<ATOMIC_RMW>(&counts[idx], 1);

        let req_bucket = IDX_REQ_DUR_BASE + ms_latency_bucket_offset(sample.request_duration_ns);
        add_slot_u64::<ATOMIC_RMW>(&self.counters[req_bucket], 1);
        add_slot_u64::<ATOMIC_RMW>(&self.request_duration_sum_ns, sample.request_duration_ns);

        let gw_bucket = IDX_GW_DUR_BASE + gw_latency_bucket_offset(sample.gateway_duration_ns);
        add_slot_u64::<ATOMIC_RMW>(&self.counters[gw_bucket], 1);
        add_slot_u64::<ATOMIC_RMW>(&self.gateway_duration_sum_ns, sample.gateway_duration_ns);

        if sample.source == ResponseSource::Upstream {
            let up_bucket = IDX_UP_DUR_BASE + ms_latency_bucket_offset(sample.upstream_duration_ns);
            add_slot_u64::<ATOMIC_RMW>(&self.counters[up_bucket], 1);
            add_slot_u64::<ATOMIC_RMW>(&self.upstream_duration_sum_ns, sample.upstream_duration_ns);
        }
        if sample.upstream_retries > 0 {
            add_slot_u64::<ATOMIC_RMW>(
                &self.upstream_retries_total,
                u64::from(sample.upstream_retries),
            );
        }

        // Publish bitmask last with Release so readers observing Acquire see prior counter stores.
        let mask_cur = masks[word].load(Ordering::Relaxed);
        if (mask_cur & bit) == 0 {
            if ATOMIC_RMW {
                masks[word].fetch_or(bit, Ordering::Release);
            } else {
                masks[word].store(mask_cur | bit, Ordering::Release);
            }
        }
    }

    /// Records a single completed request safely across concurrent writers on the same slot.
    #[inline(always)]
    pub fn record_request(&self, sample: &RequestMetricsSample) {
        self.record_request_inner::<true>(sample);
    }

    /// Records a single completed request from the sole owning NGINX worker thread (SWMR, zero `lock`).
    #[inline(always)]
    pub fn record_request_single_writer(&self, sample: &RequestMetricsSample) {
        self.record_request_inner::<false>(sample);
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

    /// Records a request terminated by an ingress plugin (multi-writer atomic RMW).
    #[inline(always)]
    pub fn ingress_reject(&self) {
        self.ingress_rejected_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a Phase 1 HTTP cache hit (multi-writer atomic RMW).
    #[inline(always)]
    pub fn cache_hit(&self) {
        self.cache_hits_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Marks a request entering Phase 1 ingress from the sole owning worker thread (SWMR, zero `lock`).
    #[inline(always)]
    pub fn request_enter_single_writer(&self) {
        let cur = self.requests_in_flight.load(Ordering::Relaxed);
        self.requests_in_flight
            .store(cur.wrapping_add(1), Ordering::Relaxed);
    }

    /// Marks a request leaving Phase 3 log from the sole owning worker thread (SWMR, zero `lock`).
    #[inline(always)]
    pub fn request_leave_single_writer(&self) {
        let cur = self.requests_in_flight.load(Ordering::Relaxed);
        self.requests_in_flight
            .store(cur.saturating_sub(1), Ordering::Relaxed);
    }

    /// Records an ingress-rejected request from the sole owning worker thread (SWMR, zero `lock`).
    #[inline(always)]
    pub fn ingress_reject_single_writer(&self) {
        let cur = self.ingress_rejected_total.load(Ordering::Relaxed);
        self.ingress_rejected_total
            .store(cur.wrapping_add(1), Ordering::Relaxed);
    }

    /// Records a Phase 1 cache hit from the sole owning worker thread (SWMR, zero `lock`).
    #[inline(always)]
    pub fn cache_hit_single_writer(&self) {
        let cur = self.cache_hits_total.load(Ordering::Relaxed);
        self.cache_hits_total
            .store(cur.wrapping_add(1), Ordering::Relaxed);
    }

    /// Records an FFI boundary error or caught panic (multi-writer atomic RMW).
    #[inline(always)]
    pub fn ffi_error(&self) {
        self.ffi_errors_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Records an FFI boundary error or caught panic from the sole owning worker thread (SWMR, zero `lock`).
    #[inline(always)]
    pub fn ffi_error_single_writer(&self) {
        let cur = self.ffi_errors_total.load(Ordering::Relaxed);
        self.ffi_errors_total
            .store(cur.wrapping_add(1), Ordering::Relaxed);
    }

    /// Records response payload bytes saved by egress compression (multi-writer atomic RMW).
    #[inline(always)]
    pub fn compression_bytes_saved(&self, bytes: u64) {
        if bytes > 0 {
            self.counters[IDX_COMPRESSION_BYTES_SAVED].fetch_add(bytes, Ordering::Relaxed);
        }
    }

    /// Records response payload bytes saved by egress compression from the sole owning worker thread (SWMR, zero `lock`).
    #[inline(always)]
    pub fn compression_bytes_saved_single_writer(&self, bytes: u64) {
        if bytes > 0 {
            let cur = self.counters[IDX_COMPRESSION_BYTES_SAVED].load(Ordering::Relaxed);
            self.counters[IDX_COMPRESSION_BYTES_SAVED]
                .store(cur.wrapping_add(bytes), Ordering::Relaxed);
        }
    }

    /// Loads both 8-word status bitmasks using `Acquire` ordering.
    #[inline]
    pub fn load_masks(&self) -> ([u64; STATUS_MASK_WORDS], [u64; STATUS_MASK_WORDS]) {
        let mut gw = [0u64; STATUS_MASK_WORDS];
        let mut up = [0u64; STATUS_MASK_WORDS];
        for i in 0..STATUS_MASK_WORDS {
            gw[i] = self.gateway_status_mask[i].load(Ordering::Acquire);
            up[i] = self.upstream_status_mask[i].load(Ordering::Acquire);
        }
        (gw, up)
    }

    /// Returns `true` if any bit is set in `mask`.
    #[inline(always)]
    pub fn has_any_bit(mask: &[u64; STATUS_MASK_WORDS]) -> bool {
        (mask[0] | mask[1] | mask[2] | mask[3] | mask[4] | mask[5] | mask[6] | mask[7]) != 0
    }

    /// Accumulates active status counters indicated by `mask` for `source` directly into `dst`.
    #[inline]
    pub fn accumulate_status_counts(
        &self,
        source: ResponseSource,
        mask: &[u64; STATUS_MASK_WORDS],
        dst: &mut [u64; HTTP_STATUS_ARRAY_LEN],
    ) {
        let counts = match source {
            ResponseSource::Gateway => &self.gateway_status_counts,
            ResponseSource::Upstream => &self.upstream_status_counts,
        };
        for (word_idx, &word) in mask.iter().enumerate() {
            let mut m = word;
            let base = word_idx << 6;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let idx = base + bit;
                dst[idx] = dst[idx].saturating_add(counts[idx].load(Ordering::Relaxed));
            }
        }
    }

    /// Loads all 24 transport/histogram counters from this slot into `dst` with relaxed ordering.
    #[inline(always)]
    pub fn load_counters(&self, dst: &mut [u64; GATEWAY_COUNTERS_LEN]) {
        let mut i = 0;
        while i < GATEWAY_COUNTERS_LEN {
            dst[i] = self.counters[i].load(Ordering::Relaxed);
            dst[i + 1] = self.counters[i + 1].load(Ordering::Relaxed);
            dst[i + 2] = self.counters[i + 2].load(Ordering::Relaxed);
            dst[i + 3] = self.counters[i + 3].load(Ordering::Relaxed);
            i += 4;
        }
    }
}
