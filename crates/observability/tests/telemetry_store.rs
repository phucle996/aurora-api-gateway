use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use aurora_observability::{SharedTelemetryArena, TelemetryRecord, TelemetryStore};

struct CountingWaker(AtomicUsize);

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn make_record(id: u64, status: u16, url: &str) -> TelemetryRecord {
    let mut rec = TelemetryRecord::zeroed();
    rec.request_id = id;
    rec.http_status = status;
    rec.duration_ns = 120_000;
    rec.set_url(url);
    rec
}

#[test]
fn emit_flush_fanout_and_pool_recycle() {
    let store = Arc::new(TelemetryStore::with_cores_and_capacity(2, 128));
    assert!(!store.has_subscribers());

    let sub_a = store.subscribe(8);
    let sub_b = store.subscribe(8);
    assert!(store.has_subscribers());
    assert!(store.has_local_subscribers());

    for i in 0..40u64 {
        assert!(store.emit(&make_record(i, 200, "/api/v1/items")));
    }
    for i in 100..125u64 {
        assert!(store.emit_on_core(1, &make_record(i, 502, "/api/v1/fail")));
    }

    let drained = store.flush_all_lanes_budget(16, 8);
    assert_eq!(drained, 65);
    assert_eq!(store.emitted_total(), 65);
    assert_eq!(store.ring_dropped_total(), 0);

    let batches_a = sub_a.drain_batches(32);
    let batches_b = sub_b.drain_batches(32);
    let count_a: usize = batches_a.iter().map(|b| b.len()).sum();
    let count_b: usize = batches_b.iter().map(|b| b.len()).sum();
    assert_eq!(count_a, 65);
    assert_eq!(count_b, 65);
    assert_eq!(batches_a[0][0].url(), "/api/v1/items");

    drop(batches_a);
    drop(batches_b);
    drop(sub_a);
    assert!(store.has_subscribers());
    drop(sub_b);
    assert!(!store.has_subscribers());
}

#[test]
fn backpressure_evicts_oldest_and_wakes_threshold() {
    let store = Arc::new(TelemetryStore::with_cores_and_capacity(1, 256));
    let sub = store.subscribe(4);

    let wake_count = Arc::new(CountingWaker(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&wake_count));
    let mut cx = Context::from_waker(&waker);
    let mut fut = sub.wait_for_batches(2);
    assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Pending);

    for batch_idx in 0..6u64 {
        assert!(store.emit(&make_record(batch_idx, 200, "/evict")));
        assert_eq!(store.flush_lane(0, 1), 1);
    }

    assert!(wake_count.0.load(Ordering::Relaxed) >= 1);
    assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(()));
    assert_eq!(sub.queued_batches(), 4);
    assert_eq!(sub.dropped_batches(), 2);

    let first = sub.try_recv_batch().expect("oldest retained batch");
    assert_eq!(first[0].request_id, 2);
}

#[test]
fn lag_drops_counted_on_ring_overwrite() {
    let store = Arc::new(TelemetryStore::with_cores_and_capacity(1, 64));
    let sub = store.subscribe(8);

    for i in 0..100u64 {
        assert!(store.emit(&make_record(i, 200, "/lag")));
    }

    let drained = store.flush_lane_budget(0, 64, 4);
    assert_eq!(drained, 64);
    assert_eq!(store.ring_dropped_total(), 36);

    let batch = sub.try_recv_batch().expect("latest 64 records");
    assert_eq!(batch.len(), 64);
    assert_eq!(batch[0].request_id, 36);
    assert_eq!(batch[63].request_id, 99);
}

#[cfg(unix)]
#[test]
fn shared_telemetry_across_fork() {
    let arena = SharedTelemetryArena::allocate(2, 128).expect("allocate telemetry shm");
    let raw = arena.into_raw();

    let parent_arena =
        unsafe { SharedTelemetryArena::from_raw_owned(raw) }.expect("parent owned arena");
    let parent_store = Arc::new(TelemetryStore::from_shared_arena(parent_arena, 0));
    let sub = parent_store.subscribe(8);
    assert!(parent_store.has_subscribers());

    // SAFETY: Child attaches inherited shared mmap, pushes 10 records to worker 1, and exits cleanly.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");

    if pid == 0 {
        let child_arena = unsafe { SharedTelemetryArena::attach_inherited(raw) }
            .expect("child attach telemetry arena");
        let child_store = TelemetryStore::from_shared_arena(child_arena, 1);
        if !child_store.has_subscribers() {
            unsafe { libc::_exit(2) };
        }
        for i in 0..10u64 {
            child_store.emit(&make_record(1000 + i, 201, "/child"));
        }
        unsafe { libc::_exit(0) };
    }

    let mut status: libc::c_int = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(waited, pid);
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);

    let drained = parent_store.flush_all_lanes(64);
    assert_eq!(drained, 10);
    let batch = sub.try_recv_batch().expect("child batch");
    assert_eq!(batch.len(), 10);
    assert_eq!(batch[0].request_id, 1000);
    assert_eq!(batch[9].request_id, 1009);
    assert_eq!(batch[0].url(), "/child");
}
