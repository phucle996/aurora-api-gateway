//! Canonical Gateway Metrics Sample, Exact HTTP Status LUT & Source Dimensions (`aurora_observability::metrics::types`).
//!
//! ```text
//!   NGINX / FFI Phase 3 Log
//!     |-- flags & GATEWAY_RESPONSE != 0 --> ResponseSource::Gateway
//!     '-- upstream_states present       --> ResponseSource::Upstream
//!                                                |
//!                                                v
//!                                     RequestMetricsSample
//!                                       |-- http_status:      u16 (100..=599 -> 0..500, else 500 "other")
//!                                       |-- source:           ResponseSource (1 B)
//!                                       |-- upstream_retries: u8
//!                                       |-- bytes_in/out:     u64
//!                                       '-- 3-layer ns:       request / gateway / upstream
//! ```

/// Minimum valid HTTP status code tracked individually in per-code counters.
pub const HTTP_STATUS_MIN: u16 = 100;

/// Maximum valid HTTP status code tracked individually in per-code counters.
pub const HTTP_STATUS_MAX: u16 = 599;

/// Catch-all slot index (`500`) for out-of-range HTTP status codes (`< 100` or `>= 600`).
pub const HTTP_STATUS_OTHER_IDX: usize = 500;

/// Total HTTP status counter slots per response source (`100..=599` + `other`).
pub const HTTP_STATUS_SLOTS: usize = 501;

/// Cacheline-padded array length (`8 * 64 = 512` slots = `4096 B`) matching `STATUS_MASK_WORDS`.
pub const HTTP_STATUS_ARRAY_LEN: usize = STATUS_MASK_WORDS * 64;

/// Number of `u64` bitmask words per response source (`8 * 64 = 512 >= 501` bits = 64 B cache line).
pub const STATUS_MASK_WORDS: usize = 8;

/// Maps an HTTP status code to its contiguous dense slot index (`0..=500`) in O(1) without branches.
#[inline(always)]
pub const fn http_status_to_slot(code: u16) -> usize {
    if code >= HTTP_STATUS_MIN && code <= HTTP_STATUS_MAX {
        (code - HTTP_STATUS_MIN) as usize
    } else {
        HTTP_STATUS_OTHER_IDX
    }
}

/// Maps a dense slot index (`0..=500`) back to its HTTP status code (`0` denotes `"other"`).
#[inline(always)]
pub const fn slot_to_http_status(idx: usize) -> u16 {
    if idx < HTTP_STATUS_OTHER_IDX {
        (idx as u16) + HTTP_STATUS_MIN
    } else {
        0
    }
}

/// Origin that produced the final HTTP response observed in Phase 3 log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ResponseSource {
    /// Response originated from an upstream backend peer.
    Upstream = 0,
    /// Response originated locally from the gateway (ingress short-circuit, cache hit, or NGINX error).
    Gateway = 1,
}

impl ResponseSource {
    /// Returns the canonical lowercase label string for this response source.
    #[inline(always)]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Upstream => "upstream",
            Self::Gateway => "gateway",
        }
    }
}

/// Point-in-time request metrics sample recorded once per completed HTTP request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestMetricsSample {
    /// Final HTTP status code sent to the downstream client.
    pub http_status: u16,
    /// Whether the final response was produced by an upstream peer or locally by the gateway.
    pub source: ResponseSource,
    /// Number of upstream retry attempts executed after the initial peer attempt (`attempts - 1`, capped at 255).
    pub upstream_retries: u8,
    /// Total request bytes received from the downstream client.
    pub bytes_in: u64,
    /// Total response bytes transmitted to the downstream client.
    pub bytes_out: u64,
    /// Total end-to-end request duration in nanoseconds.
    pub request_duration_ns: u64,
    /// Gateway-only processing overhead duration in nanoseconds (`request - upstream`).
    pub gateway_duration_ns: u64,
    /// Upstream round-trip duration in nanoseconds (recorded only when `source == ResponseSource::Upstream`).
    pub upstream_duration_ns: u64,
}
