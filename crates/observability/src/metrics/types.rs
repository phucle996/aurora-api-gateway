//! Canonical Gateway Metrics Sample & Source Dimensions (`aurora_observability::metrics::types`).
//!
//! ```text
//!   NGINX / FFI Phase 3 Log
//!     |-- flags & GATEWAY_RESPONSE != 0 --> ResponseSource::Gateway
//!     '-- upstream_states present       --> ResponseSource::Upstream
//!                                                |
//!                                                v
//!                                     RequestMetricsSample
//!                                       |-- internal_status: InternalStatus (1 B)
//!                                       |-- http_status:     u16
//!                                       |-- source:          ResponseSource (1 B)
//!                                       |-- bytes_in/out:    u64
//!                                       '-- 3-layer ns:      request / gateway / upstream
//! ```

pub use aurora_engine::lut::InternalStatus;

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
    /// Canonical internal gateway outcome (`aurora_engine::lut::InternalStatus`).
    pub internal_status: InternalStatus,
    /// Final HTTP status code sent to the downstream client.
    pub http_status: u16,
    /// Whether the final response was produced by an upstream peer or locally by the gateway.
    pub source: ResponseSource,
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
