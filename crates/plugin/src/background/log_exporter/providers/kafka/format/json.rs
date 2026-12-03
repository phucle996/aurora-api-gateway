//! Bounds-Checked Zero-Realloc JSON Access Log Formatting (`log_exporter::providers::kafka::format::json`).
//!
//! ```text
//!   TelemetryRecord + RouteCatalog
//!         │
//!         ├─► reserve(320 + url.len()) once into reusable val_buf
//!         ├─► LUT primitives: ISO-8601 timestamp | hex32 request_id | fast_write_ip | decimal u64/u16
//!         '-- write_json_escaped(url, route) -> exact slice scan, zero raw-pointer overflow
//! ```

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;
use aurora_observability::TelemetryRecord;

use super::text::fast_write_iso8601_utc;

#[inline]
fn write_json_escaped(out: &mut Vec<u8>, s: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut start = 0;
    for (i, &b) in s.iter().enumerate() {
        let escaped = match b {
            b'"' | b'\\' => {
                out.extend_from_slice(&s[start..i]);
                out.push(b'\\');
                out.push(b);
                true
            }
            b'\n' => {
                out.extend_from_slice(&s[start..i]);
                out.extend_from_slice(b"\\n");
                true
            }
            b'\r' => {
                out.extend_from_slice(&s[start..i]);
                out.extend_from_slice(b"\\r");
                true
            }
            b'\t' => {
                out.extend_from_slice(&s[start..i]);
                out.extend_from_slice(b"\\t");
                true
            }
            0x00..=0x1F => {
                out.extend_from_slice(&s[start..i]);
                out.extend_from_slice(b"\\u00");
                out.push(HEX[(b >> 4) as usize]);
                out.push(HEX[(b & 0x0F) as usize]);
                true
            }
            _ => false,
        };
        if escaped {
            start = i + 1;
        }
    }
    out.extend_from_slice(&s[start..]);
}

const JSON_PREFIX: &[u8] = b"{\"timestamp\":\"";
const JSON_INGRESS_TIME: &[u8] = b"\",\"ingress_time_nanos\":";
const JSON_REQ_ID: &[u8] = b",\"request_id\":\"";
const JSON_PEER_IP: &[u8] = b"\",\"peer_ip\":\"";
const JSON_METHOD: &[u8] = b"\",\"method\":\"";
const JSON_URL: &[u8] = b"\",\"url\":\"";
const JSON_ROUTE: &[u8] = b"\",\"route\":\"";
const JSON_HTTP_STATUS: &[u8] = b"\",\"http_status\":";
const JSON_SOURCE: &[u8] = b",\"source\":\"";
const JSON_DURATION: &[u8] = b"\",\"duration_ns\":";
const JSON_GW_DURATION: &[u8] = b",\"gateway_duration_ns\":";
const JSON_UP_DURATION: &[u8] = b",\"upstream_duration_ns\":";
const JSON_BYTES_RX: &[u8] = b",\"bytes_rx\":";
const JSON_BYTES_TX: &[u8] = b",\"bytes_tx\":";
const JSON_SUFFIX: &[u8] = b"}";

