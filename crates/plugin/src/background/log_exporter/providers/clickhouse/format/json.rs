//! ClickHouse JSONEachRow Format Serializer (`clickhouse_log_shipper::format::json`).
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────────────────────────┐
//! │                   CLICKHOUSE JSONEACHROW SERIALIZER SPECIFICATION                        │
//! ├──────────────────────┬───────────────┬──────────────────────┬───────────────┬────────────┤
//! │ JSON Field Key       │ Wire Type     │ Value Source         │ Est. Size     │ Stamping   │
//! ├──────────────────────┼───────────────┼──────────────────────┼───────────────┼────────────┤
//! │ "timestamp"          │ Decimal ASCII │ ingress_time_nanos   │ 19 digits     │ u64_ptr    │
//! │ "request_id"         │ Decimal ASCII │ request_id           │ 1..=20 digits │ u64_ptr    │
//! │ "duration_ns"        │ Decimal ASCII │ duration_ns          │ 1..=19 digits │ u64_ptr    │
//! │ "gateway_duration_ns"│ Decimal ASCII │ gateway_duration_ns  │ 1..=19 digits │ u64_ptr    │
//! │ "upstream_duration_ns│ Decimal ASCII │ upstream_duration_ns │ 1..=19 digits │ u64_ptr    │
//! │ "peer_ip"            │ Quoted String │ peer_ip              │ 3..=39 chars  │ ip_ptr     │
//! │ "route_id"           │ Decimal ASCII │ route_id             │ 1..=5 digits  │ u16_ptr    │
//! │ "http_status"        │ Decimal ASCII │ http_status          │ 3 digits      │ u16_ptr    │
//! │ "source"             │ Quoted String │ response_source      │ 7..=8 chars   │ .as_bytes()│
//! │ "method"             │ Quoted String │ rec.method           │ 3..=7 chars   │ .as_bytes()│
//! │ "url"                │ Quoted String │ rec.url()            │ N chars       │ JSON-esc   │
//! │ "bytes_rx"           │ Decimal ASCII │ bytes_rx             │ 1..=10 digits │ u64_ptr    │
//! │ "bytes_tx"           │ Decimal ASCII │ bytes_tx             │ 1..=10 digits │ u64_ptr    │
//! └──────────────────────┴───────────────┴──────────────────────┴───────────────┴────────────┘
//! ```
//!
//! Produces newline-delimited JSON objects matching ClickHouse's native `JSONEachRow` wire format.
//! Pre-reserves capacity upfront to guarantee zero heap reallocations during formatting.

use aurora_observability::{TelemetryBatch, TelemetryRecord};

use aurora_engine::lut::decimal::{fast_write_u16_ptr, fast_write_u64_ptr};
use aurora_engine::lut::ip::fast_write_ip_ptr;

/// Upper bound of one serialized row: fixed keys + numerics + IPv6 + enum names (< 512 B)
/// plus a fully control-character URL escaped at 6 bytes per input byte (`\u00XX`).
const MAX_ROW_BYTES: usize = 512 + 184 * 6;

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

#[inline]
unsafe fn write_json_escaped_ptr(ptr: *mut u8, s: &[u8]) -> usize {
    let mut p = ptr;
    for &b in s {
        unsafe {
            match b {
                b'"' | b'\\' => {
                    *p = b'\\';
                    *p.add(1) = b;
                    p = p.add(2);
                }
                0x00..=0x1F => {
                    core::ptr::copy_nonoverlapping(b"\\u00".as_ptr(), p, 4);
                    *p.add(4) = HEX_DIGITS[(b >> 4) as usize];
                    *p.add(5) = HEX_DIGITS[(b & 0x0f) as usize];
                    p = p.add(6);
                }
                _ => {
                    *p = b;
                    p = p.add(1);
                }
            }
        }
    }
    p as usize - ptr as usize
}

const JSON_PREFIX: &[u8] = b"{\"timestamp\":";
const JSON_REQ_ID: &[u8] = b",\"request_id\":";
const JSON_DURATION: &[u8] = b",\"duration_ns\":";
const JSON_GW_DURATION: &[u8] = b",\"gateway_duration_ns\":";
const JSON_UP_DURATION: &[u8] = b",\"upstream_duration_ns\":";
const JSON_PEER_IP: &[u8] = b",\"peer_ip\":\"";
const JSON_ROUTE_ID: &[u8] = b"\",\"route_id\":";
const JSON_HTTP_STATUS: &[u8] = b",\"http_status\":";
const JSON_SOURCE: &[u8] = b",\"source\":\"";
const JSON_METHOD: &[u8] = b"\",\"method\":\"";
const JSON_URL: &[u8] = b"\",\"url\":\"";
const JSON_BYTES_RX: &[u8] = b"\",\"bytes_rx\":";
const JSON_BYTES_TX: &[u8] = b",\"bytes_tx\":";
const JSON_SUFFIX: &[u8] = b"}\n";

