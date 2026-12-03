//! ClickHouse JSONEachRow Format Serializer (`clickhouse_log_shipper::format::json`).
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────────────────────────┐
//! │                   CLICKHOUSE JSONEACHROW SERIALIZER SPECIFICATION                        │
//! ├──────────────────────┬───────────────┬──────────────────────┬───────────────┬────────────┤
//! │ JSON Field Key       │ Wire Type     │ Value Source         │ Est. Size     │ Stamping   │
//! ├──────────────────────┼───────────────┼──────────────────────┼───────────────┼────────────┤
//! │ "timestamp"          │ Quoted String │ ingress_time_nanos   │ 20..30 chars  │ sec.ns(9)  │
//! │ "request_id"         │ Quoted String │ ts_hi | request_id   │ 32 chars      │ hex32_ptr  │
//! │ "duration_ns"        │ Decimal ASCII │ duration_ns          │ 1..=20 digits │ u64_ptr    │
//! │ "gateway_duration_ns"│ Decimal ASCII │ gateway_duration_ns  │ 1..=20 digits │ u64_ptr    │
//! │ "upstream_duration_ns│ Decimal ASCII │ upstream_duration_ns │ 1..=20 digits │ u64_ptr    │
//! │ "peer_ip"            │ Quoted String │ peer_ip              │ 3..=39 chars  │ ip_ptr     │
//! │ "route"              │ Quoted String │ RouteCatalog         │ N chars       │ JSON-esc   │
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

use aurora_engine::lut::decimal::{
    fast_write_u16_ptr, fast_write_u64_ptr, format_u32_10digits_simd,
};
use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_engine::request_id::format_hex32_bytes;

/// Upper bound of one serialized row excluding `route`: fixed keys + numerics + 32B hex + IPv6 + enums (< 512 B)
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

