//! OpenTelemetry ResourceMetrics JSON Formatter (`metrics_exporter::providers::otlp::json::template`).
//!
//! ```text
//!   [Initialization: OtlpJsonTemplate::new(service_name, temporality)]
//!     |-- root_header + pre-baked HTTP (source x status_class) tails
//!     |-- status_tails[InternalStatus::COUNT]
//!     '-- histogram bounds & global metric envelopes
//!
//!   [Runtime: format_into(snapshot, buf)]
//!     |-- 1. velda.http.requests.total      (Sum: 8 source x status_class DPs)
//!     |-- 2. velda.requests.total           (Sum: sparse status_mask bit-scan)
//!     |-- 3. velda.bytes_in_total           (Sum)
//!     |-- 4. velda.bytes_out_total          (Sum)
//!     |-- 5..7. velda.{request,gateway,upstream}_duration_seconds (Histogram)
//!     '-- 8..13. 6 GlobalSnapshot metrics  (Gauge / Sum)
//! ```

use aurora_engine::lut::InternalStatus;
use aurora_engine::lut::decimal::{fast_format_ts_19digits_simd, fast_write_u64};
use aurora_observability::{LatencyHistogramSnapshot, MetricsSnapshot};

use crate::background::metrics_exporter::config::OtlpTemporality;

const HTTP_SOURCE_CLASS_TAILS: [&[u8]; 8] = [
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"gateway\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"2xx\"}}]}",
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"gateway\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"3xx\"}}]}",
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"gateway\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"4xx\"}}]}",
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"gateway\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"5xx\"}}]}",
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"upstream\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"2xx\"}}]}",
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"upstream\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"3xx\"}}]}",
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"upstream\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"4xx\"}}]}",
    b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"upstream\"}},{\"key\":\"status_class\",\"value\":{\"stringValue\":\"5xx\"}}]}",
];

const SEP_REQUESTS_DELTA: &[u8] = b"]}},{\"name\":\"velda.requests.total\",\"description\":\"Total gateway requests processed by canonical internal outcome\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[";
const SEP_REQUESTS_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.requests.total\",\"description\":\"Total gateway requests processed by canonical internal outcome\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[";

const SEP_BYTES_IN_DELTA: &[u8] = b"]}},{\"name\":\"velda.bytes_in_total\",\"description\":\"Total request payload bytes received from downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[";
const SEP_BYTES_IN_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.bytes_in_total\",\"description\":\"Total request payload bytes received from downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[";

const SEP_BYTES_OUT_DELTA: &[u8] = b"]}},{\"name\":\"velda.bytes_out_total\",\"description\":\"Total response payload bytes transmitted to downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[";
const SEP_BYTES_OUT_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.bytes_out_total\",\"description\":\"Total response payload bytes transmitted to downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[";

const SEP_REQ_DUR_DELTA: &[u8] = b"]}},{\"name\":\"velda.request_duration_seconds\",\"description\":\"End-to-end HTTP request duration latency histogram\",\"unit\":\"s\",\"histogram\":{\"aggregationTemporality\":1,\"dataPoints\":[";
const SEP_REQ_DUR_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.request_duration_seconds\",\"description\":\"End-to-end HTTP request duration latency histogram\",\"unit\":\"s\",\"histogram\":{\"aggregationTemporality\":2,\"dataPoints\":[";

const SEP_GW_DUR_DELTA: &[u8] = b"]}},{\"name\":\"velda.gateway_duration_seconds\",\"description\":\"Gateway processing overhead duration latency histogram\",\"unit\":\"s\",\"histogram\":{\"aggregationTemporality\":1,\"dataPoints\":[";
const SEP_GW_DUR_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.gateway_duration_seconds\",\"description\":\"Gateway processing overhead duration latency histogram\",\"unit\":\"s\",\"histogram\":{\"aggregationTemporality\":2,\"dataPoints\":[";

const SEP_UP_DUR_DELTA: &[u8] = b"]}},{\"name\":\"velda.upstream_duration_seconds\",\"description\":\"Upstream peer response duration latency histogram\",\"unit\":\"s\",\"histogram\":{\"aggregationTemporality\":1,\"dataPoints\":[";
const SEP_UP_DUR_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.upstream_duration_seconds\",\"description\":\"Upstream peer response duration latency histogram\",\"unit\":\"s\",\"histogram\":{\"aggregationTemporality\":2,\"dataPoints\":[";

