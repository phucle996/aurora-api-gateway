//! Hardware-Accelerated Metric Counter Accumulation & Bitmask Reduction (`aurora_observability::metrics::counter`).
//!
//! ```text
//!   Gateway Counter Slice (`GATEWAY_COUNTERS_LEN = 32`, 256 B):
//!     [ 0..2  ] bytes_in, bytes_out
//!     [ 2..6  ] http_gateway_{2xx,3xx,4xx,5xx}
//!     [ 6..10 ] http_upstream_{2xx,3xx,4xx,5xx}
//!     [10..17 ] request_dur  7 buckets (<=1ms .. >1000ms)
//!     [17..24 ] gateway_dur  7 buckets (<=100us .. >50ms)
//!     [24..31 ] upstream_dur 7 buckets (<=1ms .. >1000ms)
//!     [  31   ] alignment pad (0)
//!
//!   InternalStatus Bitmask Scan (`status_mask: u64`, TZCNT + BLSR):
//!     while mask != 0 {
//!         idx = mask.trailing_zeros();
//!         mask &= mask - 1;
//!         dst[idx] = dst[idx].saturating_add(src[idx]);
//!     }
//! ```

use aurora_engine::lut::InternalStatus;

/// Number of contiguous gateway transport, HTTP status-class, and latency histogram 64-bit counters per core slot.
///
/// 32 quadwords = 256 bytes = 4 cache lines (8x 256-bit AVX2 / 16x 128-bit NEON registers).
pub const GATEWAY_COUNTERS_LEN: usize = 32;

/// Adds 32 contiguous gateway 64-bit counters from `src` into `dst`.
#[inline]
pub fn add_gateway_counters(
    dst: &mut [u64; GATEWAY_COUNTERS_LEN],
    src: &[u64; GATEWAY_COUNTERS_LEN],
) {
    for i in 0..GATEWAY_COUNTERS_LEN {
        dst[i] = dst[i].saturating_add(src[i]);
    }
}

/// Accumulates only active [`InternalStatus`] counters selected by `mask` via hardware bit-scan.
#[inline]
pub fn add_status_counts(
    dst: &mut [u64; InternalStatus::COUNT],
    src: &[u64; InternalStatus::COUNT],
    mut mask: u64,
) {
    while mask != 0 {
        let idx = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        if idx < InternalStatus::COUNT {
            dst[idx] = dst[idx].saturating_add(src[idx]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_gateway_counters_equivalence() {
        let mut base_dst = [0u64; GATEWAY_COUNTERS_LEN];
        let mut src = [0u64; GATEWAY_COUNTERS_LEN];
        for i in 0..GATEWAY_COUNTERS_LEN {
            base_dst[i] = (i as u64 + 1) * 1_000_000;
            src[i] = (i as u64 + 1) * 2_500_000;
        }

        let mut dst = base_dst;
        add_gateway_counters(&mut dst, &src);

        for i in 0..GATEWAY_COUNTERS_LEN {
            assert_eq!(dst[i], base_dst[i].saturating_add(src[i]));
        }
    }

    #[test]
    fn test_bitmask_status_aggregation() {
        let mut a = [0u64; InternalStatus::COUNT];
        let mut b = [0u64; InternalStatus::COUNT];
        a[InternalStatus::Completed as usize] = 100;
        a[InternalStatus::ClientCanceled as usize] = 20;
        b[InternalStatus::RouteNotFound as usize] = 5;
        b[InternalStatus::UpstreamStale as usize] = 2;

        let mut dst = [0u64; InternalStatus::COUNT];
        let mask_a = (1u64 << InternalStatus::Completed as u64)
            | (1u64 << InternalStatus::ClientCanceled as u64);
        let mask_b = (1u64 << InternalStatus::RouteNotFound as u64)
            | (1u64 << InternalStatus::UpstreamStale as u64);

        add_status_counts(&mut dst, &a, mask_a);
        add_status_counts(&mut dst, &b, mask_b);

        assert_eq!(dst[InternalStatus::Completed as usize], 100);
        assert_eq!(dst[InternalStatus::ClientCanceled as usize], 20);
        assert_eq!(dst[InternalStatus::RouteNotFound as usize], 5);
        assert_eq!(dst[InternalStatus::UpstreamStale as usize], 2);
    }
}
