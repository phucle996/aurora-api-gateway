//! JSON Formatting Template for Unified Trace Span Batches (`otlp_trace_exporter::json::template`).
//!
//! ```text
//!   OtlpTraceJsonEnvelope::new(service_name)
//!     '-> pre-baked Resource (service.name, telemetry.sdk.*) + Scope ("aurora-edge")
//!
//!   format_spans_json(&batches, &mut buf)
//!     '-> TelemetryRecord --> ProtoJSON Span (quoted 64-bit timestamps/intValue, OTel HTTP attr)
//! ```

use aurora_observability::{TelemetryBatch, TelemetryRecord};

#[inline]
fn push_json_escaped(buf: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let escaped = match b {
            b'"' | b'\\' => {
                buf.push_str(&s[start..i]);
                buf.push('\\');
                buf.push(b as char);
                true
            }
            0x00..=0x1F => {
                buf.push_str(&s[start..i]);
                buf.push_str("\\u00");
                buf.push(HEX[(b >> 4) as usize] as char);
                buf.push(HEX[(b & 0x0f) as usize] as char);
                true
            }
            _ => false,
        };
        if escaped {
            start = i + 1;
        }
    }
    buf.push_str(&s[start..]);
}

pub struct OtlpTraceJsonEnvelope {
    header: String,
}

