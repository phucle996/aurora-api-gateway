//! Pre-baked Line Prefix Skeletons & OpenMetrics Text Formatter (`prometheus_exporter::template`).
//!
//! ```text
//!   [Runtime: format_snapshot_into(snapshot, buf, max_bytes)]
//!     |-- aurora_http_requests_total{source="gateway|upstream",code="100..599|other"} [bit-scan]
//!     |-- aurora_bytes_in_total / aurora_bytes_out_total / aurora_compression_bytes_saved_total
//!     |-- aurora_upstream_retries_total
//!     |-- aurora_{request,gateway,upstream}_duration_nanoseconds_{bucket,sum,count}
//!     '-- 7 GlobalSnapshot gauges/counters (incl. aurora_ffi_errors_total)
//! ```

use std::sync::LazyLock;

use aurora_engine::lut::decimal::{fast_write_u64, fast_write_u128};
use aurora_observability::{LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource};

use crate::error::PluginError;

// ============================================================================
// Static Metric Family Documentation, Type Headers & Line Prefixes
// ============================================================================

const HELP_TYPE_HTTP_REQUESTS: &[u8] = b"\
# HELP aurora_http_requests_total Total HTTP requests served partitioned by response source and status code.\n\
# TYPE aurora_http_requests_total counter\n";

const PREFIX_HTTP_GATEWAY: &[u8] = b"aurora_http_requests_total{source=\"gateway\",code=\"";
const PREFIX_HTTP_UPSTREAM: &[u8] = b"aurora_http_requests_total{source=\"upstream\",code=\"";

const SKELETON_BYTES_IN: &[u8] = b"\
# HELP aurora_bytes_in_total Total request payload bytes received from downstream clients.\n\
# TYPE aurora_bytes_in_total counter\n\
aurora_bytes_in_total ";

const SKELETON_BYTES_OUT: &[u8] = b"\
# HELP aurora_bytes_out_total Total response payload bytes transmitted to downstream clients.\n\
# TYPE aurora_bytes_out_total counter\n\
aurora_bytes_out_total ";

const SKELETON_COMPRESSION_BYTES_SAVED: &[u8] = b"\
# HELP aurora_compression_bytes_saved_total Total response payload bytes saved by egress compression.\n\
# TYPE aurora_compression_bytes_saved_total counter\n\
aurora_compression_bytes_saved_total ";

const SKELETON_UPSTREAM_RETRIES: &[u8] = b"\
# HELP aurora_upstream_retries_total Total upstream peer retry attempts across completed requests.\n\
# TYPE aurora_upstream_retries_total counter\n\
aurora_upstream_retries_total ";

const HELP_TYPE_REQUEST_DURATION: &[u8] = b"\
# HELP aurora_request_duration_nanoseconds End-to-end HTTP request duration latency histogram in nanoseconds.\n\
# TYPE aurora_request_duration_nanoseconds histogram\n";

const REQ_DUR_BUCKETS: [&[u8]; 7] = [
    b"aurora_request_duration_nanoseconds_bucket{le=\"1000000\"} ",
    b"aurora_request_duration_nanoseconds_bucket{le=\"5000000\"} ",
    b"aurora_request_duration_nanoseconds_bucket{le=\"10000000\"} ",
    b"aurora_request_duration_nanoseconds_bucket{le=\"50000000\"} ",
    b"aurora_request_duration_nanoseconds_bucket{le=\"250000000\"} ",
    b"aurora_request_duration_nanoseconds_bucket{le=\"1000000000\"} ",
    b"aurora_request_duration_nanoseconds_bucket{le=\"+Inf\"} ",
];
const REQ_DUR_SUM: &[u8] = b"aurora_request_duration_nanoseconds_sum ";
const REQ_DUR_COUNT: &[u8] = b"aurora_request_duration_nanoseconds_count ";

const HELP_TYPE_GATEWAY_DURATION: &[u8] = b"\
# HELP aurora_gateway_duration_nanoseconds Gateway processing overhead duration latency histogram in nanoseconds.\n\
# TYPE aurora_gateway_duration_nanoseconds histogram\n";

const GW_DUR_BUCKETS: [&[u8]; 7] = [
    b"aurora_gateway_duration_nanoseconds_bucket{le=\"100000\"} ",
    b"aurora_gateway_duration_nanoseconds_bucket{le=\"500000\"} ",
    b"aurora_gateway_duration_nanoseconds_bucket{le=\"1000000\"} ",
    b"aurora_gateway_duration_nanoseconds_bucket{le=\"5000000\"} ",
    b"aurora_gateway_duration_nanoseconds_bucket{le=\"10000000\"} ",
    b"aurora_gateway_duration_nanoseconds_bucket{le=\"50000000\"} ",
    b"aurora_gateway_duration_nanoseconds_bucket{le=\"+Inf\"} ",
];
const GW_DUR_SUM: &[u8] = b"aurora_gateway_duration_nanoseconds_sum ";
const GW_DUR_COUNT: &[u8] = b"aurora_gateway_duration_nanoseconds_count ";

