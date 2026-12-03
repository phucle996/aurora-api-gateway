use aurora_engine::lut::decimal::{fast_format_ts_19digits_simd, fast_write_u64, fast_write_u128};
use aurora_observability::{LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource};

use crate::background::metrics_exporter::config::OtlpTemporality;
use crate::background::wire::write_json_escaped;

const ATTR_GATEWAY_STATUS_PREFIX: &[u8] = b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"gateway\"}},{\"key\":\"http.response.status_code\",\"value\":{\"stringValue\":\"";
const ATTR_UPSTREAM_STATUS_PREFIX: &[u8] = b"\",\"attributes\":[{\"key\":\"source\",\"value\":{\"stringValue\":\"upstream\"}},{\"key\":\"http.response.status_code\",\"value\":{\"stringValue\":\"";
const ATTR_STATUS_SUFFIX: &[u8] = b"\"}}]}";

const SEP_IN_FLIGHT: &[u8] = b"]}},{\"name\":\"aurora.requests_in_flight\",\"description\":\"Current number of HTTP requests in flight\",\"unit\":\"1\",\"gauge\":{\"dataPoints\":[";
const SEP_ACTIVE_GEN: &[u8] = b"]}},{\"name\":\"aurora.active_generation\",\"description\":\"Active compiled gateway bundle generation\",\"unit\":\"1\",\"gauge\":{\"dataPoints\":[";

const HIST_MS_BOUNDS_TAIL: &[u8] = b"],\"explicitBounds\":[1000000,5000000,10000000,50000000,250000000,1000000000]}";
const HIST_GW_BOUNDS_TAIL: &[u8] = b"],\"explicitBounds\":[100000,500000,1000000,5000000,10000000,50000000]}";

const SCALAR_DP_TAIL: &[u8] = b"\"}";
const ROOT_FOOTER: &[u8] = b"]}}]}]}]}";

struct JsonMetricSeps {
    bytes_in: &'static [u8],
    bytes_out: &'static [u8],
    comp_saved: &'static [u8],
    up_retries: &'static [u8],
    req_dur: &'static [u8],
    gw_dur: &'static [u8],
    up_dur: &'static [u8],
    ingress_rej: &'static [u8],
    cache_hits: &'static [u8],
    ffi_errs: &'static [u8],
    reloads: &'static [u8],
    reload_errs: &'static [u8],
}

const DELTA_SEPS: JsonMetricSeps = JsonMetricSeps {
    bytes_in: b"]}},{\"name\":\"aurora.bytes_in_total\",\"description\":\"Total request payload bytes received from downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    bytes_out: b"]}},{\"name\":\"aurora.bytes_out_total\",\"description\":\"Total response payload bytes transmitted to downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    comp_saved: b"]}},{\"name\":\"aurora.compression_bytes_saved_total\",\"description\":\"Total response payload bytes saved by egress compression\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    up_retries: b"]}},{\"name\":\"aurora.upstream_retries_total\",\"description\":\"Total upstream peer retry attempts across completed requests\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    req_dur: b"]}},{\"name\":\"aurora.request_duration_nanoseconds\",\"description\":\"End-to-end HTTP request duration latency histogram\",\"unit\":\"ns\",\"histogram\":{\"aggregationTemporality\":1,\"dataPoints\":[",
    gw_dur: b"]}},{\"name\":\"aurora.gateway_duration_nanoseconds\",\"description\":\"Gateway processing overhead duration latency histogram\",\"unit\":\"ns\",\"histogram\":{\"aggregationTemporality\":1,\"dataPoints\":[",
    up_dur: b"]}},{\"name\":\"aurora.upstream_duration_nanoseconds\",\"description\":\"Upstream peer response duration latency histogram\",\"unit\":\"ns\",\"histogram\":{\"aggregationTemporality\":1,\"dataPoints\":[",
    ingress_rej: b"]}},{\"name\":\"aurora.ingress_rejected_total\",\"description\":\"Total requests terminated by Phase 1 ingress plugins\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    cache_hits: b"]}},{\"name\":\"aurora.cache_hits_total\",\"description\":\"Total Phase 1 HTTP cache hits\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    ffi_errs: b"]}},{\"name\":\"aurora.ffi_errors_total\",\"description\":\"Total FFI boundary errors and caught panics\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    reloads: b"]}},{\"name\":\"aurora.config_reloads_total\",\"description\":\"Total configuration reload cycles performed\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
    reload_errs: b"]}},{\"name\":\"aurora.config_reload_errors_total\",\"description\":\"Total failed configuration reload cycles\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[",
};

