//! Hardware-Aligned In-Memory Gateway Metrics Subsystem (`aurora_observability::metrics`).
//!
//! ```text
//!   RequestMetricsSample --> MetricsStore (1 GatewaySlot per core) + GlobalMetrics (2 cache lines)
//!                                    |
//!                                    v  snapshot() [zero heap alloc]
//!                            MetricsSnapshot { gateway, global }
//! ```

mod counter;
mod global;
mod slot;
mod snapshot;
mod store;
mod types;

pub use counter::{GATEWAY_COUNTERS_LEN, add_gateway_counters, add_status_counts};
pub use global::GlobalMetrics;
pub use slot::{
    GatewaySlot, IDX_BYTES_IN, IDX_BYTES_OUT, IDX_GW_DUR_BASE, IDX_HTTP_GW_2XX,
    IDX_HTTP_GW_3XX, IDX_HTTP_GW_4XX, IDX_HTTP_GW_5XX, IDX_HTTP_UP_2XX, IDX_HTTP_UP_3XX,
    IDX_HTTP_UP_4XX, IDX_HTTP_UP_5XX, IDX_PAD, IDX_REQ_DUR_BASE, IDX_UP_DUR_BASE,
};
pub use snapshot::{
    GatewaySnapshot, GlobalSnapshot, LatencyHistogramSnapshot, MetricsSnapshot,
};
pub use store::{
    MAX_METRIC_WORKERS, MetricsStore, current_worker_lane, global_metrics, global_metrics_ref,
    init_global_metrics, set_current_worker_lane,
};
pub use types::{InternalStatus, RequestMetricsSample, ResponseSource};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_three_layer_latency_and_source_separation() {
        let store = MetricsStore::with_cores(2);

        // Upstream 200: request=12ms, gateway=2ms (>1ms <=5ms), upstream=10ms (<=10ms)
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                internal_status: InternalStatus::Completed,
                http_status: 200,
                source: ResponseSource::Upstream,
                bytes_in: 120,
                bytes_out: 480,
                request_duration_ns: 12_000_000,
                gateway_duration_ns: 2_000_000,
                upstream_duration_ns: 10_000_000,
            },
        );

        // Gateway 429: request=250us (<=1ms), gateway=250us (>100us <=500us), upstream=999ms (MUST be ignored!)
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
                internal_status: InternalStatus::RateLimited,
                http_status: 429,
                source: ResponseSource::Gateway,
                bytes_in: 80,
                bytes_out: 64,
                request_duration_ns: 250_000,
                gateway_duration_ns: 250_000,
                upstream_duration_ns: 999_000_000,
            },
        );

        let snap = store.snapshot();
        assert_eq!(snap.total_requests(), 2);
        assert_eq!(snap.gateway.count(InternalStatus::Completed), 1);
        assert_eq!(snap.gateway.count(InternalStatus::RateLimited), 1);
        assert_eq!(snap.gateway.bytes_in, 200);
        assert_eq!(snap.gateway.bytes_out, 544);

        // HTTP breakdown
        assert_eq!(snap.gateway.http_upstream_2xx, 1);
        assert_eq!(snap.gateway.http_upstream_3xx, 0);
        assert_eq!(snap.gateway.http_upstream_4xx, 0);
        assert_eq!(snap.gateway.http_upstream_5xx, 0);
        assert_eq!(snap.gateway.http_gateway_2xx, 0);
        assert_eq!(snap.gateway.http_gateway_3xx, 0);
        assert_eq!(snap.gateway.http_gateway_4xx, 1);
        assert_eq!(snap.gateway.http_gateway_5xx, 0);

        // request_duration: 1 in <=1ms, 1 in (10ms..=50ms] -> cumulative le_b0=1, le_b3=2
        assert_eq!(snap.gateway.request_duration.le_b0, 1);
        assert_eq!(snap.gateway.request_duration.le_b1, 1);
        assert_eq!(snap.gateway.request_duration.le_b2, 1);
        assert_eq!(snap.gateway.request_duration.le_b3, 2);
        assert_eq!(snap.gateway.request_duration.total(), 2);

        // gateway_duration: 1 in (100us..=500us], 1 in (1ms..=5ms]
        assert_eq!(snap.gateway.gateway_duration.le_b0, 0);
        assert_eq!(snap.gateway.gateway_duration.le_b1, 1);
        assert_eq!(snap.gateway.gateway_duration.le_b2, 1);
        assert_eq!(snap.gateway.gateway_duration.le_b3, 2);
        assert_eq!(snap.gateway.gateway_duration.total(), 2);

        // upstream_duration: ONLY the Upstream request (10ms -> b2) is recorded
        assert_eq!(snap.gateway.upstream_duration.le_b0, 0);
        assert_eq!(snap.gateway.upstream_duration.le_b1, 0);
        assert_eq!(snap.gateway.upstream_duration.le_b2, 1);
        assert_eq!(snap.gateway.upstream_duration.le_b5, 1);
        assert_eq!(snap.gateway.upstream_duration.gt_b5, 0);
        assert_eq!(snap.gateway.upstream_duration.total(), 1);
    }

    #[test]
    fn test_http_2xx_to_5xx_breakdown_and_multicore_aggregation() {
        let store = MetricsStore::with_cores(4);
        let statuses = [
            (ResponseSource::Gateway, 200, InternalStatus::Completed),
            (ResponseSource::Gateway, 302, InternalStatus::Completed),
            (ResponseSource::Gateway, 403, InternalStatus::IpBlocked),
            (ResponseSource::Gateway, 503, InternalStatus::ServiceUnavailable),
            (ResponseSource::Upstream, 201, InternalStatus::Completed),
            (ResponseSource::Upstream, 304, InternalStatus::Completed),
            (ResponseSource::Upstream, 404, InternalStatus::UpstreamError),
            (ResponseSource::Upstream, 502, InternalStatus::UpstreamError),
        ];

        for (i, (source, http_status, internal_status)) in statuses.into_iter().enumerate() {
            store.record_request_on_core(
                i,
                &RequestMetricsSample {
                    internal_status,
                    http_status,
                    source,
                    bytes_in: 10,
                    bytes_out: 20,
                    request_duration_ns: 2_000_000_000, // >1000ms (gt_b5)
                    gateway_duration_ns: 80_000_000,    // >50ms (gt_b5)
                    upstream_duration_ns: 1_500_000_000, // >1000ms (gt_b5)
                },
            );
        }

        let snap = store.snapshot();
        assert_eq!(snap.total_requests(), 8);
        assert_eq!(snap.gateway.http_gateway_2xx, 1);
        assert_eq!(snap.gateway.http_gateway_3xx, 1);
        assert_eq!(snap.gateway.http_gateway_4xx, 1);
        assert_eq!(snap.gateway.http_gateway_5xx, 1);
        assert_eq!(snap.gateway.http_upstream_2xx, 1);
        assert_eq!(snap.gateway.http_upstream_3xx, 1);
        assert_eq!(snap.gateway.http_upstream_4xx, 1);
        assert_eq!(snap.gateway.http_upstream_5xx, 1);
        assert_eq!(snap.gateway.request_duration.gt_b5, 8);
        assert_eq!(snap.gateway.gateway_duration.gt_b5, 8);
        assert_eq!(snap.gateway.upstream_duration.gt_b5, 4);
    }

    #[test]
    fn test_snapshot_delta_since_and_global_metrics() {
        let store = MetricsStore::with_cores(2);
        store.global().request_enter();
        store.global().ingress_reject();
        store.global().cache_hit();
        store.global().config_reload();
        store.global().config_reload_error();
        store.global().set_active_generation(7);

        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                internal_status: InternalStatus::Completed,
                http_status: 200,
                source: ResponseSource::Upstream,
                bytes_in: 100,
                bytes_out: 250,
                request_duration_ns: 2_000_000,
                gateway_duration_ns: 50_000,
                upstream_duration_ns: 1_950_000,
            },
        );

        let snap1 = store.snapshot();
        let d1 = snap1.delta_since(&MetricsSnapshot::zero());
        assert_eq!(d1.global.requests_in_flight, 1);
        assert_eq!(d1.global.ingress_rejected_total, 1);
        assert_eq!(d1.global.cache_hits_total, 1);
        assert_eq!(d1.global.config_reloads_total, 1);
        assert_eq!(d1.global.config_reload_errors, 1);
        assert_eq!(d1.global.active_generation, 7);
        assert_eq!(d1.gateway.count(InternalStatus::Completed), 1);
        assert_eq!(d1.gateway.http_upstream_2xx, 1);
        assert_eq!(d1.gateway.bytes_in, 100);
        assert_eq!(d1.gateway.bytes_out, 250);
        assert_eq!(d1.gateway.request_duration.disjoint_buckets(), [0, 1, 0, 0, 0, 0, 0]);

        // Idle interval: counters and status_mask become 0, gauges preserve current values
        let snap2 = store.snapshot();
        let d2 = snap2.delta_since(&snap1);
        assert_eq!(d2.global.requests_in_flight, 1);
        assert_eq!(d2.global.active_generation, 7);
        assert_eq!(d2.global.ingress_rejected_total, 0);
        assert_eq!(d2.gateway.status_mask, 0);
        assert_eq!(d2.gateway.total_requests(), 0);
        assert_eq!(d2.gateway.bytes_in, 0);
        assert_eq!(d2.gateway.request_duration.total(), 0);

        // Leave + second request
        store.global().request_leave();
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
                internal_status: InternalStatus::IpBlocked,
                http_status: 403,
                source: ResponseSource::Gateway,
                bytes_in: 50,
                bytes_out: 75,
                request_duration_ns: 500_000,
                gateway_duration_ns: 450_000,
                upstream_duration_ns: 0,
            },
        );
        let snap3 = store.snapshot();
        let d3 = snap3.delta_since(&snap2);
        assert_eq!(d3.global.requests_in_flight, 0);
        assert_eq!(d3.gateway.status_mask, 1u64 << InternalStatus::IpBlocked as u64);
        assert_eq!(d3.gateway.count(InternalStatus::Completed), 0);
        assert_eq!(d3.gateway.count(InternalStatus::IpBlocked), 1);
        assert_eq!(d3.gateway.http_gateway_4xx, 1);
        assert_eq!(d3.gateway.http_upstream_2xx, 0);
        assert_eq!(d3.gateway.bytes_in, 50);
        assert_eq!(d3.gateway.bytes_out, 75);
        assert_eq!(d3.gateway.request_duration.disjoint_buckets(), [1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(d3.gateway.gateway_duration.disjoint_buckets(), [0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(d3.gateway.upstream_duration.total(), 0);
    }
}
