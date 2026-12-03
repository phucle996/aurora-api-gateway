use aurora_engine::lut::decimal::{
    fast_write_u16_ptr, fast_write_u64_ptr, format_u32_10digits_simd,
};
use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_engine::request_id::format_hex32_bytes;
use aurora_observability::TelemetryBatch;

use crate::background::wire::{prefetch_telemetry_record, write_json_escaped_ptr};

const MAX_ROW_BYTES: usize = 512 + 184 * 6;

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

#[inline(never)]
pub(in crate::background::log_exporter) fn format_json_each_row(
    batches: &[TelemetryBatch],
    out: &mut Vec<u8>,
) -> usize {
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    out.reserve(total_recs * 384);
    let mut serialized_count = 0;

    for batch in batches {
        let recs = batch.as_ref();
        for (idx, rec) in recs.iter().enumerate() {
            prefetch_telemetry_record(recs, idx);
            serialized_count += 1;

            aurora_engine::catalog::with_route_bytes(rec.route_id, |route_bytes| {
                out.reserve(MAX_ROW_BYTES + route_bytes.len() * 6);

                // SAFETY: `out` has reserved `MAX_ROW_BYTES + route_bytes.len() * 6` writable bytes beyond `out.len()`, covering all fixed scalars, escapes, and URL/route bounds.
                unsafe {
                    let base_ptr = out.as_mut_ptr();
                    let mut ptr = base_ptr.add(out.len());

                    core::ptr::copy_nonoverlapping(JSON_PREFIX.as_ptr(), ptr, JSON_PREFIX.len());
                    ptr = ptr.add(JSON_PREFIX.len());

                    let secs = rec.ingress_time_nanos / 1_000_000_000;
                    let sub_ns = (rec.ingress_time_nanos % 1_000_000_000) as u32;
                    let mut sub_digits = [0u8; 10];
                    format_u32_10digits_simd(sub_ns, &mut sub_digits);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, secs));
                    *ptr = b'.';
                    ptr = ptr.add(1);
                    core::ptr::copy_nonoverlapping(sub_digits.as_ptr().add(1), ptr, 9);
                    ptr = ptr.add(9);

                    core::ptr::copy_nonoverlapping(JSON_REQ_ID.as_ptr(), ptr, JSON_REQ_ID.len());
                    ptr = ptr.add(JSON_REQ_ID.len());

                    let req_hex = format_hex32_bytes(rec.ingress_time_nanos, rec.request_id);
                    core::ptr::copy_nonoverlapping(req_hex.as_ptr(), ptr, 32);
                    ptr = ptr.add(32);

                    core::ptr::copy_nonoverlapping(
                        JSON_DURATION.as_ptr(),
                        ptr,
                        JSON_DURATION.len(),
                    );
                    ptr = ptr.add(JSON_DURATION.len());
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.duration_ns));

                    core::ptr::copy_nonoverlapping(
                        JSON_GW_DURATION.as_ptr(),
                        ptr,
                        JSON_GW_DURATION.len(),
                    );
                    ptr = ptr.add(JSON_GW_DURATION.len());
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.gateway_duration_ns));

                    core::ptr::copy_nonoverlapping(
                        JSON_UP_DURATION.as_ptr(),
                        ptr,
                        JSON_UP_DURATION.len(),
                    );
                    ptr = ptr.add(JSON_UP_DURATION.len());
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.upstream_duration_ns));

                    core::ptr::copy_nonoverlapping(JSON_PEER_IP.as_ptr(), ptr, JSON_PEER_IP.len());
                    ptr = ptr.add(JSON_PEER_IP.len());
                    ptr = ptr.add(fast_write_ip_ptr(ptr, rec.peer_ip));

                    core::ptr::copy_nonoverlapping(JSON_ROUTE.as_ptr(), ptr, JSON_ROUTE.len());
                    ptr = ptr.add(JSON_ROUTE.len());
                    ptr = ptr.add(write_json_escaped_ptr(ptr, route_bytes));

                    core::ptr::copy_nonoverlapping(
                        JSON_HTTP_STATUS.as_ptr(),
                        ptr,
                        JSON_HTTP_STATUS.len(),
                    );
                    ptr = ptr.add(JSON_HTTP_STATUS.len());
                    ptr = ptr.add(fast_write_u16_ptr(ptr, rec.http_status));

                    core::ptr::copy_nonoverlapping(JSON_SOURCE.as_ptr(), ptr, JSON_SOURCE.len());
                    ptr = ptr.add(JSON_SOURCE.len());
                    let src = rec.response_source.as_str().as_bytes();
                    core::ptr::copy_nonoverlapping(src.as_ptr(), ptr, src.len());
                    ptr = ptr.add(src.len());

                    core::ptr::copy_nonoverlapping(JSON_METHOD.as_ptr(), ptr, JSON_METHOD.len());
                    ptr = ptr.add(JSON_METHOD.len());
                    let meth = rec.method.as_bytes();
                    core::ptr::copy_nonoverlapping(meth.as_ptr(), ptr, meth.len());
                    ptr = ptr.add(meth.len());

                    core::ptr::copy_nonoverlapping(JSON_URL.as_ptr(), ptr, JSON_URL.len());
                    ptr = ptr.add(JSON_URL.len());
                    ptr = ptr.add(write_json_escaped_ptr(ptr, rec.url().as_bytes()));

                    core::ptr::copy_nonoverlapping(
                        JSON_BYTES_RX.as_ptr(),
                        ptr,
                        JSON_BYTES_RX.len(),
                    );
                    ptr = ptr.add(JSON_BYTES_RX.len());
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_rx as u64));

                    core::ptr::copy_nonoverlapping(
                        JSON_BYTES_TX.as_ptr(),
                        ptr,
                        JSON_BYTES_TX.len(),
                    );
                    ptr = ptr.add(JSON_BYTES_TX.len());
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_tx as u64));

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
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};
    use std::sync::Arc;

    fn make_test_record() -> TelemetryRecord {
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_732_011_000_123_456_789;
        rec.request_id = 987654321;
        rec.duration_ns = 250_000;
        rec.gateway_duration_ns = 50_000;
        rec.upstream_duration_ns = 200_000;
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
    fn format_json() {
        let _lock = crate::background::TEST_ROUTE_CATALOG_MUTEX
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
}
