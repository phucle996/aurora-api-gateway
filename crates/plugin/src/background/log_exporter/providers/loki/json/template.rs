//! Grafana Loki JSON Single-Stream Formatter (`loki_log_shipper::json::template`).
//!
//! ```text
//!   [Initialization: LokiStreamTemplate::new(service_name, static_labels)]
//!     '-- {"streams":[{"stream":{"service":"...","protocol":"http",...},"values":[ ... ]}]}
//!         (service_name and static_labels JSON-escaped once at startup)
//!
//!   [Runtime: format_batches(batches, out)]
//!     |-- Prefetch 256B TelemetryRecord (CL0 + CL1..3)
//!     '-- Format "level=... request_id=... url=\"...\" ..." -> single http_values scratch buffer (0 heap allocs)
//! ```

use std::cell::RefCell;
use std::collections::HashMap;

use aurora_observability::{TelemetryBatch, TelemetryRecord};

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;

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
                // Double-escaped backslash so JSON decodes to literal `\u00XX`, matching protobuf logfmt.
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

/// Pre-baked static stream header for Grafana Loki Push API HTTP gateway stream.
#[derive(Debug, Clone)]
pub struct LokiStreamTemplate {
    pub http_prefix: Vec<u8>,
}

impl LokiStreamTemplate {
    /// Builds the static stream header prefix for the HTTP gateway stream.
    pub fn new(service_name: &str, static_labels: &HashMap<String, String>) -> Self {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(b"{\"stream\":{\"service\":\"");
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

        Self { http_prefix: buf }
    }
}

/// Persistent zero-allocation JSON formatter for Grafana Loki `/loki/api/v1/push`.
pub struct LokiJsonFormatter {
    pub template: LokiStreamTemplate,
    pub http_values: Vec<u8>,
}

impl LokiJsonFormatter {
    /// Instantiates a new formatter with a pre-sized persistent scratch buffer.
    pub fn new(service_name: &str, static_labels: &HashMap<String, String>) -> Self {
        Self {
            template: LokiStreamTemplate::new(service_name, static_labels),
            http_values: Vec::with_capacity(16 * 1024),
        }
    }

    /// Wraps an existing [`LokiStreamTemplate`] with a dedicated scratch buffer.
    pub fn with_template(template: LokiStreamTemplate) -> Self {
        Self {
            template,
            http_values: Vec::with_capacity(16 * 1024),
        }
    }

    /// Serializes batches of reference-counted [`TelemetryRecord`] into a single-stream
    /// Grafana Loki JSON push payload, reusing the persistent internal scratch buffer.
    pub fn format_batches(&mut self, batches: &[TelemetryBatch], out: &mut Vec<u8>) -> usize {
        out.clear();
        self.http_values.clear();

        let total_records = format_records_into_values(batches, &mut self.http_values);
        if total_records == 0 {
            return 0;
        }

        out.extend_from_slice(b"{\"streams\":[");
        out.extend_from_slice(&self.template.http_prefix);
        out.extend_from_slice(&self.http_values);
        out.extend_from_slice(b"]}]}");
        total_records
    }
}

thread_local! {
    static THREAD_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(16 * 1024));
}

#[inline]
fn format_records_into_values(batches: &[TelemetryBatch], dst: &mut Vec<u8>) -> usize {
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
            total_records += 1;
            if !dst.is_empty() {
                dst.push(b',');
            }
            dst.extend_from_slice(b"[\"");
            fast_write_u64(dst, rec.ingress_time_nanos);
            dst.extend_from_slice(b"\",\"");
            let level: &[u8] = if rec.http_status >= 500 {
                b"level=error "
            } else if rec.http_status >= 400 {
                b"level=warn "
            } else {
                b"level=info "
            };
            dst.extend_from_slice(level);
            dst.extend_from_slice(b"request_id=");
            fast_write_hex32(dst, rec.ingress_time_nanos, rec.request_id);
            dst.extend_from_slice(b" method=");
            dst.extend_from_slice(rec.method.as_str().as_bytes());
            dst.extend_from_slice(b" url=\\\"");
            write_logfmt_in_json_escaped(dst, rec.url().as_bytes());
            dst.extend_from_slice(b"\\\" route=");
            aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
                dst.extend_from_slice(bytes);
            });
            dst.extend_from_slice(b" http_status=");
            fast_write_u64(dst, rec.http_status as u64);
            dst.extend_from_slice(b" source=");
            dst.extend_from_slice(rec.response_source.as_str().as_bytes());
            dst.extend_from_slice(b" duration_ns=");
            fast_write_u64(dst, rec.duration_ns);
            dst.extend_from_slice(b" gateway_duration_ns=");
            fast_write_u64(dst, rec.gateway_duration_ns);
            dst.extend_from_slice(b" upstream_duration_ns=");
            fast_write_u64(dst, rec.upstream_duration_ns);
            dst.extend_from_slice(b" bytes_rx=");
            fast_write_u64(dst, rec.bytes_rx as u64);
            dst.extend_from_slice(b" bytes_tx=");
            fast_write_u64(dst, rec.bytes_tx as u64);
            dst.extend_from_slice(b" client=");
            fast_write_ip(dst, rec.peer_ip);
            dst.extend_from_slice(b"\"]");
        }
    }

    total_records
}

