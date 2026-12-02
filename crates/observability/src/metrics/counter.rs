//! Hardware-Accelerated Metric Counter Accumulation & Bitmask Reduction (`aurora_observability::metrics::counter`).
//!
//! ```text
//!   Gateway Counter Slice (`GATEWAY_COUNTERS_LEN = 24`, 192 B = 3 cache lines):
//!     [ 0..2  ] bytes_in, bytes_out
//!     [ 2..9  ] request_dur  7 buckets (<=1ms .. >1000ms)
//!     [ 9..16 ] gateway_dur  7 buckets (<=100us .. >50ms)
//!     [16..23 ] upstream_dur 7 buckets (<=1ms .. >1000ms)
//!     [  23   ] compression_bytes_saved_total
//!
//!   Sparse Status Bitmask Scan (`mask: [u64; 8]`, TZCNT + BLSR):
//!     for word in 0..8: while m != 0 { idx = word*64 + m.trailing_zeros(); dst[idx] += src[idx]; }
//! ```

use super::types::{HTTP_STATUS_ARRAY_LEN, STATUS_MASK_WORDS};

/// Number of contiguous transport and 3-layer latency histogram 64-bit counters per core slot.
///
/// 24 quadwords = 192 bytes = 3 cache lines.
pub const GATEWAY_COUNTERS_LEN: usize = 24;

/// Adds 24 contiguous gateway 64-bit counters from `src` into `dst`.
#[inline]
pub fn add_gateway_counters(
    dst: &mut [u64; GATEWAY_COUNTERS_LEN],
    src: &[u64; GATEWAY_COUNTERS_LEN],
) {
    for i in 0..GATEWAY_COUNTERS_LEN {
        dst[i] = dst[i].saturating_add(src[i]);
    }
}

/// Accumulates only active exact-code HTTP status counters selected by `mask` via hardware bit-scan.
#[inline]
pub fn add_http_status_counts(
    dst: &mut [u64; HTTP_STATUS_ARRAY_LEN],
    src: &[u64; HTTP_STATUS_ARRAY_LEN],
    mask: &[u64; STATUS_MASK_WORDS],
) {
    for (word_idx, &word) in mask.iter().enumerate() {
        let mut m = word;
        let base = word_idx << 6;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            m &= m - 1;
            let idx = base + bit;
            dst[idx] = dst[idx].saturating_add(src[idx]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::http_status_to_slot;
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
    fn test_bitmask_http_status_aggregation() {
        let mut a = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);
        let mut b = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);
        let mut mask_a = [0u64; STATUS_MASK_WORDS];
        let mut mask_b = [0u64; STATUS_MASK_WORDS];

        let s200 = http_status_to_slot(200);
        let s429 = http_status_to_slot(429);
        let s504 = http_status_to_slot(504);
        let sother = http_status_to_slot(999);

        a[s200] = 100;
        mask_a[s200 >> 6] |= 1u64 << (s200 & 63);
        a[s429] = 20;
        mask_a[s429 >> 6] |= 1u64 << (s429 & 63);

        b[s504] = 5;
        mask_b[s504 >> 6] |= 1u64 << (s504 & 63);
        b[sother] = 2;
        mask_b[sother >> 6] |= 1u64 << (sother & 63);

        let mut dst = Box::new([0u64; HTTP_STATUS_ARRAY_LEN]);
        add_http_status_counts(&mut dst, &a, &mask_a);
        add_http_status_counts(&mut dst, &b, &mask_b);

        assert_eq!(dst[s200], 100);
        assert_eq!(dst[s429], 20);
        assert_eq!(dst[s504], 5);
        assert_eq!(dst[sother], 2);
    }
}