const CUMULATIVE_SEPS: JsonMetricSeps = JsonMetricSeps {
    bytes_in: b"]}},{\"name\":\"aurora.bytes_in_total\",\"description\":\"Total request payload bytes received from downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    bytes_out: b"]}},{\"name\":\"aurora.bytes_out_total\",\"description\":\"Total response payload bytes transmitted to downstream clients\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    comp_saved: b"]}},{\"name\":\"aurora.compression_bytes_saved_total\",\"description\":\"Total response payload bytes saved by egress compression\",\"unit\":\"By\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    up_retries: b"]}},{\"name\":\"aurora.upstream_retries_total\",\"description\":\"Total upstream peer retry attempts across completed requests\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    req_dur: b"]}},{\"name\":\"aurora.request_duration_nanoseconds\",\"description\":\"End-to-end HTTP request duration latency histogram\",\"unit\":\"ns\",\"histogram\":{\"aggregationTemporality\":2,\"dataPoints\":[",
    gw_dur: b"]}},{\"name\":\"aurora.gateway_duration_nanoseconds\",\"description\":\"Gateway processing overhead duration latency histogram\",\"unit\":\"ns\",\"histogram\":{\"aggregationTemporality\":2,\"dataPoints\":[",
    up_dur: b"]}},{\"name\":\"aurora.upstream_duration_nanoseconds\",\"description\":\"Upstream peer response duration latency histogram\",\"unit\":\"ns\",\"histogram\":{\"aggregationTemporality\":2,\"dataPoints\":[",
    ingress_rej: b"]}},{\"name\":\"aurora.ingress_rejected_total\",\"description\":\"Total requests terminated by Phase 1 ingress plugins\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    cache_hits: b"]}},{\"name\":\"aurora.cache_hits_total\",\"description\":\"Total Phase 1 HTTP cache hits\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    ffi_errs: b"]}},{\"name\":\"aurora.ffi_errors_total\",\"description\":\"Total FFI boundary errors and caught panics\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    reloads: b"]}},{\"name\":\"aurora.config_reloads_total\",\"description\":\"Total configuration reload cycles performed\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
    reload_errs: b"]}},{\"name\":\"aurora.config_reload_errors_total\",\"description\":\"Total failed configuration reload cycles\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":2,\"isMonotonic\":true,\"dataPoints\":[",
};

