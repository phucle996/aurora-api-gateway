//! Point-in-Time Pure In-Memory Gateway Metrics Snapshots (`aurora_observability::metrics::snapshot`).
//!
//! ```text
//!   MetricsStore::snapshot()
//!     |-- GatewaySnapshot
//!     |     |-- gateway_status_mask  [u64; 8] + gateway_status_counts  Box<[u64; 501]>
//!     |     |-- upstream_status_mask [u64; 8] + upstream_status_counts Box<[u64; 501]>
//!     |     |-- bytes_in, bytes_out, compression_bytes_saved, upstream_retries
//!     |     '-- {request,gateway,upstream}_duration: LatencyHistogramSnapshot
//!     '-- GlobalSnapshot
//!           (requests_in_flight, ingress_rejected_total, cache_hits_total,
//!            ffi_errors_total, config_reloads_total, config_reload_errors, active_generation)
//!
//!   snapshot.delta_since(&prev)
//!     |-- Monotonic exact HTTP status counts & cumulative histogram buckets -> saturating_sub
//!     '-- Gauges (requests_in_flight, active_generation)                     -> preserved from self
//! ```

use super::types::{
    HTTP_STATUS_ARRAY_LEN, HTTP_STATUS_SLOTS, ResponseSource, STATUS_MASK_WORDS,
    http_status_to_slot, slot_to_http_status,
};

/// Point-in-time snapshot of a 7-bucket latency histogram with 128-bit nanosecond cumulative sum.
///
/// `le_b0..le_b5` are cumulative bucket counts; `gt_b5` holds observations strictly above
/// the highest finite bound (`total() == le_b5 + gt_b5`), and `sum_ns` tracks cumulative nanoseconds
/// widened to `u128` across worker slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LatencyHistogramSnapshot {
    pub le_b0: u64,
    pub le_b1: u64,
    pub le_b2: u64,
    pub le_b3: u64,
    pub le_b4: u64,
    pub le_b5: u64,
    pub gt_b5: u64,
    pub sum_ns: u128,
}

impl LatencyHistogramSnapshot {
    /// Builds a cumulative snapshot from 7 disjoint per-bucket counts `[b0..b5, gt_b5]` and 128-bit nanosecond sum.
    #[inline]
    pub const fn from_disjoint(buckets: &[u64; 7], sum_ns: u128) -> Self {
        let le_b0 = buckets[0];
        let le_b1 = le_b0.saturating_add(buckets[1]);
        let le_b2 = le_b1.saturating_add(buckets[2]);
        let le_b3 = le_b2.saturating_add(buckets[3]);
        let le_b4 = le_b3.saturating_add(buckets[4]);
        let le_b5 = le_b4.saturating_add(buckets[5]);
        Self {
            le_b0,
            le_b1,
            le_b2,
            le_b3,
            le_b4,
            le_b5,
            gt_b5: buckets[6],
            sum_ns,
        }
    }

    /// Returns total observations across all buckets (`+Inf` bucket / `_count`).
    #[inline(always)]
    pub const fn total(&self) -> u64 {
        self.le_b5.saturating_add(self.gt_b5)
    }

    /// Converts cumulative `le_b0..le_b5` + `gt_b5` into 7 disjoint per-bucket counts (OTLP/StatsD).
    #[inline]
    pub const fn disjoint_buckets(&self) -> [u64; 7] {
        [
            self.le_b0,
            self.le_b1.saturating_sub(self.le_b0),
            self.le_b2.saturating_sub(self.le_b1),
            self.le_b3.saturating_sub(self.le_b2),
            self.le_b4.saturating_sub(self.le_b3),
            self.le_b5.saturating_sub(self.le_b4),
            self.gt_b5,
        ]
    }

    /// Computes an interval delta histogram against an earlier snapshot (`self - prev`).
    #[inline]
    pub const fn delta_since(&self, prev: &Self) -> Self {
        Self {
            le_b0: self.le_b0.saturating_sub(prev.le_b0),
            le_b1: self.le_b1.saturating_sub(prev.le_b1),
            le_b2: self.le_b2.saturating_sub(prev.le_b2),
            le_b3: self.le_b3.saturating_sub(prev.le_b3),
            le_b4: self.le_b4.saturating_sub(prev.le_b4),
            le_b5: self.le_b5.saturating_sub(prev.le_b5),
            gt_b5: self.gt_b5.saturating_sub(prev.gt_b5),
            sum_ns: self.sum_ns.saturating_sub(prev.sum_ns),
        }
    }
}