const SEP_IN_FLIGHT: &[u8] = b"]}},{\"name\":\"velda.requests_in_flight\",\"description\":\"Current number of HTTP requests in flight\",\"unit\":\"1\",\"gauge\":{\"dataPoints\":[";

const SEP_INGRESS_REJ_DELTA: &[u8] = b"]}},{\"name\":\"velda.ingress_rejected_total\",\"description\":\"Total requests terminated by Phase 1 ingress plugins\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[";
const SEP_INGRESS_REJ_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.ingress_rejected_total\",\"description\":\"Total requests terminated by Phase 1 ingress plugins\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[";

const SEP_CACHE_HITS_DELTA: &[u8] = b"]}},{\"name\":\"velda.cache_hits_total\",\"description\":\"Total Phase 1 HTTP cache hits\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[";
const SEP_CACHE_HITS_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.cache_hits_total\",\"description\":\"Total Phase 1 HTTP cache hits\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[";

const SEP_RELOADS_DELTA: &[u8] = b"]}},{\"name\":\"velda.config_reloads_total\",\"description\":\"Total configuration reload cycles performed\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[";
const SEP_RELOADS_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.config_reloads_total\",\"description\":\"Total configuration reload cycles performed\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[";

const SEP_RELOAD_ERRS_DELTA: &[u8] = b"]}},{\"name\":\"velda.config_reload_errors_total\",\"description\":\"Total failed configuration reload cycles\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[";
const SEP_RELOAD_ERRS_CUMULATIVE: &[u8] = b"]}},{\"name\":\"velda.config_reload_errors_total\",\"description\":\"Total failed configuration reload cycles\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[";

const SEP_ACTIVE_GEN: &[u8] = b"]}},{\"name\":\"velda.active_generation\",\"description\":\"Active compiled gateway bundle generation\",\"unit\":\"1\",\"gauge\":{\"dataPoints\":[";

const HIST_MS_BOUNDS_TAIL: &[u8] = b"],\"explicitBounds\":[0.001,0.005,0.01,0.05,0.25,1.0]}";
const HIST_GW_BOUNDS_TAIL: &[u8] = b"],\"explicitBounds\":[0.0001,0.0005,0.001,0.005,0.01,0.05]}";

const SCALAR_DP_TAIL: &[u8] = b"\"}";
const ROOT_FOOTER: &[u8] = b"]}}]}]}]}";

#[inline]
fn write_histogram_dp(
    buf: &mut Vec<u8>,
    ts_bytes: &[u8; 19],
    hist: &LatencyHistogramSnapshot,
    bounds_tail: &[u8],
) {
    let disjoint = hist.disjoint_buckets();
    buf.extend_from_slice(b"{\"timeUnixNano\":\"");
    buf.extend_from_slice(ts_bytes);
    buf.extend_from_slice(b"\",\"count\":\"");
    fast_write_u64(buf, hist.total());
    buf.extend_from_slice(b"\",\"bucketCounts\":[");
    for (i, &count) in disjoint.iter().enumerate() {
        if i > 0 {
            buf.push(b',');
        }
        buf.push(b'"');
        fast_write_u64(buf, count);
        buf.push(b'"');
    }
    buf.extend_from_slice(bounds_tail);
}

/// Pre-baked static chunk interleaving template for OpenTelemetry ResourceMetrics JSON.
pub struct OtlpJsonTemplate {
    temporality: OtlpTemporality,
    root_header: Vec<u8>,
    status_tails: Vec<Vec<u8>>,
}

