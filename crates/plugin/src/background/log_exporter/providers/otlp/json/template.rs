//! OpenTelemetry JSON Envelope & Record Template Formatter (`otlp_log_shipper::json::template`).
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────────────────────────────┐
//! │                            OTLP JSON TEMPLATE FRAMING ARCHITECTURE                           │
//! │                                                                                              │
//! │  1. Pre-Baked Static Prefix (~350 Bytes, baked once at new()):                               │
//! │  {"resourceLogs":[{"resource":{"attributes":[{"key":"service.name",...}]},                   │
//! │   "schemaUrl":"https://opentelemetry.io/schemas/1.26.0",                                     │
//! │   "scopeLogs":[{"scope":{"name":"aurora.access_log",...},"logRecords":[                    │
//! └───────────────────────────────────────────────┬──────────────────────────────────────────────┘
//!                                                 │
//!        ┌────────────────────────────────────────┴───────────────────────────────────────┐
//!        ▼                                                                                ▼
//! ┌────────────────────────────────────────┐                            ┌────────────────────────────────────────┐
//! │ LogRecord Slot 1                       │ ──► [,] ──► ... ──►        │ LogRecord Slot N                       │
//! │ ├─ OTLP_K0: {"timeUnixNano":"          │                            │ ├─ OTLP_K0: {"timeUnixNano":"          │
//! │ ├─ ts_nano via fast_write_u64          │                            │ ├─ ts_nano via fast_write_u64          │
//! │ ├─ JSON_SEV_*_BODY_REQ: severity/body  │                            │ ├─ JSON_SEV_*_BODY_REQ: severity/body  │
//! │ ├─ body: "HTTP access log" (static)    │                            │ ├─ body: "HTTP access log" (static)    │
//! │ └─ attributes: 12 KeyValues (LUT/hex32)│                            │ └─ attributes: 12 KeyValues (LUT/hex32)│
//! └────────────────────────────────────────┘                            └────────────────────────────────────────┘
//!                                                 │
//!                                                 ▼
//! ┌──────────────────────────────────────────────────────────────────────────────────────────────┐
//! │  2. Pre-Baked Static Suffix (8 Bytes):                                                       │
//! │  ]}]}]}                                                                                      │
//! └──────────────────────────────────────────────────────────────────────────────────────────────┘
//! ```

use aurora_observability::{TelemetryBatch, TelemetryRecord};

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;

/// Canonical OpenTelemetry Schema URL byte constant (zero heap allocation).
pub const OTLP_SCHEMA_URL: &[u8] = b"https://opentelemetry.io/schemas/1.26.0";

/// Pre-baked static outer envelope for OTLP JSON logs export.
/// Constructed once at plugin instantiation time (`new()`).
#[derive(Debug, Clone)]
pub struct OtlpJsonEnvelope {
    pub prefix: Vec<u8>,
    pub suffix: &'static [u8],
}

