//! Direct Protobuf Wire Serializer (`otlp_trace_exporter::proto::template`).
//!
//! ```text
//!  TelemetryRecord (CL0) ──► encode_single_span_wire() ──► ExportTraceServiceRequest Wire Stream
//!                            ├── trace_id / span_id (derived from ingress_time_nanos | request_id)
//!                            ├── name ("<method> <route_bytes>") ◄── RouteCatalog &[u8]
//!                            ├── timestamps (fixed64)
//!                            └── attributes ◄───────────────────── http_status + ResponseSource
//! ```

use aurora_observability::{TelemetryBatch, TelemetryRecord};

/// Fast inline varint encoding for u64.
#[inline(always)]
pub fn write_varint(buf: &mut Vec<u8>, mut val: u64) {
    while val >= 0x80 {
        buf.push((val as u8 & 0x7F) | 0x80);
        val >>= 7;
    }
    buf.push(val as u8);
}

/// Computes length in bytes of a varint without writing it.
#[inline(always)]
pub const fn varint_len(mut val: u64) -> usize {
    let mut len = 1;
    while val >= 0x80 {
        len += 1;
        val >>= 7;
    }
    len
}

/// Serializes a `KeyValue { key, value: AnyValue::StringValue(val) }` with the given outer `field_tag`.
#[inline(always)]
fn write_str_kv(buf: &mut Vec<u8>, field_tag: u8, key: &[u8], val: &[u8]) {
    let str_val_len = 1 + varint_len(val.len() as u64) + val.len();
    let kv_len = 1
        + varint_len(key.len() as u64)
        + key.len()
        + 1
        + varint_len(str_val_len as u64)
        + str_val_len;

    buf.push(field_tag);
    write_varint(buf, kv_len as u64);

    buf.push(0x0A); // KeyValue.key tag 1
    write_varint(buf, key.len() as u64);
    buf.extend_from_slice(key);

    buf.push(0x12); // KeyValue.value tag 2
    write_varint(buf, str_val_len as u64);
    buf.push(0x0A); // AnyValue.string_value tag 1
    write_varint(buf, val.len() as u64);
    buf.extend_from_slice(val);
}

/// Serializes a `KeyValue { key, value: AnyValue::IntValue(val) }` as Span attribute tag 9.
#[inline(always)]
fn write_int_attribute(buf: &mut Vec<u8>, key: &[u8], val: i64) {
    let val_u64 = val as u64;
    let int_val_len = 1 + varint_len(val_u64);
    let kv_len = 1
        + varint_len(key.len() as u64)
        + key.len()
        + 1
        + varint_len(int_val_len as u64)
        + int_val_len;

    buf.push(0x4A); // Span.attributes tag 9
    write_varint(buf, kv_len as u64);

    buf.push(0x0A); // KeyValue.key tag 1
    write_varint(buf, key.len() as u64);
    buf.extend_from_slice(key);

    buf.push(0x12); // KeyValue.value tag 2
    write_varint(buf, int_val_len as u64);
    buf.push(0x18); // AnyValue.int_value tag 3
    write_varint(buf, val_u64);
}

pub struct OtlpTraceProtoEnvelope {
    resource_wire: Vec<u8>,
    scope_wire: Vec<u8>,
    spans_wire: Vec<u8>,
    single_span: Vec<u8>,
}

impl OtlpTraceProtoEnvelope {
    /// Pre-bakes static Resource (`service.name`, `telemetry.sdk.*`) and InstrumentationScope wire fragments.
    pub fn new(service_name: impl Into<String>) -> Self {
        let service_bytes = service_name.into().into_bytes();

        let mut resource_wire = Vec::new();
        write_str_kv(&mut resource_wire, 0x0A, b"service.name", &service_bytes);
        write_str_kv(
            &mut resource_wire,
            0x0A,
            b"telemetry.sdk.name",
            b"aurora-edge",
        );
        write_str_kv(
            &mut resource_wire,
            0x0A,
            b"telemetry.sdk.language",
            b"rust",
        );

        let mut scope_wire = Vec::new();
        let scope_name = b"aurora-edge";
        scope_wire.push(0x0A);
        write_varint(&mut scope_wire, scope_name.len() as u64);
        scope_wire.extend_from_slice(scope_name);

        let version_bytes = env!("CARGO_PKG_VERSION").as_bytes();
        scope_wire.push(0x12);
        write_varint(&mut scope_wire, version_bytes.len() as u64);
        scope_wire.extend_from_slice(version_bytes);

        Self {
            resource_wire,
            scope_wire,
            spans_wire: Vec::with_capacity(16 * 1024),
            single_span: Vec::with_capacity(256),
        }
    }

