//! Cacheline-Aligned Per-Core Gateway Metrics Slot (`aurora_observability::metrics::slot`).
//!
//! ```text
//!   GatewaySlot (#[repr(C, align(64))], 1 slot per worker core)
//!     |-- 0..8    : status_mask    (AtomicU64 bit i set iff status_counts[i] > 0)
//!     |-- 8..336  : status_counts  ([AtomicU64; InternalStatus::COUNT])
//!     '-- 336..592: counters       ([AtomicU64; 32], 256 B)
//!                     |-- [ 0..2  ] bytes_in, bytes_out
//!                     |-- [ 2..6  ] http_gw_{2xx,3xx,4xx,5xx}
//!                     |-- [ 6..10 ] http_up_{2xx,3xx,4xx,5xx}
//!                     |-- [10..17 ] request_dur  (<=1ms..>1000ms)
//!                     |-- [17..24 ] gateway_dur  (<=100us..>50ms)
//!                     |-- [24..31 ] upstream_dur (<=1ms..>1000ms; Upstream only)
//!                     '-- [  31   ] alignment pad (0)
//!
//!   record_request(&sample)
//!     |-- status_counts[idx] += 1 (Relaxed)
//!     |-- bytes_in/out, http_{gw|up}_{2xx..5xx}, 3-layer latency buckets (Relaxed)
//!     '-- if (status_mask & bit) == 0 -> status_mask.fetch_or(bit, Release)
//! ```

use std::sync::atomic::{AtomicU64, Ordering};

use aurora_engine::lut::InternalStatus;

use super::counter::GATEWAY_COUNTERS_LEN;
use super::types::{RequestMetricsSample, ResponseSource};

// Compile-time guard: 64-bit `status_mask` accommodates up to 64 states.
const _: () = assert!(InternalStatus::COUNT <= 64);

pub const IDX_BYTES_IN: usize = 0;
pub const IDX_BYTES_OUT: usize = 1;

pub const IDX_HTTP_GW_2XX: usize = 2;
pub const IDX_HTTP_GW_3XX: usize = 3;
pub const IDX_HTTP_GW_4XX: usize = 4;
pub const IDX_HTTP_GW_5XX: usize = 5;

pub const IDX_HTTP_UP_2XX: usize = 6;
pub const IDX_HTTP_UP_3XX: usize = 7;
pub const IDX_HTTP_UP_4XX: usize = 8;
pub const IDX_HTTP_UP_5XX: usize = 9;

pub const IDX_REQ_DUR_BASE: usize = 10;
pub const IDX_GW_DUR_BASE: usize = 17;
pub const IDX_UP_DUR_BASE: usize = 24;
pub const IDX_PAD: usize = 31;

#[inline(always)]
const fn ms_latency_bucket_offset(ns: u64) -> usize {
    if ns <= 1_000_000 {
        0
    } else if ns <= 5_000_000 {
        1
    } else if ns <= 10_000_000 {
        2
    } else if ns <= 50_000_000 {
        3
    } else if ns <= 250_000_000 {
        4
    } else if ns <= 1_000_000_000 {
        5
    } else {
        6
    }
}

#[inline(always)]
const fn gw_latency_bucket_offset(ns: u64) -> usize {
    if ns <= 100_000 {
        0
    } else if ns <= 500_000 {
        1
    } else if ns <= 1_000_000 {
        2
    } else if ns <= 5_000_000 {
        3
    } else if ns <= 10_000_000 {
        4
    } else if ns <= 50_000_000 {
        5
    } else {
        6
    }
}

/// Cacheline-aligned per-core atomic metrics slot for gateway HTTP telemetry.
#[repr(C, align(64))]
pub struct GatewaySlot {
    /// Bitmask where bit `i` is set once `status_counts[i]` has been incremented at least once.
    pub status_mask: AtomicU64,
    /// Per-state monotonic request counters indexed by `InternalStatus as usize`.
    pub status_counts: [AtomicU64; InternalStatus::COUNT],
    /// Contiguous bandwidth, HTTP status-class, and 3-layer latency histogram counters.
    pub counters: [AtomicU64; GATEWAY_COUNTERS_LEN],
}

