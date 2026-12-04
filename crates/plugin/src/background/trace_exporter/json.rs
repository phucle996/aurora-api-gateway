use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::format_hex32_bytes;
use aurora_observability::TelemetryRecord;

use crate::background::wire::{prefetch_telemetry_record, write_json_escaped};

pub(super) struct OtlpTraceJsonEnvelope {
    header: Vec<u8>,
}

impl OtlpTraceJsonEnvelope {
    pub(super) fn new(service_name: &str) -> Self {
        let mut header = Vec::with_capacity(280 + service_name.len());
        header.extend_from_slice(
            b"{\"resourceSpans\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"",
        );
        write_json_escaped(&mut header, service_name.as_bytes());
        header.extend_from_slice(
            b"\"}},{\"key\":\"telemetry.sdk.name\",\"value\":{\"stringValue\":\"aurora-edge\"}},{\"key\":\"telemetry.sdk.language\",\"value\":{\"stringValue\":\"rust\"}}]},\"scopeSpans\":[{\"scope\":{\"name\":\"aurora-edge\",\"version\":\"",
        );
        header.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
        header.extend_from_slice(b"\"},\"spans\":[");

        Self { header }
    }

    pub(super) fn format_spans(&self, slices: &[&[TelemetryRecord]], buf: &mut Vec<u8>) -> usize {
        buf.clear();
        let total_spans: usize = slices.iter().map(|s| s.len()).sum();
        if total_spans == 0 {
            return 0;
        }

        buf.reserve(self.header.len() + total_spans * 420 + 6);
        buf.extend_from_slice(&self.header);

        let mut first = true;
        for recs in slices {
            for (idx, record) in recs.iter().enumerate() {
                prefetch_telemetry_record(recs, idx);
                if !first {
                    buf.push(b',');
                }
                first = false;
                encode_span_json(record, buf);
            }
        }

        buf.extend_from_slice(b"]}]}]}");
        total_spans
    }
}

fn encode_span_json(record: &TelemetryRecord, buf: &mut Vec<u8>) {
    let hex32 = format_hex32_bytes(record.ingress_time_nanos, record.request_id);
    let method = record.method.as_bytes();
    let end_time_unix_nano = record.ingress_time_nanos.saturating_add(record.duration_ns);

    buf.extend_from_slice(b"{\"traceId\":\"");
    buf.extend_from_slice(&hex32);
    buf.extend_from_slice(b"\",\"spanId\":\"");
    buf.extend_from_slice(&hex32[16..]);
    buf.extend_from_slice(b"\",\"name\":\"");
    buf.extend_from_slice(method);
    buf.push(b' ');

    aurora_engine::catalog::with_route_bytes(record.route_id, |route_bytes| {
        let route = if std::str::from_utf8(route_bytes).is_ok() {
            route_bytes
        } else {
            b"unmatched"
        };
        write_json_escaped(buf, route);

        buf.extend_from_slice(b"\",\"kind\":2,\"startTimeUnixNano\":\"");
        fast_write_u64(buf, record.ingress_time_nanos);
        buf.extend_from_slice(b"\",\"endTimeUnixNano\":\"");
        fast_write_u64(buf, end_time_unix_nano);
        buf.extend_from_slice(b"\",\"status\":{\"code\":");
        buf.push(if record.http_status >= 500 { b'2' } else { b'0' });
        buf.extend_from_slice(
            b"},\"attributes\":[{\"key\":\"http.response.status_code\",\"value\":{\"intValue\":\"",
        );
        fast_write_u64(buf, record.http_status as u64);
        buf.extend_from_slice(
            b"\"}},{\"key\":\"aurora.response.source\",\"value\":{\"stringValue\":\"",
        );
        buf.extend_from_slice(record.response_source.as_str().as_bytes());
        buf.extend_from_slice(
            b"\"}},{\"key\":\"http.request.method\",\"value\":{\"stringValue\":\"",
        );
        buf.extend_from_slice(method);
        buf.extend_from_slice(b"\"}},{\"key\":\"http.route\",\"value\":{\"stringValue\":\"");
        write_json_escaped(buf, route);
        buf.extend_from_slice(b"\"}}");
    });

    if record.peer_ip != 0 {
        buf.extend_from_slice(b",{\"key\":\"client.address\",\"value\":{\"stringValue\":\"");
        fast_write_ip(buf, record.peer_ip);
        buf.extend_from_slice(b"\"}}");
    }

    buf.extend_from_slice(b"]}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::ResponseSource;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value as AnyVal;

    #[test]
    fn json_encode() {
        let _lock = crate::background::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat =
            aurora_engine::catalog::RouteCatalog::build(["/api/\"orders\"\\v1", "/api/not-found"]);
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
        ok_rec.peer_ip =
            aurora_engine::lut::ip::encode_ipv4_u128(u32::from_be_bytes([192, 168, 1, 10]));

        let mut err_rec = TelemetryRecord::zeroed();
        err_rec.ingress_time_nanos = 0x0102_0304_0506_070a;
        err_rec.duration_ns = 5_000_000;
        err_rec.request_id = 0x191a_1b1c_1d1e_1f20;
        err_rec.http_status = 500;
        err_rec.response_source = ResponseSource::Gateway;
        err_rec.route_id = aurora_engine::UNMATCHED_ROUTE_ID;
        err_rec.method = aurora_engine::HttpMethod::Post;

        let recs = [ok_rec, err_rec];
        let mut buf = Vec::new();
        let total = envelope.format_spans(&[&recs], &mut buf);
        assert_eq!(total, 2);

        let text = std::str::from_utf8(&buf).unwrap();

        let official: ExportTraceServiceRequest = serde_json::from_str(text).unwrap();
        let res_spans = &official.resource_spans[0];
        let res_attrs = &res_spans.resource.as_ref().unwrap().attributes;
        assert_eq!(
            res_attrs[0].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue(service_name.to_string()))
        );

        let spans = &res_spans.scope_spans[0].spans;
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].name, "GET /api/\"orders\"\\v1");
        assert_eq!(spans[0].attributes.len(), 5);
        assert_eq!(
            spans[0].attributes[4].value.as_ref().unwrap().value,
            Some(AnyVal::StringValue("192.168.1.10".to_string()))
        );
        assert_eq!(spans[1].name, "POST unmatched");
        assert_eq!(spans[1].status.as_ref().unwrap().code, 2);
        assert_eq!(spans[1].attributes.len(), 4);
    }
}