const HELP_TYPE_UPSTREAM_DURATION: &[u8] = b"\
# HELP aurora_upstream_duration_nanoseconds Upstream peer response duration latency histogram in nanoseconds.\n\
# TYPE aurora_upstream_duration_nanoseconds histogram\n";

const UP_DUR_BUCKETS: [&[u8]; 7] = [
    b"aurora_upstream_duration_nanoseconds_bucket{le=\"1000000\"} ",
    b"aurora_upstream_duration_nanoseconds_bucket{le=\"5000000\"} ",
    b"aurora_upstream_duration_nanoseconds_bucket{le=\"10000000\"} ",
    b"aurora_upstream_duration_nanoseconds_bucket{le=\"50000000\"} ",
    b"aurora_upstream_duration_nanoseconds_bucket{le=\"250000000\"} ",
    b"aurora_upstream_duration_nanoseconds_bucket{le=\"1000000000\"} ",
    b"aurora_upstream_duration_nanoseconds_bucket{le=\"+Inf\"} ",
];
const UP_DUR_SUM: &[u8] = b"aurora_upstream_duration_nanoseconds_sum ";
const UP_DUR_COUNT: &[u8] = b"aurora_upstream_duration_nanoseconds_count ";

// Global L7 & Control-Plane Skeletons
const SKELETON_REQUESTS_IN_FLIGHT: &[u8] = b"\
# HELP aurora_requests_in_flight Current number of HTTP requests in flight.\n\
# TYPE aurora_requests_in_flight gauge\n\
aurora_requests_in_flight ";

const SKELETON_INGRESS_REJECTED: &[u8] = b"\
# HELP aurora_ingress_rejected_total Total requests terminated by Phase 1 ingress plugins.\n\
# TYPE aurora_ingress_rejected_total counter\n\
aurora_ingress_rejected_total ";

const SKELETON_CACHE_HITS: &[u8] = b"\
# HELP aurora_cache_hits_total Total Phase 1 HTTP cache hits.\n\
# TYPE aurora_cache_hits_total counter\n\
aurora_cache_hits_total ";

const SKELETON_FFI_ERRORS: &[u8] = b"\
# HELP aurora_ffi_errors_total Total FFI boundary errors and caught panics.\n\
# TYPE aurora_ffi_errors_total counter\n\
aurora_ffi_errors_total ";

const SKELETON_CONFIG_RELOADS: &[u8] = b"\
# HELP aurora_config_reloads_total Total configuration reload cycles performed.\n\
# TYPE aurora_config_reloads_total counter\n\
aurora_config_reloads_total ";

const SKELETON_CONFIG_ERRORS: &[u8] = b"\
# HELP aurora_config_reload_errors_total Total failed configuration reload cycles.\n\
# TYPE aurora_config_reload_errors_total counter\n\
aurora_config_reload_errors_total ";

const SKELETON_ACTIVE_GENERATION: &[u8] = b"\
# HELP aurora_active_generation Active compiled gateway bundle generation.\n\
# TYPE aurora_active_generation gauge\n\
aurora_active_generation ";

#[inline(always)]
fn write_metric_u64(buf: &mut Vec<u8>, prefix: &[u8], val: u64) {
    buf.extend_from_slice(prefix);
    fast_write_u64(buf, val);
    buf.push(b'\n');
}

#[inline(always)]
fn write_metric_u128(buf: &mut Vec<u8>, prefix: &[u8], val: u128) {
    buf.extend_from_slice(prefix);
    fast_write_u128(buf, val);
    buf.push(b'\n');
}

#[inline]
fn write_histogram(
    buf: &mut Vec<u8>,
    header: &[u8],
    bucket_prefixes: &[&[u8]; 7],
    sum_prefix: &[u8],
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
    write_metric_u128(buf, sum_prefix, hist.sum_ns);
    write_metric_u64(buf, count_prefix, total);
}

/// Immutable template for Prometheus / OpenMetrics serialization.
pub struct PrometheusTemplate;

impl Default for PrometheusTemplate {
    fn default() -> Self {
        Self::new()
    }
}

