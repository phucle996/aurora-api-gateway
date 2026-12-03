use std::collections::HashMap;

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;
use aurora_observability::TelemetryBatch;

use crate::background::wire::{prefetch_telemetry_record, write_json_escaped};

#[inline]
fn write_logfmt_in_json_escaped(out: &mut Vec<u8>, s: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut start = 0;
    for (i, &b) in s.iter().enumerate() {
        let rep: Option<&[u8]> = match b {
            b'"' => Some(b"\\\\\\\""),
            b'\\' => Some(b"\\\\\\\\"),
            b'\n' => Some(b"\\\\n"),
            b'\r' => Some(b"\\\\r"),
            b'\t' => Some(b"\\\\t"),
            0x00..=0x1F => {
                out.extend_from_slice(&s[start..i]);
                // QUIRK: Double-escaped backslash so JSON decodes to literal \u00XX, matching protobuf logfmt.
                out.extend_from_slice(b"\\\\u00");
                out.push(HEX[(b >> 4) as usize]);
                out.push(HEX[(b & 0x0f) as usize]);
                start = i + 1;
                None
            }
            _ => None,
        };
        if let Some(esc) = rep {
            out.extend_from_slice(&s[start..i]);
            out.extend_from_slice(esc);
            start = i + 1;
        }
    }
    out.extend_from_slice(&s[start..]);
}

pub(in crate::background::log_exporter) struct LokiJsonFormatter {
    http_prefix: Box<[u8]>,
}

impl LokiJsonFormatter {
    pub(in crate::background::log_exporter) fn new(
        service_name: &str,
        static_labels: &HashMap<String, String>,
    ) -> Self {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(b"{\"streams\":[{\"stream\":{\"service\":\"");
        write_json_escaped(&mut buf, service_name.as_bytes());
        buf.extend_from_slice(b"\",\"protocol\":\"http\"");
        for (k, v) in static_labels {
            buf.extend_from_slice(b",\"");
            write_json_escaped(&mut buf, k.as_bytes());
            buf.extend_from_slice(b"\":\"");
            write_json_escaped(&mut buf, v.as_bytes());
            buf.push(b'"');
        }
        buf.extend_from_slice(b"},\"values\":[");

        Self {
            http_prefix: buf.into_boxed_slice(),
        }
    }

