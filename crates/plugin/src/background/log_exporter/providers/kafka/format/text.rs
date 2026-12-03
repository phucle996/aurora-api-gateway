use aurora_engine::lut::decimal::{fast_write_u16_ptr, fast_write_u64_ptr};
use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_engine::request_id::format_hex32_bytes;
use aurora_observability::TelemetryRecord;

use crate::background::wire::format_iso8601_utc_bytes;

const TEXT_OPEN_BRACKET: &[u8] = b" [";
const TEXT_CLOSE_BRACKET_QUOTE: &[u8] = b"] \"";
const TEXT_HTTP_END_QUOTE: &[u8] = b"HTTP\" http_status=";
const TEXT_REQUEST_ID: &[u8] = b" request_id=";
const TEXT_SOURCE: &[u8] = b" source=";
const TEXT_DURATION_NS: &[u8] = b" duration_ns=";
const TEXT_GW_DURATION_NS: &[u8] = b" gateway_duration_ns=";
const TEXT_UP_DURATION_NS: &[u8] = b" upstream_duration_ns=";
const TEXT_ROUTE: &[u8] = b" route=";
const TEXT_BYTES_RX: &[u8] = b" bytes_rx=";
const TEXT_BYTES_TX: &[u8] = b" bytes_tx=";

pub(in crate::background::log_exporter::providers::kafka) fn format_single_record_text(
    rec: &TelemetryRecord,
    route_bytes: &[u8],
    out: &mut Vec<u8>,
) {
    let url_len = (rec.url_len as usize).min(rec.url_bytes.len());
    let url = &rec.url_bytes[..url_len];
    let method = rec.method.as_str().as_bytes();
    let src = rec.response_source.as_str().as_bytes();
    let max_len = 368 + method.len() + src.len() + url.len().max(1) + route_bytes.len();
    out.reserve(max_len);

    // SAFETY: `out.reserve(max_len)` guarantees writable capacity >= static labels (129B) +
    // ip (<=46B) + timestamp (20B) + hex32 (32B) + u16 (<=5B) + 5*u64 (<=100B) + method +
    // src + url_or_dash + route_bytes < `max_len`.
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

        ptr = ptr.add(fast_write_ip_ptr(ptr, rec.peer_ip));
        push_bytes!(TEXT_OPEN_BRACKET);
        let ts = format_iso8601_utc_bytes(rec.ingress_time_nanos / 1_000_000_000);
        push_bytes!(&ts);
        push_bytes!(TEXT_CLOSE_BRACKET_QUOTE);

        push_bytes!(method);
        *ptr = b' ';
        ptr = ptr.add(1);
        if !url.is_empty() {
            push_bytes!(url);
            *ptr = b' ';
            ptr = ptr.add(1);
        } else {
            push_bytes!(b"- ");
        }
        push_bytes!(TEXT_HTTP_END_QUOTE);
        ptr = ptr.add(fast_write_u16_ptr(ptr, rec.http_status));

        push_bytes!(TEXT_REQUEST_ID);
        let hex32 = format_hex32_bytes(rec.ingress_time_nanos, rec.request_id);
        push_bytes!(&hex32);

        push_bytes!(TEXT_SOURCE);
        push_bytes!(src);

        push_bytes!(TEXT_DURATION_NS);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.duration_ns));

        push_bytes!(TEXT_GW_DURATION_NS);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.gateway_duration_ns));

        push_bytes!(TEXT_UP_DURATION_NS);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.upstream_duration_ns));

        push_bytes!(TEXT_BYTES_RX);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_rx as u64));

        push_bytes!(TEXT_BYTES_TX);
        ptr = ptr.add(fast_write_u64_ptr(ptr, rec.bytes_tx as u64));

        push_bytes!(TEXT_ROUTE);
        push_bytes!(route_bytes);

        out.set_len(ptr as usize - base as usize);
    }
}

#[cfg(test)]
mod tests {
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    use super::*;

    #[test]
    fn format_text() {
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_700_000_000_000_000_000;
        rec.request_id = 99;
        rec.duration_ns = 250_000;
        rec.gateway_duration_ns = 50_000;
        rec.upstream_duration_ns = 200_000;
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_7F00_0001;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.set_url("/index.html");

        let mut out = Vec::new();
        format_single_record_text(&rec, b"route-upstream", &mut out);

        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("127.0.0.1 [2023-11-14T22:13:20Z] \"GET /index.html HTTP\" "));
        assert!(s.contains("http_status=200"));
        assert!(s.contains("request_id="));
        assert!(s.contains("source=upstream"));
        assert!(s.contains("route=route-upstream"));
        assert!(s.contains("duration_ns=250000"));
        assert!(s.contains("gateway_duration_ns=50000"));
        assert!(s.contains("upstream_duration_ns=200000"));
    }
}
