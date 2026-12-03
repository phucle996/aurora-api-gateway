use aurora_engine::lut::decimal::{fast_write_u16_ptr, fast_write_u64_ptr};
use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_engine::request_id::format_hex32_bytes;
use aurora_observability::TelemetryBatch;

use crate::background::log_exporter::config::EsBulkOpType;
use crate::background::wire::{
    prefetch_telemetry_record, write_json_escaped, write_json_escaped_ptr,
};

const JSON_PREFIX: &[u8] = b"{\"@timestamp\":";
const JSON_TS_NS: &[u8] = b",\"timestamp\":";
const JSON_REQ_ID: &[u8] = b",\"request_id\":\"";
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

#[cold]
#[inline(never)]
pub(super) fn prebake_bulk_action_line(op_type: EsBulkOpType, index: &str) -> Box<[u8]> {
    let op: &[u8] = match op_type {
        EsBulkOpType::Create => b"{\"create\":{\"_index\":\"",
        EsBulkOpType::Index => b"{\"index\":{\"_index\":\"",
    };
    let mut out = Vec::with_capacity(op.len() + index.len() + 4);
    out.extend_from_slice(op);
    write_json_escaped(&mut out, index.as_bytes());
    out.extend_from_slice(b"\"}}\n");
    out.into_boxed_slice()
}

#[inline(never)]
pub(super) fn format_bulk_ndjson(
    batches: &[TelemetryBatch],
    prebaked_action: &[u8],
    out: &mut Vec<u8>,
) -> usize {
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    if total_recs == 0 {
        return 0;
    }
    out.reserve(total_recs.saturating_mul(prebaked_action.len().saturating_add(448)));
    let mut serialized_count = 0;

    aurora_engine::catalog::with_route_catalog(|catalog| {
        for batch in batches {
            let recs = batch.as_ref();
            for (idx, rec) in recs.iter().enumerate() {
                prefetch_telemetry_record(recs, idx);

                serialized_count += 1;
                let url_len = (rec.url_len as usize).min(rec.url_bytes.len());
                let url = &rec.url_bytes[..url_len];
                let route_bytes =
                    catalog.map_or(b"unmatched".as_slice(), |c| c.route_bytes(rec.route_id));
                let meth = rec.method.as_bytes();
                let src = rec.response_source.as_str().as_bytes();

                let max_row = 448usize
                    .saturating_add(prebaked_action.len())
                    .saturating_add(meth.len())
                    .saturating_add(src.len())
                    .saturating_add(url.len().saturating_mul(6))
                    .saturating_add(route_bytes.len().saturating_mul(6));
                out.reserve(max_row);

                // SAFETY: `out.reserve(max_row)` guarantees writable capacity >= `prebaked_action.len()` +
                // static keys (208B) + ip (<=45B) + hex32 (32B) + u16 (<=5B) + 7*u64 (<=140B) +
                // method + src + escaped url (<=url.len()*6) + escaped route (<=route_bytes.len()*6)
                // = 430B+ < `max_row`.
                unsafe {
                    let base_ptr = out.as_mut_ptr();
                    let mut ptr = base_ptr.add(out.len());

                    macro_rules! push_bytes {
                        ($slice:expr) => {{
                            let s = $slice;
                            core::ptr::copy_nonoverlapping(s.as_ptr(), ptr, s.len());
                            ptr = ptr.add(s.len());
                        }};
                    }

                    push_bytes!(prebaked_action);
                    push_bytes!(JSON_PREFIX);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.ingress_time_nanos / 1_000_000));

                    push_bytes!(JSON_TS_NS);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.ingress_time_nanos));

                    push_bytes!(JSON_REQ_ID);
                    let hex32 = format_hex32_bytes(rec.ingress_time_nanos, rec.request_id);
                    push_bytes!(&hex32);

                    push_bytes!(JSON_DURATION);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.duration_ns));

                    push_bytes!(JSON_GW_DURATION);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.gateway_duration_ns));

                    push_bytes!(JSON_UP_DURATION);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.upstream_duration_ns));

                    push_bytes!(JSON_PEER_IP);
                    ptr = ptr.add(fast_write_ip_ptr(ptr, rec.peer_ip));

                    push_bytes!(JSON_ROUTE);
                    ptr = ptr.add(write_json_escaped_ptr(ptr, route_bytes));

                    push_bytes!(JSON_HTTP_STATUS);
                    ptr = ptr.add(fast_write_u16_ptr(ptr, rec.http_status));

                    push_bytes!(JSON_SOURCE);
                    push_bytes!(src);

                    push_bytes!(JSON_METHOD);
                    push_bytes!(meth);

                    push_bytes!(JSON_URL);
                    ptr = ptr.add(write_json_escaped_ptr(ptr, url));

                    push_bytes!(JSON_BYTES_RX);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_rx as u64));

                    push_bytes!(JSON_BYTES_TX);
                    ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_tx as u64));

                    push_bytes!(JSON_SUFFIX);

                    out.set_len(ptr as usize - base_ptr as usize);
                }
            }
        }
    });

    serialized_count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_engine::catalog::{RouteCatalog, set_global_route_catalog};
    use aurora_observability::{ResponseSource, TelemetryRecord};

    #[test]
    fn format_bulk() {
        let _lock = crate::background::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_global_route_catalog(RouteCatalog::build(["orders-api"]));

        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_732_011_000_123_456_789;
        rec.request_id = 42;
        rec.duration_ns = 12_500;
        rec.gateway_duration_ns = 2_500;
        rec.upstream_duration_ns = 10_000;
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_C0A8_010A;
        rec.route_id = 0;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.set_url("/v1/items?a=\"1\"\x01");

        let action = prebake_bulk_action_line(EsBulkOpType::Create, "velda-logs");
        let batch = TelemetryBatch::from_arc(Arc::new([rec]));
        let mut out = Vec::new();
        let count = format_bulk_ndjson(&[batch], &action, &mut out);
        assert_eq!(count, 1);

        let text = std::str::from_utf8(&out).unwrap();
        let mut lines = text.lines();
        assert_eq!(
            lines.next().unwrap(),
            r#"{"create":{"_index":"velda-logs"}}"#
        );
        let doc: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(doc["@timestamp"], 1_732_011_000_123u64);
        assert_eq!(doc["request_id"].as_str().unwrap().len(), 32);
        assert_eq!(doc["route"], "orders-api");
        assert_eq!(doc["http_status"], 200);
        assert_eq!(doc["source"], "upstream");
        assert_eq!(doc["gateway_duration_ns"], 2_500);
        assert_eq!(doc["upstream_duration_ns"], 10_000);
        assert_eq!(doc["peer_ip"], "192.168.1.10");
        assert_eq!(doc["url"], "/v1/items?a=\"1\"\x01");
    }
}
