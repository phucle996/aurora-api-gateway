use aurora_observability::TelemetryRecord;

use crate::background::wire::{prefetch_telemetry_record, varint_len, write_varint};

#[inline(always)]
fn write_str_kv(buf: &mut Vec<u8>, field_tag: u8, key: &[u8], val: &[u8]) {
    let str_val_len = 1 + varint_len(val.len()) + val.len();
    let kv_len = 1 + varint_len(key.len()) + key.len() + 1 + varint_len(str_val_len) + str_val_len;

    buf.push(field_tag);
    write_varint(buf, kv_len);

    buf.push(0x0A);
    write_varint(buf, key.len());
    buf.extend_from_slice(key);

    buf.push(0x12);
    write_varint(buf, str_val_len);
    buf.push(0x0A);
    write_varint(buf, val.len());
    buf.extend_from_slice(val);
}

#[inline(always)]
fn write_int_attribute(buf: &mut Vec<u8>, key: &[u8], val: usize) {
    let int_val_len = 1 + varint_len(val);
    let kv_len = 1 + varint_len(key.len()) + key.len() + 1 + varint_len(int_val_len) + int_val_len;

    buf.push(0x4A);
    write_varint(buf, kv_len);

    buf.push(0x0A);
    write_varint(buf, key.len());
    buf.extend_from_slice(key);

    buf.push(0x12);
    write_varint(buf, int_val_len);
    buf.push(0x18);
    write_varint(buf, val);
}

pub(super) struct OtlpTraceProtoEnvelope {
    resource_wire: Vec<u8>,
    scope_wire: Vec<u8>,
    spans_wire: Vec<u8>,
    single_span: Vec<u8>,
}

impl OtlpTraceProtoEnvelope {
    pub(super) fn new(service_name: &str) -> Self {
        let mut resource_wire = Vec::new();
        write_str_kv(&mut resource_wire, 0x0A, b"service.name", service_name.as_bytes());
        write_str_kv(&mut resource_wire, 0x0A, b"telemetry.sdk.name", b"aurora-edge");
        write_str_kv(&mut resource_wire, 0x0A, b"telemetry.sdk.language", b"rust");

        let mut scope_wire = Vec::new();
        let scope_name = b"aurora-edge";
        scope_wire.push(0x0A);
        write_varint(&mut scope_wire, scope_name.len());
        scope_wire.extend_from_slice(scope_name);

        let version_bytes = env!("CARGO_PKG_VERSION").as_bytes();
        scope_wire.push(0x12);
        write_varint(&mut scope_wire, version_bytes.len());
        scope_wire.extend_from_slice(version_bytes);

        Self {
            resource_wire,
            scope_wire,
            spans_wire: Vec::with_capacity(16 * 1024),
            single_span: Vec::with_capacity(256),
        }
    }

    pub(super) fn format_spans(
        &mut self,
        slices: &[&[TelemetryRecord]],
        out_buf: &mut Vec<u8>,
    ) -> usize {
        let total_spans: usize = slices.iter().map(|s| s.len()).sum();
        if total_spans == 0 {
            out_buf.clear();
            return 0;
        }

        self.spans_wire.clear();
        for recs in slices {
            for (idx, record) in recs.iter().enumerate() {
                prefetch_telemetry_record(recs, idx);
                self.single_span.clear();
                encode_span_wire(record, &mut self.single_span);

                self.spans_wire.push(0x12);
                write_varint(&mut self.spans_wire, self.single_span.len());
                self.spans_wire.extend_from_slice(&self.single_span);
            }
        }

        let scope_part_len = 1 + varint_len(self.scope_wire.len()) + self.scope_wire.len();
        let scope_spans_len = scope_part_len + self.spans_wire.len();
        let res_part_len = 1 + varint_len(self.resource_wire.len()) + self.resource_wire.len();
        let scope_spans_part_len = 1 + varint_len(scope_spans_len) + scope_spans_len;
        let res_spans_len = res_part_len + scope_spans_part_len;
        let total_req_len = 1 + varint_len(res_spans_len) + res_spans_len;

        out_buf.clear();
        out_buf.reserve(total_req_len);

        out_buf.push(0x0A);
        write_varint(out_buf, res_spans_len);

        out_buf.push(0x0A);
        write_varint(out_buf, self.resource_wire.len());
        out_buf.extend_from_slice(&self.resource_wire);

        out_buf.push(0x12);
        write_varint(out_buf, scope_spans_len);

        out_buf.push(0x0A);
        write_varint(out_buf, self.scope_wire.len());
        out_buf.extend_from_slice(&self.scope_wire);

        out_buf.extend_from_slice(&self.spans_wire);
        total_spans
    }
}

