use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;
use aurora_observability::TelemetryBatch;

use crate::background::wire::{
    fast_write_iso8601_utc, prefetch_telemetry_record, write_json_escaped,
};

const JSON_PREFIX: &[u8] = b"{\"timestamp\":\"";
const JSON_TS_EPOCH: &[u8] = b"\",\"timestamp_epoch_sec\":";
const JSON_REQ_ID: &[u8] = b",\"request_id\":\"";
const JSON_CLIENT: &[u8] = b"\",\"client\":\"";

const JSON_METHOD: &[u8] = b"\",\"method\":\"";
const JSON_URL: &[u8] = b"\",\"url\":\"";
const JSON_ROUTE: &[u8] = b"\",\"route\":\"";
const JSON_HTTP_STATUS: &[u8] = b"\",\"http_status\":";
const JSON_SOURCE: &[u8] = b",\"source\":\"";
const JSON_DURATION_NS: &[u8] = b"\",\"duration_ns\":";
const JSON_GW_DURATION_NS: &[u8] = b",\"gateway_duration_ns\":";
const JSON_UP_DURATION_NS: &[u8] = b",\"upstream_duration_ns\":";
const JSON_BYTES_RX: &[u8] = b",\"bytes_rx\":";
const JSON_BYTES_TX: &[u8] = b",\"bytes_tx\":";
const JSON_SUFFIX: &[u8] = b"}\n";

pub(super) fn format_ndjson_records(batches: &[TelemetryBatch], total_recs: usize, out: &mut Vec<u8>) {
    out.reserve(total_recs * 320);

    for batch in batches {
        let recs = batch.as_ref();
        for (idx, rec) in recs.iter().enumerate() {
            prefetch_telemetry_record(recs, idx);
            let ts_sec = rec.ingress_time_nanos / 1_000_000_000;
            out.extend_from_slice(JSON_PREFIX);
            fast_write_iso8601_utc(out, ts_sec);
            out.extend_from_slice(JSON_TS_EPOCH);
            fast_write_u64(out, ts_sec);
            out.extend_from_slice(JSON_REQ_ID);
            fast_write_hex32(out, rec.ingress_time_nanos, rec.request_id);
            out.extend_from_slice(JSON_CLIENT);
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
            out.extend_from_slice(JSON_DURATION_NS);
            fast_write_u64(out, rec.duration_ns);
            out.extend_from_slice(JSON_GW_DURATION_NS);
            fast_write_u64(out, rec.gateway_duration_ns);
            out.extend_from_slice(JSON_UP_DURATION_NS);
            fast_write_u64(out, rec.upstream_duration_ns);
            out.extend_from_slice(JSON_BYTES_RX);
            fast_write_u64(out, rec.bytes_rx as u64);
            out.extend_from_slice(JSON_BYTES_TX);
            fast_write_u64(out, rec.bytes_tx as u64);
            out.extend_from_slice(JSON_SUFFIX);
        }
    }
}
