use aurora_observability::{
    MetricsStore, RequestMetricsSample, ResponseSource, SharedMetricsArena,
};

fn sample(status: u16, source: ResponseSource, req_ns: u64, gw_ns: u64, up_ns: u64) -> RequestMetricsSample {
    RequestMetricsSample {
        http_status: status,
        source,
        upstream_retries: 0,
        bytes_in: 128,
        bytes_out: 512,
        request_duration_ns: req_ns,
        gateway_duration_ns: gw_ns,
        upstream_duration_ns: up_ns,
    }
}

#[test]
fn record_and_delta_snapshot() {
    let store = MetricsStore::single_worker();

    store.request_enter();
    store.ingress_reject();
    store.cache_hit();
    store.ffi_error();
    store.compression_bytes_saved(2048);
    store.global().config_reload();
    store.global().set_active_generation(7);
    store.global().config_reload_error();

    let mut s1 = sample(200, ResponseSource::Upstream, 2_000_000, 150_000, 1_850_000);
    s1.upstream_retries = 2;
    store.record_request(&s1);
    store.record_request(&sample(429, ResponseSource::Gateway, 80_000, 80_000, 0));
    store.record_request(&sample(999, ResponseSource::Gateway, 1_500_000_000, 60_000_000, 0));

    let snap1 = store.snapshot();
    assert_eq!(snap1.total_requests(), 3);
    assert_eq!(snap1.gateway.count(ResponseSource::Upstream, 200), 1);
    assert_eq!(snap1.gateway.count(ResponseSource::Gateway, 429), 1);
    assert_eq!(snap1.gateway.count(ResponseSource::Gateway, 999), 1);
    assert_eq!(snap1.gateway.bytes_in, 384);
    assert_eq!(snap1.gateway.bytes_out, 1536);
    assert_eq!(snap1.gateway.compression_bytes_saved, 2048);
    assert_eq!(snap1.gateway.upstream_retries, 2);
    assert_eq!(snap1.gateway.request_duration.total(), 3);
    assert_eq!(snap1.gateway.gateway_duration.total(), 3);
    assert_eq!(snap1.gateway.upstream_duration.total(), 1);
    assert_eq!(snap1.gateway.request_duration.sum_ns, 1_502_080_000);
    assert_eq!(snap1.gateway.gateway_duration.sum_ns, 60_230_000);
    assert_eq!(snap1.gateway.upstream_duration.sum_ns, 1_850_000);
    assert_eq!(snap1.global.requests_in_flight, 1);
    assert_eq!(snap1.global.ingress_rejected_total, 1);
    assert_eq!(snap1.global.cache_hits_total, 1);
    assert_eq!(snap1.global.ffi_errors_total, 1);
    assert_eq!(snap1.global.config_reloads_total, 1);
    assert_eq!(snap1.global.config_reload_errors, 1);
    assert_eq!(snap1.global.active_generation, 7);

    store.request_leave();
    store.record_request(&sample(200, ResponseSource::Upstream, 500_000, 50_000, 450_000));
    let snap2 = store.snapshot();
    let delta = snap2.delta_since(&snap1);

    assert_eq!(delta.total_requests(), 1);
    assert_eq!(delta.gateway.count(ResponseSource::Upstream, 200), 1);
    assert_eq!(delta.gateway.count(ResponseSource::Gateway, 429), 0);
    assert_eq!(delta.gateway.bytes_in, 128);
    assert_eq!(delta.gateway.request_duration.total(), 1);
    assert_eq!(delta.global.requests_in_flight, 0);
    assert_eq!(delta.global.active_generation, 7);
    assert_eq!(delta.global.ingress_rejected_total, 0);
}

#[test]
fn in_flight_visible_before_phase_log() {
    let store = MetricsStore::single_worker();
    store.request_enter();
    store.request_enter();
    store.compression_bytes_saved(512);
    store.ffi_error();

    let snap = store.snapshot();
    assert_eq!(snap.total_requests(), 0);
    assert_eq!(snap.global.requests_in_flight, 2);
    assert_eq!(snap.global.ffi_errors_total, 1);
    assert_eq!(snap.gateway.compression_bytes_saved, 512);

    store.request_leave();
    store.request_leave();
    store.request_leave();
    assert_eq!(store.snapshot().global.requests_in_flight, 0);
}

#[cfg(unix)]
#[test]
fn shared_metrics_across_fork() {
    let arena = SharedMetricsArena::allocate(2).expect("allocate shared metrics arena");
    let raw = arena.into_raw();

    // SAFETY: Forking single-threaded test child; child only writes to shared mmap and calls `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");

    if pid == 0 {
        let child_arena = unsafe { SharedMetricsArena::attach_inherited(raw) }
            .expect("child attach metrics arena");
        let child_store = MetricsStore::from_shared_arena(child_arena, 1);
        child_store.request_enter();
        child_store.ingress_reject();
        child_store.record_request(&sample(
            503,
            ResponseSource::Gateway,
            4_000_000,
            200_000,
            0,
        ));
        child_store.request_leave();
        unsafe { libc::_exit(0) };
    }

    let mut status: libc::c_int = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(waited, pid);
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);

    let parent_arena =
        unsafe { SharedMetricsArena::from_raw_owned(raw) }.expect("parent reattach owned");
    let parent_store = MetricsStore::from_shared_arena(parent_arena, 0);
    parent_store.record_request(&sample(
        200,
        ResponseSource::Upstream,
        1_000_000,
        50_000,
        950_000,
    ));

    let snap = parent_store.snapshot();
    assert_eq!(snap.total_requests(), 2);
    assert_eq!(snap.gateway.count(ResponseSource::Upstream, 200), 1);
    assert_eq!(snap.gateway.count(ResponseSource::Gateway, 503), 1);
    assert_eq!(snap.global.ingress_rejected_total, 1);
    assert_eq!(snap.global.requests_in_flight, 0);
}
