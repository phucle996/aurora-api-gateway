//! Head-Based Ingress Telemetry Sampling (`aurora_observability::sampling::telemetry`).
//!
//! ```text
//! Request Arrival (Ingress)
//!   └─► TelemetrySampling::should_sample()
//!         ├── threshold == 0                ──► false (0 TLS reads; skip UA / URL / emit)
//!         ├── threshold == THRESHOLD_ALWAYS ──► true  (0 TLS reads; emit 100%)
//!         └── 0 < threshold < THRESHOLD_ALWAYS
//!               └─► thread-local Weyl gate (keep_threshold: 3 ALU ops, 1 decision/req)
//! ```

use super::state::{THRESHOLD_ALWAYS, keep_threshold, rate_to_threshold};

/// Compact POD head-based telemetry sampling policy compiled per listener.
///
/// Intentionally does **not** implement `Default` so every caller and listener config
/// must provide an explicit sampling rate (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetrySampling {
    pub threshold: u64,
}

impl TelemetrySampling {
    /// Returns a policy with telemetry completely disabled (`0%`).
    #[inline(always)]
    pub const fn off() -> Self {
        Self { threshold: 0 }
    }

    /// Returns a policy emitting `100%` of requests into the SPSC telemetry ring.
    #[inline(always)]
    pub const fn always() -> Self {
        Self {
            threshold: THRESHOLD_ALWAYS,
        }
    }

    /// Compiles a validated probability in `0.0..=1.0` into a fixed-point Weyl threshold.
    #[inline]
    pub fn from_rate(rate: f64) -> Self {
        Self {
            threshold: rate_to_threshold(rate),
        }
    }

    /// Evaluates once at ingress whether the request should prepare and emit a `TelemetryRecord`.
    #[inline(always)]
    pub fn should_sample(&self) -> bool {
        if self.threshold == 0 {
            return false;
        }
        if self.threshold == THRESHOLD_ALWAYS {
            return true;
        }
        keep_threshold(self.threshold)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampling::state::seed_worker;

    #[test]
    fn head_based_off_and_always_are_exact() {
        seed_worker(1);
        let off = TelemetrySampling::off();
        let always = TelemetrySampling::always();
        for _ in 0..10_000 {
            assert!(!off.should_sample());
            assert!(always.should_sample());
        }
    }

    #[test]
    fn head_based_fractional_rate_converges() {
        seed_worker(4);
        let s = TelemetrySampling::from_rate(0.05);
        let n = 100_000u64;
        let kept = (0..n).filter(|_| s.should_sample()).count() as f64;
        let observed = kept / n as f64;
        assert!(
            (observed - 0.05).abs() < 0.003,
            "expected ~0.05, got {observed}"
        );
    }
}
