use crate::ingress::rate_limit::RateLimitAlgorithm;

pub const TOKEN_SCALE: u64 = 1000;
pub const MAX_MICRO_LEASE: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateDecision {
    pub allowed: bool,
    pub remaining: u64,
    pub in_overdraft: bool,
    pub retry_after_secs: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct QuotaSpec {
    pub algorithm: RateLimitAlgorithm,
    pub rate_per_second: u64,
    pub burst_capacity: u64,
    pub effective_capacity: u64,
    pub max_micro_lease: u64,
    pub worker_count: u64,
    pub tb_idle_ms: u64,
}

impl QuotaSpec {
    #[inline]
    pub const fn new(
        algorithm: RateLimitAlgorithm,
        rate_per_second: u64,
        burst_capacity: u64,
        overdraft_percent: u8,
        worker_count: u64,
    ) -> Self {
        let rate = if rate_per_second == 0 {
            1
        } else {
            rate_per_second
        };
        let hard = if burst_capacity == 0 {
            1
        } else {
            burst_capacity
        };
        let workers = if worker_count == 0 { 1 } else { worker_count };
        let effective_capacity = effective_capacity_with_grace(hard, overdraft_percent);
        let max_micro_lease = max_micro_lease_linear(hard, workers);
        let idle = hard.saturating_mul(1000) / rate;
        let tb_idle_ms = if idle < 2000 { 2000 } else { idle };
        Self {
            algorithm,
            rate_per_second: rate,
            burst_capacity: hard,
            effective_capacity,
            max_micro_lease,
            worker_count: workers,
            tb_idle_ms,
        }
    }
}

#[inline]
pub const fn effective_capacity_with_grace(burst_capacity: u64, overdraft_percent: u8) -> u64 {
    let hard = if burst_capacity == 0 {
        1
    } else {
        burst_capacity
    };
    let pct = overdraft_percent as u64;
    let grace = (hard / 100)
        .saturating_mul(pct)
        .saturating_add(((hard % 100) * pct) / 100);
    hard.saturating_add(grace)
}

#[inline]
pub const fn max_micro_lease_linear(burst_capacity: u64, worker_count: u64) -> u64 {
    let hard = if burst_capacity == 0 {
        1
    } else {
        burst_capacity
    };
    let workers = if worker_count == 0 { 1 } else { worker_count };
    let linear = hard / workers.saturating_mul(8);
    if linear < 1 {
        1
    } else if linear > MAX_MICRO_LEASE {
        MAX_MICRO_LEASE
    } else {
        linear
    }
}

#[inline]
pub const fn compute_micro_lease(avail: u64, spec: &QuotaSpec) -> u64 {
    if avail == 0 {
        return 0;
    }
    let denom = spec.worker_count.saturating_mul(2);
    let dynamic = match avail.checked_div(denom) {
        Some(v) => v,
        None => avail,
    };
    let stepped = if dynamic == 0 { 1 } else { dynamic };
    let capped = if stepped > spec.max_micro_lease {
        spec.max_micro_lease
    } else {
        stepped
    };
    if capped > avail { avail } else { capped }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BucketState {
    pub used_milli: u64,
    pub cluster_milli: u64,
    pub last_ms: u64,
    pub epoch_sec: u64,
    pub prev_window_count: u32,
}

#[inline]
pub fn lease_from_bucket(
    spec: &QuotaSpec,
    now_ms: u64,
    bucket: &mut BucketState,
) -> (RateDecision, u64, bool) {
    let now_ms = now_ms.max(bucket.last_ms);
    let epoch = now_ms / 1000;
    let mut epoch_advanced = false;

    let current_used = match spec.algorithm {
        RateLimitAlgorithm::TokenBucket => {
            if bucket.epoch_sec < epoch {
                bucket.epoch_sec = epoch;
                epoch_advanced = true;
            }
            let elapsed_ms = now_ms.saturating_sub(bucket.last_ms);
            if elapsed_ms > 0 {
                let refill_milli = elapsed_ms.saturating_mul(spec.rate_per_second);
                let take_local = refill_milli.min(bucket.used_milli);
                bucket.used_milli -= take_local;
                bucket.cluster_milli = bucket
                    .cluster_milli
                    .saturating_sub(refill_milli - take_local);
                bucket.last_ms = now_ms;
            }
            bucket
                .used_milli
                .saturating_add(bucket.cluster_milli)
                .div_ceil(TOKEN_SCALE)
        }
        RateLimitAlgorithm::FixedWindow => {
            if bucket.epoch_sec < epoch {
                bucket.epoch_sec = epoch;
                bucket.used_milli = 0;
                bucket.cluster_milli = 0;
                bucket.prev_window_count = 0;
                bucket.last_ms = now_ms;
                epoch_advanced = true;
            }
            (bucket.used_milli / TOKEN_SCALE).saturating_add(bucket.cluster_milli / TOKEN_SCALE)
        }
        RateLimitAlgorithm::SlidingWindow => {
            if bucket.epoch_sec < epoch {
                if epoch - bucket.epoch_sec == 1 {
                    let prev_total = (bucket.used_milli / TOKEN_SCALE)
                        .saturating_add(bucket.cluster_milli / TOKEN_SCALE);
                    bucket.prev_window_count = prev_total.min(u32::MAX as u64) as u32;
                } else {
                    bucket.prev_window_count = 0;
                }
                bucket.used_milli = 0;
                bucket.cluster_milli = 0;
                bucket.epoch_sec = epoch;
                bucket.last_ms = now_ms;
                epoch_advanced = true;
            }
            let offset_ms = now_ms % 1000;
            let weighted_prev =
                u64::from(bucket.prev_window_count).saturating_mul(1000 - offset_ms) / 1000;
            (bucket.used_milli / TOKEN_SCALE)
                .saturating_add(weighted_prev)
                .saturating_add(bucket.cluster_milli / TOKEN_SCALE)
        }
    };

    let avail = spec.effective_capacity.saturating_sub(current_used);
    if avail == 0 {
        return (
            RateDecision {
                allowed: false,
                remaining: 0,
                in_overdraft: true,
                retry_after_secs: 1,
            },
            0,
            epoch_advanced,
        );
    }

    let granted = compute_micro_lease(avail, spec);
    bucket.used_milli = bucket
        .used_milli
        .saturating_add(granted.saturating_mul(TOKEN_SCALE));

    let after_first = current_used.saturating_add(1);
    let remaining = spec.burst_capacity.saturating_sub(after_first);
    let in_overdraft = after_first > spec.burst_capacity;

    (
        RateDecision {
            allowed: true,
            remaining,
            in_overdraft,
            retry_after_secs: 0,
        },
        granted,
        epoch_advanced,
    )
}

#[inline]
pub fn is_bucket_expired(spec: &QuotaSpec, bucket: &BucketState, now_ms: u64) -> bool {
    let current_epoch = now_ms / 1000;
    match spec.algorithm {
        RateLimitAlgorithm::FixedWindow => bucket.epoch_sec < current_epoch,
        RateLimitAlgorithm::SlidingWindow => bucket.epoch_sec.saturating_add(1) < current_epoch,
        RateLimitAlgorithm::TokenBucket => {
            now_ms.saturating_sub(bucket.last_ms) >= spec.tb_idle_ms
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_overdraft_and_lease() {
        assert_eq!(effective_capacity_with_grace(100, 5), 105);
        assert_eq!(effective_capacity_with_grace(u64::MAX, 100), u64::MAX);

        let small = QuotaSpec::new(RateLimitAlgorithm::FixedWindow, 10, 10, 0, 4);
        assert_eq!(small.max_micro_lease, 1);
        assert_eq!(compute_micro_lease(10, &small), 1);

        let large = QuotaSpec::new(RateLimitAlgorithm::FixedWindow, 1000, 1000, 5, 4);
        assert_eq!(large.effective_capacity, 1050);
        assert_eq!(large.max_micro_lease, 31);
        assert_eq!(compute_micro_lease(1050, &large), 31);
        assert_eq!(compute_micro_lease(24, &large), 3);
        assert_eq!(compute_micro_lease(5, &large), 1);
        assert_eq!(compute_micro_lease(0, &large), 0);
    }

    #[test]
    fn token_bucket_decays_peer_usage() {
        let spec = QuotaSpec::new(RateLimitAlgorithm::TokenBucket, 10, 10, 0, 1);
        let mut st = BucketState {
            used_milli: 0,
            cluster_milli: 10_000,
            last_ms: 5_000,
            epoch_sec: 5,
            prev_window_count: 0,
        };
        let (denied, granted, _) = lease_from_bucket(&spec, 5_000, &mut st);
        assert!(!denied.allowed);
        assert_eq!(granted, 0);

        let (recovered, g2, _) = lease_from_bucket(&spec, 6_000, &mut st);
        assert!(recovered.allowed);
        assert_eq!(g2, 1);
        assert_eq!(st.cluster_milli, 0);
    }

    #[test]
    fn sliding_window_carries_peer_usage() {
        let spec = QuotaSpec::new(RateLimitAlgorithm::SlidingWindow, 10, 10, 0, 1);
        let mut st = BucketState {
            used_milli: 4_000,
            cluster_milli: 6_000,
            last_ms: 5_100,
            epoch_sec: 5,
            prev_window_count: 0,
        };
        let (dec, _, advanced) = lease_from_bucket(&spec, 6_500, &mut st);
        assert!(advanced);
        assert_eq!(st.prev_window_count, 10);
        assert!(dec.allowed);
        assert_eq!(dec.remaining, 4);
    }
}