const JSON_PREFIX: &[u8] = b"{\"timestamp\":\"";
const JSON_REQ_ID: &[u8] = b"\",\"request_id\":\"";
const JSON_DURATION: &[u8] = b"\",\"duration_ns\":";
const JSON_GW_DURATION: &[u8] = b",\"gateway_duration_ns\":";
const JSON_UP_DURATION: &[u8] = b",\"upstream_duration_ns\":";
const JSON_PEER_IP: &[u8] = b",\"peer_ip\":\"";
const JSON_ROUTE: &[u8] = b"\",\"route\":\"";
const JSON_HTTP_STATUS: &[u8] = b"\",\"http_status\":";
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

            aurora_engine::catalog::with_route_bytes(rec.route_id, |route_bytes| {
                // Reserve per-row capacity including worst-case 6x JSON escaping for `route_bytes` before taking raw pointers.
                out.reserve(MAX_ROW_BYTES + route_bytes.len() * 6);

                unsafe {
                    let base_ptr = out.as_mut_ptr();
                    let mut ptr = base_ptr.add(out.len());

                    // 1. Prefix: `{"timestamp":"`
                    core::ptr::copy_nonoverlapping(JSON_PREFIX.as_ptr(), ptr, JSON_PREFIX.len());
                    ptr = ptr.add(JSON_PREFIX.len());

                    // 2. timestamp as "<secs>.<nanos:09>" for DateTime64(9)
                    let secs = rec.ingress_time_nanos / 1_000_000_000;
                    let sub_ns = (rec.ingress_time_nanos % 1_000_000_000) as u32;
                    let mut sub_digits = [0u8; 10];
                    format_u32_10digits_simd(sub_ns, &mut sub_digits);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, secs));
                    *ptr = b'.';
                    ptr = ptr.add(1);
                    core::ptr::copy_nonoverlapping(sub_digits.as_ptr().add(1), ptr, 9);
                    ptr = ptr.add(9);

                    // 3. `","request_id":"`
                    core::ptr::copy_nonoverlapping(JSON_REQ_ID.as_ptr(), ptr, JSON_REQ_ID.len());
                    ptr = ptr.add(JSON_REQ_ID.len());

                    // 4. 32-char lowercase hex request_id
                    let req_hex = format_hex32_bytes(rec.ingress_time_nanos, rec.request_id);
                    core::ptr::copy_nonoverlapping(req_hex.as_ptr(), ptr, 32);
                    ptr = ptr.add(32);

                    // 5. `","duration_ns":`
                    core::ptr::copy_nonoverlapping(
                        JSON_DURATION.as_ptr(),
                        ptr,
                        JSON_DURATION.len(),
                    );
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

                    // 9. `","route":"`
                    core::ptr::copy_nonoverlapping(JSON_ROUTE.as_ptr(), ptr, JSON_ROUTE.len());
                    ptr = ptr.add(JSON_ROUTE.len());
                    ptr = ptr.add(write_json_escaped_ptr(ptr, route_bytes));

                    // 10. `","http_status":`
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
                    core::ptr::copy_nonoverlapping(
                        JSON_BYTES_RX.as_ptr(),
                        ptr,
                        JSON_BYTES_RX.len(),
                    );
                    ptr = ptr.add(JSON_BYTES_RX.len());
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_rx as u64));

                    // 15. bytes_tx
                    core::ptr::copy_nonoverlapping(
                        JSON_BYTES_TX.as_ptr(),
                        ptr,
                        JSON_BYTES_TX.len(),
                    );
                    ptr = ptr.add(JSON_BYTES_TX.len());
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_tx as u64));

                    // 16. suffix `}\n`
                    core::ptr::copy_nonoverlapping(JSON_SUFFIX.as_ptr(), ptr, JSON_SUFFIX.len());
                    ptr = ptr.add(JSON_SUFFIX.len());

                    out.set_len(ptr as usize - base_ptr as usize);
                }
            });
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
        rec.route_id = 0;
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
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat =
            aurora_engine::catalog::RouteCatalog::build(["route-orders", "route-health"]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let rec = make_test_record();
        let mut unmatched_rec = make_test_record();
        unmatched_rec.ingress_time_nanos = 1_732_011_000_000_000_005;
        unmatched_rec.route_id = aurora_engine::UNMATCHED_ROUTE_ID;

        let batch = TelemetryBatch::from_arc(Arc::new([rec, unmatched_rec]));
        let mut out = Vec::new();

        let count = format_json_each_row(&[batch], &mut out);
        assert_eq!(count, 2);
        assert!(!out.is_empty());

        let all_lines = std::str::from_utf8(&out).unwrap();
        let mut lines = all_lines.lines();
        let line0 = lines.next().unwrap();
        let line1 = lines.next().unwrap();
        assert!(lines.next().is_none());

        let expected_req_id = format!(
            "{:032x}",
            ((1_732_011_000_123_456_789u128) << 64) | (987654321u128)
        );
        assert!(line0.starts_with("{\"timestamp\":\"1732011000.123456789\""));
        assert!(line0.contains(&format!("\"request_id\":\"{expected_req_id}\"")));
        assert!(line0.contains("\"duration_ns\":250000"));
        assert!(line0.contains("\"gateway_duration_ns\":50000"));
        assert!(line0.contains("\"upstream_duration_ns\":200000"));
        assert!(line0.contains("\"peer_ip\":\"192.168.1.100\""));
        assert!(line0.contains("\"route\":\"route-orders\""));
        assert!(line0.contains("\"http_status\":201"));
        assert!(line0.contains("\"source\":\"upstream\""));
        assert!(line0.contains("\"method\":\"POST\""));
        assert!(line0.contains("\"url\":\"/api/v1/orders?id=123\""));
        assert!(line0.contains("\"bytes_rx\":128"));
        assert!(line0.contains("\"bytes_tx\":4096"));
        assert!(all_lines.ends_with("}\n"));

        // Verify valid JSON parse for both rows
        let parsed0: serde_json::Value = serde_json::from_str(line0).unwrap();
        assert_eq!(parsed0["timestamp"], "1732011000.123456789");
        assert_eq!(parsed0["request_id"], expected_req_id);
        assert_eq!(parsed0["peer_ip"], "192.168.1.100");
        assert_eq!(parsed0["route"], "route-orders");
        assert_eq!(parsed0["http_status"], 201);
        assert_eq!(parsed0["source"], "upstream");
        assert_eq!(parsed0["gateway_duration_ns"], 50000);
        assert_eq!(parsed0["upstream_duration_ns"], 200000);
        assert_eq!(parsed0["method"], "POST");

        let parsed1: serde_json::Value = serde_json::from_str(line1).unwrap();
        assert_eq!(parsed1["timestamp"], "1732011000.000000005");
        assert_eq!(parsed1["route"], "unmatched");
    }

    #[test]
    fn test_json_url_escape_and_max_row() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let evil_route = "route-\"quoted\"\\path\n";
        let route_cat = aurora_engine::catalog::RouteCatalog::build([evil_route]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let mut rec = make_test_record();
        rec.peer_ip = 0x2001_0db8_85a3_1234_5678_8a2e_0370_7334;
        rec.ingress_time_nanos = u64::MAX;
        rec.request_id = u64::MAX;
        rec.duration_ns = u64::MAX;
        rec.gateway_duration_ns = u64::MAX;
        rec.upstream_duration_ns = u64::MAX;
        rec.route_id = 0;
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
        assert_eq!(parsed["route"].as_str().unwrap(), evil_route);
        assert_eq!(parsed["url"].as_str().unwrap(), rec.url());
    }
}