#[inline]
fn write_histogram_dp(
    buf: &mut Vec<u8>,
    start_ts_bytes: &[u8; 19],
    ts_bytes: &[u8; 19],
    hist: &LatencyHistogramSnapshot,
    bounds_tail: &[u8],
) {
    let disjoint = hist.disjoint_buckets();
    buf.extend_from_slice(b"{\"startTimeUnixNano\":\"");
    buf.extend_from_slice(start_ts_bytes);
    buf.extend_from_slice(b"\",\"timeUnixNano\":\"");
    buf.extend_from_slice(ts_bytes);
    buf.extend_from_slice(b"\",\"count\":\"");
    fast_write_u64(buf, hist.total());
    buf.extend_from_slice(b"\",\"sum\":");
    fast_write_u128(buf, hist.sum_ns);
    buf.extend_from_slice(b",\"bucketCounts\":[");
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

pub(in crate::background::metrics_exporter) struct OtlpJsonTemplate {
    seps: &'static JsonMetricSeps,
    root_header: Box<[u8]>,
}

impl OtlpJsonTemplate {
    pub(in crate::background::metrics_exporter) fn new(
        service_name: &str,
        temporality: OtlpTemporality,
    ) -> Self {
        let (agg, seps) = match temporality {
            OtlpTemporality::Delta => (b"1", &DELTA_SEPS),
            OtlpTemporality::Cumulative => (b"2", &CUMULATIVE_SEPS),
        };
        let mut root_header = Vec::with_capacity(512);
        root_header.extend_from_slice(b"{\"resourceMetrics\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"");
        write_json_escaped(&mut root_header, service_name.as_bytes());
        root_header.extend_from_slice(b"\"}},{\"key\":\"telemetry.sdk.name\",\"value\":{\"stringValue\":\"aurora-edge\"}},{\"key\":\"telemetry.sdk.language\",\"value\":{\"stringValue\":\"rust\"}}]},\"scopeMetrics\":[{\"scope\":{\"name\":\"aurora-edge\",\"version\":\"");
        root_header.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
        root_header.extend_from_slice(b"\"},\"metrics\":[{\"name\":\"aurora.http_requests_total\",\"description\":\"Total HTTP requests served partitioned by response source and status code\",\"unit\":\"1\",\"sum\":{\"aggregationTemporality\":");
        root_header.extend_from_slice(agg);
        root_header.extend_from_slice(b",\"isMonotonic\":true,\"dataPoints\":[");

        Self {
            seps,
            root_header: root_header.into_boxed_slice(),
        }
    }

    pub(in crate::background::metrics_exporter) fn format_into(
        &self,
        snapshot: &MetricsSnapshot,
        start_time_nanos: u64,
        buf: &mut Vec<u8>,
    ) {
        buf.clear();
        buf.reserve(8 * 1024);

        let now_nanos = if snapshot.captured_at_nanos > 0 {
            snapshot.captured_at_nanos as u128
        } else {
            aurora_engine::clock::now_unix_nanos() as u128
        };
        let effective_start_nanos = if start_time_nanos > 0 {
            start_time_nanos as u128
        } else {
            now_nanos
        };

        let mut start_ts_bytes = [0u8; 19];
        let mut ts_bytes = [0u8; 19];
        fast_format_ts_19digits_simd(effective_start_nanos, &mut start_ts_bytes);
        fast_format_ts_19digits_simd(now_nanos, &mut ts_bytes);

        let mut prefix_sum_first = [0u8; 89];
        prefix_sum_first[..22].copy_from_slice(b"{\"startTimeUnixNano\":\"");
        prefix_sum_first[22..41].copy_from_slice(&start_ts_bytes);
        prefix_sum_first[41..59].copy_from_slice(b"\",\"timeUnixNano\":\"");
        prefix_sum_first[59..78].copy_from_slice(&ts_bytes);
        prefix_sum_first[78..89].copy_from_slice(b"\",\"asInt\":\"");

        let mut prefix_sum_next = [0u8; 90];
        prefix_sum_next[0] = b',';
        prefix_sum_next[1..90].copy_from_slice(&prefix_sum_first);

        let mut prefix_gauge = [0u8; 47];
        prefix_gauge[..17].copy_from_slice(b"{\"timeUnixNano\":\"");
        prefix_gauge[17..36].copy_from_slice(&ts_bytes);
        prefix_gauge[36..47].copy_from_slice(b"\",\"asInt\":\"");

        let gw = &snapshot.gateway;
        let seps = self.seps;

        buf.extend_from_slice(&self.root_header);
        let mut first = true;
        for (source, attr_prefix) in [
            (ResponseSource::Gateway, ATTR_GATEWAY_STATUS_PREFIX),
            (ResponseSource::Upstream, ATTR_UPSTREAM_STATUS_PREFIX),
        ] {
            gw.for_each_status(source, |code, count| {
                if first {
                    buf.extend_from_slice(&prefix_sum_first);
                    first = false;
                } else {
                    buf.extend_from_slice(&prefix_sum_next);
                }
                fast_write_u64(buf, count);
                buf.extend_from_slice(attr_prefix);
                if code > 0 {
                    fast_write_u64(buf, code as u64);
                } else {
                    buf.extend_from_slice(b"other");
                }
                buf.extend_from_slice(ATTR_STATUS_SUFFIX);
            });
        }

        for &(sep, val) in &[
            (seps.bytes_in, gw.bytes_in),
            (seps.bytes_out, gw.bytes_out),
            (seps.comp_saved, gw.compression_bytes_saved),
            (seps.up_retries, gw.upstream_retries),
        ] {
            buf.extend_from_slice(sep);
            buf.extend_from_slice(&prefix_sum_first);
            fast_write_u64(buf, val);
            buf.extend_from_slice(SCALAR_DP_TAIL);
        }

        buf.extend_from_slice(seps.req_dur);
        write_histogram_dp(
            buf,
            &start_ts_bytes,
            &ts_bytes,
            &gw.request_duration,
            HIST_MS_BOUNDS_TAIL,
        );

        buf.extend_from_slice(seps.gw_dur);
        write_histogram_dp(
            buf,
            &start_ts_bytes,
            &ts_bytes,
            &gw.gateway_duration,
            HIST_GW_BOUNDS_TAIL,
        );

        buf.extend_from_slice(seps.up_dur);
        write_histogram_dp(
            buf,
            &start_ts_bytes,
            &ts_bytes,
            &gw.upstream_duration,
            HIST_MS_BOUNDS_TAIL,
        );

        for &(sep, val, is_gauge) in &[
            (SEP_IN_FLIGHT, snapshot.global.requests_in_flight, true),
            (seps.ingress_rej, snapshot.global.ingress_rejected_total, false),
            (seps.cache_hits, snapshot.global.cache_hits_total, false),
            (seps.ffi_errs, snapshot.global.ffi_errors_total, false),
            (seps.reloads, snapshot.global.config_reloads_total, false),
            (seps.reload_errs, snapshot.global.config_reload_errors, false),
            (SEP_ACTIVE_GEN, snapshot.global.active_generation, true),
        ] {
            buf.extend_from_slice(sep);
            buf.extend_from_slice(if is_gauge {
                &prefix_gauge
            } else {
                &prefix_sum_first
            });
            fast_write_u64(buf, val);
            buf.extend_from_slice(SCALAR_DP_TAIL);
        }

        buf.extend_from_slice(ROOT_FOOTER);
    }

    #[cfg(test)]
    fn format(&self, snapshot: &MetricsSnapshot, start_time_nanos: u64) -> String {
        let mut buf = Vec::with_capacity(8 * 1024);
        self.format_into(snapshot, start_time_nanos, &mut buf);
        // SAFETY: Output comprises valid ASCII JSON fragments and JSON-escaped valid UTF-8 `service_name`.
        unsafe { String::from_utf8_unchecked(buf) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};
    use std::sync::Arc;

    #[test]
    fn format_json() {
        let store = Arc::new(MetricsStore::with_cores(2));
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                http_status: 200,
                source: ResponseSource::Upstream,
                upstream_retries: 2,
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
                http_status: 429,
                source: ResponseSource::Gateway,
                upstream_retries: 0,
                bytes_in: 10,
                bytes_out: 20,
                request_duration_ns: 3_000_000,
                gateway_duration_ns: 3_000_000,
                upstream_duration_ns: 0,
            },
        );
        store.slot_on_core(0).compression_bytes_saved(128);
        store.slot_on_core(1).ffi_error();
        store.global().request_enter();
        store.global().config_reload();
        store.global().set_active_generation(9);

        let snap1 = store.snapshot();
        let delta = snap1.delta_since(&MetricsSnapshot::zero());
        let start_ns = snap1.captured_at_nanos.saturating_sub(1_000_000_000);
        let tpl = OtlpJsonTemplate::new("test-service", OtlpTemporality::Delta);
        let json_str = tpl.format(&delta, start_ns);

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
        assert_eq!(off_metrics.len(), 15);
        assert_eq!(off_metrics[0].name, "aurora.http_requests_total");
        assert_eq!(off_metrics[1].name, "aurora.bytes_in_total");
        assert_eq!(off_metrics[2].name, "aurora.bytes_out_total");
        assert_eq!(off_metrics[3].name, "aurora.compression_bytes_saved_total");
        assert_eq!(off_metrics[4].name, "aurora.upstream_retries_total");
        assert_eq!(off_metrics[5].name, "aurora.request_duration_nanoseconds");
        assert_eq!(off_metrics[5].unit, "ns");
        assert_eq!(off_metrics[6].name, "aurora.gateway_duration_nanoseconds");
        assert_eq!(off_metrics[6].unit, "ns");
        assert_eq!(off_metrics[7].name, "aurora.upstream_duration_nanoseconds");
        assert_eq!(off_metrics[7].unit, "ns");
        assert_eq!(off_metrics[8].name, "aurora.requests_in_flight");
        assert_eq!(off_metrics[9].name, "aurora.ingress_rejected_total");
        assert_eq!(off_metrics[10].name, "aurora.cache_hits_total");
        assert_eq!(off_metrics[11].name, "aurora.ffi_errors_total");
        assert_eq!(off_metrics[12].name, "aurora.config_reloads_total");
        assert_eq!(off_metrics[13].name, "aurora.config_reload_errors_total");
        assert_eq!(off_metrics[14].name, "aurora.active_generation");

        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum(sum)) =
            &off_metrics[0].data
        {
            assert_eq!(sum.aggregation_temporality, 1);
            assert_eq!(sum.data_points.len(), 2);
            assert_eq!(sum.data_points[0].start_time_unix_nano, start_ns);
            assert_eq!(sum.data_points[0].attributes[0].key, "source");
            assert_eq!(
                sum.data_points[0].attributes[1].key,
                "http.response.status_code"
            );
        } else {
            panic!("Expected Sum metric");
        }

        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Histogram(hist)) =
            &off_metrics[7].data
        {
            assert_eq!(hist.data_points[0].start_time_unix_nano, start_ns);
            assert_eq!(hist.data_points[0].count, 1);
            assert_eq!(hist.data_points[0].sum, Some(800_000.0));
            assert_eq!(hist.data_points[0].bucket_counts, vec![1, 0, 0, 0, 0, 0, 0]);
            assert_eq!(
                hist.data_points[0].explicit_bounds,
                vec![
                    1_000_000.0,
                    5_000_000.0,
                    10_000_000.0,
                    50_000_000.0,
                    250_000_000.0,
                    1_000_000_000.0
                ]
            );
        } else {
            panic!("Expected upstream Histogram metric");
        }
    }
}