impl OtlpJsonTemplate {
    /// Constructs a new [`OtlpJsonTemplate`] with pre-baked JSON chunks.
    pub fn new(service_name: &str, temporality: OtlpTemporality) -> Self {
        let agg = match temporality {
            OtlpTemporality::Delta => "1",
            OtlpTemporality::Cumulative => "2",
        };
        let mut root_header = Vec::with_capacity(512);
        root_header.extend_from_slice(b"{\"resourceMetrics\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"");
        root_header.extend_from_slice(service_name.as_bytes());
        root_header.extend_from_slice(b"\"}},{\"key\":\"telemetry.sdk.name\",\"value\":{\"stringValue\":\"velda-edge\"}},{\"key\":\"telemetry.sdk.language\",\"value\":{\"stringValue\":\"rust\"}}]},\"scopeMetrics\":[{\"scope\":{\"name\":\"velda-edge\",\"version\":\"");
        root_header.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
        root_header.extend_from_slice(b"\"},\"metrics\":[{\"name\":\"velda.http.requests.total\",\"description\":\"Total HTTP requests served partitioned by response source and status class\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":");
        root_header.extend_from_slice(agg.as_bytes());
        root_header.extend_from_slice(b",\"isMonotonic\":true,\"dataPoints\":[");

        let mut status_tails = Vec::with_capacity(InternalStatus::COUNT);
        for &status in &InternalStatus::ALL {
            let mut tail = Vec::with_capacity(128);
            tail.extend_from_slice(
                b"\",\"attributes\":[{\"key\":\"internal_status\",\"value\":{\"stringValue\":\"",
            );
            tail.extend_from_slice(status.as_bytes());
            tail.extend_from_slice(b"\"}}]}");
            status_tails.push(tail);
        }

        Self {
            temporality,
            root_header,
            status_tails,
        }
    }

    /// Formats a snapshot into `buf` using bit-scan filtering on `status_mask`.
    pub fn format_into(&self, snapshot: &MetricsSnapshot, buf: &mut Vec<u8>) {
        buf.clear();
        buf.reserve(8 * 1024);

        let now_nanos = if snapshot.captured_at_nanos > 0 {
            snapshot.captured_at_nanos as u128
        } else {
            aurora_engine::clock::now_unix_nanos() as u128
        };

        let mut ts_bytes = [0u8; 19];
        fast_format_ts_19digits_simd(now_nanos, &mut ts_bytes);

        let mut prefix_first = [0u8; 47];
        prefix_first[..17].copy_from_slice(b"{\"timeUnixNano\":\"");
        prefix_first[17..36].copy_from_slice(&ts_bytes);
        prefix_first[36..47].copy_from_slice(b"\",\"asInt\":\"");

        let mut prefix_next = [0u8; 48];
        prefix_next[0] = b',';
        prefix_next[1..18].copy_from_slice(b"{\"timeUnixNano\":\"");
        prefix_next[18..37].copy_from_slice(&ts_bytes);
        prefix_next[37..48].copy_from_slice(b"\",\"asInt\":\"");

        let gw = &snapshot.gateway;

        // 1. velda.http.requests.total (8 source x status_class DPs)
        buf.extend_from_slice(&self.root_header);
        let http_vals = [
            gw.http_gateway_2xx,
            gw.http_gateway_3xx,
            gw.http_gateway_4xx,
            gw.http_gateway_5xx,
            gw.http_upstream_2xx,
            gw.http_upstream_3xx,
            gw.http_upstream_4xx,
            gw.http_upstream_5xx,
        ];
        for (i, (&val, tail)) in http_vals
            .iter()
            .zip(HTTP_SOURCE_CLASS_TAILS.iter())
            .enumerate()
        {
            if i == 0 {
                buf.extend_from_slice(&prefix_first);
            } else {
                buf.extend_from_slice(&prefix_next);
            }
            fast_write_u64(buf, val);
            buf.extend_from_slice(tail);
        }

        // 2. velda.requests.total (sparse active InternalStatus bit-scan)
        buf.extend_from_slice(match self.temporality {
            OtlpTemporality::Delta => SEP_REQUESTS_DELTA,
            OtlpTemporality::Cumulative => SEP_REQUESTS_CUMULATIVE,
        });
        let mut first = true;
        let mut mask = gw.status_mask;
        while mask != 0 {
            let status_idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(tail) = self.status_tails.get(status_idx) {
                if first {
                    buf.extend_from_slice(&prefix_first);
                    first = false;
                } else {
                    buf.extend_from_slice(&prefix_next);
                }
                fast_write_u64(buf, gw.status_counts[status_idx]);
                buf.extend_from_slice(tail);
            }
        }

        // 3..4. Bandwidth counters (bytes_in_total, bytes_out_total)
        let (rx_sep, tx_sep, req_d_sep, gw_d_sep, up_d_sep, rej_sep, cache_sep, rel_sep, rel_err_sep) =
            match self.temporality {
                OtlpTemporality::Delta => (
                    SEP_BYTES_IN_DELTA,
                    SEP_BYTES_OUT_DELTA,
                    SEP_REQ_DUR_DELTA,
                    SEP_GW_DUR_DELTA,
                    SEP_UP_DUR_DELTA,
                    SEP_INGRESS_REJ_DELTA,
                    SEP_CACHE_HITS_DELTA,
                    SEP_RELOADS_DELTA,
                    SEP_RELOAD_ERRS_DELTA,
                ),
                OtlpTemporality::Cumulative => (
                    SEP_BYTES_IN_CUMULATIVE,
                    SEP_BYTES_OUT_CUMULATIVE,
                    SEP_REQ_DUR_CUMULATIVE,
                    SEP_GW_DUR_CUMULATIVE,
                    SEP_UP_DUR_CUMULATIVE,
                    SEP_INGRESS_REJ_CUMULATIVE,
                    SEP_CACHE_HITS_CUMULATIVE,
                    SEP_RELOADS_CUMULATIVE,
                    SEP_RELOAD_ERRS_CUMULATIVE,
                ),
            };

        for &(sep, val) in &[(rx_sep, gw.bytes_in), (tx_sep, gw.bytes_out)] {
            buf.extend_from_slice(sep);
            buf.extend_from_slice(&prefix_first);
            fast_write_u64(buf, val);
            buf.extend_from_slice(SCALAR_DP_TAIL);
        }

        // 5..7. 3-Layer Latency Histograms
        buf.extend_from_slice(req_d_sep);
        write_histogram_dp(buf, &ts_bytes, &gw.request_duration, HIST_MS_BOUNDS_TAIL);

        buf.extend_from_slice(gw_d_sep);
        write_histogram_dp(buf, &ts_bytes, &gw.gateway_duration, HIST_GW_BOUNDS_TAIL);

        buf.extend_from_slice(up_d_sep);
        write_histogram_dp(buf, &ts_bytes, &gw.upstream_duration, HIST_MS_BOUNDS_TAIL);

        // 8..13. 6 Global Scalar Metrics
        for &(sep, val) in &[
            (SEP_IN_FLIGHT, snapshot.global.requests_in_flight),
            (rej_sep, snapshot.global.ingress_rejected_total),
            (cache_sep, snapshot.global.cache_hits_total),
            (rel_sep, snapshot.global.config_reloads_total),
            (rel_err_sep, snapshot.global.config_reload_errors),
            (SEP_ACTIVE_GEN, snapshot.global.active_generation),
        ] {
            buf.extend_from_slice(sep);
            buf.extend_from_slice(&prefix_first);
            fast_write_u64(buf, val);
            buf.extend_from_slice(SCALAR_DP_TAIL);
        }

        buf.extend_from_slice(ROOT_FOOTER);
    }

    /// Formats a snapshot into a newly allocated UTF-8 [`String`].
    pub fn format(&self, snapshot: &MetricsSnapshot) -> String {
        let mut buf = Vec::with_capacity(8 * 1024);
        self.format_into(snapshot, &mut buf);
        // SAFETY: Output is strictly valid ASCII JSON.
        unsafe { String::from_utf8_unchecked(buf) }
    }
}

thread_local! {
    static CACHED_JSON_TEMPLATE: std::cell::RefCell<Option<(String, OtlpTemporality, OtlpJsonTemplate)>> =
        const { std::cell::RefCell::new(None) };
}

/// Encodes a [`MetricsSnapshot`] directly into `buf` without intermediate allocations.
pub fn format_otlp_metrics_into(
    snapshot: &MetricsSnapshot,
    service_name: &str,
    temporality: OtlpTemporality,
    buf: &mut Vec<u8>,
) {
    CACHED_JSON_TEMPLATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.as_ref().map(|(s, t, _)| (s.as_str(), *t)) != Some((service_name, temporality)) {
            *borrow = Some((
                service_name.to_string(),
                temporality,
                OtlpJsonTemplate::new(service_name, temporality),
            ));
        }
        borrow.as_ref().unwrap().2.format_into(snapshot, buf);
    });
}