    /// Serializes batches of unified [`TelemetryRecord`] into an OTLP `ExportTraceServiceRequest`
    /// protobuf byte buffer, touching only Cache Line 0 trace fields.
    pub fn format_spans_wire(
        &mut self,
        batches: &[TelemetryBatch],
        out_buf: &mut Vec<u8>,
    ) -> usize {
        let mut total_spans = 0;
        for b in batches {
            total_spans += b.len();
        }

        if total_spans == 0 {
            out_buf.clear();
            return 0;
        }

        self.spans_wire.clear();
        for batch in batches {
            for record in batch.iter() {
                self.single_span.clear();
                Self::encode_single_span_wire(record, &mut self.single_span);

                // ScopeSpans.spans is tag 2 -> 0x12
                self.spans_wire.push(0x12);
                write_varint(&mut self.spans_wire, self.single_span.len() as u64);
                self.spans_wire.extend_from_slice(&self.single_span);
            }
        }

        let scope_part_len = 1 + varint_len(self.scope_wire.len() as u64) + self.scope_wire.len();
        let scope_spans_len = scope_part_len + self.spans_wire.len();

        let res_part_len =
            1 + varint_len(self.resource_wire.len() as u64) + self.resource_wire.len();
        let scope_spans_part_len = 1 + varint_len(scope_spans_len as u64) + scope_spans_len;
        let res_spans_len = res_part_len + scope_spans_part_len;

        let total_req_len = 1 + varint_len(res_spans_len as u64) + res_spans_len;

        out_buf.clear();
        out_buf.reserve(total_req_len);

        out_buf.push(0x0A); // ExportTraceServiceRequest.resource_spans tag 1
        write_varint(out_buf, res_spans_len as u64);

        out_buf.push(0x0A); // ResourceSpans.resource tag 1
        write_varint(out_buf, self.resource_wire.len() as u64);
        out_buf.extend_from_slice(&self.resource_wire);

        out_buf.push(0x12); // ResourceSpans.scope_spans tag 2
        write_varint(out_buf, scope_spans_len as u64);

        out_buf.push(0x0A); // ScopeSpans.scope tag 1
        write_varint(out_buf, self.scope_wire.len() as u64);
        out_buf.extend_from_slice(&self.scope_wire);

        out_buf.extend_from_slice(&self.spans_wire);

        total_spans
    }

