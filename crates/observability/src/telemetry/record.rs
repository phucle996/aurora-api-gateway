//! Canonical 256-Byte Cacheline-Aligned Telemetry Record (`aurora_observability::telemetry::record`).
//!
//! ```text
//! ┌────────────────────────────────────────────────────────────────────────────────────────┐
//! │                  TELEMETRYRECORD MEMORY LAYOUT (256 BYTES, 64-BYTE ALIGNED)            │
//! ├────────────────────────────────────────────────────────────────────────────────────────┤
//! │ CACHE LINE 0 (Bytes 0..64): Unified Execution Scalars & Trace Span Fields              │
//! │ 0..8   : request_id (u64 entropy)       │ 8..16  : duration_ns (u64 elapsed)           │
//! │ 16..32 : peer_ip (u128 RFC 4291 mapped) │ 32..40 : ingress_time_nanos (u64 epoch nano) │
//! │ 40..44 : bytes_rx (u32)                 │ 44..48 : bytes_tx (u32)                      │
//! │ 48..56 : upstream_duration_ns (u64)     │ 56..58 : route_id (u16)                      │
//! │ 58..60 : http_status (u16)              │ 60..61 : method (HttpMethod: u8)             │
//! │ 61..62 : response_source (u8)           │ 62..64 : _cl0_pad ([u8; 2])                  │
//! ├────────────────────────────────────────────────────────────────────────────────────────┤
//! │ CACHE LINE 1..3 (Bytes 64..256): Gateway Overhead Duration & URL Buffer                │
//! │ 64..72 : gateway_duration_ns (u64)      │ 72..74 : url_len (u16: 0..=182)              │
//! │ 74..256: url_bytes ([u8; 182])                                                         │
//! └────────────────────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Hardware Layout & Rationale
//! Exactly 256 bytes (`#[repr(C, align(64))]`, exactly 4 CPU cache lines) with zero compiler padding
//! and zero heap pointers. All fields read by trace exporters (`request_id`, `ingress_time_nanos`,
//! `duration_ns`, `peer_ip`, `http_status`, `route_id`, `method`, `response_source`,
//! `upstream_duration_ns`) sit in Cache Line 0 (`0..64 B`) so trace serialization touches only the
//! first cache line of each record while log shippers read the full 256-byte record.

use aurora_engine::lut::HttpMethod;

use crate::metrics::ResponseSource;

/// Maximum UTF-8 bytes stored inside `TelemetryRecord::url_bytes`.
pub const MAX_URL_BYTES: usize = 182;

/// Canonical 256-byte (exactly 4 CPU cache lines) pure POD Access Log + Trace Record.
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryRecord {
    pub request_id: u64,
    pub duration_ns: u64,
    pub peer_ip: u128,
    pub ingress_time_nanos: u64,
    pub bytes_rx: u32,
    pub bytes_tx: u32,
    pub upstream_duration_ns: u64,
    pub route_id: u16,
    pub http_status: u16,
    pub method: HttpMethod,
    pub response_source: ResponseSource,
    pub _cl0_pad: [u8; 2],
    pub gateway_duration_ns: u64,
    pub url_len: u16,
    pub url_bytes: [u8; MAX_URL_BYTES],
}

const _: () = assert!(std::mem::size_of::<TelemetryRecord>() == 256);
const _: () = assert!(std::mem::align_of::<TelemetryRecord>() == 64);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, duration_ns) == 8);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, peer_ip) == 16);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, ingress_time_nanos) == 32);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, bytes_rx) == 40);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, bytes_tx) == 44);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, upstream_duration_ns) == 48);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, route_id) == 56);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, http_status) == 58);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, method) == 60);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, response_source) == 61);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, _cl0_pad) == 62);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, gateway_duration_ns) == 64);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, url_len) == 72);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, url_bytes) == 74);

pub const BATCH_FLAG_HAS_ERRORS: u8 = 1 << 0;

/// Compact per-batch summary stamped into Cache Line header of [`super::pool::TelemetryBatchSlot`]
/// during ring draining so background exporters can skip/pre-size payloads in 1 cache line read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TelemetryBatchSummary {
    pub first_ts_ns: u64,
    pub last_ts_ns: u64,
    pub error_count: u32,
    pub payload_bytes: u32,
    pub url_bytes_sum: u32,
    pub flags: u8,
}

