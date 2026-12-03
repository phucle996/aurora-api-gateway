mod json;
mod text;

use aurora_observability::TelemetryBatch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalLogFormat {
    Json,
    Clf,
    Text,
}

impl LocalLogFormat {
    pub(super) fn from_str_lossy(raw: &str) -> Self {
        if raw.eq_ignore_ascii_case("json") {
            Self::Json
        } else if raw.eq_ignore_ascii_case("clf") {
            Self::Clf
        } else {
            Self::Text
        }
    }
}

pub(super) fn format_std_log_payload(
    batches: &[TelemetryBatch],
    format: LocalLogFormat,
    out: &mut Vec<u8>,
) -> usize {
    out.clear();
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    if total_recs == 0 {
        return 0;
    }

    match format {
        LocalLogFormat::Json => json::format_ndjson_records(batches, total_recs, out),
        LocalLogFormat::Clf => text::format_clf_records(batches, total_recs, out),
        LocalLogFormat::Text => text::format_text_records(batches, total_recs, out),
    }

    total_recs
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};
    use std::sync::Arc;

    #[test]
    fn format_payload() {
        let mut http_rec = TelemetryRecord::zeroed();
        http_rec.request_id = 0x1234_5678;
        http_rec.ingress_time_nanos = 1_710_000_000_000_000_000;
        http_rec.duration_ns = 250;
        http_rec.gateway_duration_ns = 50;
        http_rec.upstream_duration_ns = 200;
        http_rec.peer_ip = aurora_engine::lut::ip::encode_ip_u128("192.168.1.100".parse().unwrap());
        http_rec.bytes_rx = 64;
        http_rec.bytes_tx = 512;
        http_rec.route_id = 1;
        http_rec.http_status = 200;
        http_rec.response_source = ResponseSource::Upstream;
        http_rec.method = HttpMethod::Get;

        let batch: Arc<[TelemetryRecord]> = Arc::from(vec![http_rec]);
        let batches = vec![TelemetryBatch::from_arc(batch)];

        let mut text_out = Vec::new();
        let count = format_std_log_payload(&batches, LocalLogFormat::Text, &mut text_out);
        assert_eq!(count, 1);
        let text_str = String::from_utf8(text_out).unwrap();
        assert!(text_str.contains("192.168.1.100"));
        assert!(text_str.contains("duration_ns=250 gateway_duration_ns=50 upstream_duration_ns=200 source=upstream"));
        assert!(text_str.contains("\"GET - HTTP\" 200 512"));

        let mut json_out = Vec::new();
        let count = format_std_log_payload(&batches, LocalLogFormat::Json, &mut json_out);
        assert_eq!(count, 1);
        let json_str = String::from_utf8(json_out).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(json_str.trim_end()).unwrap();
        assert_eq!(parsed["http_status"], 200);
        assert_eq!(parsed["source"], "upstream");
        assert_eq!(parsed["duration_ns"], 250);
        assert_eq!(parsed["gateway_duration_ns"], 50);
        assert_eq!(parsed["upstream_duration_ns"], 200);
        assert_eq!(parsed["request_id"], "17bb23f0a5eb00000000000012345678");

        let mut clf_out = Vec::new();
        let count = format_std_log_payload(&batches, LocalLogFormat::Clf, &mut clf_out);
        assert_eq!(count, 1);
        let clf_str = String::from_utf8(clf_out).unwrap();
        assert!(clf_str.contains(
            "192.168.1.100 - - [2024-03-09T16:00:00Z] \"GET - HTTP\" 200 512\n"
        ));
    }
}