impl OtlpTraceJsonEnvelope {
    pub fn new(service_name: impl Into<String>) -> Self {
        let service_name = service_name.into();
        let mut header = String::with_capacity(280 + service_name.len());
        header.push_str("{\"resourceSpans\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"");
        push_json_escaped(&mut header, &service_name);
        header.push_str("\"}},{\"key\":\"telemetry.sdk.name\",\"value\":{\"stringValue\":\"aurora-edge\"}},{\"key\":\"telemetry.sdk.language\",\"value\":{\"stringValue\":\"rust\"}}]},\"scopeSpans\":[{\"scope\":{\"name\":\"aurora-edge\",\"version\":\"");
        header.push_str(env!("CARGO_PKG_VERSION"));
        header.push_str("\"},\"spans\":[");

        Self { header }
    }

    /// Formats batches of unified [`TelemetryRecord`] into an OTLP-compliant JSON string.
    pub fn format_spans_json(&self, batches: &[TelemetryBatch], buf: &mut String) -> usize {
        buf.clear();
        let mut total_spans = 0;
        for b in batches {
            total_spans += b.len();
        }

        if total_spans == 0 {
            return 0;
        }

        let mut itoa_buf = itoa::Buffer::new();

        buf.push_str(&self.header);

        let mut first = true;
        for batch in batches {
            for record in batch.iter() {
                if !first {
                    buf.push(',');
                }
                first = false;

                Self::format_single_span_json(record, buf, &mut itoa_buf);
            }
        }

        buf.push_str("]}]}]}");
        total_spans
    }

    fn format_single_span_json(
        record: &TelemetryRecord,
        buf: &mut String,
        itoa_buf: &mut itoa::Buffer,
    ) {
        const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";

        let trace_id = record.trace_id_bytes();
        let mut trace_hex = [0u8; 32];
        for (i, &b) in trace_id.iter().enumerate() {
            trace_hex[i * 2] = HEX_CHARS[(b >> 4) as usize];
            trace_hex[i * 2 + 1] = HEX_CHARS[(b & 0x0f) as usize];
        }
        let trace_str = unsafe { std::str::from_utf8_unchecked(&trace_hex) };

        let span_id = record.span_id_bytes();
        let mut span_hex = [0u8; 16];
        for (i, &b) in span_id.iter().enumerate() {
            span_hex[i * 2] = HEX_CHARS[(b >> 4) as usize];
            span_hex[i * 2 + 1] = HEX_CHARS[(b & 0x0f) as usize];
        }
        let span_str = unsafe { std::str::from_utf8_unchecked(&span_hex) };

        buf.push_str("{\"traceId\":\"");
        buf.push_str(trace_str);
        buf.push_str("\",\"spanId\":\"");
        buf.push_str(span_str);
        buf.push('"');

        buf.push_str(",\"name\":\"");
        buf.push_str(record.method.as_str());
        buf.push(' ');
        aurora_engine::catalog::with_route_bytes(record.route_id, |route_bytes| {
            if let Ok(p) = std::str::from_utf8(route_bytes) {
                push_json_escaped(buf, p);
            } else {
                buf.push_str("unmatched");
            }
        });
        let end_time_unix_nano = record.ingress_time_nanos.saturating_add(record.duration_ns);
        buf.push_str("\",\"kind\":2,\"startTimeUnixNano\":\"");
        buf.push_str(itoa_buf.format(record.ingress_time_nanos));
        buf.push_str("\",\"endTimeUnixNano\":\"");
        buf.push_str(itoa_buf.format(end_time_unix_nano));
        buf.push_str("\",\"status\":{\"code\":");
        buf.push_str(if record.http_status >= 500 { "2" } else { "0" });
        buf.push_str(
            "},\"attributes\":[{\"key\":\"http.response.status_code\",\"value\":{\"intValue\":\"",
        );
        buf.push_str(itoa_buf.format(record.http_status));
        buf.push_str("\"}},{\"key\":\"aurora.response.source\",\"value\":{\"stringValue\":\"");
        buf.push_str(record.response_source.as_str());
        buf.push_str("\"}},{\"key\":\"http.request.method\",\"value\":{\"stringValue\":\"");
        buf.push_str(record.method.as_str());
        buf.push_str("\"}},{\"key\":\"http.route\",\"value\":{\"stringValue\":\"");
        aurora_engine::catalog::with_route_bytes(record.route_id, |route_bytes| {
            if let Ok(p) = std::str::from_utf8(route_bytes) {
                push_json_escaped(buf, p);
            } else {
                buf.push_str("unmatched");
            }
        });
        buf.push_str("\"}}");

        if record.peer_ip != 0 {
            buf.push_str(",{\"key\":\"client.address\",\"value\":{\"stringValue\":\"");
            let (bytes, len) = aurora_engine::lut::ip::format_ip_bytes(record.peer_ip);
            buf.push_str(unsafe { std::str::from_utf8_unchecked(&bytes[..len]) });
            buf.push_str("\"}}");
        }

        buf.push_str("]}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::ResponseSource;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value as AnyVal;
    use std::sync::Arc;

    #[test]
    fn json_encode() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat = aurora_engine::catalog::RouteCatalog::build([
            "/api/\"orders\"\\v1",
            "/api/not-found",
        ]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let service_name = "order-\"gateway\"\\prod\x07";
        let envelope = OtlpTraceJsonEnvelope::new(service_name);

        let mut ok_rec = TelemetryRecord::zeroed();
        ok_rec.ingress_time_nanos = 0x0102_0304_0506_0708;
        ok_rec.duration_ns = 15_000_000;
        ok_rec.request_id = 0x090a_0b0c_0d0e_0f10;
        ok_rec.http_status = 200;
        ok_rec.response_source = ResponseSource::Upstream;
        ok_rec.route_id = 0;
        ok_rec.method = aurora_engine::HttpMethod::Get;
        ok_rec.peer_ip = aurora_engine::lut::ip::encode_ipv4_u128(u32::from_be_bytes([192, 168, 1, 10]));

        let mut not_found_rec = TelemetryRecord::zeroed();
        not_found_rec.ingress_time_nanos = 0x0102_0304_0506_0709;
        not_found_rec.duration_ns = 2_000_000;
        not_found_rec.request_id = 0x1112_1314_1516_1718;
        not_found_rec.http_status = 404;
        not_found_rec.response_source = ResponseSource::Gateway;
        not_found_rec.route_id = 1;
        not_found_rec.method = aurora_engine::HttpMethod::Delete;

        let mut err_rec = TelemetryRecord::zeroed();
        err_rec.ingress_time_nanos = 0x0102_0304_0506_070a;
        err_rec.duration_ns = 5_000_000;
        err_rec.request_id = 0x191a_1b1c_1d1e_1f20;
        err_rec.http_status = 500;
        err_rec.response_source = ResponseSource::Gateway;
        err_rec.route_id = aurora_engine::UNMATCHED_ROUTE_ID;
        err_rec.method = aurora_engine::HttpMethod::Post;

        let batch = TelemetryBatch::from_arc(Arc::from([ok_rec, not_found_rec, err_rec]));
        let mut json_buf = String::new();
        let total = envelope.format_spans_json(&[batch], &mut json_buf);

        assert_eq!(total, 3);
        assert!(!json_buf.contains("velda"));
        assert!(!json_buf.contains("http.target"));
        assert!(!json_buf.contains("http.method"));
        assert!(!json_buf.contains("net.peer.ip"));

        let parsed: serde_json::Value =
            serde_json::from_str(&json_buf).expect("Valid OTLP JSON output");
        let s0_raw = &parsed["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert!(s0_raw["startTimeUnixNano"].is_string());
        assert!(s0_raw["endTimeUnixNano"].is_string());
        assert!(s0_raw["attributes"][0]["value"]["intValue"].is_string());

        let official: ExportTraceServiceRequest = serde_json::from_str(&json_buf)
            .expect("OTLP JSON traces must deserialize into official opentelemetry-proto schema");
        let res_spans = &official.resource_spans[0];
        let res_attrs = &res_spans.resource.as_ref().unwrap().attributes;
        assert_eq!(res_attrs[0].key, "service.name");
        assert_eq!(
            res_attrs[0].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue(service_name.to_string()))
        );
        assert_eq!(res_attrs[1].key, "telemetry.sdk.name");
        assert_eq!(
            res_attrs[1].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("aurora-edge".to_string()))
        );
        assert_eq!(res_attrs[2].key, "telemetry.sdk.language");
        assert_eq!(
            res_attrs[2].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("rust".to_string()))
        );

        let scope = res_spans.scope_spans[0].scope.as_ref().unwrap();
        assert_eq!(scope.name, "aurora-edge");
        assert_eq!(scope.version, env!("CARGO_PKG_VERSION"));

        let spans = &res_spans.scope_spans[0].spans;
        assert_eq!(spans.len(), 3);

        let s0 = &spans[0];
        assert_eq!(s0.name, "GET /api/\"orders\"\\v1");
        assert_eq!(s0.kind, 2);
        assert_eq!(s0.start_time_unix_nano, 0x0102_0304_0506_0708);
        assert_eq!(s0.end_time_unix_nano, 0x0102_0304_0506_0708 + 15_000_000);
        assert_eq!(s0.status.as_ref().unwrap().code, 0);
        assert_eq!(s0.attributes.len(), 5);
        assert_eq!(s0.attributes[0].key, "http.response.status_code");
        assert_eq!(s0.attributes[0].value.as_ref().unwrap().value, Some(AnyVal::IntValue(200)));
        assert_eq!(s0.attributes[1].key, "aurora.response.source");
        assert_eq!(
            s0.attributes[1].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("upstream".to_string()))
        );
        assert_eq!(s0.attributes[2].key, "http.request.method");
        assert_eq!(
            s0.attributes[2].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("GET".to_string()))
        );
        assert_eq!(s0.attributes[3].key, "http.route");
        assert_eq!(
            s0.attributes[3].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("/api/\"orders\"\\v1".to_string()))
        );
        assert_eq!(s0.attributes[4].key, "client.address");
        assert_eq!(
            s0.attributes[4].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("192.168.1.10".to_string()))
        );

        let s1 = &spans[1];
        assert_eq!(s1.status.as_ref().unwrap().code, 0);
        assert_eq!(s1.attributes.len(), 4);
        assert_eq!(s1.attributes[0].value.as_ref().unwrap().value, Some(AnyVal::IntValue(404)));

        let s2 = &spans[2];
        assert_eq!(s2.name, "POST unmatched");
        assert_eq!(s2.status.as_ref().unwrap().code, 2);
        assert_eq!(s2.attributes[0].value.as_ref().unwrap().value, Some(AnyVal::IntValue(500)));
        assert_eq!(
            s2.attributes[1].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("gateway".to_string()))
        );
        assert_eq!(
            s2.attributes[3].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("unmatched".to_string()))
        );
    }
}