/// Computes delta counts and active bitmask for a single response source via bit-scan.
fn delta_source_counts(
    curr_mask: &[u64; STATUS_MASK_WORDS],
    curr_counts: &[u64; HTTP_STATUS_ARRAY_LEN],
    prev_counts: &[u64; HTTP_STATUS_ARRAY_LEN],
) -> ([u64; STATUS_MASK_WORDS], Box<[u64; HTTP_STATUS_ARRAY_LEN]>) {
    let mut delta_counts = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);
    let mut delta_mask = [0u64; STATUS_MASK_WORDS];
    for (word_idx, &word) in curr_mask.iter().enumerate() {
        let mut m = word;
        let base = word_idx << 6;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            m &= m - 1;
            let idx = base + bit;
            let d = curr_counts[idx].saturating_sub(prev_counts[idx]);
            if d > 0 {
                delta_counts[idx] = d;
                delta_mask[word_idx] |= 1u64 << bit;
            }
        }
    }
    (delta_mask, delta_counts)
}

/// Aggregated gateway HTTP request, exact status code, bandwidth, and 3-layer latency snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewaySnapshot {
    pub gateway_status_mask: [u64; STATUS_MASK_WORDS],
    pub upstream_status_mask: [u64; STATUS_MASK_WORDS],
    pub gateway_status_counts: Box<[u64; HTTP_STATUS_ARRAY_LEN]>,
    pub upstream_status_counts: Box<[u64; HTTP_STATUS_ARRAY_LEN]>,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub compression_bytes_saved: u64,
    pub upstream_retries: u64,
    pub request_duration: LatencyHistogramSnapshot,
    pub gateway_duration: LatencyHistogramSnapshot,
    pub upstream_duration: LatencyHistogramSnapshot,
}

impl Default for GatewaySnapshot {
    fn default() -> Self {
        Self::zero()
    }
}

impl GatewaySnapshot {
    /// Returns a zero-initialized gateway snapshot.
    pub fn zero() -> Self {
        Self {
            gateway_status_mask: [0; STATUS_MASK_WORDS],
            upstream_status_mask: [0; STATUS_MASK_WORDS],
            gateway_status_counts: Box::new([0; HTTP_STATUS_ARRAY_LEN]),
            upstream_status_counts: Box::new([0; HTTP_STATUS_ARRAY_LEN]),
            bytes_in: 0,
            bytes_out: 0,
            compression_bytes_saved: 0,
            upstream_retries: 0,
            request_duration: LatencyHistogramSnapshot::default(),
            gateway_duration: LatencyHistogramSnapshot::default(),
            upstream_duration: LatencyHistogramSnapshot::default(),
        }
    }

    #[inline(always)]
    fn source_slice(&self, source: ResponseSource) -> (&[u64; STATUS_MASK_WORDS], &[u64; HTTP_STATUS_ARRAY_LEN]) {
        match source {
            ResponseSource::Gateway => (&self.gateway_status_mask, &self.gateway_status_counts),
            ResponseSource::Upstream => (&self.upstream_status_mask, &self.upstream_status_counts),
        }
    }

    /// Returns the exact count recorded for `(source, http_status)`.
    ///
    /// Codes outside `100..=599` read from the shared `other` bucket (`slot 500`).
    #[inline(always)]
    pub fn count(&self, source: ResponseSource, http_status: u16) -> u64 {
        let (_, counts) = self.source_slice(source);
        counts[http_status_to_slot(http_status)]
    }