impl TelemetryBatchSummary {
    /// Computes summary fields over an arbitrary slice (used for unpooled fallback/test batches).
    pub fn from_slice(records: &[TelemetryRecord]) -> Self {
        let Some(first) = records.first() else {
            return Self::default();
        };
        let mut error_count: u32 = 0;
        let mut payload_bytes: u32 = 0;
        let mut url_bytes_sum: u32 = 0;
        for rec in records {
            if rec.http_status >= 400 {
                error_count += 1;
            }
            payload_bytes = payload_bytes.saturating_add(rec.bytes_rx.saturating_add(rec.bytes_tx));
            url_bytes_sum = url_bytes_sum.saturating_add((rec.url_len as u32).min(MAX_URL_BYTES as u32));
        }
        Self {
            first_ts_ns: first.ingress_time_nanos,
            last_ts_ns: records
                .last()
                .map_or(first.ingress_time_nanos, |r| r.ingress_time_nanos),
            error_count,
            payload_bytes,
            url_bytes_sum,
            flags: if error_count > 0 {
                BATCH_FLAG_HAS_ERRORS
            } else {
                0
            },
        }
    }
}

impl Default for TelemetryRecord {
    #[inline(always)]
    fn default() -> Self {
        Self::zeroed()
    }
}

impl TelemetryRecord {
    #[inline(always)]
    pub const fn zeroed() -> Self {
        Self {
            request_id: 0,
            duration_ns: 0,
            peer_ip: 0,
            ingress_time_nanos: 0,
            bytes_rx: 0,
            bytes_tx: 0,
            upstream_duration_ns: 0,
            route_id: aurora_engine::UNMATCHED_ROUTE_ID,
            http_status: 200,
            method: HttpMethod::Unknown,
            response_source: ResponseSource::Gateway,
            _cl0_pad: [0; 2],
            gateway_duration_ns: 0,
            url_len: 0,
            url_bytes: [0; MAX_URL_BYTES],
        }
    }

    /// Returns `true` for 1xx–3xx HTTP status codes (`< 400`).
    #[inline(always)]
    pub const fn is_success(&self) -> bool {
        self.http_status < 400
    }

    /// Returns `true` for 4xx client error HTTP status codes (`400..=499`).
    #[inline(always)]
    pub const fn is_client_error(&self) -> bool {
        self.http_status >= 400 && self.http_status < 500
    }

    /// Returns `true` for 5xx server/upstream error HTTP status codes (`>= 500`).
    #[inline(always)]
    pub const fn is_server_error(&self) -> bool {
        self.http_status >= 500
    }

    /// Reconstructs the 16-byte W3C trace ID from Edge-minted timestamp and entropy.
    #[inline(always)]
    pub const fn trace_id_bytes(&self) -> [u8; 16] {
        (((self.ingress_time_nanos as u128) << 64) | (self.request_id as u128)).to_be_bytes()
    }

    /// Reconstructs the 8-byte W3C span ID from the Edge-minted request entropy seed.
    #[inline(always)]
    pub const fn span_id_bytes(&self) -> [u8; 8] {
        self.request_id.to_be_bytes()
    }

    /// Accesses the stored monolithic URL as a string slice (or `"-"` if empty/unset).
    #[inline(always)]
    pub fn url(&self) -> &str {
        if self.url_len == 0 {
            "-"
        } else {
            let len = (self.url_len as usize).min(MAX_URL_BYTES);
            std::str::from_utf8(&self.url_bytes[..len]).unwrap_or("-")
        }
    }

    /// Sets the request URL, copying up to `MAX_URL_BYTES` (182 B) on a valid UTF-8 boundary.
    #[inline(always)]
    pub fn set_url(&mut self, url: &str) {
        let len = url.floor_char_boundary(MAX_URL_BYTES);
        self.url_len = len as u16;
        self.url_bytes[..len].copy_from_slice(&url.as_bytes()[..len]);
        if len < MAX_URL_BYTES {
            self.url_bytes[len..].fill(0);
        }
    }

