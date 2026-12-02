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
mod shm;
mod slot;
mod snapshot;
mod store;
mod types;

pub use counter::{GATEWAY_COUNTERS_LEN, add_gateway_counters, add_http_status_counts};
pub use global::GlobalMetrics;
pub use shm::{METRICS_SHM_MAGIC, METRICS_SHM_VERSION, SharedMetricsArena};
pub use slot::{
    GatewaySlot, IDX_BYTES_IN, IDX_BYTES_OUT, IDX_COMPRESSION_BYTES_SAVED, IDX_GW_DUR_BASE,
    IDX_REQ_DUR_BASE, IDX_UP_DUR_BASE,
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
                upstream_retries: 0,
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
                upstream_retries: 0,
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
        assert_eq!(snap.gateway.request_duration.sum_ns, 12_250_000);

        // gateway_duration: 1 in (100us..=500us], 1 in (1ms..=5ms]
        assert_eq!(snap.gateway.gateway_duration.le_b0, 0);
        assert_eq!(snap.gateway.gateway_duration.le_b1, 1);
        assert_eq!(snap.gateway.gateway_duration.le_b2, 1);
        assert_eq!(snap.gateway.gateway_duration.le_b3, 2);
        assert_eq!(snap.gateway.gateway_duration.total(), 2);
        assert_eq!(snap.gateway.gateway_duration.sum_ns, 2_250_000);

        // upstream_duration: ONLY the Upstream request (10ms -> b2) is recorded
        assert_eq!(snap.gateway.upstream_duration.le_b0, 0);
        assert_eq!(snap.gateway.upstream_duration.le_b1, 0);
        assert_eq!(snap.gateway.upstream_duration.le_b2, 1);
        assert_eq!(snap.gateway.upstream_duration.le_b5, 1);
        assert_eq!(snap.gateway.upstream_duration.gt_b5, 0);
        assert_eq!(snap.gateway.upstream_duration.total(), 1);
        assert_eq!(snap.gateway.upstream_duration.sum_ns, 10_000_000);
        let zero_delta = snap.delta_since(&snap);
        assert_eq!(zero_delta.gateway.request_duration.sum_ns, 0);
        assert_eq!(zero_delta.gateway.gateway_duration.sum_ns, 0);
        assert_eq!(zero_delta.gateway.upstream_duration.sum_ns, 0);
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
                    upstream_retries: 0,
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
                upstream_retries: 0,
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
                upstream_retries: 0,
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
                upstream_retries: 0,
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

    #[test]
    fn test_shared_metrics_arena_multi_worker_aggregation() {
        let master_arena = SharedMetricsArena::allocate(4).expect("allocate shared arena");
        let base_ptr = master_arena.as_ptr();
        assert_eq!((base_ptr as usize) & 63, 0);
        assert_eq!(master_arena.worker_count(), 4);
        assert!(master_arena.unmap_on_drop());

        // Validation failure cases on attach_inherited
        unsafe {
            assert!(SharedMetricsArena::attach_inherited(std::ptr::null_mut()).is_none());
            assert!(SharedMetricsArena::attach_inherited(base_ptr.add(8)).is_none());
        }

        let stores: Vec<MetricsStore> = (0..4)
            .map(|worker_id| {
                let inherited =
                    unsafe { SharedMetricsArena::attach_inherited(base_ptr) }.expect("attach");
                assert!(!inherited.unmap_on_drop());
                MetricsStore::from_shared_arena(inherited, worker_id)
            })
            .collect();

        // Worker 0: Upstream 200, 1 in-flight left open, 1 cache hit
        stores[0].request_enter();
        stores[0].request_enter();
        stores[0].request_leave();
        stores[0].cache_hit();
        stores[0].record_request(&RequestMetricsSample {
            http_status: 200,
            source: ResponseSource::Upstream,
            upstream_retries: 0,
            bytes_in: 100,
            bytes_out: 400,
            request_duration_ns: 2_000_000,   // <= 5ms
            gateway_duration_ns: 200_000,     // <= 500us
            upstream_duration_ns: 1_800_000,  // <= 5ms
        });

        // Worker 1: Gateway 403, 2 ingress rejects, 1 in-flight left open
        stores[1].request_enter();
        stores[1].ingress_reject();
        stores[1].ingress_reject();
        stores[1].record_request(&RequestMetricsSample {
            http_status: 403,
            source: ResponseSource::Gateway,
            upstream_retries: 0,
            bytes_in: 60,
            bytes_out: 80,
            request_duration_ns: 500_000,    // <= 1ms
            gateway_duration_ns: 50_000,     // <= 100us
            upstream_duration_ns: 0,
        });

        // Worker 2: Gateway 418, 1 cache hit, 0 in-flight
        stores[2].request_enter();
        stores[2].cache_hit();
        stores[2].request_leave();
        stores[2].record_request(&RequestMetricsSample {
            http_status: 418,
            source: ResponseSource::Gateway,
            upstream_retries: 0,
            bytes_in: 40,
            bytes_out: 20,
            request_duration_ns: 8_000_000,  // <= 10ms
            gateway_duration_ns: 900_000,    // <= 1ms
            upstream_duration_ns: 0,
        });

        // Worker 3: Upstream 502, 1 in-flight ONLY (no completed request yet) + another completed 502
        // First test lifecycle visibility BEFORE Worker 3 completes any request:
        stores[3].request_enter();
        stores[3].ingress_reject();
        let pre_snap = stores[0].snapshot();
        assert_eq!(pre_snap.global.requests_in_flight, 3);
        assert_eq!(pre_snap.global.ingress_rejected_total, 3);
        assert_eq!(pre_snap.global.cache_hits_total, 2);
        assert_eq!(stores[0].in_flight_count(), 3);

        stores[3].record_request(&RequestMetricsSample {
            http_status: 502,
            source: ResponseSource::Upstream,
            upstream_retries: 0,
            bytes_in: 200,
            bytes_out: 300,
            request_duration_ns: 40_000_000,  // <= 50ms
            gateway_duration_ns: 2_000_000,   // <= 5ms
            upstream_duration_ns: 38_000_000, // <= 50ms
        });

        let snap = stores[0].snapshot();
        assert_eq!(snap.total_requests(), 4);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 200), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 403), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 418), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 502), 1);
        assert_eq!(snap.gateway.bytes_in, 400);
        assert_eq!(snap.gateway.bytes_out, 800);
        assert_eq!(snap.global.requests_in_flight, 3);
        assert_eq!(snap.global.ingress_rejected_total, 3);
        assert_eq!(snap.global.cache_hits_total, 2);
        assert_eq!(
            snap.gateway.request_duration.disjoint_buckets(),
            [1, 1, 1, 1, 0, 0, 0]
        );
        assert_eq!(
            snap.gateway.gateway_duration.disjoint_buckets(),
            [1, 1, 1, 1, 0, 0, 0]
        );
        assert_eq!(
            snap.gateway.upstream_duration.disjoint_buckets(),
            [0, 1, 0, 1, 0, 0, 0]
        );
    }

    #[test]
    fn test_shared_metrics_arena_non_power_of_two_workers() {
        let arena = SharedMetricsArena::allocate(3).expect("allocate 3-worker arena");
        let base_ptr = arena.as_ptr();
        assert_eq!(arena.worker_count(), 3);

        let stores: Vec<MetricsStore> = (0..3)
            .map(|worker_id| {
                let inherited =
                    unsafe { SharedMetricsArena::attach_inherited(base_ptr) }.expect("attach");
                MetricsStore::from_shared_arena(inherited, worker_id)
            })
            .collect();

        for (idx, store) in stores.iter().enumerate() {
            assert_eq!(store.active_cores(), 3);
            assert!(store.is_single_writer());
            store.request_enter();
            store.record_request(&RequestMetricsSample {
                http_status: 200 + idx as u16,
                source: ResponseSource::Upstream,
                upstream_retries: 0,
                bytes_in: 10,
                bytes_out: 20,
                request_duration_ns: 500_000,
                gateway_duration_ns: 50_000,
                upstream_duration_ns: 450_000,
            });
        }

        // Verify slot_on_core handles non-power-of-two modulo cleanly without clamping to slot 0.
        assert_eq!(stores[0].slot_on_core(4).requests_in_flight.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(stores[0].slot_on_core(5).requests_in_flight.load(std::sync::atomic::Ordering::Relaxed), 1);

        let snap = stores[0].snapshot();
        assert_eq!(snap.total_requests(), 3);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 200), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 201), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 202), 1);
        assert_eq!(snap.global.requests_in_flight, 3);
        assert_eq!(snap.gateway.bytes_in, 30);
        assert_eq!(snap.gateway.bytes_out, 60);
    }

    #[cfg(unix)]
    #[test]
    fn test_shared_metrics_arena_across_fork() {
        let master_arena = SharedMetricsArena::allocate(2).expect("allocate shared arena");
        let base_ptr = master_arena.as_ptr();

        let parent_inherited =
            unsafe { SharedMetricsArena::attach_inherited(base_ptr) }.expect("parent attach");
        let parent_store = MetricsStore::from_shared_arena(parent_inherited, 0);

        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");

        if pid == 0 {
            // Child process (worker 1): attach_inherited sets unmap_on_drop = false,
            // writes to slots[1], drops store cleanly, and exits immediately.
            let Some(child_arena) = (unsafe { SharedMetricsArena::attach_inherited(base_ptr) })
            else {
                unsafe { libc::_exit(2) };
            };
            let child_store = MetricsStore::from_shared_arena(child_arena, 1);
            child_store.request_enter();
            child_store.ingress_reject();
            child_store.cache_hit();
            child_store.record_request(&RequestMetricsSample {
                http_status: 503,
                source: ResponseSource::Gateway,
                upstream_retries: 0,
                bytes_in: 128,
                bytes_out: 256,
                request_duration_ns: 3_000_000,
                gateway_duration_ns: 300_000,
                upstream_duration_ns: 0,
            });
            drop(child_store);
            unsafe { libc::_exit(0) };
        }

        let mut status: libc::c_int = 0;
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid);
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 0);

        // Parent (worker 0) observes child writes in slots[1] and mapping remains intact.
        parent_store.record_request(&RequestMetricsSample {
            http_status: 200,
            source: ResponseSource::Upstream,
            upstream_retries: 0,
            bytes_in: 64,
            bytes_out: 128,
            request_duration_ns: 1_000_000,
            gateway_duration_ns: 100_000,
            upstream_duration_ns: 900_000,
        });

        let snap = parent_store.snapshot();
        assert_eq!(snap.total_requests(), 2);
        assert_eq!(snap.gateway.count(ResponseSource::Upstream, 200), 1);
        assert_eq!(snap.gateway.count(ResponseSource::Gateway, 503), 1);
        assert_eq!(snap.gateway.bytes_in, 192);
        assert_eq!(snap.gateway.bytes_out, 384);
        assert_eq!(snap.global.requests_in_flight, 1);
        assert_eq!(snap.global.ingress_rejected_total, 1);
        assert_eq!(snap.global.cache_hits_total, 1);
    }

    #[test]
    fn test_multi_worker_sum_ns_widens_to_u128_without_clamping() {
        let store = MetricsStore::with_cores(2);
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                http_status: 200,
                source: ResponseSource::Upstream,
                upstream_retries: 0,
                bytes_in: 0,
                bytes_out: 0,
                request_duration_ns: u64::MAX - 1_000,
                gateway_duration_ns: 100_000,
                upstream_duration_ns: u64::MAX - 101_000,
            },
        );
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
                http_status: 200,
                source: ResponseSource::Upstream,
                upstream_retries: 0,
                bytes_in: 0,
                bytes_out: 0,
                request_duration_ns: 20_000,
                gateway_duration_ns: 5_000,
                upstream_duration_ns: 15_000,
            },
        );

        let snap = store.snapshot();
        let expected_req = u128::from(u64::MAX - 1_000) + 20_000;
        let expected_up = u128::from(u64::MAX - 101_000) + 15_000;
        assert!(expected_req > u128::from(u64::MAX));
        assert_eq!(snap.gateway.request_duration.sum_ns, expected_req);
        assert_eq!(snap.gateway.gateway_duration.sum_ns, 105_000);
        assert_eq!(snap.gateway.upstream_duration.sum_ns, expected_up);
    }

    #[test]
    fn test_zero_padding_metrics_retries_ffi_errors_and_compression_saved() {
        // Exercise pre-Phase-3 visibility (!has_gw && !has_up branch in MetricsStore::snapshot)
        let pre_store = MetricsStore::single_worker();
        pre_store.ffi_error();
        pre_store.compression_bytes_saved(512);
        pre_store.compression_bytes_saved(0);

        let pre_snap = pre_store.snapshot();
        assert_eq!(pre_snap.global.ffi_errors_total, 1);
        assert_eq!(pre_snap.gateway.compression_bytes_saved, 512);
        assert_eq!(pre_snap.gateway.upstream_retries, 0);

        // Multi-core accumulation + no double-counting after record_request (has_gw || has_up branch)
        let store = MetricsStore::with_cores(2);
        store.slot_on_core(0).ffi_error();
        store.slot_on_core(1).ffi_error();
        store.slot_on_core(1).ffi_error();
        store.slot_on_core(0).compression_bytes_saved(1_024);
        store.slot_on_core(1).compression_bytes_saved(2_048);

        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                http_status: 200,
                source: ResponseSource::Upstream,
                upstream_retries: 0,
                bytes_in: 10,
                bytes_out: 20,
                request_duration_ns: 1_000,
                gateway_duration_ns: 100,
                upstream_duration_ns: 900,
            },
        );
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
                http_status: 502,
                source: ResponseSource::Upstream,
                upstream_retries: 3,
                bytes_in: 10,
                bytes_out: 20,
                request_duration_ns: 5_000,
                gateway_duration_ns: 500,
                upstream_duration_ns: 4_500,
            },
        );

        let snap1 = store.snapshot();
        assert_eq!(snap1.gateway.upstream_retries, 3);
        assert_eq!(snap1.gateway.compression_bytes_saved, 3_072);
        assert_eq!(snap1.global.ffi_errors_total, 3);

        store.slot_on_core(0).ffi_error();
        store.slot_on_core(1).compression_bytes_saved(256);
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                http_status: 200,
                source: ResponseSource::Upstream,
                upstream_retries: 2,
                bytes_in: 10,
                bytes_out: 20,
                request_duration_ns: 2_000,
                gateway_duration_ns: 200,
                upstream_duration_ns: 1_800,
            },
        );

        let snap2 = store.snapshot();
        let delta = snap2.delta_since(&snap1);
        assert_eq!(delta.gateway.upstream_retries, 2);
        assert_eq!(delta.gateway.compression_bytes_saved, 256);
        assert_eq!(delta.global.ffi_errors_total, 1);
    }
}