    /// Visits every observed `(http_status, count)` pair for `source` in ascending status order
    /// (`0` denotes the `"other"` bucket for codes outside `100..=599`).
    #[inline]
    pub fn for_each_status(&self, source: ResponseSource, mut f: impl FnMut(u16, u64)) {
        let (mask, counts) = self.source_slice(source);
        for (word_idx, &word) in mask.iter().enumerate() {
            let mut m = word;
            let base = word_idx << 6;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let idx = base + bit;
                if idx < HTTP_STATUS_SLOTS {
                    let count = counts[idx];
                    if count > 0 {
                        f(slot_to_http_status(idx), count);
                    }
                }
            }
        }
    }

    /// Returns total recorded requests for `source` across all active status slots.
    #[inline]
    pub fn total_for_source(&self, source: ResponseSource) -> u64 {
        let mut sum = 0u64;
        self.for_each_status(source, |_, c| sum = sum.saturating_add(c));
        sum
    }

    /// Computes total requests across both gateway and upstream sources via bit-scan.
    #[inline]
    pub fn total_requests(&self) -> u64 {
        self.total_for_source(ResponseSource::Gateway)
            .saturating_add(self.total_for_source(ResponseSource::Upstream))
    }

    /// Computes an interval delta snapshot against an earlier snapshot (`self - prev`).
    pub fn delta_since(&self, prev: &Self) -> Self {
        let (gateway_status_mask, gateway_status_counts) = delta_source_counts(
            &self.gateway_status_mask,
            &self.gateway_status_counts,
            &prev.gateway_status_counts,
        );
        let (upstream_status_mask, upstream_status_counts) = delta_source_counts(
            &self.upstream_status_mask,
            &self.upstream_status_counts,
            &prev.upstream_status_counts,
        );

        Self {
            gateway_status_mask,
            upstream_status_mask,
            gateway_status_counts,
            upstream_status_counts,
            bytes_in: self.bytes_in.saturating_sub(prev.bytes_in),
            bytes_out: self.bytes_out.saturating_sub(prev.bytes_out),
            compression_bytes_saved: self
                .compression_bytes_saved
                .saturating_sub(prev.compression_bytes_saved),
            upstream_retries: self.upstream_retries.saturating_sub(prev.upstream_retries),
            request_duration: self.request_duration.delta_since(&prev.request_duration),
            gateway_duration: self.gateway_duration.delta_since(&prev.gateway_duration),
            upstream_duration: self.upstream_duration.delta_since(&prev.upstream_duration),
        }
    }
}

/// Point-in-time snapshot of global process-wide L7 and control-plane metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GlobalSnapshot {
    /// HTTP requests currently in flight (gauge).
    pub requests_in_flight: u64,
    /// Requests terminated by Phase 1 ingress plugins (counter).
    pub ingress_rejected_total: u64,
    /// Phase 1 HTTP cache hits (counter).
    pub cache_hits_total: u64,
    /// FFI boundary errors and caught panics across ingress/egress/log phases (counter).
    pub ffi_errors_total: u64,
    /// Total configuration reload cycles applied (counter).
    pub config_reloads_total: u64,
    /// Total failed configuration reload attempts (counter).
    pub config_reload_errors: u64,
    /// Active compiled-space generation (gauge).
    pub active_generation: u64,
}

impl GlobalSnapshot {
    /// Computes an interval delta snapshot against `prev`, preserving instantaneous gauges.
    #[inline]
    pub const fn delta_since(&self, prev: &Self) -> Self {
        Self {
            requests_in_flight: self.requests_in_flight,
            ingress_rejected_total: self
                .ingress_rejected_total
                .saturating_sub(prev.ingress_rejected_total),
            cache_hits_total: self.cache_hits_total.saturating_sub(prev.cache_hits_total),
            ffi_errors_total: self.ffi_errors_total.saturating_sub(prev.ffi_errors_total),
            config_reloads_total: self
                .config_reloads_total
                .saturating_sub(prev.config_reloads_total),
            config_reload_errors: self
                .config_reload_errors
                .saturating_sub(prev.config_reload_errors),
            active_generation: self.active_generation,
        }
    }
}

/// Complete point-in-time snapshot of the metrics store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricsSnapshot {
    /// Monotonic Unix epoch timestamp in nanoseconds when this snapshot was captured.
    pub captured_at_nanos: u64,
    /// Aggregated per-core gateway HTTP and latency metrics.
    pub gateway: GatewaySnapshot,
    /// Global process-wide gauges and counters.
    pub global: GlobalSnapshot,
}

impl Default for MetricsSnapshot {
    fn default() -> Self {
        Self::zero()
    }
}

impl MetricsSnapshot {
    /// Creates a zero-initialized snapshot with current timestamp.
    pub fn zero() -> Self {
        Self {
            captured_at_nanos: aurora_engine::clock::now_unix_nanos(),
            gateway: GatewaySnapshot::zero(),
            global: GlobalSnapshot::default(),
        }
    }

    /// Returns total recorded requests across all exact HTTP status slots.
    #[inline]
    pub fn total_requests(&self) -> u64 {
        self.gateway.total_requests()
    }

    /// Computes an interval delta snapshot against an earlier snapshot (`self - prev`).
    #[inline]
    pub fn delta_since(&self, prev: &Self) -> Self {
        Self {
            captured_at_nanos: self.captured_at_nanos,
            gateway: self.gateway.delta_since(&prev.gateway),
            global: self.global.delta_since(&prev.global),
        }
    }
}
