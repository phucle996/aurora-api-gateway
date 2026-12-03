//! Wire Protobuf Encoder for Grafana Loki PushRequest (`loki_log_shipper::proto::template`).
//!
//! ```text
//!   [Initialization: LokiProtoLabels::new(service_name, static_labels)]
//!     '-- http_labels: {service="aurora-gateway",protocol="http",...}
//!
//!   [Runtime: LokiProtoFormatter::format_batches(batches, out)]
//!     '-- TelemetryRecord (256B) -> line_buf ("level=... request_id=... url=\"...\" ...") -> EntryAdapter -> single HTTP StreamAdapter
//! ```

use std::collections::HashMap;

use aurora_observability::{TelemetryBatch, TelemetryRecord};

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;

#[inline]
fn write_logfmt_escaped(out: &mut Vec<u8>, s: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut start = 0;
    for (i, &b) in s.iter().enumerate() {
        let rep: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x00..=0x1F => {
                out.extend_from_slice(&s[start..i]);
                out.extend_from_slice(b"\\u00");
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

/// Pre-baked Prometheus label descriptor for the HTTP gateway stream.
#[derive(Debug, Clone)]
pub struct LokiProtoLabels {
    pub http_labels: String,
}

impl LokiProtoLabels {
    /// Builds Prometheus labels syntax string: `{service="...",protocol="http",k="v"}`.
    pub fn new(service_name: &str, static_labels: &HashMap<String, String>) -> Self {
        let mut s = String::with_capacity(128);
        s.push('{');
        s.push_str("service=\"");
        s.push_str(service_name);
        s.push_str("\",protocol=\"http\"");

        let mut sorted_keys: Vec<&String> = static_labels.keys().collect();
        sorted_keys.sort();
        for k in sorted_keys {
            if let Some(v) = static_labels.get(k) {
                s.push(',');
                s.push_str(k);
                s.push_str("=\"");
                s.push_str(v);
                s.push('"');
            }
        }
        s.push('}');

        Self { http_labels: s }
    }
}

/// High-performance Protobuf wire encoder for Grafana Loki PushRequest.
///
/// Encodes `PushRequest` directly into a wire buffer with zero intermediate AST allocation
/// and persistent scratch buffers.
pub struct LokiProtoFormatter {
    pub labels: LokiProtoLabels,
    pub http_entries_buf: Vec<u8>,
    pub line_buf: Vec<u8>,
}

impl LokiProtoFormatter {
    /// Instantiates a new Protobuf formatter with pre-sized persistent scratch buffers.
    pub fn new(service_name: &str, static_labels: &HashMap<String, String>) -> Self {
        Self {
            labels: LokiProtoLabels::new(service_name, static_labels),
            http_entries_buf: Vec::with_capacity(16 * 1024),
            line_buf: Vec::with_capacity(512),
        }
    }

    /// Wraps pre-baked [`LokiProtoLabels`] with persistent scratch buffers.
    pub fn with_labels(labels: LokiProtoLabels) -> Self {
        Self {
            labels,
            http_entries_buf: Vec::with_capacity(16 * 1024),
            line_buf: Vec::with_capacity(512),
        }
    }

    /// Serializes batches of reference-counted [`TelemetryRecord`] into a binary Protobuf
    /// `logproto.PushRequest` wire payload.
    ///
    /// Guarantees 0 heap allocations during export flush cycle.
    pub fn format_batches(&mut self, batches: &[TelemetryBatch], out: &mut Vec<u8>) -> usize {
        out.clear();
        self.http_entries_buf.clear();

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
                let seconds = (rec.ingress_time_nanos / 1_000_000_000) as i64;
                let nanos = (rec.ingress_time_nanos % 1_000_000_000) as i32;

                self.line_buf.clear();
                let level: &[u8] = if rec.http_status >= 500 {
                    b"level=error "
                } else if rec.http_status >= 400 {
                    b"level=warn "
                } else {
                    b"level=info "
                };
                self.line_buf.extend_from_slice(level);
                self.line_buf.extend_from_slice(b"request_id=");
                fast_write_hex32(&mut self.line_buf, rec.ingress_time_nanos, rec.request_id);
                self.line_buf.extend_from_slice(b" method=");
                self.line_buf.extend_from_slice(rec.method.as_str().as_bytes());
                self.line_buf.extend_from_slice(b" url=\"");
                write_logfmt_escaped(&mut self.line_buf, rec.url().as_bytes());
                self.line_buf.extend_from_slice(b"\" route=");
                aurora_engine::catalog::with_route_bytes(rec.route_id, |bytes| {
                    self.line_buf.extend_from_slice(bytes);
                });
                self.line_buf.extend_from_slice(b" http_status=");
                fast_write_u64(&mut self.line_buf, rec.http_status as u64);
                self.line_buf.extend_from_slice(b" source=");
                self.line_buf
                    .extend_from_slice(rec.response_source.as_str().as_bytes());
                self.line_buf.extend_from_slice(b" duration_ns=");
                fast_write_u64(&mut self.line_buf, rec.duration_ns);
                self.line_buf.extend_from_slice(b" gateway_duration_ns=");
                fast_write_u64(&mut self.line_buf, rec.gateway_duration_ns);
                self.line_buf.extend_from_slice(b" upstream_duration_ns=");
                fast_write_u64(&mut self.line_buf, rec.upstream_duration_ns);
                self.line_buf.extend_from_slice(b" bytes_rx=");
                fast_write_u64(&mut self.line_buf, rec.bytes_rx as u64);
                self.line_buf.extend_from_slice(b" bytes_tx=");
                fast_write_u64(&mut self.line_buf, rec.bytes_tx as u64);
                self.line_buf.extend_from_slice(b" client=");
                fast_write_ip(&mut self.line_buf, rec.peer_ip);

                Self::encode_entry_into(&mut self.http_entries_buf, seconds, nanos, &self.line_buf);
            }
        }

        if total_records == 0 {
            return 0;
        }

        Self::encode_stream_into(out, &self.labels.http_labels, &self.http_entries_buf);
        total_records
    }

    #[inline(always)]
    fn encode_entry_into(buf: &mut Vec<u8>, seconds: i64, nanos: i32, line: &[u8]) {
        // Timestamp message length
        let ts_msg_len = 1
            + varint_len(seconds as u64)
            + if nanos != 0 {
                1 + varint_len(nanos as u64)
            } else {
                0
            };

        // EntryAdapter fields length:
        // Tag 1 (Timestamp field): 0x0A, varint(ts_msg_len), then timestamp payload
        let ts_field_len = 1 + varint_len(ts_msg_len as u64) + ts_msg_len;
        // Tag 2 (line field): 0x12, varint(line.len()), then line bytes
        let line_field_len = 1 + varint_len(line.len() as u64) + line.len();

        let entry_msg_len = ts_field_len + line_field_len;

        // Tag 2 of StreamAdapter (entries repeated): 0x12, varint(entry_msg_len)
        buf.push(0x12);
        write_varint(buf, entry_msg_len as u64);

        // EntryAdapter field 1: Timestamp
        buf.push(0x0A);
        write_varint(buf, ts_msg_len as u64);
        buf.push(0x08);
        write_varint(buf, seconds as u64);
        if nanos != 0 {
            buf.push(0x10);
            write_varint(buf, nanos as u64);
        }

        // EntryAdapter field 2: line
        buf.push(0x12);
        write_varint(buf, line.len() as u64);
        buf.extend_from_slice(line);
    }

    #[inline(always)]
    fn encode_stream_into(out: &mut Vec<u8>, labels: &str, entries_buf: &[u8]) {
        let labels_bytes = labels.as_bytes();
        let labels_field_len = 1 + varint_len(labels_bytes.len() as u64) + labels_bytes.len();
        let stream_msg_len = labels_field_len + entries_buf.len();

        // PushRequest field 1: streams repeated (tag 1: 0x0A, varint(stream_msg_len))
        out.push(0x0A);
        write_varint(out, stream_msg_len as u64);

        // StreamAdapter field 1: labels
        out.push(0x0A);
        write_varint(out, labels_bytes.len() as u64);
        out.extend_from_slice(labels_bytes);

        // StreamAdapter field 2: entries
        out.extend_from_slice(entries_buf);
    }
}

/// Standalone formatting helper for Grafana Loki PushRequest wire format.
pub fn format_loki_records_proto(
    batches: &[TelemetryBatch],
    labels: &LokiProtoLabels,
    out: &mut Vec<u8>,
) -> usize {
    let mut formatter = LokiProtoFormatter::with_labels(labels.clone());
    formatter.format_batches(batches, out)
}

#[cfg(test)]
mod tests {
    use super::super::model::PushRequest;
    use super::*;
    use prost::Message;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    #[test]
    fn test_loki_proto_decode() {
        let mut labels = HashMap::new();
        labels.insert("env".to_string(), "staging".to_string());
        let mut formatter = LokiProtoFormatter::new("my-service", &labels);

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

        let batches = vec![TelemetryBatch::from_arc(Arc::from(vec![
            http_rec, gw_rec,
        ]))];
        let mut wire_out = Vec::new();
        let count = formatter.format_batches(&batches, &mut wire_out);
        assert_eq!(count, 2);
        assert!(!wire_out.is_empty());

        // Decode binary wire_out with Prost PushRequest model!
        let decoded = PushRequest::decode(&wire_out[..]).expect("Valid Protobuf PushRequest");
        assert_eq!(decoded.streams.len(), 1);

        let s0 = &decoded.streams[0];
        assert_eq!(
            s0.labels,
            "{service=\"my-service\",protocol=\"http\",env=\"staging\"}"
        );
        assert_eq!(s0.entries.len(), 2);

        let e0 = &s0.entries[0];
        assert_eq!(e0.timestamp.as_ref().unwrap().seconds, 1_710_000_001);
        assert_eq!(e0.timestamp.as_ref().unwrap().nanos, 123_456_789);
        assert!(
            e0.line
                .starts_with("level=info request_id=17bb23f0e8e19715aaaabbbbccccdddd")
        );
        assert!(e0.line.contains(" url=\"-\" "));
        assert!(e0.line.contains("client=192.168.1.10"));
        assert!(e0.line.contains("http_status=200 source=upstream"));

        let e1 = &s0.entries[1];
        assert_eq!(e1.timestamp.as_ref().unwrap().seconds, 1_710_000_002);
        assert_eq!(e1.timestamp.as_ref().unwrap().nanos, 987_654_321);
        assert!(
            e1.line
                .starts_with("level=warn request_id=17bb23f157fefcb11111222233334444")
        );
        assert!(e1.line.contains(" url=\"-\" "));
        assert!(e1.line.contains("client=::1"));
        assert!(e1.line.contains("http_status=429 source=gateway"));
    }

    #[test]
    fn test_loki_proto_matches_json_log_lines_byte_for_byte() {
        use crate::background::log_exporter::providers::loki::json::LokiJsonFormatter;

        let labels = HashMap::new();
        let mut proto_fmt = LokiProtoFormatter::new("svc", &labels);
        let mut json_fmt = LokiJsonFormatter::new("svc", &labels);

        let mut r_info = TelemetryRecord::zeroed();
        r_info.request_id = 0x10;
        r_info.ingress_time_nanos = 1_710_000_001_000_000_000;
        r_info.http_status = 200;
        r_info.response_source = ResponseSource::Upstream;
        r_info.method = HttpMethod::Get;
        r_info.set_url("http://api.test/path?a=b&c=d");

        let mut r_warn = r_info;
        r_warn.http_status = 400;
        r_warn.set_url("https://api.test/q=\"x\"\\y\n\r\t\x07");

        let mut r_err = r_info;
        r_err.http_status = 500;
        r_err.response_source = ResponseSource::Gateway;
        r_err.set_url("https://api.test/500");

        let batches = vec![TelemetryBatch::from_arc(Arc::from(vec![
            r_info, r_warn, r_err,
        ]))];

        let mut proto_out = Vec::new();
        let mut json_out = Vec::new();
        assert_eq!(proto_fmt.format_batches(&batches, &mut proto_out), 3);
        assert_eq!(json_fmt.format_batches(&batches, &mut json_out), 3);

        let decoded = PushRequest::decode(&proto_out[..]).expect("Valid PushRequest");
        let parsed: serde_json::Value =
            serde_json::from_slice(&json_out).expect("Valid JSON PushRequest");
        let json_values = parsed["streams"][0]["values"].as_array().unwrap();

        assert_eq!(decoded.streams[0].entries.len(), 3);
        assert_eq!(json_values.len(), 3);

        assert!(decoded.streams[0].entries[0].line.starts_with("level=info "));
        assert!(decoded.streams[0].entries[0].line.contains(" url=\"http://api.test/path?a=b&c=d\" "));
        assert!(decoded.streams[0].entries[1].line.starts_with("level=warn "));
        assert!(
            decoded.streams[0].entries[1]
                .line
                .contains(" url=\"https://api.test/q=\\\"x\\\"\\\\y\\n\\r\\t\\u0007\" ")
        );
        assert!(decoded.streams[0].entries[2].line.starts_with("level=error "));
        assert!(decoded.streams[0].entries[2].line.contains(" url=\"https://api.test/500\" "));

        for (i, entry) in decoded.streams[0].entries.iter().enumerate() {
            let json_line = json_values[i][1].as_str().unwrap();
            assert_eq!(
                entry.line.as_bytes(),
                json_line.as_bytes(),
                "entry {i} mismatch between protobuf and json decoded logfmt line"
            );
        }
    }
}