impl PrometheusTemplate {
    /// Constructs a [`PrometheusTemplate`].
    pub fn new() -> Self {
        Self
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

        // 1. Exact HTTP status counts partitioned by response source (sparse bit-scan)
        buf.extend_from_slice(HELP_TYPE_HTTP_REQUESTS);
        for (source, prefix) in [
            (ResponseSource::Gateway, PREFIX_HTTP_GATEWAY),
            (ResponseSource::Upstream, PREFIX_HTTP_UPSTREAM),
        ] {
            gw.for_each_status(source, |code, count| {
                buf.extend_from_slice(prefix);
                if code > 0 {
                    fast_write_u64(buf, code as u64);
                } else {
                    buf.extend_from_slice(b"other");
                }
                buf.extend_from_slice(b"\"} ");
                fast_write_u64(buf, count);
                buf.push(b'\n');
            });
        }

        // 2. Bandwidth, compression savings & upstream retries
        write_metric_u64(buf, SKELETON_BYTES_IN, gw.bytes_in);
        write_metric_u64(buf, SKELETON_BYTES_OUT, gw.bytes_out);
        write_metric_u64(
            buf,
            SKELETON_COMPRESSION_BYTES_SAVED,
            gw.compression_bytes_saved,
        );
        write_metric_u64(buf, SKELETON_UPSTREAM_RETRIES, gw.upstream_retries);

        // 4. 3-Layer latency histograms
        write_histogram(
            buf,
            HELP_TYPE_REQUEST_DURATION,
            &REQ_DUR_BUCKETS,
            REQ_DUR_SUM,
            REQ_DUR_COUNT,
            &gw.request_duration,
        );
        write_histogram(
            buf,
            HELP_TYPE_GATEWAY_DURATION,
            &GW_DUR_BUCKETS,
            GW_DUR_SUM,
            GW_DUR_COUNT,
            &gw.gateway_duration,
        );
        write_histogram(
            buf,
            HELP_TYPE_UPSTREAM_DURATION,
            &UP_DUR_BUCKETS,
            UP_DUR_SUM,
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
        write_metric_u64(buf, SKELETON_FFI_ERRORS, snapshot.global.ffi_errors_total);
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
                http_status: 200,
                source: ResponseSource::Upstream,
                upstream_retries: 2,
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
                http_status: 429,
                source: ResponseSource::Gateway,
                upstream_retries: 0,
                bytes_in: 50,
                bytes_out: 30,
                request_duration_ns: 2_000_000,
                gateway_duration_ns: 2_000_000,
                upstream_duration_ns: 0,
            },
        );
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
                http_status: 700,
                source: ResponseSource::Upstream,
                upstream_retries: 1,
                bytes_in: 0,
                bytes_out: 0,
                request_duration_ns: 100_000,
                gateway_duration_ns: 50_000,
                upstream_duration_ns: 50_000,
            },
        );
        store.slot_on_core(0).compression_bytes_saved(512);
        store.slot_on_core(1).ffi_error();
        store.global().request_enter();
        store.global().ingress_reject();
        store.global().cache_hit();
        store.global().config_reload();
        store.global().config_reload_error();
        store.global().set_active_generation(42);

        let snapshot = store.snapshot();
        let mut buffer = String::with_capacity(8 * 1024);
        format_snapshot(&snapshot, &mut buffer, 1024 * 1024).expect("Formatting should succeed");

        assert!(buffer.contains(r#"aurora_http_requests_total{source="upstream",code="200"} 1"#));
        assert!(buffer.contains(r#"aurora_http_requests_total{source="upstream",code="other"} 1"#));
        assert!(buffer.contains(r#"aurora_http_requests_total{source="gateway",code="429"} 1"#));
        assert!(!buffer.contains("aurora_requests_total"));
        assert!(!buffer.contains("status_class"));
        assert!(!buffer.contains("internal_status"));
        assert!(buffer.contains("aurora_bytes_in_total 150"));
        assert!(buffer.contains("aurora_bytes_out_total 230"));
        assert!(buffer.contains("aurora_compression_bytes_saved_total 512"));
        assert!(buffer.contains("aurora_upstream_retries_total 3"));
        assert!(buffer.contains(r#"aurora_request_duration_nanoseconds_bucket{le="1000000"} 2"#));
        assert!(buffer.contains(r#"aurora_request_duration_nanoseconds_bucket{le="+Inf"} 3"#));
        assert!(buffer.contains("aurora_request_duration_nanoseconds_sum 3100000"));
        assert!(buffer.contains("aurora_request_duration_nanoseconds_count 3"));
        assert!(buffer.contains(r#"aurora_gateway_duration_nanoseconds_bucket{le="500000"} 2"#));
        assert!(buffer.contains("aurora_gateway_duration_nanoseconds_sum 2250000"));
        assert!(buffer.contains("aurora_gateway_duration_nanoseconds_count 3"));
        assert!(buffer.contains(r#"aurora_upstream_duration_nanoseconds_bucket{le="1000000"} 2"#));
        assert!(buffer.contains("aurora_upstream_duration_nanoseconds_sum 850000"));
        assert!(buffer.contains("aurora_upstream_duration_nanoseconds_count 2"));
        assert!(buffer.contains("aurora_requests_in_flight 1"));
        assert!(buffer.contains("aurora_ingress_rejected_total 1"));
        assert!(buffer.contains("aurora_cache_hits_total 1"));
        assert!(buffer.contains("aurora_ffi_errors_total 1"));
        assert!(buffer.contains("aurora_config_reloads_total 1"));
        assert!(buffer.contains("aurora_config_reload_errors_total 1"));
        assert!(buffer.contains("aurora_active_generation 42"));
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
