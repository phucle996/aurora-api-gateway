//! Point-in-Time Pure In-Memory Gateway Metrics Snapshots (`aurora_observability::metrics::snapshot`).
//!
//! ```text
//!   MetricsStore::snapshot()
//!     |-- GatewaySnapshot
//!     |     |-- status_mask + status_counts[InternalStatus::COUNT]
//!     |     |-- http_gateway_{2xx..5xx}, http_upstream_{2xx..5xx}
//!     |     |-- bytes_in, bytes_out
//!     |     '-- {request,gateway,upstream}_duration: LatencyHistogramSnapshot
//!     |           (cumulative le_b0..le_b5, non-cumulative gt_b5 -> total() = le_b5 + gt_b5)
//!     '-- GlobalSnapshot
//!           (requests_in_flight, ingress_rejected_total, cache_hits_total,
//!            config_reloads_total, config_reload_errors, active_generation)
//!
//!   snapshot.delta_since(&prev)
//!     |-- Monotonic counters & cumulative histogram buckets -> saturating_sub
//!     '-- Gauges (requests_in_flight, active_generation)    -> preserved from self
//! ```

use aurora_engine::lut::InternalStatus;

/// Point-in-time snapshot of a 7-bucket latency histogram.
///
/// `le_b0..le_b5` are cumulative bucket counts; `gt_b5` holds observations strictly above
/// the highest finite bound (`total() == le_b5 + gt_b5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LatencyHistogramSnapshot {
    pub le_b0: u64,
    pub le_b1: u64,
    pub le_b2: u64,
    pub le_b3: u64,
    pub le_b4: u64,
    pub le_b5: u64,
    pub gt_b5: u64,
}

impl LatencyHistogramSnapshot {
    /// Builds a cumulative snapshot from 7 disjoint per-bucket counts `[b0..b5, gt_b5]`.
    #[inline]
    pub const fn from_disjoint(buckets: &[u64; 7]) -> Self {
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
        }
    }
}

/// Aggregated gateway HTTP request, bandwidth, and 3-layer latency snapshot across all core slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatewaySnapshot {
    /// Bitmask where bit `i` is set iff `status_counts[i] > 0`.
    pub status_mask: u64,
    /// Per-state cumulative request counts indexed by `InternalStatus as usize`.
    pub status_counts: [u64; InternalStatus::COUNT],
    pub http_gateway_2xx: u64,
    pub http_gateway_3xx: u64,
    pub http_gateway_4xx: u64,
    pub http_gateway_5xx: u64,
    pub http_upstream_2xx: u64,
    pub http_upstream_3xx: u64,
    pub http_upstream_4xx: u64,
    pub http_upstream_5xx: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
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
    pub const fn zero() -> Self {
        Self {
            status_mask: 0,
            status_counts: [0; InternalStatus::COUNT],
            http_gateway_2xx: 0,
            http_gateway_3xx: 0,
            http_gateway_4xx: 0,
            http_gateway_5xx: 0,
            http_upstream_2xx: 0,
            http_upstream_3xx: 0,
            http_upstream_4xx: 0,
            http_upstream_5xx: 0,
            bytes_in: 0,
            bytes_out: 0,
            request_duration: LatencyHistogramSnapshot {
                le_b0: 0,
                le_b1: 0,
                le_b2: 0,
                le_b3: 0,
                le_b4: 0,
                le_b5: 0,
                gt_b5: 0,
            },
            gateway_duration: LatencyHistogramSnapshot {
                le_b0: 0,
                le_b1: 0,
                le_b2: 0,
                le_b3: 0,
                le_b4: 0,
                le_b5: 0,
                gt_b5: 0,
            },
            upstream_duration: LatencyHistogramSnapshot {
                le_b0: 0,
                le_b1: 0,
                le_b2: 0,
                le_b3: 0,
                le_b4: 0,
                le_b5: 0,
                gt_b5: 0,
            },
        }
    }

    /// Returns the request count recorded for a specific [`InternalStatus`].
    #[inline(always)]
    pub const fn count(&self, status: InternalStatus) -> u64 {
        self.status_counts[status as usize]
    }

    /// Computes total requests across all observed [`InternalStatus`] states via bit-scan.
    #[inline]
    pub fn total_requests(&self) -> u64 {
        let mut sum = 0u64;
        let mut mask = self.status_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if idx < InternalStatus::COUNT {
                sum = sum.saturating_add(self.status_counts[idx]);
            }
        }
        sum
    }

    /// Computes an interval delta snapshot against an earlier snapshot (`self - prev`).
    pub fn delta_since(&self, prev: &Self) -> Self {
        let mut delta_counts = [0u64; InternalStatus::COUNT];
        let mut delta_mask = 0u64;
        let mut mask = self.status_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if idx < InternalStatus::COUNT {
                let d = self.status_counts[idx].saturating_sub(prev.status_counts[idx]);
                if d > 0 {
                    delta_counts[idx] = d;
                    delta_mask |= 1u64 << idx;
                }
            }
        }

        Self {
            status_mask: delta_mask,
            status_counts: delta_counts,
            http_gateway_2xx: self.http_gateway_2xx.saturating_sub(prev.http_gateway_2xx),
            http_gateway_3xx: self.http_gateway_3xx.saturating_sub(prev.http_gateway_3xx),
            http_gateway_4xx: self.http_gateway_4xx.saturating_sub(prev.http_gateway_4xx),
            http_gateway_5xx: self.http_gateway_5xx.saturating_sub(prev.http_gateway_5xx),
            http_upstream_2xx: self.http_upstream_2xx.saturating_sub(prev.http_upstream_2xx),
            http_upstream_3xx: self.http_upstream_3xx.saturating_sub(prev.http_upstream_3xx),
            http_upstream_4xx: self.http_upstream_4xx.saturating_sub(prev.http_upstream_4xx),
            http_upstream_5xx: self.http_upstream_5xx.saturating_sub(prev.http_upstream_5xx),
            bytes_in: self.bytes_in.saturating_sub(prev.bytes_in),
            bytes_out: self.bytes_out.saturating_sub(prev.bytes_out),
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

    /// Returns total recorded requests across all [`InternalStatus`] states.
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
