//! Pre-baked Line Prefix Skeletons & OpenMetrics Text Formatter (`prometheus_exporter::template`).
//!
//! ```text
//!   [Initialization: PrometheusTemplate::new()]
//!     '-- Pre-bakes static HELP/TYPE headers + velda_requests_total{internal_status="..."}
//!
//!   [Runtime: format_snapshot_into(snapshot, buf, max_bytes)]
//!     |-- velda_http_requests_total{source="gateway|upstream",status_class="2xx..5xx"}
//!     |-- velda_requests_total{internal_status="..."}  [bit-scan status_mask]
//!     |-- velda_bytes_in_total / velda_bytes_out_total
//!     |-- velda_{request,gateway,upstream}_duration_seconds_{bucket,count}
//!     '-- 6 GlobalSnapshot gauges/counters
//! ```

use std::sync::LazyLock;

use aurora_engine::lut::InternalStatus;
use aurora_engine::lut::decimal::fast_write_u64;
use aurora_observability::{LatencyHistogramSnapshot, MetricsSnapshot};

use crate::error::PluginError;

// ============================================================================
// Static Metric Family Documentation, Type Headers & Line Prefixes
// ============================================================================

const HELP_TYPE_HTTP_REQUESTS: &[u8] = b"\
# HELP velda_http_requests_total Total HTTP requests served partitioned by response source and status class.\n\
# TYPE velda_http_requests_total counter\n";

const PREFIX_HTTP_GW_2XX: &[u8] = b"velda_http_requests_total{source=\"gateway\",status_class=\"2xx\"} ";
const PREFIX_HTTP_GW_3XX: &[u8] = b"velda_http_requests_total{source=\"gateway\",status_class=\"3xx\"} ";
const PREFIX_HTTP_GW_4XX: &[u8] = b"velda_http_requests_total{source=\"gateway\",status_class=\"4xx\"} ";
const PREFIX_HTTP_GW_5XX: &[u8] = b"velda_http_requests_total{source=\"gateway\",status_class=\"5xx\"} ";
const PREFIX_HTTP_UP_2XX: &[u8] = b"velda_http_requests_total{source=\"upstream\",status_class=\"2xx\"} ";
const PREFIX_HTTP_UP_3XX: &[u8] = b"velda_http_requests_total{source=\"upstream\",status_class=\"3xx\"} ";
const PREFIX_HTTP_UP_4XX: &[u8] = b"velda_http_requests_total{source=\"upstream\",status_class=\"4xx\"} ";
const PREFIX_HTTP_UP_5XX: &[u8] = b"velda_http_requests_total{source=\"upstream\",status_class=\"5xx\"} ";

const HELP_TYPE_REQUESTS_TOTAL: &[u8] = b"\
# HELP velda_requests_total Total gateway requests processed by canonical internal outcome.\n\
# TYPE velda_requests_total counter\n";

const SKELETON_BYTES_IN: &[u8] = b"\
# HELP velda_bytes_in_total Total request payload bytes received from downstream clients.\n\
# TYPE velda_bytes_in_total counter\n\
velda_bytes_in_total ";

const SKELETON_BYTES_OUT: &[u8] = b"\
# HELP velda_bytes_out_total Total response payload bytes transmitted to downstream clients.\n\
# TYPE velda_bytes_out_total counter\n\
velda_bytes_out_total ";

const HELP_TYPE_REQUEST_DURATION: &[u8] = b"\
# HELP velda_request_duration_seconds End-to-end HTTP request duration latency histogram in seconds.\n\
# TYPE velda_request_duration_seconds histogram\n";

const REQ_DUR_BUCKETS: [&[u8]; 7] = [
    b"velda_request_duration_seconds_bucket{le=\"0.001\"} ",
    b"velda_request_duration_seconds_bucket{le=\"0.005\"} ",
    b"velda_request_duration_seconds_bucket{le=\"0.01\"} ",
    b"velda_request_duration_seconds_bucket{le=\"0.05\"} ",
    b"velda_request_duration_seconds_bucket{le=\"0.25\"} ",
    b"velda_request_duration_seconds_bucket{le=\"1.0\"} ",
    b"velda_request_duration_seconds_bucket{le=\"+Inf\"} ",
];
const REQ_DUR_COUNT: &[u8] = b"velda_request_duration_seconds_count ";

const HELP_TYPE_GATEWAY_DURATION: &[u8] = b"\
# HELP velda_gateway_duration_seconds Gateway processing overhead duration latency histogram in seconds.\n\
# TYPE velda_gateway_duration_seconds histogram\n";

