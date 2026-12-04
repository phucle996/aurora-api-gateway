use super::config::IpNetwork;
use super::stream::ParsedIp;

const EXACT_LINEAR_LIMIT: usize = 16;
const RANGE_LINEAR_LIMIT: usize = 8;

#[repr(C, align(64))]
#[derive(Debug, Clone, Default)]
pub struct IpFilterEngine {
    exact_v4: Box<[u32]>,
    ranges_v4: Box<[(u32, u32)]>,
    exact_v6: Box<[u128]>,
    ranges_v6: Box<[(u128, u128)]>,
}

const _: () = assert!(std::mem::size_of::<IpFilterEngine>() == 64);
const _: () = assert!(std::mem::align_of::<IpFilterEngine>() == 64);

pub(crate) fn merge_intervals_v4(mut intervals: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    if intervals.len() <= 1 {
        return intervals;
    }
    intervals.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(intervals.len());
    for (lo, hi) in intervals {
        if let Some(last) = merged.last_mut()
            && lo <= last.1.saturating_add(1)
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            merged.push((lo, hi));
        }
    }
    merged
}

pub(crate) fn merge_intervals_v6(mut intervals: Vec<(u128, u128)>) -> Vec<(u128, u128)> {
    if intervals.len() <= 1 {
        return intervals;
    }
    intervals.sort_unstable();
    let mut merged: Vec<(u128, u128)> = Vec::with_capacity(intervals.len());
    for (lo, hi) in intervals {
        if let Some(last) = merged.last_mut()
            && lo <= last.1.saturating_add(1)
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            merged.push((lo, hi));
        }
    }
    merged
}

#[inline]
fn match_ranges_v4(ip: u32, ranges: &[(u32, u32)]) -> bool {
    if ranges.len() <= RANGE_LINEAR_LIMIT {
        let mut hit = false;
        for &(lo, hi) in ranges {
            hit |= (ip >= lo) & (ip <= hi);
        }
        return hit;
    }
    let idx = ranges.partition_point(|&(lo, _)| lo <= ip);
    idx > 0 && ip <= ranges[idx - 1].1
}

