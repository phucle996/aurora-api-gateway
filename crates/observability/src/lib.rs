pub(crate) mod worker_tls {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) struct WorkerTls {
        pub(crate) lane: Cell<usize>,
        pub(crate) lane_set: Cell<bool>,
    }

    impl WorkerTls {
        const fn new() -> Self {
            Self {
                lane: Cell::new(0),
                lane_set: Cell::new(false),
            }
        }
    }

    static LANE_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        pub(crate) static WORKER_TLS: WorkerTls = const { WorkerTls::new() };
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn init_auto_lane(tls: &WorkerTls) -> usize {
        let lane = LANE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        tls.lane.set(lane);
        tls.lane_set.set(true);
        lane
    }
}

pub mod metrics;
pub mod telemetry;

pub use metrics::*;
pub use telemetry::*;