#[inline]
fn encode_span_wire(record: &TelemetryRecord, buf: &mut Vec<u8>) {
    buf.push(0x0A);
    buf.push(16);
    buf.extend_from_slice(&record.trace_id_bytes());

    buf.push(0x12);
    buf.push(8);
    buf.extend_from_slice(&record.span_id_bytes());

    let method_bytes = record.method.as_bytes();
    let end_time_unix_nano = record.ingress_time_nanos.saturating_add(record.duration_ns);

    aurora_engine::catalog::with_route_bytes(record.route_id, |route_bytes| {
        let name_len = method_bytes.len() + 1 + route_bytes.len();
        buf.push(0x2A);
        write_varint(buf, name_len);
        buf.extend_from_slice(method_bytes);
        buf.push(b' ');
        buf.extend_from_slice(route_bytes);

        buf.push(0x30);
        write_varint(buf, 2);

        buf.push(0x39);
        buf.extend_from_slice(&record.ingress_time_nanos.to_le_bytes());

        buf.push(0x41);
        buf.extend_from_slice(&end_time_unix_nano.to_le_bytes());

        write_int_attribute(buf, b"http.response.status_code", record.http_status as usize);
        write_str_kv(
            buf,
            0x4A,
            b"aurora.response.source",
            record.response_source.as_str().as_bytes(),
        );
        write_str_kv(buf, 0x4A, b"http.request.method", method_bytes);
        write_str_kv(buf, 0x4A, b"http.route", route_bytes);
    });

    if record.peer_ip != 0 {
        let (ip_buf, ip_len) = aurora_engine::lut::ip::format_ip_bytes(record.peer_ip);
        write_str_kv(buf, 0x4A, b"client.address", &ip_buf[..ip_len]);
    }

    if record.http_status >= 500 {
        buf.extend_from_slice(&[0x7A, 0x02, 0x18, 0x02]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::ResponseSource;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value as AnyVal;

    #[test]
    fn wire_encode_decode() {
        let _lock = crate::background::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat = aurora_engine::catalog::RouteCatalog::build(["/api/health", "/api/orders"]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let mut envelope = OtlpTraceProtoEnvelope::new("order-gateway");

        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 0x1798_09b1_5174_0000;
        rec.duration_ns = 15_000_000;
        rec.request_id = 0x0a14_1e28_323c_4650;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.route_id = 0;
        rec.method = aurora_engine::HttpMethod::Get;
        rec.peer_ip = aurora_engine::lut::ip::encode_ipv4_u128(u32::from_be_bytes([10, 20, 30, 40]));

        let mut err_rec = TelemetryRecord::zeroed();
        err_rec.ingress_time_nanos = 0x1798_09b1_5174_0002;
        err_rec.duration_ns = 5_000_000;
        err_rec.request_id = 0x1a14_1e28_323c_4650;
        err_rec.http_status = 503;
        err_rec.response_source = ResponseSource::Gateway;
        err_rec.route_id = 1;
        err_rec.method = aurora_engine::HttpMethod::Post;

        let recs = [rec, err_rec];
        let mut out_buf = Vec::new();
        let total = envelope.format_spans(&[&recs], &mut out_buf);
        assert_eq!(total, 2);

        let official = <ExportTraceServiceRequest as prost_otlp::Message>::decode(&out_buf[..])
            .expect("decode ExportTraceServiceRequest");
        let spans = &official.resource_spans[0].scope_spans[0].spans;
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].trace_id, &rec.trace_id_bytes());
        assert_eq!(spans[0].span_id, &rec.span_id_bytes());
        assert_eq!(spans[0].name, "GET /api/health");
        assert_eq!(spans[0].attributes.len(), 5);
        assert_eq!(
            spans[0].attributes[4].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("10.20.30.40".to_string()))
        );
        assert_eq!(spans[1].name, "POST /api/orders");
        assert_eq!(spans[1].status.as_ref().unwrap().code, 2);
        assert_eq!(spans[1].attributes.len(), 4);
    }
}
