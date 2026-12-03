//! Text & Common Log Format (CLF) Serialization (`log_exporter::providers::kafka::format::text`).
//!
//! ```text
//!   TelemetryRecord + RouteCatalog
//!         │
//!         '-- "<peer_ip> [<ISO-8601 UTC>] \"<METHOD> <url|-> HTTP\" http_status=... request_id=<hex32> ... route=<name>"
//! ```

use aurora_engine::lut::decimal::{DIGIT_PAIRS, fast_write_u64};
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;
use aurora_observability::TelemetryRecord;

/// Formats an exact 20-character ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into ASCII bytes
/// directly into `buf` using Howard Hinnant's branchless integer date algorithm and 2-digit decimal LUT.
#[inline(always)]
pub fn fast_write_iso8601_utc(buf: &mut Vec<u8>, ts: u32) {
    let sec = (ts % 60) as u8;
    let min = ((ts / 60) % 60) as u8;
    let hour = ((ts / 3600) % 24) as u8;
    let days = (ts / 86400) as i64;

    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let y = (if m <= 2 { y + 1 } else { y }) as u32;

    let y1 = (y / 100) as u8;
    let y2 = (y % 100) as u8;

    let y1_idx = (y1 as usize) * 2;
    let y2_idx = (y2 as usize) * 2;
    let m_idx = (m as usize) * 2;
    let d_idx = (d as usize) * 2;
    let h_idx = (hour as usize) * 2;
    let min_idx = (min as usize) * 2;
    let s_idx = (sec as usize) * 2;

    let mut out = [0u8; 20];
    unsafe {
        let p = DIGIT_PAIRS.as_ptr();
        out[0] = *p.add(y1_idx);
        out[1] = *p.add(y1_idx + 1);
        out[2] = *p.add(y2_idx);
        out[3] = *p.add(y2_idx + 1);
        out[4] = b'-';
        out[5] = *p.add(m_idx);
        out[6] = *p.add(m_idx + 1);
        out[7] = b'-';
        out[8] = *p.add(d_idx);
        out[9] = *p.add(d_idx + 1);
        out[10] = b'T';
        out[11] = *p.add(h_idx);
        out[12] = *p.add(h_idx + 1);
        out[13] = b':';
        out[14] = *p.add(min_idx);
        out[15] = *p.add(min_idx + 1);
        out[16] = b':';
        out[17] = *p.add(s_idx);
        out[18] = *p.add(s_idx + 1);
        out[19] = b'Z';
    }

    buf.extend_from_slice(&out);
}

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

/// Formats an individual [`TelemetryRecord`] into a uniform single-line text representation.
pub fn format_single_record_text(rec: &TelemetryRecord, out: &mut Vec<u8>) {
    fast_write_ip(out, rec.peer_ip);
    out.extend_from_slice(TEXT_OPEN_BRACKET);
    fast_write_iso8601_utc(out, (rec.ingress_time_nanos / 1_000_000_000) as u32);
    out.extend_from_slice(TEXT_CLOSE_BRACKET_QUOTE);

    out.extend_from_slice(rec.method.as_str().as_bytes());
    out.push(b' ');
    if !rec.url().is_empty() {
        out.extend_from_slice(rec.url().as_bytes());
        out.push(b' ');
    } else {
        out.extend_from_slice(b"- ");
    }
    out.extend_from_slice(TEXT_HTTP_END_QUOTE);
    fast_write_u64(out, rec.http_status as u64);

    out.extend_from_slice(TEXT_REQUEST_ID);
    fast_write_hex32(out, rec.ingress_time_nanos, rec.request_id);

    out.extend_from_slice(TEXT_SOURCE);
    out.extend_from_slice(rec.response_source.as_str().as_bytes());

    out.extend_from_slice(TEXT_DURATION_NS);
    fast_write_u64(out, rec.duration_ns);

    out.extend_from_slice(TEXT_GW_DURATION_NS);
    fast_write_u64(out, rec.gateway_duration_ns);

    out.extend_from_slice(TEXT_UP_DURATION_NS);
    fast_write_u64(out, rec.upstream_duration_ns);

    out.extend_from_slice(TEXT_BYTES_RX);
    fast_write_u64(out, rec.bytes_rx as u64);

    out.extend_from_slice(TEXT_BYTES_TX);
    fast_write_u64(out, rec.bytes_tx as u64);

    out.extend_from_slice(TEXT_ROUTE);
    aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
        out.extend_from_slice(bytes);
    });
}

#[cfg(test)]
mod tests {
    use aurora_engine::HttpMethod;
    use aurora_engine::catalog::{RouteCatalog, set_global_route_catalog};
    use aurora_observability::ResponseSource;

    use super::*;

    #[test]
    fn test_format_single_record_text_upstream() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_global_route_catalog(RouteCatalog::build(["route-upstream"]));

        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_700_000_000_000_000_000;
        rec.request_id = 99;
        rec.duration_ns = 250_000;
        rec.gateway_duration_ns = 50_000;
        rec.upstream_duration_ns = 200_000;
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_7F00_0001; // 127.0.0.1
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.route_id = 0;
        rec.set_url("/index.html");

        let mut out = Vec::new();
        format_single_record_text(&rec, &mut out);

        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("127.0.0.1"));
        assert!(s.contains("\"GET /index.html HTTP\" "));
        assert!(s.contains("http_status=200"));
        assert!(s.contains("request_id="));
        assert!(s.contains("source=upstream"));
        assert!(s.contains("route=route-upstream"));
        assert!(s.contains("duration_ns=250000"));
        assert!(s.contains("gateway_duration_ns=50000"));
        assert!(s.contains("upstream_duration_ns=200000"));
    }

    #[test]
    fn test_format_single_record_text_gateway_and_empty_url() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_global_route_catalog(RouteCatalog::build(["route-gw"]));

        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_700_000_000_000_000_000;
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_7F00_0001;
        rec.http_status = 429;
        rec.response_source = ResponseSource::Gateway;
        rec.method = HttpMethod::Post;
        rec.route_id = 0;

        let mut out = Vec::new();
        format_single_record_text(&rec, &mut out);

        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("\"POST - HTTP\" http_status=429"));
        assert!(s.contains("source=gateway"));
        assert!(s.contains("route=route-gw"));
    }
}
