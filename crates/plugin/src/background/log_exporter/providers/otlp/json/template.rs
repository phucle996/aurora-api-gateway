use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;
use aurora_observability::TelemetryBatch;

use crate::background::wire::{prefetch_telemetry_record, write_json_escaped};

use super::super::OTLP_SCHEMA_URL;

pub(in crate::background::log_exporter::providers::otlp) struct OtlpJsonEnvelope {
    prefix: Vec<u8>,
}

impl OtlpJsonEnvelope {
    pub(in crate::background::log_exporter::providers::otlp) fn new(service_name: &str) -> Self {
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

        Self { prefix }
    }
}

const OTLP_JSON_SUFFIX: &[u8] = b"]}]}]}";

const OTLP_K0: &[u8] = b"{\"timeUnixNano\":\"";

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

pub(in crate::background::log_exporter::providers::otlp) fn format_otlp_records_json(
    batches: &[TelemetryBatch],
    envelope: &OtlpJsonEnvelope,
    out: &mut Vec<u8>,
) -> usize {
    out.clear();
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    if total_recs == 0 {
        return 0;
    }

    out.reserve(envelope.prefix.len() + total_recs * 520 + OTLP_JSON_SUFFIX.len());
    out.extend_from_slice(&envelope.prefix);

    let mut total_records = 0usize;

    for batch in batches {
        let recs = batch.as_ref();
        for (idx, rec) in recs.iter().enumerate() {
            prefetch_telemetry_record(recs, idx + 4);
            if total_records > 0 {
                out.push(b',');
            }
            total_records += 1;

            out.extend_from_slice(OTLP_K0);
            fast_write_u64(out, rec.ingress_time_nanos);

            if rec.http_status >= 500 {
                out.extend_from_slice(JSON_SEV_ERROR_BODY_REQ);
            } else if rec.http_status >= 400 {
                out.extend_from_slice(JSON_SEV_WARN_BODY_REQ);
            } else {
                out.extend_from_slice(JSON_SEV_INFO_BODY_REQ);
            }

            fast_write_hex32(out, rec.ingress_time_nanos, rec.request_id);

            out.extend_from_slice(OTLP_K_METHOD);
            out.extend_from_slice(rec.method.as_str().as_bytes());

            out.extend_from_slice(OTLP_K_URL);
            write_json_escaped(out, rec.url().as_bytes());

            out.extend_from_slice(OTLP_K_HTTP_STATUS);
            fast_write_u64(out, rec.http_status as u64);

            out.extend_from_slice(OTLP_K_SOURCE);
            out.extend_from_slice(rec.response_source.as_str().as_bytes());

            out.extend_from_slice(OTLP_K_DURATION);
            fast_write_u64(out, rec.duration_ns);

            out.extend_from_slice(OTLP_K_GW_DURATION);
            fast_write_u64(out, rec.gateway_duration_ns);

            out.extend_from_slice(OTLP_K_UP_DURATION);
            fast_write_u64(out, rec.upstream_duration_ns);

            out.extend_from_slice(OTLP_K_RESP_SIZE);
            fast_write_u64(out, rec.bytes_tx as u64);

            out.extend_from_slice(OTLP_K_REQ_SIZE);
            fast_write_u64(out, rec.bytes_rx as u64);

            out.extend_from_slice(OTLP_K_ROUTE);
            aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
                write_json_escaped(out, bytes);
            });

            out.extend_from_slice(OTLP_K_CLIENT_ADDR);
            fast_write_ip(out, rec.peer_ip);

            out.extend_from_slice(OTLP_REC_END);
        }
    }

    out.extend_from_slice(OTLP_JSON_SUFFIX);
    total_records
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};

    #[test]
    fn format_json() {
        let _lock = crate::background::TEST_ROUTE_CATALOG_MUTEX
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
        assert!(json_str.contains("17bb23f0a5eb00004bf92f3577b34da6"));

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
}
