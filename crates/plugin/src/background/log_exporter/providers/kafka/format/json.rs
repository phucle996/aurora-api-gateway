use aurora_engine::lut::decimal::{fast_write_u16_ptr, fast_write_u64_ptr};
use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_engine::request_id::format_hex32_bytes;
use aurora_observability::TelemetryRecord;

use crate::background::wire::{format_iso8601_utc_bytes, write_json_escaped_ptr};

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

pub(in crate::background::log_exporter::providers::kafka) fn format_single_record_json(
    rec: &TelemetryRecord,
    route_bytes: &[u8],
    out: &mut Vec<u8>,
) {
    let url_len = (rec.url_len as usize).min(rec.url_bytes.len());
    let url = &rec.url_bytes[..url_len];
    let method = rec.method.as_str().as_bytes();
    let src = rec.response_source.as_str().as_bytes();
    let max_len = 448 + method.len() + src.len() + url.len() * 6 + route_bytes.len() * 6;
    out.reserve(max_len);

    // SAFETY: `out.reserve(max_len)` guarantees writable capacity >= static keys (212B) +
    // timestamp (20B) + hex32 (32B) + ip (<=45B) + u16 (<=5B) + 6*u64 (<=120B) + method +
    // src + escaped url (<=url.len()*6) + escaped route (<=route_bytes.len()*6) = 434B+ <= `max_len`.
    unsafe {
        let base = out.as_mut_ptr();
        let mut ptr = base.add(out.len());

        macro_rules! push_bytes {
            ($slice:expr) => {{
                let s = $slice;
                core::ptr::copy_nonoverlapping(s.as_ptr(), ptr, s.len());
                ptr = ptr.add(s.len());
            }};
        }

        push_bytes!(JSON_PREFIX);
        let ts = format_iso8601_utc_bytes(rec.ingress_time_nanos / 1_000_000_000);
        push_bytes!(&ts);

        push_bytes!(JSON_INGRESS_TIME);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.ingress_time_nanos));

        push_bytes!(JSON_REQ_ID);
        let hex32 = format_hex32_bytes(rec.ingress_time_nanos, rec.request_id);
        push_bytes!(&hex32);

        push_bytes!(JSON_PEER_IP);
        ptr = ptr.add(fast_write_ip_ptr(ptr, rec.peer_ip));

        push_bytes!(JSON_METHOD);
        push_bytes!(method);

        push_bytes!(JSON_URL);
        ptr = ptr.add(write_json_escaped_ptr(ptr, url));

        push_bytes!(JSON_ROUTE);
        ptr = ptr.add(write_json_escaped_ptr(ptr, route_bytes));

        push_bytes!(JSON_HTTP_STATUS);
        ptr = ptr.add(fast_write_u16_ptr(ptr, rec.http_status));

        push_bytes!(JSON_SOURCE);
        push_bytes!(src);

        push_bytes!(JSON_DURATION);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.duration_ns));

        push_bytes!(JSON_GW_DURATION);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.gateway_duration_ns));

        push_bytes!(JSON_UP_DURATION);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.upstream_duration_ns));

        push_bytes!(JSON_BYTES_RX);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_rx as u64));

        push_bytes!(JSON_BYTES_TX);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_tx as u64));

        push_bytes!(JSON_SUFFIX);

        out.set_len(ptr as usize - base as usize);
    }
}

#[cfg(test)]
mod tests {
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    use super::*;

    #[test]
    fn format_json() {
        let mut rec = TelemetryRecord::zeroed();
        rec.request_id = 0x12345;
        rec.duration_ns = 500_000;
        rec.gateway_duration_ns = 100_000;
        rec.upstream_duration_ns = 400_000;
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_7F00_0001;
        rec.ingress_time_nanos = 1_700_000_000_000_000_000;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.set_url("/api/v1/resource?id=10&name=\"test\"\x01");

        let mut out = Vec::new();
        format_single_record_json(&rec, b"orders-api", &mut out);

        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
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
        assert_eq!(parsed["url"], "/api/v1/resource?id=10&name=\"test\"\x01");
    }
}