/// Encodes a [`MetricsSnapshot`] into compliant OpenTelemetry ResourceMetrics JSON.
pub fn format_otlp_metrics_json(
    snapshot: &MetricsSnapshot,
    service_name: &str,
    temporality: OtlpTemporality,
) -> String {
    let mut buf = Vec::with_capacity(8 * 1024);
    format_otlp_metrics_into(snapshot, service_name, temporality, &mut buf);
    // SAFETY: Output is strictly valid ASCII JSON.
    unsafe { String::from_utf8_unchecked(buf) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};
    use std::sync::Arc;

    #[test]
    fn test_format_otlp_metrics_json() {
        let store = Arc::new(MetricsStore::with_cores(2));
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                internal_status: InternalStatus::Completed,
                http_status: 200,
                source: ResponseSource::Upstream,
                bytes_in: 42,
                bytes_out: 84,
                request_duration_ns: 1_000_000,
                gateway_duration_ns: 200_000,
                upstream_duration_ns: 800_000,
            },
        );
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
                internal_status: InternalStatus::RateLimited,
                http_status: 429,
                source: ResponseSource::Gateway,
                bytes_in: 10,
                bytes_out: 20,
                request_duration_ns: 3_000_000,
                gateway_duration_ns: 3_000_000,
                upstream_duration_ns: 0,
            },
        );
        store.global().request_enter();
        store.global().config_reload();
        store.global().set_active_generation(9);

        let snap1 = store.snapshot();
        let delta = snap1.delta_since(&MetricsSnapshot::zero());
        let json_str = format_otlp_metrics_json(&delta, "test-service", OtlpTemporality::Delta);

        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("Valid JSON");
        assert!(parsed["resourceMetrics"].is_array());
        assert_eq!(
            parsed["resourceMetrics"][0]["resource"]["attributes"][0]["value"]["stringValue"],
            "test-service"
        );

        let official: opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest =
            serde_json::from_str(&json_str)
                .expect("OTLP JSON metrics must deserialize into official opentelemetry-proto schema");
        let off_metrics = &official.resource_metrics[0].scope_metrics[0].metrics;
        assert_eq!(off_metrics.len(), 13);
        assert_eq!(off_metrics[0].name, "velda.http.requests.total");
        assert_eq!(off_metrics[1].name, "velda.requests.total");
        assert_eq!(off_metrics[2].name, "velda.bytes_in_total");
        assert_eq!(off_metrics[3].name, "velda.bytes_out_total");
        assert_eq!(off_metrics[4].name, "velda.request_duration_seconds");
        assert_eq!(off_metrics[5].name, "velda.gateway_duration_seconds");
        assert_eq!(off_metrics[6].name, "velda.upstream_duration_seconds");
        assert_eq!(off_metrics[7].name, "velda.requests_in_flight");
        assert_eq!(off_metrics[8].name, "velda.ingress_rejected_total");
        assert_eq!(off_metrics[9].name, "velda.cache_hits_total");
        assert_eq!(off_metrics[10].name, "velda.config_reloads_total");
        assert_eq!(off_metrics[11].name, "velda.config_reload_errors_total");
        assert_eq!(off_metrics[12].name, "velda.active_generation");

        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum(sum)) =
            &off_metrics[1].data
        {
            assert_eq!(sum.aggregation_temporality, 1);
            assert_eq!(sum.data_points.len(), 2);
            assert_eq!(sum.data_points[0].attributes[0].key, "internal_status");
        } else {
            panic!("Expected Sum metric");
        }

        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Histogram(hist)) =
            &off_metrics[6].data
        {
            assert_eq!(hist.data_points[0].count, 1);
            assert_eq!(hist.data_points[0].bucket_counts, vec![1, 0, 0, 0, 0, 0, 0]);
        } else {
            panic!("Expected upstream Histogram metric");
        }
    }

    #[test]
    fn test_otlp_json_template_reuse() {
        let store = Arc::new(MetricsStore::new());
        let snapshot = store.snapshot();
        let template = OtlpJsonTemplate::new("reuse-service", OtlpTemporality::Cumulative);

        let mut buf1 = Vec::new();
        template.format_into(&snapshot, &mut buf1);
        assert!(!buf1.is_empty());

        let mut buf2 = Vec::new();
        template.format_into(&snapshot, &mut buf2);
        assert_eq!(buf1.len(), buf2.len());
    }
}