const GW_DUR_BUCKETS: [&[u8]; 7] = [
    b"velda_gateway_duration_seconds_bucket{le=\"0.0001\"} ",
    b"velda_gateway_duration_seconds_bucket{le=\"0.0005\"} ",
    b"velda_gateway_duration_seconds_bucket{le=\"0.001\"} ",
    b"velda_gateway_duration_seconds_bucket{le=\"0.005\"} ",
    b"velda_gateway_duration_seconds_bucket{le=\"0.01\"} ",
    b"velda_gateway_duration_seconds_bucket{le=\"0.05\"} ",
    b"velda_gateway_duration_seconds_bucket{le=\"+Inf\"} ",
];
const GW_DUR_COUNT: &[u8] = b"velda_gateway_duration_seconds_count ";

const HELP_TYPE_UPSTREAM_DURATION: &[u8] = b"\
# HELP velda_upstream_duration_seconds Upstream peer response duration latency histogram in seconds.\n\
# TYPE velda_upstream_duration_seconds histogram\n";

const UP_DUR_BUCKETS: [&[u8]; 7] = [
    b"velda_upstream_duration_seconds_bucket{le=\"0.001\"} ",
    b"velda_upstream_duration_seconds_bucket{le=\"0.005\"} ",
    b"velda_upstream_duration_seconds_bucket{le=\"0.01\"} ",
    b"velda_upstream_duration_seconds_bucket{le=\"0.05\"} ",
    b"velda_upstream_duration_seconds_bucket{le=\"0.25\"} ",
    b"velda_upstream_duration_seconds_bucket{le=\"1.0\"} ",
    b"velda_upstream_duration_seconds_bucket{le=\"+Inf\"} ",
];
const UP_DUR_COUNT: &[u8] = b"velda_upstream_duration_seconds_count ";

// Global L7 & Control-Plane Skeletons
const SKELETON_REQUESTS_IN_FLIGHT: &[u8] = b"\
# HELP velda_requests_in_flight Current number of HTTP requests in flight.\n\
# TYPE velda_requests_in_flight gauge\n\
velda_requests_in_flight ";

const SKELETON_INGRESS_REJECTED: &[u8] = b"\
# HELP velda_ingress_rejected_total Total requests terminated by Phase 1 ingress plugins.\n\
# TYPE velda_ingress_rejected_total counter\n\
velda_ingress_rejected_total ";

const SKELETON_CACHE_HITS: &[u8] = b"\
# HELP velda_cache_hits_total Total Phase 1 HTTP cache hits.\n\
# TYPE velda_cache_hits_total counter\n\
velda_cache_hits_total ";

const SKELETON_CONFIG_RELOADS: &[u8] = b"\
# HELP velda_config_reloads_total Total configuration reload cycles performed.\n\
# TYPE velda_config_reloads_total counter\n\
velda_config_reloads_total ";

const SKELETON_CONFIG_ERRORS: &[u8] = b"\
# HELP velda_config_reload_errors_total Total failed configuration reload cycles.\n\
# TYPE velda_config_reload_errors_total counter\n\
velda_config_reload_errors_total ";

const SKELETON_ACTIVE_GENERATION: &[u8] = b"\
# HELP velda_active_generation Active compiled gateway bundle generation.\n\
# TYPE velda_active_generation gauge\n\
velda_active_generation ";

#[inline(always)]
fn write_metric_u64(buf: &mut Vec<u8>, prefix: &[u8], val: u64) {
    buf.extend_from_slice(prefix);
    fast_write_u64(buf, val);
    buf.push(b'\n');
}

#[inline]
fn write_histogram(
    buf: &mut Vec<u8>,
    header: &[u8],
    bucket_prefixes: &[&[u8]; 7],
    count_prefix: &[u8],
    hist: &LatencyHistogramSnapshot,
) {
    let total = hist.total();
    buf.extend_from_slice(header);
    write_metric_u64(buf, bucket_prefixes[0], hist.le_b0);
    write_metric_u64(buf, bucket_prefixes[1], hist.le_b1);
    write_metric_u64(buf, bucket_prefixes[2], hist.le_b2);
    write_metric_u64(buf, bucket_prefixes[3], hist.le_b3);
    write_metric_u64(buf, bucket_prefixes[4], hist.le_b4);
    write_metric_u64(buf, bucket_prefixes[5], hist.le_b5);
    write_metric_u64(buf, bucket_prefixes[6], total);
    write_metric_u64(buf, count_prefix, total);
}

/// Immutable pre-baked template for Prometheus / OpenMetrics serialization.
pub struct PrometheusTemplate {
    status_requests: Box<[Box<[u8]>]>,
}