/// Serializes an individual [`TelemetryRecord`] into a compact JSON record using bounds-checked `Vec` writes.
pub fn format_single_record_json(rec: &TelemetryRecord, out: &mut Vec<u8>) {
    out.reserve(320 + rec.url().len());

    let ts_sec = (rec.ingress_time_nanos / 1_000_000_000) as u32;
    out.extend_from_slice(JSON_PREFIX);
    fast_write_iso8601_utc(out, ts_sec);

    out.extend_from_slice(JSON_INGRESS_TIME);
    fast_write_u64(out, rec.ingress_time_nanos);

    out.extend_from_slice(JSON_REQ_ID);
    fast_write_hex32(out, rec.ingress_time_nanos, rec.request_id);

    out.extend_from_slice(JSON_PEER_IP);
    fast_write_ip(out, rec.peer_ip);

    out.extend_from_slice(JSON_METHOD);
    out.extend_from_slice(rec.method.as_str().as_bytes());

    out.extend_from_slice(JSON_URL);
    write_json_escaped(out, rec.url().as_bytes());

    out.extend_from_slice(JSON_ROUTE);
    aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
        write_json_escaped(out, bytes);
    });

    out.extend_from_slice(JSON_HTTP_STATUS);
    fast_write_u64(out, rec.http_status as u64);

    out.extend_from_slice(JSON_SOURCE);
    out.extend_from_slice(rec.response_source.as_str().as_bytes());

    out.extend_from_slice(JSON_DURATION);
    fast_write_u64(out, rec.duration_ns);

    out.extend_from_slice(JSON_GW_DURATION);
    fast_write_u64(out, rec.gateway_duration_ns);

    out.extend_from_slice(JSON_UP_DURATION);
    fast_write_u64(out, rec.upstream_duration_ns);

    out.extend_from_slice(JSON_BYTES_RX);
    fast_write_u64(out, rec.bytes_rx as u64);

    out.extend_from_slice(JSON_BYTES_TX);
    fast_write_u64(out, rec.bytes_tx as u64);

    out.extend_from_slice(JSON_SUFFIX);
}

#[cfg(test)]
mod tests {
    use aurora_engine::HttpMethod;
    use aurora_engine::catalog::{RouteCatalog, set_global_route_catalog};
    use aurora_observability::ResponseSource;
    use aurora_observability::telemetry::MAX_URL_BYTES;

    use super::*;

    #[test]
    fn test_format_single_record_json() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_global_route_catalog(RouteCatalog::build(["orders-api"]));

        let mut rec = TelemetryRecord::zeroed();
        rec.request_id = 0x12345;
        rec.duration_ns = 500_000;
        rec.gateway_duration_ns = 100_000;
        rec.upstream_duration_ns = 400_000;
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_7F00_0001; // 127.0.0.1
        rec.ingress_time_nanos = 1_700_000_000_000_000_000;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.route_id = 0;
        rec.set_url("/api/v1/resource?id=10&name=\"test\"");

        let mut out = Vec::new();
        format_single_record_json(&rec, &mut out);

        let parsed: serde_json::Value =
            serde_json::from_slice(&out).expect("Must produce valid JSON");
        assert_eq!(parsed["timestamp"], "2023-11-14T22:13:20Z");
        assert_eq!(parsed["ingress_time_nanos"], 1_700_000_000_000_000_000u64);
        assert_eq!(parsed["request_id"].as_str().unwrap().len(), 32);
        assert_eq!(parsed["http_status"], 200);
        assert_eq!(parsed["source"], "upstream");
        assert_eq!(parsed["route"], "orders-api");
        assert_eq!(parsed["gateway_duration_ns"], 100_000);
        assert_eq!(parsed["upstream_duration_ns"], 400_000);
        assert_eq!(parsed["method"], "GET");
        assert_eq!(parsed["peer_ip"], "127.0.0.1");
        assert_eq!(parsed["url"], "/api/v1/resource?id=10&name=\"test\"");
    }

    #[test]
    fn test_format_single_record_json_worst_case_control_url_no_overflow() {
        let mut rec = TelemetryRecord::zeroed();
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_7F00_0001;
        rec.ingress_time_nanos = 1_700_000_000_000_000_000;
        rec.http_status = 400;
        rec.method = HttpMethod::Post;
        let bad_url = "\x01".repeat(MAX_URL_BYTES);
        rec.set_url(&bad_url);

        let mut out = Vec::new();
        format_single_record_json(&rec, &mut out);
        assert!(out.len() > 1100);

        let parsed: serde_json::Value =
            serde_json::from_slice(&out).expect("Expanded control-char URL must still be valid JSON");
        assert_eq!(parsed["url"], bad_url);
    }
}