    /// Formats a complete URL (scheme + host + path_and_query) directly into the 182-byte buffer
    /// on a valid UTF-8 char boundary with zero heap allocations.
    #[inline(always)]
    pub fn encode_url(
        is_tls: bool,
        host: Option<&str>,
        path_and_query: &str,
    ) -> (u16, [u8; MAX_URL_BYTES]) {
        let mut bytes = [0u8; MAX_URL_BYTES];
        let mut len = 0usize;

        if let Some(h) = host {
            let scheme: &[u8] = if is_tls { b"https://" } else { b"http://" };
            let copy_s = scheme.len();
            // SAFETY: `scheme.len()` <= 8 <= MAX_URL_BYTES, `len == 0`.
            unsafe {
                std::ptr::copy_nonoverlapping(scheme.as_ptr(), bytes.as_mut_ptr(), copy_s);
            }
            len = copy_s;

            let copy_h = h.floor_char_boundary(MAX_URL_BYTES - len);
            if copy_h > 0 {
                // SAFETY: `len + copy_h <= MAX_URL_BYTES` and buffers do not overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        h.as_bytes().as_ptr(),
                        bytes.as_mut_ptr().add(len),
                        copy_h,
                    );
                }
                len += copy_h;
            }
        }

        let copy_pq = path_and_query.floor_char_boundary(MAX_URL_BYTES - len);
        if copy_pq > 0 {
            // SAFETY: `len + copy_pq <= MAX_URL_BYTES` and buffers do not overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    path_and_query.as_bytes().as_ptr(),
                    bytes.as_mut_ptr().add(len),
                    copy_pq,
                );
            }
            len += copy_pq;
        }

        (len as u16, bytes)
    }

    /// Encodes a raw byte slice into the fixed 182-byte URL buffer without heap allocation.
    #[inline(always)]
    pub const fn from_url_bytes(url: &[u8]) -> (u16, [u8; MAX_URL_BYTES]) {
        let len = if url.len() > MAX_URL_BYTES {
            MAX_URL_BYTES
        } else {
            url.len()
        };
        let mut bytes = [0u8; MAX_URL_BYTES];
        let mut i = 0;
        while i < len {
            bytes[i] = url[i];
            i += 1;
        }
        (len as u16, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_geometry_and_alignment() {
        assert_eq!(std::mem::size_of::<TelemetryRecord>(), 256);
        assert_eq!(std::mem::align_of::<TelemetryRecord>(), 64);
        assert_eq!(std::mem::offset_of!(TelemetryRecord, http_status), 58);
        assert_eq!(std::mem::offset_of!(TelemetryRecord, method), 60);
        assert_eq!(std::mem::offset_of!(TelemetryRecord, response_source), 61);
        assert_eq!(std::mem::offset_of!(TelemetryRecord, gateway_duration_ns), 64);
        assert_eq!(std::mem::offset_of!(TelemetryRecord, url_len), 72);
        assert_eq!(std::mem::offset_of!(TelemetryRecord, url_bytes), 74);

        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 0x1122_3344_5566_7788;
        rec.request_id = 0x99aa_bbcc_ddee_ff00;
        assert_eq!(
            rec.trace_id_bytes(),
            [
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
                0xff, 0x00
            ]
        );
        assert_eq!(
            rec.span_id_bytes(),
            [0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00]
        );

        rec.http_status = 200;
        assert!(rec.is_success() && !rec.is_client_error() && !rec.is_server_error());
        rec.http_status = 429;
        assert!(!rec.is_success() && rec.is_client_error() && !rec.is_server_error());
        rec.http_status = 502;
        assert!(!rec.is_success() && !rec.is_client_error() && rec.is_server_error());
    }

    #[test]
    fn test_record_url_mutation() {
        let mut rec = TelemetryRecord::zeroed();
        assert_eq!(rec.url(), "-");

        rec.set_url("/api/v1/checkout?user=123");
        assert_eq!(rec.url(), "/api/v1/checkout?user=123");
        assert_eq!(rec.url_len, 25);
    }

    #[test]
    fn proof_observability_bug_utf8_url_truncation() {
        let mut rec = TelemetryRecord::zeroed();
        let mut s = "a".repeat(MAX_URL_BYTES - 1);
        s.push('é'); // 2 bytes -> byte 182 splits 'é' in half
        rec.set_url(&s);
        assert_eq!(rec.url(), "a".repeat(MAX_URL_BYTES - 1));

        let prefix = format!("/{}", "b".repeat(162));
        let path = format!("{prefix}é");
        let (len, bytes) = TelemetryRecord::encode_url(true, Some("example.com"), &path);
        assert!(
            std::str::from_utf8(&bytes[..len as usize]).is_ok(),
            "encode_url must never split a multi-byte UTF-8 character across the 182-byte cap"
        );
    }
}