const _: () = assert!(std::mem::align_of::<GatewaySlot>() == 64);

impl Default for GatewaySlot {
    fn default() -> Self {
        Self::new()
    }
}

impl GatewaySlot {
    /// Creates a new zeroed gateway metrics slot.
    pub const fn new() -> Self {
        Self {
            status_mask: AtomicU64::new(0),
            status_counts: [const { AtomicU64::new(0) }; InternalStatus::COUNT],
            counters: [const { AtomicU64::new(0) }; GATEWAY_COUNTERS_LEN],
        }
    }

    /// Records a single completed request into this core-local slot without locks.
    #[inline(always)]
    pub fn record_request(&self, sample: &RequestMetricsSample) {
        let idx = sample.internal_status as usize;
        self.status_counts[idx].fetch_add(1, Ordering::Relaxed);

        if sample.bytes_in > 0 {
            self.counters[IDX_BYTES_IN].fetch_add(sample.bytes_in, Ordering::Relaxed);
        }
        if sample.bytes_out > 0 {
            self.counters[IDX_BYTES_OUT].fetch_add(sample.bytes_out, Ordering::Relaxed);
        }

        let http_idx = match (sample.source, sample.http_status / 100) {
            (ResponseSource::Gateway, 2) => Some(IDX_HTTP_GW_2XX),
            (ResponseSource::Gateway, 3) => Some(IDX_HTTP_GW_3XX),
            (ResponseSource::Gateway, 4) => Some(IDX_HTTP_GW_4XX),
            (ResponseSource::Gateway, 5) => Some(IDX_HTTP_GW_5XX),
            (ResponseSource::Upstream, 2) => Some(IDX_HTTP_UP_2XX),
            (ResponseSource::Upstream, 3) => Some(IDX_HTTP_UP_3XX),
            (ResponseSource::Upstream, 4) => Some(IDX_HTTP_UP_4XX),
            (ResponseSource::Upstream, 5) => Some(IDX_HTTP_UP_5XX),
            _ => None,
        };
        if let Some(cidx) = http_idx {
            self.counters[cidx].fetch_add(1, Ordering::Relaxed);
        }

        let req_bucket = IDX_REQ_DUR_BASE + ms_latency_bucket_offset(sample.request_duration_ns);
        self.counters[req_bucket].fetch_add(1, Ordering::Relaxed);

        let gw_bucket = IDX_GW_DUR_BASE + gw_latency_bucket_offset(sample.gateway_duration_ns);
        self.counters[gw_bucket].fetch_add(1, Ordering::Relaxed);

        if sample.source == ResponseSource::Upstream {
            let up_bucket = IDX_UP_DUR_BASE + ms_latency_bucket_offset(sample.upstream_duration_ns);
            self.counters[up_bucket].fetch_add(1, Ordering::Relaxed);
        }

        // Publish bitmask last with Release so readers observing status_mask (Acquire) see all updates.
        let bit = 1u64 << idx;
        if (self.status_mask.load(Ordering::Relaxed) & bit) == 0 {
            self.status_mask.fetch_or(bit, Ordering::Release);
        }
    }

    /// Accumulates active status counters indicated by `mask` directly into `dst`.
    #[inline(always)]
    pub fn accumulate_status_counts(&self, mut mask: u64, dst: &mut [u64; InternalStatus::COUNT]) {
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if idx < InternalStatus::COUNT {
                dst[idx] = dst[idx].saturating_add(self.status_counts[idx].load(Ordering::Relaxed));
            }
        }
    }

    /// Loads all 32 counters from this slot into `dst` with relaxed ordering.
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