#[inline]
fn match_ranges_v6(ip: u128, ranges: &[(u128, u128)]) -> bool {
    if ranges.len() <= RANGE_LINEAR_LIMIT {
        let mut hit = false;
        for &(lo, hi) in ranges {
            hit |= (ip >= lo) & (ip <= hi);
        }
        return hit;
    }
    let idx = ranges.partition_point(|&(lo, _)| lo <= ip);
    idx > 0 && ip <= ranges[idx - 1].1
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
#[target_feature(enable = "avx2")]
unsafe fn match_exact_v4_avx2(ip: u32, exact: &[u32]) -> bool {
    use std::arch::x86_64::*;

    let (chunks, rem) = exact.as_chunks::<8>();
    let v_ip = _mm256_set1_epi32(ip as i32);
    for chunk in chunks {
        // SAFETY: `chunk` holds 8 contiguous `u32` (32 bytes); unaligned load is valid.
        let v = unsafe { _mm256_loadu_si256(chunk.as_ptr() as *const __m256i) };
        if _mm256_movemask_epi8(_mm256_cmpeq_epi32(v, v_ip)) != 0 {
            return true;
        }
    }
    let mut hit = false;
    for &x in rem {
        hit |= x == ip;
    }
    hit
}

#[cfg(all(target_arch = "x86_64", not(target_feature = "avx2")))]
#[target_feature(enable = "sse2")]
unsafe fn match_exact_v4_sse2(ip: u32, exact: &[u32]) -> bool {
    use std::arch::x86_64::*;

    let (chunks, rem) = exact.as_chunks::<4>();
    let v_ip = _mm_set1_epi32(ip as i32);
    for chunk in chunks {
        // SAFETY: `chunk` holds 4 contiguous `u32` (16 bytes); unaligned load is valid.
        let v = unsafe { _mm_loadu_si128(chunk.as_ptr() as *const __m128i) };
        if _mm_movemask_epi8(_mm_cmpeq_epi32(v, v_ip)) != 0 {
            return true;
        }
    }
    let mut hit = false;
    for &x in rem {
        hit |= x == ip;
    }
    hit
}

#[inline]
fn match_exact_v4_small(ip: u32, exact: &[u32]) -> bool {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if exact.len() >= 8 {
        // SAFETY: Guarded by `cfg(target_feature = "avx2")`.
        return unsafe { match_exact_v4_avx2(ip, exact) };
    }
    #[cfg(all(target_arch = "x86_64", not(target_feature = "avx2")))]
    if exact.len() >= 4 {
        // SAFETY: SSE2 is baseline on all `x86_64` targets.
        return unsafe { match_exact_v4_sse2(ip, exact) };
    }
    let mut hit = false;
    for &x in exact {
        hit |= x == ip;
    }
    hit
}

impl IpFilterEngine {
    pub fn from_cidrs(cidrs: &[IpNetwork]) -> Self {
        let mut exact_v4 = Vec::new();
        let mut exact_v6 = Vec::new();
        let mut raw_ranges_v4 = Vec::new();
        let mut raw_ranges_v6 = Vec::new();

        for &cidr in cidrs {
            match cidr {
                IpNetwork::V4 { net, mask } => {
                    if mask == !0u32 {
                        exact_v4.push(net);
                    } else {
                        raw_ranges_v4.push((net, net | !mask));
                    }
                }
                IpNetwork::V6 { net, mask } => {
                    if mask == !0u128 {
                        exact_v6.push(net);
                    } else {
                        raw_ranges_v6.push((net, net | !mask));
                    }
                }
            }
        }

        let ranges_v4 = merge_intervals_v4(raw_ranges_v4);
        let ranges_v6 = merge_intervals_v6(raw_ranges_v6);

        exact_v4.sort_unstable();
        exact_v4.dedup();
        if !ranges_v4.is_empty() {
            exact_v4.retain(|&ip| !match_ranges_v4(ip, &ranges_v4));
        }

        exact_v6.sort_unstable();
        exact_v6.dedup();
        if !ranges_v6.is_empty() {
            exact_v6.retain(|&ip| !match_ranges_v6(ip, &ranges_v6));
        }

        Self {
            exact_v4: exact_v4.into_boxed_slice(),
            ranges_v4: ranges_v4.into_boxed_slice(),
            exact_v6: exact_v6.into_boxed_slice(),
            ranges_v6: ranges_v6.into_boxed_slice(),
        }
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.exact_v4.is_empty()
            && self.ranges_v4.is_empty()
            && self.exact_v6.is_empty()
            && self.ranges_v6.is_empty()
    }

    #[inline]
    pub fn matches_v4(&self, ip: u32) -> bool {
        if !self.exact_v4.is_empty() {
            let hit = if self.exact_v4.len() <= EXACT_LINEAR_LIMIT {
                match_exact_v4_small(ip, &self.exact_v4)
            } else {
                self.exact_v4.binary_search(&ip).is_ok()
            };
            if hit {
                return true;
            }
        }
        if !self.ranges_v4.is_empty() {
            return match_ranges_v4(ip, &self.ranges_v4);
        }
        false
    }

    #[inline]
    pub fn matches_v6(&self, ip: u128) -> bool {
        if !self.exact_v6.is_empty() {
            let hit = if self.exact_v6.len() <= EXACT_LINEAR_LIMIT {
                self.exact_v6.contains(&ip)
            } else {
                self.exact_v6.binary_search(&ip).is_ok()
            };
            if hit {
                return true;
            }
        }
        if !self.ranges_v6.is_empty() {
            return match_ranges_v6(ip, &self.ranges_v6);
        }
        false
    }

    #[inline(always)]
    pub fn matches_ip(&self, ip: ParsedIp) -> bool {
        match ip {
            ParsedIp::V4(bits) => self.matches_v4(bits),
            ParsedIp::V6(bits) => self.matches_v6(bits),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_merge_and_lookup() {
        let cidrs = vec![
            IpNetwork::from_cidr("10.0.0.1").unwrap(),
            IpNetwork::from_cidr("192.168.0.0/24").unwrap(),
            IpNetwork::from_cidr("192.168.1.0/24").unwrap(),
            IpNetwork::from_cidr("192.168.1.42").unwrap(),
            IpNetwork::from_cidr("2001:db8::1").unwrap(),
            IpNetwork::from_cidr("2001:db8:a00::/40").unwrap(),
            IpNetwork::from_cidr("2001:db8:b00::/40").unwrap(),
        ];
        let engine = IpFilterEngine::from_cidrs(&cidrs);
        assert_eq!(engine.exact_v4.len(), 1);
        assert_eq!(engine.ranges_v4.len(), 1);
        assert_eq!(engine.exact_v6.len(), 1);
        assert_eq!(engine.ranges_v6.len(), 1);

        assert!(engine.matches_v4(0x0A00_0001));
        assert!(engine.matches_v4(0xC0A8_0000));
        assert!(engine.matches_v4(0xC0A8_01FF));
        assert!(!engine.matches_v4(0xC0A8_0200));
        assert!(engine.matches_v6(0x2001_0DB8_0000_0000_0000_0000_0000_0001));
        assert!(engine.matches_v6(0x2001_0DB8_0B12_0000_0000_0000_0000_0001));
        assert!(!engine.matches_v6(0x2001_0DB8_0C00_0000_0000_0000_0000_0001));

        let many: Vec<IpNetwork> = (0..64u32)
            .map(|i| IpNetwork::V4 {
                net: 0x0A00_0000 | (i << 9),
                mask: !0xFFu32,
            })
            .collect();
        let big = IpFilterEngine::from_cidrs(&many);
        assert_eq!(big.ranges_v4.len(), 64);
        assert!(big.matches_v4(0x0A00_0000 | (37 << 9) | 55));
        assert!(!big.matches_v4(0x0A00_0000 | (37 << 9) | 0x100));
    }
}
