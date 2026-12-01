//! Text & Common Log Format (CLF) Access Log Formatting (`std_log_shipper::format::text`).

use aurora_observability::{TelemetryBatch, TelemetryRecord};

use super::fast_write_iso8601_utc;
use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;

// Pre-baked static text chunks
const TEXT_OPEN_BRACKET: &[u8] = b" [";
const TEXT_CLOSE_BRACKET_QUOTE: &[u8] = b"] \"";
const TEXT_HTTP_QUOTE_SPACE: &[u8] = b"HTTP\" ";
const TEXT_DURATION_NS: &[u8] = b" duration_ns=";
const TEXT_GW_DURATION_NS: &[u8] = b" gateway_duration_ns=";
const TEXT_UP_DURATION_NS: &[u8] = b" upstream_duration_ns=";
const TEXT_SOURCE: &[u8] = b" source=";
const TEXT_PATH: &[u8] = b" path=";
const TEXT_ROUTE: &[u8] = b" route=";
const TEXT_BYTES_RX: &[u8] = b" bytes_rx=";
const CLF_PREFIX: &[u8] = b" - - [";

/// Formats batches of [`TelemetryRecord`] into Extended Text format directly into `out`.
///
/// Pre-reserves buffer capacity to guarantee 0 heap reallocations.
pub fn format_text_records(batches: &[TelemetryBatch], total_recs: usize, out: &mut Vec<u8>) {
    out.reserve(total_recs * 340);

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
            let method = rec.method;

            let ts_sec = (rec.ingress_time_nanos / 1_000_000_000) as u32;
            fast_write_ip(out, rec.peer_ip);
            out.extend_from_slice(TEXT_OPEN_BRACKET);
            fast_write_iso8601_utc(out, ts_sec);
            out.extend_from_slice(TEXT_CLOSE_BRACKET_QUOTE);

            out.extend_from_slice(method.as_str().as_bytes());
            out.push(b' ');
            if !rec.url().is_empty() {
                out.extend_from_slice(rec.url().as_bytes());
                out.push(b' ');
            } else {
                out.extend_from_slice(b"- ");
            }
            out.extend_from_slice(TEXT_HTTP_QUOTE_SPACE);
            fast_write_u64(out, rec.http_status as u64);
            out.push(b' ');
            fast_write_u64(out, rec.bytes_tx as u64);
            out.extend_from_slice(TEXT_DURATION_NS);
            fast_write_u64(out, rec.duration_ns);
            out.extend_from_slice(TEXT_GW_DURATION_NS);
            fast_write_u64(out, rec.gateway_duration_ns);
            out.extend_from_slice(TEXT_UP_DURATION_NS);
            fast_write_u64(out, rec.upstream_duration_ns);
            out.extend_from_slice(TEXT_SOURCE);
            out.extend_from_slice(rec.response_source.as_str().as_bytes());
            out.extend_from_slice(TEXT_PATH);
            out.extend_from_slice(rec.url().as_bytes());
            out.extend_from_slice(TEXT_BYTES_RX);
            fast_write_u64(out, rec.bytes_rx as u64);
            out.extend_from_slice(TEXT_ROUTE);
            aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
                out.extend_from_slice(bytes);
            });
            out.push(b'\n');
        }
    }
}

/// Formats batches of [`TelemetryRecord`] into Standard Common Log Format (CLF) directly into `out`.
pub fn format_clf_records(batches: &[TelemetryBatch], total_recs: usize, out: &mut Vec<u8>) {
    out.reserve(total_recs * 160);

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
            let method = rec.method;

            let ts_sec = (rec.ingress_time_nanos / 1_000_000_000) as u32;
            fast_write_ip(out, rec.peer_ip);
            out.extend_from_slice(CLF_PREFIX);
            fast_write_iso8601_utc(out, ts_sec);
            out.extend_from_slice(TEXT_CLOSE_BRACKET_QUOTE);

            out.extend_from_slice(method.as_str().as_bytes());
            out.push(b' ');
            if !rec.url().is_empty() {
                out.extend_from_slice(rec.url().as_bytes());
                out.push(b' ');
            } else {
                out.extend_from_slice(b"- ");
            }
            out.extend_from_slice(TEXT_HTTP_QUOTE_SPACE);
            fast_write_u64(out, rec.http_status as u64);
            out.push(b' ');
            fast_write_u64(out, rec.bytes_tx as u64);
            out.push(b'\n');
        }
    }
}