impl Default for PrometheusTemplate {
    fn default() -> Self {
        Self::new()
    }
}

impl PrometheusTemplate {
    /// Constructs and pre-bakes all `InternalStatus` label prefix skeletons.
    pub fn new() -> Self {
        let status_requests = InternalStatus::ALL
            .iter()
            .map(|status| {
                let name = status.as_str();
                format!("velda_requests_total{{internal_status=\"{name}\"}} ")
                    .into_bytes()
                    .into_boxed_slice()
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { status_requests }
    }

    /// Renders a [`MetricsSnapshot`] directly into a pre-allocated byte buffer.
    ///
    /// # Errors
    /// Returns [`PluginError::BufferOverflow`] if formatted output exceeds `max_buffer_size_bytes`.
    pub fn format_snapshot_into(
        &self,
        snapshot: &MetricsSnapshot,
        buf: &mut Vec<u8>,
        max_buffer_size_bytes: usize,
    ) -> Result<(), PluginError> {
        buf.clear();
        buf.reserve(4096);

        let gw = &snapshot.gateway;

        // 1. HTTP requests by response source & status class
        buf.extend_from_slice(HELP_TYPE_HTTP_REQUESTS);
        write_metric_u64(buf, PREFIX_HTTP_GW_2XX, gw.http_gateway_2xx);
        write_metric_u64(buf, PREFIX_HTTP_GW_3XX, gw.http_gateway_3xx);
        write_metric_u64(buf, PREFIX_HTTP_GW_4XX, gw.http_gateway_4xx);
        write_metric_u64(buf, PREFIX_HTTP_GW_5XX, gw.http_gateway_5xx);
        write_metric_u64(buf, PREFIX_HTTP_UP_2XX, gw.http_upstream_2xx);
        write_metric_u64(buf, PREFIX_HTTP_UP_3XX, gw.http_upstream_3xx);
        write_metric_u64(buf, PREFIX_HTTP_UP_4XX, gw.http_upstream_4xx);
        write_metric_u64(buf, PREFIX_HTTP_UP_5XX, gw.http_upstream_5xx);

        // 2. Gateway internal outcomes (sparse bitmask scan)
        buf.extend_from_slice(HELP_TYPE_REQUESTS_TOTAL);
        let mut mask = gw.status_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(prefix) = self.status_requests.get(idx) {
                write_metric_u64(buf, prefix, gw.status_counts[idx]);
            }
        }

        // 3. Bandwidth counters
        write_metric_u64(buf, SKELETON_BYTES_IN, gw.bytes_in);
        write_metric_u64(buf, SKELETON_BYTES_OUT, gw.bytes_out);

        // 4. 3-Layer latency histograms
        write_histogram(
            buf,
            HELP_TYPE_REQUEST_DURATION,
            &REQ_DUR_BUCKETS,
            REQ_DUR_COUNT,
            &gw.request_duration,
        );
        write_histogram(
            buf,
            HELP_TYPE_GATEWAY_DURATION,
            &GW_DUR_BUCKETS,
            GW_DUR_COUNT,
            &gw.gateway_duration,
        );
        write_histogram(
            buf,
            HELP_TYPE_UPSTREAM_DURATION,
            &UP_DUR_BUCKETS,
            UP_DUR_COUNT,
            &gw.upstream_duration,
        );

        // 5. Global L7 & control-plane metrics
        write_metric_u64(
            buf,
            SKELETON_REQUESTS_IN_FLIGHT,
            snapshot.global.requests_in_flight,
        );
        write_metric_u64(
            buf,
            SKELETON_INGRESS_REJECTED,
            snapshot.global.ingress_rejected_total,
        );
        write_metric_u64(buf, SKELETON_CACHE_HITS, snapshot.global.cache_hits_total);
        write_metric_u64(
            buf,
            SKELETON_CONFIG_RELOADS,
            snapshot.global.config_reloads_total,
        );
        write_metric_u64(
            buf,
            SKELETON_CONFIG_ERRORS,
            snapshot.global.config_reload_errors,
        );
        write_metric_u64(
            buf,
            SKELETON_ACTIVE_GENERATION,
            snapshot.global.active_generation,
        );

        if buf.len() > max_buffer_size_bytes {
            return Err(PluginError::BufferOverflow(max_buffer_size_bytes / 1024));
        }

        Ok(())
    }

    /// Renders a [`MetricsSnapshot`] into the provided reusable String buffer.
    pub fn format_snapshot_string(
        &self,
        snapshot: &MetricsSnapshot,
        buffer: &mut String,
        max_buffer_size_bytes: usize,
    ) -> Result<(), PluginError> {
        buffer.clear();
        buffer.reserve(4096);

        // SAFETY: All appended bytes are strictly valid ASCII (Prometheus headers, prefixes, digits, and \n)
        let buf = unsafe { buffer.as_mut_vec() };
        self.format_snapshot_into(snapshot, buf, max_buffer_size_bytes)
    }
}

static GLOBAL_TEMPLATE: LazyLock<PrometheusTemplate> = LazyLock::new(PrometheusTemplate::new);

/// Renders a [`MetricsSnapshot`] into the provided reusable String buffer using the pre-baked global template.
///
/// # Errors
/// Returns [`PluginError::BufferOverflow`] if the formatted output exceeds `max_buffer_size_bytes`.
pub fn format_snapshot(
    snapshot: &MetricsSnapshot,
    buffer: &mut String,
    max_buffer_size_bytes: usize,
) -> Result<(), PluginError> {
    GLOBAL_TEMPLATE.format_snapshot_string(snapshot, buffer, max_buffer_size_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};

    #[test]
    fn test_format_snapshot_structure() {
        let store = MetricsStore::with_cores(2);
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                internal_status: InternalStatus::Completed,
                http_status: 200,
                source: ResponseSource::Upstream,
                bytes_in: 100,
                bytes_out: 200,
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
                bytes_in: 50,
                bytes_out: 30,
                request_duration_ns: 2_000_000,
                gateway_duration_ns: 2_000_000,
                upstream_duration_ns: 0,
            },
        );
        store.global().request_enter();
        store.global().ingress_reject();
        store.global().cache_hit();
        store.global().config_reload();
        store.global().config_reload_error();
        store.global().set_active_generation(42);

