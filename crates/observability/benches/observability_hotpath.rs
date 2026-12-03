use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use aurora_observability::{
    MetricsStore, RequestMetricsSample, ResponseSource, SharedMetricsArena, TelemetryRecord,
    TelemetryStore,
};

fn bench(name: &str, iters: u64, mut f: impl FnMut()) {
    for _ in 0..10_000.min(iters / 10).max(1_000) {
        f();
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        f();
    }
    let ns = t0.elapsed().as_nanos() as f64 / iters as f64;
    println!("| {name:<44} | {iters:>10} | {ns:>8.2} ns |");
}

fn main() {
    let sw_metrics = MetricsStore::single_worker();
    let mw_metrics = MetricsStore::with_cores(4);
    let shm_metrics =
        MetricsStore::from_shared_arena(SharedMetricsArena::allocate(4).expect("shm"), 0);

    let sample = RequestMetricsSample {
        http_status: 200,
        source: ResponseSource::Upstream,
        upstream_retries: 0,
        bytes_in: 128,
        bytes_out: 1024,
        request_duration_ns: 420_000,
        gateway_duration_ns: 15_000,
        upstream_duration_ns: 405_000,
    };

    for _ in 0..16 {
        shm_metrics.record_request(&sample);
    }

    let telemetry = Arc::new(TelemetryStore::with_cores_and_capacity(4, 4096));
    let mut rec = TelemetryRecord::zeroed();
    rec.request_id = 0x1234_5678_9abc_def0;
    rec.http_status = 200;
    rec.duration_ns = 420_000;
    rec.set_url("/api/v1/orders?limit=50");

    println!("| Observability Hot-Path Benchmark           | Iterations | Time / op |");
    println!("|---|---:|---:|");

    bench("MetricsStore::record_request (SWMR)", 5_000_000, || {
        sw_metrics.record_request(black_box(&sample));
    });
    bench("MetricsStore::record_request (multi-writer)", 5_000_000, || {
        mw_metrics.record_request(black_box(&sample));
    });
    bench("MetricsStore::request_enter + leave (SWMR)", 5_000_000, || {
        sw_metrics.request_enter();
        sw_metrics.request_leave();
    });
    bench("MetricsStore::snapshot (4 workers)", 200_000, || {
        black_box(shm_metrics.snapshot());
    });
    bench("TelemetryStore::has_subscribers (0 subs)", 5_000_000, || {
        black_box(telemetry.has_subscribers());
    });
    bench("TelemetryStore::emit (256B AVX2 NT)", 1_000_000, || {
        black_box(telemetry.emit(black_box(&rec)));
    });

    let sub = telemetry.subscribe(64);
    bench("TelemetryStore::flush_lane (64 recs/batch)", 50_000, || {
        for _ in 0..64 {
            telemetry.emit(black_box(&rec));
        }
        black_box(telemetry.flush_lane(0, 64));
        black_box(sub.try_recv_batch());
    });
}
