use std::collections::HashMap;

use aurora_engine::lut::decimal::fast_write_u64;
use aurora_engine::lut::ip::fast_write_ip;
use aurora_engine::request_id::fast_write_hex32;
use aurora_observability::TelemetryBatch;

use crate::background::wire::{prefetch_telemetry_record, varint_len, write_varint};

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

fn push_prom_label_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
}

fn build_http_labels(service_name: &str, static_labels: &HashMap<String, String>) -> Box<str> {
    let mut s = String::with_capacity(128);
    s.push_str("{service=\"");
    push_prom_label_escaped(&mut s, service_name);
    s.push_str("\",protocol=\"http\"");

    let mut sorted_keys: Vec<&String> = static_labels.keys().collect();
    sorted_keys.sort();
    for k in sorted_keys {
        if let Some(v) = static_labels.get(k) {
            s.push(',');
            s.push_str(k);
            s.push_str("=\"");
            push_prom_label_escaped(&mut s, v);
            s.push('"');
        }
    }
    s.push('}');
    s.into_boxed_str()
}

pub(in crate::background::log_exporter) struct LokiProtoFormatter {
    http_labels: Box<str>,
    http_entries_buf: Vec<u8>,
    line_buf: Vec<u8>,
}

impl LokiProtoFormatter {
    pub(in crate::background::log_exporter) fn new(
        service_name: &str,
        static_labels: &HashMap<String, String>,
    ) -> Self {
        Self {
            http_labels: build_http_labels(service_name, static_labels),
            http_entries_buf: Vec::with_capacity(16 * 1024),
            line_buf: Vec::with_capacity(512),
        }
    }

    pub(in crate::background::log_exporter) fn format_batches(
        &mut self,
        batches: &[TelemetryBatch],
        out: &mut Vec<u8>,
    ) -> usize {
        out.clear();
        self.http_entries_buf.clear();

        let mut total_records = 0usize;

        for batch in batches {
            let recs = batch.as_ref();
            for (idx, rec) in recs.iter().enumerate() {
                prefetch_telemetry_record(recs, idx);
                total_records += 1;
                let seconds = (rec.ingress_time_nanos / 1_000_000_000) as usize;
                let nanos = (rec.ingress_time_nanos % 1_000_000_000) as usize;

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

        Self::encode_stream_into(out, &self.http_labels, &self.http_entries_buf);
        total_records
    }

    #[inline(always)]
    fn encode_entry_into(buf: &mut Vec<u8>, seconds: usize, nanos: usize, line: &[u8]) {
        let ts_msg_len = 1
            + varint_len(seconds)
            + if nanos != 0 { 1 + varint_len(nanos) } else { 0 };
        let ts_field_len = 1 + varint_len(ts_msg_len) + ts_msg_len;
        let line_field_len = 1 + varint_len(line.len()) + line.len();
        let entry_msg_len = ts_field_len + line_field_len;

        buf.push(0x12);
        write_varint(buf, entry_msg_len);

        buf.push(0x0A);
        write_varint(buf, ts_msg_len);
        buf.push(0x08);
        write_varint(buf, seconds);
        if nanos != 0 {
            buf.push(0x10);
            write_varint(buf, nanos);
        }

        buf.push(0x12);
        write_varint(buf, line.len());
        buf.extend_from_slice(line);
    }

    #[inline(always)]
    fn encode_stream_into(out: &mut Vec<u8>, labels: &str, entries_buf: &[u8]) {
        let labels_bytes = labels.as_bytes();
        let labels_field_len = 1 + varint_len(labels_bytes.len()) + labels_bytes.len();
        let stream_msg_len = labels_field_len + entries_buf.len();

        out.push(0x0A);
        write_varint(out, stream_msg_len);

        out.push(0x0A);
        write_varint(out, labels_bytes.len());
        out.extend_from_slice(labels_bytes);

        out.extend_from_slice(entries_buf);
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::PushRequest;
    use super::*;
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};
    use prost::Message;
    use std::sync::Arc;

    #[test]
    fn encode_proto() {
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
}