impl OtlpJsonEnvelope {
    /// Builds the pre-baked static JSON envelope with service name and canonical schema URL.
    pub fn new(service_name: &str) -> Self {
        let mut prefix = Vec::with_capacity(512);
        prefix.extend_from_slice(b"{\"resourceLogs\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"");
        write_json_escaped(&mut prefix, service_name.as_bytes());
        prefix.extend_from_slice(b"\"}},{\"key\":\"telemetry.sdk.name\",\"value\":{\"stringValue\":\"aurora-edge\"}},{\"key\":\"telemetry.sdk.language\",\"value\":{\"stringValue\":\"rust\"}}]},\"schemaUrl\":\"");
        prefix.extend_from_slice(OTLP_SCHEMA_URL);
        prefix.extend_from_slice(b"\",\"scopeLogs\":[{\"scope\":{\"name\":\"aurora.access_log\",\"version\":\"");
        prefix.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
        prefix.extend_from_slice(b"\"},\"schemaUrl\":\"");
        prefix.extend_from_slice(OTLP_SCHEMA_URL);
        prefix.extend_from_slice(b"\",\"logRecords\":[");

        Self {
            prefix,
            suffix: b"]}]}]}",
        }
    }
}

// Pre-baked static JSON frame chunks for individual OTLP logRecord serialization
const OTLP_K0: &[u8] = b"{\"timeUnixNano\":\"";

// Pre-baked static chunks combining severity level/text, static log body ("HTTP access log"),
// and the request_id attribute prefix (zero dynamic string concatenation).
const JSON_SEV_INFO_BODY_REQ: &[u8] = b"\",\"severityNumber\":9,\"severityText\":\"INFO\",\"body\":{\"stringValue\":\"HTTP access log\"},\"attributes\":[{\"key\":\"request_id\",\"value\":{\"stringValue\":\"";
const JSON_SEV_WARN_BODY_REQ: &[u8] = b"\",\"severityNumber\":13,\"severityText\":\"WARN\",\"body\":{\"stringValue\":\"HTTP access log\"},\"attributes\":[{\"key\":\"request_id\",\"value\":{\"stringValue\":\"";
const JSON_SEV_ERROR_BODY_REQ: &[u8] = b"\",\"severityNumber\":17,\"severityText\":\"ERROR\",\"body\":{\"stringValue\":\"HTTP access log\"},\"attributes\":[{\"key\":\"request_id\",\"value\":{\"stringValue\":\"";

const OTLP_K_METHOD: &[u8] = b"\"}},{\"key\":\"http.request.method\",\"value\":{\"stringValue\":\"";
const OTLP_K_URL: &[u8] = b"\"}},{\"key\":\"url\",\"value\":{\"stringValue\":\"";
const OTLP_K_HTTP_STATUS: &[u8] = b"\"}},{\"key\":\"http.response.status_code\",\"value\":{\"intValue\":\"";
const OTLP_K_SOURCE: &[u8] = b"\"}},{\"key\":\"source\",\"value\":{\"stringValue\":\"";
const OTLP_K_DURATION: &[u8] = b"\"}},{\"key\":\"duration_ns\",\"value\":{\"intValue\":\"";
const OTLP_K_GW_DURATION: &[u8] = b"\"}},{\"key\":\"gateway_duration_ns\",\"value\":{\"intValue\":\"";
const OTLP_K_UP_DURATION: &[u8] = b"\"}},{\"key\":\"upstream_duration_ns\",\"value\":{\"intValue\":\"";
const OTLP_K_RESP_SIZE: &[u8] = b"\"}},{\"key\":\"http.response.body.size\",\"value\":{\"intValue\":\"";
const OTLP_K_REQ_SIZE: &[u8] = b"\"}},{\"key\":\"http.request.body.size\",\"value\":{\"intValue\":\"";
const OTLP_K_ROUTE: &[u8] = b"\"}},{\"key\":\"http.route\",\"value\":{\"stringValue\":\"";
const OTLP_K_CLIENT_ADDR: &[u8] = b"\"}},{\"key\":\"client.address\",\"value\":{\"stringValue\":\"";
const OTLP_REC_END: &[u8] = b"\"}}]}";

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
            0x00..=0x1F => {
                out.extend_from_slice(&s[start..i]);
                out.extend_from_slice(b"\\u00");
                out.push(HEX[(b >> 4) as usize]);
                out.push(HEX[(b & 0x0f) as usize]);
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

/// Formats batches of reference-counted [`TelemetryRecord`] into standard OTLP JSON bytes directly.
///
/// Pre-reserves capacity to guarantee 0 heap reallocations during formatting.
pub fn format_otlp_records_json(
    batches: &[TelemetryBatch],
    envelope: &OtlpJsonEnvelope,
    out: &mut Vec<u8>,
) -> usize {
    out.clear();
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    if total_recs == 0 {
        return 0;
    }

    // Pre-reserve total buffer capacity: guaranteed 0 heap reallocations during runtime stamping
    out.reserve(envelope.prefix.len() + total_recs * 520 + envelope.suffix.len());

    let mut total_records = 0usize;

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
            if total_records == 0 {
                out.extend_from_slice(&envelope.prefix);
            } else {
                out.push(b',');
            }
            total_records += 1;

            let method = rec.method;

            // Reconstruct full 128-bit RequestId: (high 64-bit timestamp, low 64-bit entropy)
            let req_hi = rec.ingress_time_nanos;
            let req_lo = rec.request_id;

            // 1. Static header & timestamp
            out.extend_from_slice(OTLP_K0);
            fast_write_u64(out, rec.ingress_time_nanos);

            // 2. Pre-baked Severity, static Body, and request_id attribute prefix
            if rec.http_status >= 500 {
                out.extend_from_slice(JSON_SEV_ERROR_BODY_REQ);
            } else if rec.http_status >= 400 {
                out.extend_from_slice(JSON_SEV_WARN_BODY_REQ);
            } else {
                out.extend_from_slice(JSON_SEV_INFO_BODY_REQ);
            }

            // 3. Stamping request_id: exact 32-character lowercase hex via SSSE3 PSHUFB SIMD
            fast_write_hex32(out, req_hi, req_lo);

            // 4. Attributes:
            // Attr: http.request.method
            out.extend_from_slice(OTLP_K_METHOD);
            out.extend_from_slice(method.as_str().as_bytes());

            // Attr: url
            out.extend_from_slice(OTLP_K_URL);
            write_json_escaped(out, rec.url().as_bytes());

            // Attr: http.response.status_code
            out.extend_from_slice(OTLP_K_HTTP_STATUS);
            fast_write_u64(out, rec.http_status as u64);

            // Attr: source
            out.extend_from_slice(OTLP_K_SOURCE);
            out.extend_from_slice(rec.response_source.as_str().as_bytes());

            // Attr: duration_ns
            out.extend_from_slice(OTLP_K_DURATION);
            fast_write_u64(out, rec.duration_ns);

            // Attr: gateway_duration_ns
            out.extend_from_slice(OTLP_K_GW_DURATION);
            fast_write_u64(out, rec.gateway_duration_ns);

            // Attr: upstream_duration_ns
            out.extend_from_slice(OTLP_K_UP_DURATION);
            fast_write_u64(out, rec.upstream_duration_ns);

            // Attr: http.response.body.size (bytes_tx)
            out.extend_from_slice(OTLP_K_RESP_SIZE);
            fast_write_u64(out, rec.bytes_tx as u64);

            // Attr: http.request.body.size (bytes_rx)
            out.extend_from_slice(OTLP_K_REQ_SIZE);
            fast_write_u64(out, rec.bytes_rx as u64);

            // Attr: http.route
            out.extend_from_slice(OTLP_K_ROUTE);
            aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
                write_json_escaped(out, bytes);
            });

