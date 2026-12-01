//! Hardware-Aligned In-Memory Gateway Metrics Subsystem (`aurora_observability::metrics`).
//!
//! ```text
//!   RequestMetricsSample --> MetricsStore (1 GatewaySlot per core) + GlobalMetrics (2 cache lines)
//!                                    |
//!                                    v  snapshot() [exact HTTP 100..=599 + other per source]
//!                            MetricsSnapshot { gateway, global }
//! ```

mod counter;
mod global;
mod slot;
mod snapshot;
mod store;
mod types;

pub use counter::{GATEWAY_COUNTERS_LEN, add_gateway_counters, add_http_status_counts};
pub use global::GlobalMetrics;
pub use slot::{
    GatewaySlot, IDX_BYTES_IN, IDX_BYTES_OUT, IDX_GW_DUR_BASE, IDX_PAD, IDX_REQ_DUR_BASE,
    IDX_UP_DUR_BASE,
};
pub use snapshot::{
    GatewaySnapshot, GlobalSnapshot, LatencyHistogramSnapshot, MetricsSnapshot,
};
pub use store::{
    MAX_METRIC_WORKERS, MetricsStore, current_worker_lane, global_metrics, global_metrics_ref,
    init_global_metrics, set_current_worker_lane,
};
pub use types::{
    HTTP_STATUS_ARRAY_LEN, HTTP_STATUS_MAX, HTTP_STATUS_MIN, HTTP_STATUS_OTHER_IDX,
    HTTP_STATUS_SLOTS, RequestMetricsSample, ResponseSource, STATUS_MASK_WORDS,
    http_status_to_slot, slot_to_http_status,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_three_layer_latency_and_exact_status_codes() {
        let store = MetricsStore::with_cores(2);

        // Upstream 200: request=12ms, gateway=2ms (>1ms <=5ms), upstream=10ms (<=10ms)
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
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
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 200), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 429), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 200), 0);
        assert_eq!(snap.gateway.bytes_in, 200);
        assert_eq!(snap.gateway.bytes_out, 544);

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
    fn test_exact_status_codes_and_out_of_range_other_bucket() {
        let store = MetricsStore::with_cores(4);
        let statuses = [
            (ResponseSource::Gateway, 200),
            (ResponseSource::Gateway, 302),
            (ResponseSource::Gateway, 418),
            (ResponseSource::Gateway, 499),
            (ResponseSource::Gateway, 503),
            (ResponseSource::Upstream, 201),
            (ResponseSource::Upstream, 304),
            (ResponseSource::Upstream, 404),
            (ResponseSource::Upstream, 502),
            (ResponseSource::Upstream, 700), // out-of-range -> slot 500 ("other", code 0)
        ];

        for (i, (source, http_status)) in statuses.into_iter().enumerate() {
            store.record_request_on_core(
                i,
                &RequestMetricsSample {
                    http_status,
                    source,
                    bytes_in: 10,
                    bytes_out: 20,
                    request_duration_ns: 2_000_000_000,
                    gateway_duration_ns: 80_000_000,
                    upstream_duration_ns: 1_500_000_000,
                },
            );
        }

        let snap = store.snapshot();
        assert_eq!(snap.total_requests(), 10);
        assert_eq!(snap.gateway.total_for_source(ResponseSource::Gateway), 5);
        assert_eq!(snap.gateway.total_for_source(ResponseSource::Upstream), 5);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 418), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 499), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 502), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 0), 1);

        let mut seen_gw = Vec::new();
        snap.gateway
            .for_each_status(ResponseSource::Gateway, |code, c| seen_gw.push((code, c)));
        assert_eq!(
            seen_gw,
            vec![(200, 1), (302, 1), (418, 1), (499, 1), (503, 1)]
        );

        let mut seen_up = Vec::new();
        snap.gateway
            .for_each_status(ResponseSource::Upstream, |code, c| seen_up.push((code, c)));
        assert_eq!(
            seen_up,
            vec![(201, 1), (304, 1), (404, 1), (502, 1), (0, 1)]
        );

        assert_eq!(snap.gateway.request_duration.gt_b5, 10);
        assert_eq!(snap.gateway.gateway_duration.gt_b5, 10);
        assert_eq!(snap.gateway.upstream_duration.gt_b5, 5);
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
        assert_eq!(d1.gateway.count(ResponseSource::Upstream, 200), 1);
        assert_eq!(d1.gateway.bytes_in, 100);
        assert_eq!(d1.gateway.bytes_out, 250);
        assert_eq!(d1.gateway.request_duration.disjoint_buckets(), [0, 1, 0, 0, 0, 0, 0]);

        // Idle interval: counters and bitmasks become 0, gauges preserve current values
        let snap2 = store.snapshot();
        let d2 = snap2.delta_since(&snap1);
        assert_eq!(d2.global.requests_in_flight, 1);
        assert_eq!(d2.global.active_generation, 7);
        assert_eq!(d2.global.ingress_rejected_total, 0);
        assert_eq!(d2.gateway.gateway_status_mask, [0; STATUS_MASK_WORDS]);
        assert_eq!(d2.gateway.upstream_status_mask, [0; STATUS_MASK_WORDS]);
        assert_eq!(d2.gateway.total_requests(), 0);
        assert_eq!(d2.gateway.bytes_in, 0);
        assert_eq!(d2.gateway.request_duration.total(), 0);

        // Leave + second request (403 Gateway)
        store.global().request_leave();
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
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
        assert_eq!(d3.gateway.count(ResponseSource::Upstream, 200), 0);
        assert_eq!(d3.gateway.count(ResponseSource::Gateway, 403), 1);
        assert_eq!(d3.gateway.total_requests(), 1);
        assert_eq!(d3.gateway.bytes_in, 50);
        assert_eq!(d3.gateway.bytes_out, 75);
        assert_eq!(d3.gateway.request_duration.disjoint_buckets(), [1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(d3.gateway.gateway_duration.disjoint_buckets(), [0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(d3.gateway.upstream_duration.total(), 0);
    }

    #[test]
    fn test_single_worker_store_and_exact_latency_boundaries() {
        let store = MetricsStore::single_worker();
        assert!(store.is_single_writer());
        assert_eq!(store.active_cores(), 1);

        store.global().request_enter_local();
        store.global().request_enter_local();
        store.global().request_leave_local();
        store.global().request_leave_local();
        store.global().request_leave_local(); // saturates at 0
        assert_eq!(
            store.global().requests_in_flight.load(std::sync::atomic::Ordering::Relaxed),
            0
        );

        let samples = [
            // Exact upper bounds for ms buckets (0..5) + overflow (6) and gw buckets (0..5) + overflow (6)
            (1_000_000, 100_000, ResponseSource::Upstream, 200u16),
            (1_000_001, 100_001, ResponseSource::Upstream, 204u16),
            (5_000_000, 500_000, ResponseSource::Gateway, 301u16),
            (5_000_001, 500_001, ResponseSource::Gateway, 401u16),
            (10_000_000, 1_000_000, ResponseSource::Upstream, 404u16),
            (50_000_000, 5_000_000, ResponseSource::Upstream, 429u16),
            (250_000_000, 10_000_000, ResponseSource::Upstream, 502u16),
            (1_000_000_000, 50_000_000, ResponseSource::Upstream, 504u16),
            (1_000_000_001, 50_000_001, ResponseSource::Gateway, 418u16),
        ];

        for (req_ns, gw_ns, source, code) in samples {
            store.record_request(&RequestMetricsSample {
                http_status: code,
                source,
                bytes_in: 10,
                bytes_out: 20,
                request_duration_ns: req_ns,
                gateway_duration_ns: gw_ns,
                upstream_duration_ns: req_ns,
            });
        }

        let snap = store.snapshot();
        assert_eq!(snap.total_requests(), 9);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 200), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 504), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 418), 1);
        // req buckets: <=1ms(1), <=5ms(2), <=10ms(2), <=50ms(1), <=250ms(1), <=1s(1), >1s(1)
        assert_eq!(
            snap.gateway.request_duration.disjoint_buckets(),
            [1, 2, 2, 1, 1, 1, 1]
        );
        // gw buckets: <=100us(1), <=500us(2), <=1ms(2), <=5ms(1), <=10ms(1), <=50ms(1), >50ms(1)
        assert_eq!(
            snap.gateway.gateway_duration.disjoint_buckets(),
            [1, 2, 2, 1, 1, 1, 1]
        );
        // upstream buckets: indices without the 3 Gateway entries -> 1, 1, 1, 1, 1, 1, 0
        assert_eq!(
            snap.gateway.upstream_duration.disjoint_buckets(),
            [1, 1, 1, 1, 1, 1, 0]
        );
    }
}