        let snapshot = store.snapshot();
        let mut buffer = String::with_capacity(8 * 1024);
        format_snapshot(&snapshot, &mut buffer, 1024 * 1024).expect("Formatting should succeed");

        assert!(buffer.contains(r#"velda_http_requests_total{source="upstream",status_class="2xx"} 1"#));
        assert!(buffer.contains(r#"velda_http_requests_total{source="gateway",status_class="4xx"} 1"#));
        assert!(buffer.contains(r#"velda_http_requests_total{source="gateway",status_class="5xx"} 0"#));
        assert!(buffer.contains(r#"velda_requests_total{internal_status="completed"} 1"#));
        assert!(buffer.contains(r#"velda_requests_total{internal_status="rate_limited"} 1"#));
        assert!(!buffer.contains(r#"internal_status="pool_exhausted""#));
        assert!(buffer.contains("velda_bytes_in_total 150"));
        assert!(buffer.contains("velda_bytes_out_total 230"));
        assert!(buffer.contains(r#"velda_request_duration_seconds_bucket{le="0.001"} 1"#));
        assert!(buffer.contains(r#"velda_request_duration_seconds_bucket{le="+Inf"} 2"#));
        assert!(buffer.contains("velda_request_duration_seconds_count 2"));
        assert!(buffer.contains(r#"velda_gateway_duration_seconds_bucket{le="0.0005"} 1"#));
        assert!(buffer.contains("velda_gateway_duration_seconds_count 2"));
        assert!(buffer.contains(r#"velda_upstream_duration_seconds_bucket{le="0.001"} 1"#));
        assert!(buffer.contains("velda_upstream_duration_seconds_count 1"));
        assert!(buffer.contains("velda_requests_in_flight 1"));
        assert!(buffer.contains("velda_ingress_rejected_total 1"));
        assert!(buffer.contains("velda_cache_hits_total 1"));
        assert!(buffer.contains("velda_config_reloads_total 1"));
        assert!(buffer.contains("velda_config_reload_errors_total 1"));
        assert!(buffer.contains("velda_active_generation 42"));
    }

    #[test]
    fn test_format_snapshot_overflow_guard() {
        let store = MetricsStore::new();
        let snapshot = store.snapshot();
        let mut buffer = String::with_capacity(128);

        let err = format_snapshot(&snapshot, &mut buffer, 100).expect_err("Should overflow");
        assert!(matches!(err, PluginError::BufferOverflow(_)));
    }

    #[test]
    fn test_format_into_vec_matches_string() {
        let store = MetricsStore::new();
        let snapshot = store.snapshot();
        let template = PrometheusTemplate::new();

        let mut buf_vec = Vec::new();
        template
            .format_snapshot_into(&snapshot, &mut buf_vec, 1024 * 1024)
            .unwrap();

        let mut buf_str = String::new();
        template
            .format_snapshot_string(&snapshot, &mut buf_str, 1024 * 1024)
            .unwrap();

        assert_eq!(buf_vec, buf_str.as_bytes());
    }
}