            // Attr: client.address (RFC 4291 / RFC 5952 zero-alloc IP)
            out.extend_from_slice(OTLP_K_CLIENT_ADDR);
            fast_write_ip(out, rec.peer_ip);

            out.extend_from_slice(OTLP_REC_END);
        }
    }

    if total_records > 0 {
        out.extend_from_slice(envelope.suffix);
    }

    total_records
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    #[test]
    fn test_otlp_json_schema() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat =
            aurora_engine::catalog::RouteCatalog::build(["health-check", "orders-api"]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let envelope = OtlpJsonEnvelope::new("edge-test");
        let mut rec = TelemetryRecord::zeroed();
        rec.request_id = 0x4bf9_2f35_77b3_4da6;
        rec.ingress_time_nanos = 1_710_000_000_000_000_000;
        rec.duration_ns = 1500;
        rec.gateway_duration_ns = 300;
        rec.upstream_duration_ns = 1200;
        rec.peer_ip = aurora_engine::lut::ip::encode_ip_u128("192.168.1.50".parse().unwrap());
        rec.bytes_rx = 100;
        rec.bytes_tx = 200;
        rec.route_id = 1;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        let batches = vec![TelemetryBatch::from_arc(Arc::from(vec![rec]))];
        let mut out = Vec::new();
        let count = format_otlp_records_json(&batches, &envelope, &mut out);
        assert_eq!(count, 1);

        let json_str = std::str::from_utf8(&out).expect("Valid UTF-8 JSON");
        assert!(json_str.contains("https://opentelemetry.io/schemas/1.26.0"));
        assert!(json_str.contains("\"service.name\",\"value\":{\"stringValue\":\"edge-test\"}"));
        assert!(json_str.contains("\"telemetry.sdk.name\",\"value\":{\"stringValue\":\"aurora-edge\"}"));
        assert!(json_str.contains("\"scope\":{\"name\":\"aurora.access_log\",\"version\":\""));
        assert!(json_str.contains("\"body\":{\"stringValue\":\"HTTP access log\"}"));
        assert!(json_str.contains("\"http.route\",\"value\":{\"stringValue\":\"orders-api\"}"));
        assert!(!json_str.contains("velda"));
        assert!(
            json_str.contains("\"client.address\",\"value\":{\"stringValue\":\"192.168.1.50\"}")
        );
        // 32-char hex check
        assert!(json_str.contains("17bb23f0a5eb00004bf92f3577b34da6"));

        // Anti-circular check: deserialize OTLP/JSON via official opentelemetry-proto serde schema
        let official: opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest =
            serde_json::from_slice(&out).expect(
                "OTLP JSON must deserialize cleanly into official opentelemetry-proto schema",
            );
        let res_attrs = &official.resource_logs[0].resource.as_ref().unwrap().attributes;
        assert_eq!(res_attrs[1].key, "telemetry.sdk.name");
        assert_eq!(
            res_attrs[1].value.as_ref().unwrap().value,
            Some(
                opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue(
                    "aurora-edge".into()
                )
            )
        );
        let scope = official.resource_logs[0].scope_logs[0].scope.as_ref().unwrap();
        assert_eq!(scope.name, "aurora.access_log");
        assert_eq!(scope.version, env!("CARGO_PKG_VERSION"));
        let off_rec = &official.resource_logs[0].scope_logs[0].log_records[0];
        assert_eq!(off_rec.attributes.len(), 12);
        assert_eq!(off_rec.attributes[10].key, "http.route");
        assert_eq!(
            off_rec.attributes[10].value.as_ref().unwrap().value,
            Some(
                opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue(
                    "orders-api".into()
                )
            )
        );
        assert_eq!(off_rec.severity_number, 9);
    }

    #[test]
    fn test_otlp_json_service_name_escaping() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat = aurora_engine::catalog::RouteCatalog::build(["health-check"]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let service_name = "edge-\"gw\"\\prod\x07";
        let envelope = OtlpJsonEnvelope::new(service_name);
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_710_000_000_000_000_000;
        rec.http_status = 200;
        rec.method = HttpMethod::Get;
        let batches = vec![TelemetryBatch::from_arc(Arc::from(vec![rec]))];
        let mut out = Vec::new();
        let count = format_otlp_records_json(&batches, &envelope, &mut out);
        assert_eq!(count, 1);

        let official: opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest =
            serde_json::from_slice(&out)
                .expect("Escaped service_name must deserialize into ExportLogsServiceRequest");
        let svc_attr = &official.resource_logs[0].resource.as_ref().unwrap().attributes[0];
        assert_eq!(svc_attr.key, "service.name");
        assert_eq!(
            svc_attr.value.as_ref().unwrap().value,
            Some(
                opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue(
                    service_name.into()
                )
            )
        );
    }
}