    pub(in crate::background::log_exporter) fn format_batches(
        &mut self,
        batches: &[TelemetryBatch],
        out: &mut Vec<u8>,
    ) -> usize {
        out.clear();
        let total_recs: usize = batches.iter().map(|b| b.len()).sum();
        if total_recs == 0 {
            return 0;
        }

        out.reserve(self.http_prefix.len() + total_recs * 280 + 4);
        out.extend_from_slice(&self.http_prefix);

        let mut emitted = 0usize;
        for batch in batches {
            let recs = batch.as_ref();
            for (idx, rec) in recs.iter().enumerate() {
                prefetch_telemetry_record(recs, idx);
                if emitted > 0 {
                    out.push(b',');
                }
                emitted += 1;
                out.extend_from_slice(b"[\"");
                fast_write_u64(out, rec.ingress_time_nanos);
                out.extend_from_slice(b"\",\"");
                let level: &[u8] = if rec.http_status >= 500 {
                    b"level=error "
                } else if rec.http_status >= 400 {
                    b"level=warn "
                } else {
                    b"level=info "
                };
                out.extend_from_slice(level);
                out.extend_from_slice(b"request_id=");
                fast_write_hex32(out, rec.ingress_time_nanos, rec.request_id);
                out.extend_from_slice(b" method=");
                out.extend_from_slice(rec.method.as_str().as_bytes());
                out.extend_from_slice(b" url=\\\"");
                write_logfmt_in_json_escaped(out, rec.url().as_bytes());
                out.extend_from_slice(b"\\\" route=");
                aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
                    write_json_escaped(out, bytes);
                });
                out.extend_from_slice(b" http_status=");
                fast_write_u64(out, rec.http_status as u64);
                out.extend_from_slice(b" source=");
                out.extend_from_slice(rec.response_source.as_str().as_bytes());
                out.extend_from_slice(b" duration_ns=");
                fast_write_u64(out, rec.duration_ns);
                out.extend_from_slice(b" gateway_duration_ns=");
                fast_write_u64(out, rec.gateway_duration_ns);
                out.extend_from_slice(b" upstream_duration_ns=");
                fast_write_u64(out, rec.upstream_duration_ns);
                out.extend_from_slice(b" bytes_rx=");
                fast_write_u64(out, rec.bytes_rx as u64);
                out.extend_from_slice(b" bytes_tx=");
                fast_write_u64(out, rec.bytes_tx as u64);
                out.extend_from_slice(b" client=");
                fast_write_ip(out, rec.peer_ip);
                out.extend_from_slice(b"\"]");
            }
        }

        out.extend_from_slice(b"]}]}");
        emitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};

    #[test]
    fn format_json() {
        let mut labels = HashMap::new();
        labels.insert("env".to_string(), "prod".to_string());
        let mut formatter = LokiJsonFormatter::new("test-service", &labels);

        let mut http_rec = TelemetryRecord::zeroed();
        http_rec.request_id = 0xaaaa_bbbb_cccc_dddd;
        http_rec.ingress_time_nanos = 1_710_000_001_123_456_789;
        http_rec.duration_ns = 320;
        http_rec.gateway_duration_ns = 70;
        http_rec.upstream_duration_ns = 250;
        http_rec.peer_ip = aurora_engine::lut::ip::encode_ip_u128("192.168.1.10".parse().unwrap());
        http_rec.bytes_rx = 128;
        http_rec.bytes_tx = 512;
        http_rec.route_id = 1;
        http_rec.http_status = 200;
        http_rec.response_source = ResponseSource::Upstream;
        http_rec.method = HttpMethod::Get;

        let mut gw_rec = TelemetryRecord::zeroed();
        gw_rec.request_id = 0x1111_2222_3333_4444;
        gw_rec.ingress_time_nanos = 1_710_000_002_987_654_321;
        gw_rec.duration_ns = 890;
        gw_rec.gateway_duration_ns = 890;
        gw_rec.upstream_duration_ns = 0;
        gw_rec.peer_ip = aurora_engine::lut::ip::encode_ip_u128("::1".parse().unwrap());
        gw_rec.bytes_rx = 64;
        gw_rec.bytes_tx = 256;
        gw_rec.route_id = 2;
        gw_rec.http_status = 429;
        gw_rec.response_source = ResponseSource::Gateway;
        gw_rec.method = HttpMethod::Post;

        let batches = vec![TelemetryBatch::from_arc(std::sync::Arc::from(vec![
            http_rec, gw_rec,
        ]))];
        let mut out = Vec::new();
        let count = formatter.format_batches(&batches, &mut out);
        assert_eq!(count, 2);

        let json_str = std::str::from_utf8(&out).expect("Valid JSON");
        let parsed: serde_json::Value = serde_json::from_str(json_str).expect("Valid Loki JSON");
        assert_eq!(parsed["streams"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["streams"][0]["values"].as_array().unwrap().len(), 2);
        assert!(json_str.contains("\"service\":\"test-service\""));
        assert!(json_str.contains("\"protocol\":\"http\""));
        assert!(json_str.contains("\"env\":\"prod\""));
        assert!(json_str.contains("http_status=200 source=upstream"));
        assert!(json_str.contains("http_status=429 source=gateway"));

        assert!(
            json_str.contains(
                "[\"1710000001123456789\",\"level=info request_id=17bb23f0e8e19715aaaabbbbccccdddd"
            )
        );
        assert!(
            json_str.contains(
                "[\"1710000002987654321\",\"level=warn request_id=17bb23f157fefcb11111222233334444"
            )
        );

        let line0 = parsed["streams"][0]["values"][0][1].as_str().unwrap();
        let line1 = parsed["streams"][0]["values"][1][1].as_str().unwrap();
        assert!(line0.starts_with("level=info request_id="));
        assert!(line0.contains(" url=\"-\" "));
        assert!(line1.starts_with("level=warn request_id="));
        assert!(line1.contains(" url=\"-\" "));

        assert!(json_str.contains("client=::1"));
        assert!(json_str.contains("client=192.168.1.10"));
    }
}