    #[inline]
    fn encode_single_span_wire(record: &TelemetryRecord, buf: &mut Vec<u8>) {
        // Tag 1: trace_id (16B, derived locally from Edge-minted timestamp and entropy)
        buf.push(0x0A);
        buf.push(16);
        buf.extend_from_slice(&record.trace_id_bytes());

        // Tag 2: span_id (8B)
        buf.push(0x12);
        buf.push(8);
        buf.extend_from_slice(&record.span_id_bytes());

        // Tag 5: name = "<method> <route>"
        let method_bytes = record.method.as_bytes();
        aurora_engine::catalog::with_route_bytes(record.route_id, |route_bytes| {
            let name_len = method_bytes.len() + 1 + route_bytes.len();
            buf.push(0x2A);
            write_varint(buf, name_len as u64);
            buf.extend_from_slice(method_bytes);
            buf.push(b' ');
            buf.extend_from_slice(route_bytes);
        });

        // Tag 6: kind (2 = SPAN_KIND_SERVER)
        buf.push(0x30);
        write_varint(buf, 2);

        // Tag 7: start_time_unix_nano (fixed64)
        buf.push(0x39);
        buf.extend_from_slice(&record.ingress_time_nanos.to_le_bytes());

        // Tag 8: end_time_unix_nano (fixed64)
        let end_time_unix_nano = record.ingress_time_nanos.saturating_add(record.duration_ns);
        buf.push(0x41);
        buf.extend_from_slice(&end_time_unix_nano.to_le_bytes());

        // Tag 9: attributes
        write_int_attribute(
            buf,
            b"http.response.status_code",
            record.http_status as i64,
        );
        write_str_kv(
            buf,
            0x4A,
            b"aurora.response.source",
            record.response_source.as_str().as_bytes(),
        );
        write_str_kv(buf, 0x4A, b"http.request.method", method_bytes);

        aurora_engine::catalog::with_route_bytes(record.route_id, |route_bytes| {
            write_str_kv(buf, 0x4A, b"http.route", route_bytes);
        });

        if record.peer_ip != 0 {
            let (ip_buf, ip_len) = aurora_engine::lut::ip::format_ip_bytes(record.peer_ip);
            write_str_kv(buf, 0x4A, b"client.address", &ip_buf[..ip_len]);
        }

        // Tag 15: status (only emitted for ERROR = 2 when >= 500; omitted for UNSET = 0)
        if record.http_status >= 500 {
            buf.extend_from_slice(&[0x7A, 0x02, 0x18, 0x02]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::ResponseSource;
    use opentelemetry_proto::tonic::common::v1::any_value::Value as AnyVal;
    use std::sync::Arc;

    #[test]
    fn wire_encode_decode() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat = aurora_engine::catalog::RouteCatalog::build([
            "/api/health",
            "/api/missing",
            "/api/orders",
        ]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let mut envelope = OtlpTraceProtoEnvelope::new("order-gateway");
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 0x1798_09b1_5174_0000;
        rec.duration_ns = 15_000_000;
        rec.request_id = 0x0a14_1e28_323c_4650;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.route_id = 0; // "/api/health"
        rec.method = aurora_engine::HttpMethod::Get;
        rec.peer_ip = aurora_engine::lut::ip::encode_ipv4_u128(u32::from_be_bytes([10, 20, 30, 40]));

        let mut not_found_rec = TelemetryRecord::zeroed();
        not_found_rec.ingress_time_nanos = 0x1798_09b1_5174_0001;
        not_found_rec.duration_ns = 2_000_000;
        not_found_rec.request_id = 0x0b14_1e28_323c_4650;
        not_found_rec.http_status = 404;
        not_found_rec.response_source = ResponseSource::Gateway;
        not_found_rec.route_id = 1; // "/api/missing"
        not_found_rec.method = aurora_engine::HttpMethod::Delete;

        let mut err_rec = TelemetryRecord::zeroed();
        err_rec.ingress_time_nanos = 0x1798_09b1_5174_0002;
        err_rec.duration_ns = 5_000_000;
        err_rec.request_id = 0x1a14_1e28_323c_4650;
        err_rec.http_status = 503;
        err_rec.response_source = ResponseSource::Gateway;
        err_rec.route_id = 2; // "/api/orders"
        err_rec.method = aurora_engine::HttpMethod::Post;

        let expected_trace_id = rec.trace_id_bytes();
        let expected_span_id = rec.span_id_bytes();

        let batch = TelemetryBatch::from_arc(Arc::from([rec, not_found_rec, err_rec]));
        let mut out_buf = Vec::new();
        let total = envelope.format_spans_wire(&[batch], &mut out_buf);

        assert_eq!(total, 3);
        assert!(!out_buf.is_empty());
        assert!(!out_buf.windows(5).any(|w| w == b"velda"));

        let official = <opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest as prost_otlp::Message>::decode(&out_buf[..])
            .expect("Official opentelemetry-proto decode wire buffer");

        assert_eq!(official.resource_spans.len(), 1);
        let res_spans = &official.resource_spans[0];
        let resource = res_spans.resource.as_ref().unwrap();
        assert_eq!(resource.attributes.len(), 3);
        assert_eq!(resource.attributes[0].key, "service.name");
        assert_eq!(
            resource.attributes[0].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("order-gateway".to_string()))
        );
        assert_eq!(resource.attributes[1].key, "telemetry.sdk.name");
        assert_eq!(
            resource.attributes[1].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("aurora-edge".to_string()))
        );
        assert_eq!(resource.attributes[2].key, "telemetry.sdk.language");
        assert_eq!(
            resource.attributes[2].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("rust".to_string()))
        );

        let scope_spans = &res_spans.scope_spans[0];
        let scope = scope_spans.scope.as_ref().unwrap();
        assert_eq!(scope.name, "aurora-edge");
        assert_eq!(scope.version, env!("CARGO_PKG_VERSION"));

        let os = &scope_spans.spans[0];
        assert_eq!(os.trace_id, &expected_trace_id);
        assert_eq!(os.span_id, &expected_span_id);
        assert_eq!(os.name, "GET /api/health");
        assert_eq!(os.kind, 2);
        assert_eq!(os.start_time_unix_nano, 0x1798_09b1_5174_0000);
        assert_eq!(os.end_time_unix_nano, 0x1798_09b1_5174_0000 + 15_000_000);
        assert!(os.status.as_ref().is_none_or(|s| s.code == 0));

        let keys: Vec<&str> = os.attributes.iter().map(|kv| kv.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "http.response.status_code",
                "aurora.response.source",
                "http.request.method",
                "http.route",
                "client.address",
            ]
        );
        assert_eq!(os.attributes[0].value.as_ref().unwrap().value, Some(AnyVal::IntValue(200)));
        assert_eq!(
            os.attributes[1].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("upstream".to_string()))
        );
        assert_eq!(
            os.attributes[2].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("GET".to_string()))
        );
        assert_eq!(
            os.attributes[3].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("/api/health".to_string()))
        );
        assert_eq!(
            os.attributes[4].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("10.20.30.40".to_string()))
        );

        let os_404 = &scope_spans.spans[1];
        assert!(os_404.status.as_ref().is_none_or(|s| s.code == 0));
        let keys_404: Vec<&str> = os_404.attributes.iter().map(|kv| kv.key.as_str()).collect();
        assert_eq!(
            keys_404,
            vec![
                "http.response.status_code",
                "aurora.response.source",
                "http.request.method",
                "http.route",
            ]
        );

        let os_err = &scope_spans.spans[2];
        assert_eq!(os_err.status.as_ref().unwrap().code, 2);
    }
}