/// Standalone formatting entrypoint for Grafana Loki Push API JSON payloads.
pub fn format_loki_push_payload(
    batches: &[TelemetryBatch],
    template: &LokiStreamTemplate,
    out: &mut Vec<u8>,
) -> usize {
    THREAD_SCRATCH.with(|scratch| {
        let mut http_values = scratch.borrow_mut();
        out.clear();
        http_values.clear();

        let total_records = format_records_into_values(batches, &mut http_values);
        if total_records == 0 {
            return 0;
        }

        out.extend_from_slice(b"{\"streams\":[");
        out.extend_from_slice(&template.http_prefix);
        out.extend_from_slice(&http_values);
        out.extend_from_slice(b"]}]}");
        total_records
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    #[test]
    fn test_loki_json_formatter_hex32_and_ipv6() {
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

        // Verify full 32-hex request_id with level prefix and quoted logfmt url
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

        // Verify RFC 5952 IPv6 compression
        assert!(json_str.contains("client=::1"));
        assert!(json_str.contains("client=192.168.1.10"));
    }

    #[test]
    fn test_loki_json_logfmt_url_level_and_startup_label_escaping() {
        let mut labels = HashMap::new();
        labels.insert("env\"k\\1".to_string(), "prod\"v\\1\n".to_string());
        let mut formatter = LokiJsonFormatter::new("svc\"name\\0", &labels);

        let mut info_rec = TelemetryRecord::zeroed();
        info_rec.request_id = 0x1;
        info_rec.ingress_time_nanos = 1_710_000_001_000_000_000;
        info_rec.http_status = 200;
        info_rec.response_source = ResponseSource::Upstream;
        info_rec.method = HttpMethod::Get;
        info_rec.set_url("http://api.test/path?a=b&c=d");

        let mut warn_rec = info_rec;
        warn_rec.http_status = 404;
        warn_rec.set_url("https://api.test/q=\"x\"\\y\n\r\t\x07");

        let mut err_rec = info_rec;
        err_rec.http_status = 502;
        err_rec.response_source = ResponseSource::Gateway;
        err_rec.set_url("https://api.test/err");

        let batches = vec![TelemetryBatch::from_arc(std::sync::Arc::from(vec![
            info_rec, warn_rec, err_rec,
        ]))];
        let mut out = Vec::new();
        let count = formatter.format_batches(&batches, &mut out);
        assert_eq!(count, 3);

        let json_str = std::str::from_utf8(&out).expect("Valid UTF-8 JSON");
        let parsed: serde_json::Value = serde_json::from_str(json_str).expect("Valid JSON");

        // Startup-escaped stream labels
        assert_eq!(parsed["streams"][0]["stream"]["service"], "svc\"name\\0");
        assert_eq!(
            parsed["streams"][0]["stream"]["env\"k\\1"],
            "prod\"v\\1\n"
        );

        let l0 = parsed["streams"][0]["values"][0][1].as_str().unwrap();
        let l1 = parsed["streams"][0]["values"][1][1].as_str().unwrap();
        let l2 = parsed["streams"][0]["values"][2][1].as_str().unwrap();

        assert!(l0.starts_with("level=info request_id="));
        assert!(l0.contains(" url=\"http://api.test/path?a=b&c=d\" "));

        assert!(l1.starts_with("level=warn request_id="));
        assert!(l1.contains(" url=\"https://api.test/q=\\\"x\\\"\\\\y\\n\\r\\t\\u0007\" "));

        assert!(l2.starts_with("level=error request_id="));
        assert!(l2.contains(" url=\"https://api.test/err\" "));
    }

    #[test]
    fn test_loki_json_empty_batch() {
        let template = LokiStreamTemplate::new("test", &HashMap::new());
        let mut out = Vec::new();
        let batches: Vec<TelemetryBatch> = Vec::new();
        let count = format_loki_push_payload(&batches, &template, &mut out);
        assert_eq!(count, 0);
        assert!(out.is_empty());
    }
}