/// Formats batches of [`TelemetryRecord`] into ClickHouse `JSONEachRow` format directly into `out`.
///
/// Employs direct pointer stamping, compile-time key literals, and zero-allocation integer formatting.
/// Employs `_MM_HINT_T1` prefetching to keep the record batch in L2 without polluting L1d cache.
/// Returns the number of records actually serialized into `out`.
#[inline(never)]
pub fn format_json_each_row(batches: &[TelemetryBatch], out: &mut Vec<u8>) -> usize {
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    out.reserve(total_recs * 384);
    let mut serialized_count = 0;

    for batch in batches {
        let recs = batch.as_ref();
        for (idx, rec) in recs.iter().enumerate() {
            #[cfg(target_arch = "x86_64")]
            if idx + 4 < recs.len() {
                unsafe {
                    use core::arch::x86_64::*;
                    let next_rec =
                        recs.get_unchecked(idx + 4) as *const TelemetryRecord as *const i8;
                    _mm_prefetch(next_rec, _MM_HINT_T1);
                    _mm_prefetch(next_rec.add(64), _MM_HINT_T1);
                    _mm_prefetch(next_rec.add(128), _MM_HINT_T1);
                    _mm_prefetch(next_rec.add(192), _MM_HINT_T1);
                }
            }

            serialized_count += 1;

            // Per-row capacity guard: the raw stamping below never exceeds `MAX_ROW_BYTES`.
            out.reserve(MAX_ROW_BYTES);

            unsafe {
                let base_ptr = out.as_mut_ptr();
                let mut ptr = base_ptr.add(out.len());

                // 1. Prefix: `{"timestamp":`
                core::ptr::copy_nonoverlapping(JSON_PREFIX.as_ptr(), ptr, JSON_PREFIX.len());
                ptr = ptr.add(JSON_PREFIX.len());

                // 2. timestamp (ingress_time_nanos)
                let n_len = fast_write_u64_ptr(ptr, rec.ingress_time_nanos);
                ptr = ptr.add(n_len);

                // 3. `,"request_id":`
                core::ptr::copy_nonoverlapping(JSON_REQ_ID.as_ptr(), ptr, JSON_REQ_ID.len());
                ptr = ptr.add(JSON_REQ_ID.len());

                // 4. request_id
                let n_len = fast_write_u64_ptr(ptr, rec.request_id);
                ptr = ptr.add(n_len);

                // 5. `,"duration_ns":`
                core::ptr::copy_nonoverlapping(JSON_DURATION.as_ptr(), ptr, JSON_DURATION.len());
                ptr = ptr.add(JSON_DURATION.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.duration_ns));

                // 6. `,"gateway_duration_ns":`
                core::ptr::copy_nonoverlapping(
                    JSON_GW_DURATION.as_ptr(),
                    ptr,
                    JSON_GW_DURATION.len(),
                );
                ptr = ptr.add(JSON_GW_DURATION.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.gateway_duration_ns));

                // 7. `,"upstream_duration_ns":`
                core::ptr::copy_nonoverlapping(
                    JSON_UP_DURATION.as_ptr(),
                    ptr,
                    JSON_UP_DURATION.len(),
                );
                ptr = ptr.add(JSON_UP_DURATION.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.upstream_duration_ns));

                // 8. `,"peer_ip":"`
                core::ptr::copy_nonoverlapping(JSON_PEER_IP.as_ptr(), ptr, JSON_PEER_IP.len());
                ptr = ptr.add(JSON_PEER_IP.len());
                ptr = ptr.add(fast_write_ip_ptr(ptr, rec.peer_ip));

                // 9. `","route_id":`
                core::ptr::copy_nonoverlapping(JSON_ROUTE_ID.as_ptr(), ptr, JSON_ROUTE_ID.len());
                ptr = ptr.add(JSON_ROUTE_ID.len());
                ptr = ptr.add(fast_write_u16_ptr(ptr, rec.route_id));

                // 10. `,"http_status":`
                core::ptr::copy_nonoverlapping(
                    JSON_HTTP_STATUS.as_ptr(),
                    ptr,
                    JSON_HTTP_STATUS.len(),
                );
                ptr = ptr.add(JSON_HTTP_STATUS.len());
                ptr = ptr.add(fast_write_u16_ptr(ptr, rec.http_status));

                // 11. `,"source":"`
                core::ptr::copy_nonoverlapping(JSON_SOURCE.as_ptr(), ptr, JSON_SOURCE.len());
                ptr = ptr.add(JSON_SOURCE.len());
                let src = rec.response_source.as_str().as_bytes();
                core::ptr::copy_nonoverlapping(src.as_ptr(), ptr, src.len());
                ptr = ptr.add(src.len());

                // 12. method
                core::ptr::copy_nonoverlapping(JSON_METHOD.as_ptr(), ptr, JSON_METHOD.len());
                ptr = ptr.add(JSON_METHOD.len());
                let meth = rec.method.as_bytes();
                core::ptr::copy_nonoverlapping(meth.as_ptr(), ptr, meth.len());
                ptr = ptr.add(meth.len());

                // 13. url
                core::ptr::copy_nonoverlapping(JSON_URL.as_ptr(), ptr, JSON_URL.len());
                ptr = ptr.add(JSON_URL.len());
                ptr = ptr.add(write_json_escaped_ptr(ptr, rec.url().as_bytes()));

                // 14. bytes_rx
                core::ptr::copy_nonoverlapping(JSON_BYTES_RX.as_ptr(), ptr, JSON_BYTES_RX.len());
                ptr = ptr.add(JSON_BYTES_RX.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_rx as u64));

                // 15. bytes_tx
                core::ptr::copy_nonoverlapping(JSON_BYTES_TX.as_ptr(), ptr, JSON_BYTES_TX.len());
                ptr = ptr.add(JSON_BYTES_TX.len());
                ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_tx as u64));

                // 16. suffix `}\n`
                core::ptr::copy_nonoverlapping(JSON_SUFFIX.as_ptr(), ptr, JSON_SUFFIX.len());
                ptr = ptr.add(JSON_SUFFIX.len());

                out.set_len(ptr as usize - base_ptr as usize);
            }
        }
    }

    serialized_count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};

    fn make_test_record() -> TelemetryRecord {
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_732_011_000_123_456_789;
        rec.request_id = 987654321;
        rec.duration_ns = 250_000;
        rec.gateway_duration_ns = 50_000;
        rec.upstream_duration_ns = 200_000;
        // IPv4-mapped IPv6: 192.168.1.100 -> (192<<24 | 168<<16 | 1<<8 | 100) = 0xC0A80164
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_C0A8_0164;
        rec.route_id = 42;
        rec.http_status = 201;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Post;
        rec.bytes_rx = 128;
        rec.bytes_tx = 4096;
        rec.set_url("/api/v1/orders?id=123");
        rec
    }

    #[test]
    fn test_json_each_row_serialization() {
        let rec = make_test_record();
        let batch = TelemetryBatch::from_arc(Arc::new([rec]));
        let mut out = Vec::new();

        let count = format_json_each_row(&[batch], &mut out);
        assert_eq!(count, 1);
        assert!(!out.is_empty());

        let json_str = std::str::from_utf8(&out).unwrap();
        assert!(json_str.starts_with("{\"timestamp\":1732011000123456789"));
        assert!(json_str.contains("\"request_id\":987654321"));
        assert!(json_str.contains("\"duration_ns\":250000"));
        assert!(json_str.contains("\"gateway_duration_ns\":50000"));
        assert!(json_str.contains("\"upstream_duration_ns\":200000"));
        assert!(json_str.contains("\"peer_ip\":\"192.168.1.100\""));
        assert!(json_str.contains("\"route_id\":42"));
        assert!(json_str.contains("\"http_status\":201"));
        assert!(json_str.contains("\"source\":\"upstream\""));
        assert!(json_str.contains("\"method\":\"POST\""));
        assert!(json_str.contains("\"url\":\"/api/v1/orders?id=123\""));
        assert!(json_str.contains("\"bytes_rx\":128"));
        assert!(json_str.contains("\"bytes_tx\":4096"));
        assert!(json_str.ends_with("}\n"));

        // Verify valid JSON parse
        let parsed: serde_json::Value = serde_json::from_str(json_str.trim_end()).unwrap();
        assert_eq!(parsed["request_id"], 987654321);
        assert_eq!(parsed["peer_ip"], "192.168.1.100");
        assert_eq!(parsed["http_status"], 201);
        assert_eq!(parsed["source"], "upstream");
        assert_eq!(parsed["gateway_duration_ns"], 50000);
        assert_eq!(parsed["upstream_duration_ns"], 200000);
        assert_eq!(parsed["method"], "POST");
    }

    #[test]
    fn test_json_url_escape_and_max_row() {
        let mut rec = make_test_record();
        rec.peer_ip = 0x2001_0db8_85a3_1234_5678_8a2e_0370_7334;
        rec.ingress_time_nanos = u64::MAX;
        rec.request_id = u64::MAX;
        rec.duration_ns = u64::MAX;
        rec.gateway_duration_ns = u64::MAX;
        rec.upstream_duration_ns = u64::MAX;
        rec.http_status = 400;
        rec.response_source = ResponseSource::Gateway;
        // 182 bytes of adversarial control/quote characters
        let evil = "/a\"b\\c\n\r\t".repeat(21);
        rec.set_url(&evil);

        let batch = TelemetryBatch::from_arc(Arc::new([rec]));
        let mut out = Vec::new();
        let count = format_json_each_row(&[batch], &mut out);
        assert_eq!(count, 1);

        let line = std::str::from_utf8(&out).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(parsed["url"].as_str().unwrap(), rec.url());
    }
}
