//! Lifecycle, ActiveSpace Management, Master/Worker SHM Arenas, and Shadow Supervisor (`ffi::lifecycle`).
//!
//! ```text
//!   [NGINX Master]
//!     aurora_master_init(worker_count)
//!       |-- SharedMetricsArena::allocate(workers)   --> SHARED_METRICS_PTR
//!       '-- SharedTelemetryArena::allocate(workers) --> SHARED_TELEMETRY_PTR
//!             |
//!             v (fork workers; master reload/exit swaps & munmaps old master VMA only)
//!   [NGINX Worker w]
//!     aurora_process_init(w)
//!       |-- init_worker_tracing()                  --> stderr (AURORA_LOG/RUST_LOG, default warn) -> NGINX error_log
//!       |-- attach_inherited(SHARED_METRICS_PTR)   | single_worker() -> MetricsStore
//!       |-- attach_inherited(SHARED_TELEMETRY_PTR) | single_worker() -> TelemetryStore
//!       '-- ensure_shadow_started(w, WorkerTopology(w, workers))
//!             |-- reconcile_rx  --> reconcile_plugin_tasks_for_worker(..., topology)
//!             '-- 20ms tick     --> if store.has_local_subscribers() { flush_all_lanes_budget(512, 8) }
//! ```

use aurora_engine::{BUNDLE_SHM_PATH, BundleShmReader, BundleShmWriter, ShmReadStatus};
use aurora_observability::{
    MAX_METRIC_WORKERS, MetricsStore, SHARED_TELEMETRY_RING_CAPACITY, SharedMetricsArena,
    SharedTelemetryArena, TelemetryStore, global_metrics_ref, global_telemetry_store,
    init_global_metrics, init_global_telemetry_store,
};
use aurora_plugin::{
    CompiledGatewaySpace, LoadedPlugin, WorkerTopology, compile_bundle_from_shm,
    create_plugin_task_state, create_task_handle, reconcile_plugin_tasks_for_worker,
    set_core_shadow_handle, set_supervisor_handle, shutdown_plugin_tasks,
};
use parking_lot::{Mutex, RwLock};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::thread::JoinHandle;
use tokio::sync::{mpsc, watch};

pub(crate) static ACTIVE_SPACE: RwLock<Option<Arc<CompiledGatewaySpace>>> = RwLock::new(None);
static SHM_PATH: Mutex<Option<String>> = Mutex::new(None);
static SHM_READER: Mutex<Option<BundleShmReader>> = Mutex::new(None);
static SYNC_BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());

static SHARED_METRICS_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static SHARED_TELEMETRY_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static WORKER_COUNT: AtomicU32 = AtomicU32::new(1);
static WORKER_ID: AtomicU32 = AtomicU32::new(0);
static MASTER_ARENAS_MUTEX: Mutex<()> = Mutex::new(());
static TRACING_INIT: std::sync::Once = std::sync::Once::new();

/// Initializes worker-local stderr `tracing` subscriber strictly post-`fork()` so forked
/// NGINX workers never inherit a locked subscriber mutex from the master process.
fn init_worker_tracing() {
    TRACING_INIT.call_once(|| {
        let filter = tracing_subscriber::EnvFilter::try_from_env("AURORA_LOG")
            .or_else(|_| tracing_subscriber::EnvFilter::try_from_default_env())
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
        let _ = tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .with_target(true)
            .with_env_filter(filter)
            .try_init();
    });
}

struct ShadowController {
    reconcile_tx: mpsc::UnboundedSender<Vec<LoadedPlugin>>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<JoinHandle<()>>,
}

static SHADOW_CTRL: Mutex<Option<ShadowController>> = Mutex::new(None);

#[inline]
pub(crate) fn load_active_space() -> Option<Arc<CompiledGatewaySpace>> {
    ACTIVE_SPACE.read().as_ref().map(Arc::clone)
}

fn ensure_shadow_started(worker_id: u32, topology: WorkerTopology) {
    let mut guard = SHADOW_CTRL.lock();
    if guard.is_some() {
        return;
    }

    let (reconcile_tx, mut reconcile_rx) = mpsc::unbounded_channel::<Vec<LoadedPlugin>>();
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let thread = std::thread::Builder::new()
        .name(format!("aurora-shadow-{worker_id}"))
        .spawn(move || {
            let _ = aurora_engine::hardware::set_current_thread_idle_priority();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("aurora shadow tokio runtime");

            let rt_handle = rt.handle().clone();
            let sup_handle = create_task_handle(rt_handle.clone(), 64);
            let shadow_handle = create_task_handle(rt_handle, 128);
            set_supervisor_handle(sup_handle.clone());
            set_core_shadow_handle(shadow_handle.clone());

            rt.block_on(async move {
                let mut task_state = create_plugin_task_state();
                let mut telemetry_tick =
                    tokio::time::interval(std::time::Duration::from_millis(20));
                let shadow_slice = [shadow_handle];
                let mut prev_ring_drops: u64 = 0;
                let mut last_drop_warn: Option<tokio::time::Instant> = None;

                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown_rx.changed() => {
                            shutdown_plugin_tasks(&mut task_state).await;
                            break;
                        }
                        Some(plugins) = reconcile_rx.recv() => {
                            reconcile_plugin_tasks_for_worker(
                                &mut task_state,
                                &plugins,
                                &sup_handle,
                                &shadow_slice,
                                topology,
                            )
                            .await;
                        }
                        _ = telemetry_tick.tick() => {
                            let store = global_telemetry_store();
                            if store.has_local_subscribers() {
                                store.flush_all_lanes_budget(512, 8);
                                let total_drops = store.ring_dropped_total();
                                if total_drops > prev_ring_drops {
                                    let now = tokio::time::Instant::now();
                                    let should_warn = last_drop_warn.is_none_or(|prev| {
                                        now.duration_since(prev) >= std::time::Duration::from_secs(5)
                                    });
                                    if should_warn {
                                        tracing::warn!(
                                            dropped_delta = total_drops - prev_ring_drops,
                                            total_dropped = total_drops,
                                            "Telemetry ring consumer lag dropped records"
                                        );
                                        last_drop_warn = Some(now);
                                    }
                                    prev_ring_drops = total_drops;
                                }
                            }
                        }
                    }
                }
            });
        })
        .ok();

    *guard = Some(ShadowController {
        reconcile_tx,
        shutdown_tx,
        thread,
    });
}

pub(crate) fn install_compiled_space(space: CompiledGatewaySpace) {
    let global = global_metrics_ref().global();
    global.set_active_generation(space.generation);
    if WORKER_ID.load(Ordering::Relaxed) == 0 && ACTIVE_SPACE.read().is_some() {
        global.config_reload();
    }

    aurora_engine::catalog::set_global_route_catalog(Arc::clone(&space.route_catalog));

    if let Some(ctrl) = SHADOW_CTRL.lock().as_ref() {
        let _ = ctrl.reconcile_tx.send(space.background.clone());
    }

    *ACTIVE_SPACE.write() = Some(Arc::new(space));
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_abi_version() -> u32 {
    crate::abi::AURORA_ABI_VERSION
}

/// Allocates master-owned `MAP_SHARED | MAP_ANON` metrics and telemetry arenas before `fork()`.
///
/// On reload, swaps out and unmaps only the master process's previous VMA so already-forked
/// workers keep their inherited mappings until they exit. Returns `0` on success, `1` on error.
#[unsafe(no_mangle)]
pub extern "C" fn aurora_master_init(worker_count: u32) -> u32 {
    let workers = (worker_count.max(1) as usize).min(MAX_METRIC_WORKERS);
    let Ok(metrics_arena) = SharedMetricsArena::allocate(workers) else {
        return 1;
    };
    let Ok(telemetry_arena) =
        SharedTelemetryArena::allocate(workers, SHARED_TELEMETRY_RING_CAPACITY)
    else {
        return 1;
    };

    let _guard = MASTER_ARENAS_MUTEX.lock();
    WORKER_COUNT.store(workers as u32, Ordering::Release);

    let prev_metrics = SHARED_METRICS_PTR.swap(metrics_arena.into_raw(), Ordering::AcqRel);
    if !prev_metrics.is_null() {
        // SAFETY: `prev_metrics` was produced by `SharedMetricsArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedMetricsArena::from_raw_owned(prev_metrics) });
    }

    let prev_telemetry = SHARED_TELEMETRY_PTR.swap(telemetry_arena.into_raw(), Ordering::AcqRel);
    if !prev_telemetry.is_null() {
        // SAFETY: `prev_telemetry` was produced by `SharedTelemetryArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedTelemetryArena::from_raw_owned(prev_telemetry) });
    }

    0
}

/// Unmaps master-owned shared metrics and telemetry arenas during NGINX master exit.
#[unsafe(no_mangle)]
pub extern "C" fn aurora_master_exit() {
    let _guard = MASTER_ARENAS_MUTEX.lock();
    let prev_metrics = SHARED_METRICS_PTR.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !prev_metrics.is_null() {
        // SAFETY: `prev_metrics` was produced by `SharedMetricsArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedMetricsArena::from_raw_owned(prev_metrics) });
    }
    let prev_telemetry = SHARED_TELEMETRY_PTR.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !prev_telemetry.is_null() {
        // SAFETY: `prev_telemetry` was produced by `SharedTelemetryArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedTelemetryArena::from_raw_owned(prev_telemetry) });
    }
}

pub(crate) fn init_worker_with_shm_path(worker_id: u32, path_str: &str) -> u32 {
    init_worker_tracing();
    WORKER_ID.store(worker_id, Ordering::Relaxed);

    let metrics_ptr = SHARED_METRICS_PTR.load(Ordering::Acquire);
    let metrics_store = if !metrics_ptr.is_null() {
        // SAFETY: Master allocated `metrics_ptr` via `SharedMetricsArena::into_raw` prior to `fork()`.
        if let Some(arena) = unsafe { SharedMetricsArena::attach_inherited(metrics_ptr) } {
            MetricsStore::from_shared_arena(arena, worker_id as usize)
        } else {
            MetricsStore::single_worker()
        }
    } else {
        MetricsStore::single_worker()
    };
    let _ = init_global_metrics(Arc::new(metrics_store));

    let telemetry_ptr = SHARED_TELEMETRY_PTR.load(Ordering::Acquire);
    let telemetry_store = if !telemetry_ptr.is_null() {
        // SAFETY: Master allocated `telemetry_ptr` via `SharedTelemetryArena::into_raw` prior to `fork()`.
        if let Some(arena) = unsafe { SharedTelemetryArena::attach_inherited(telemetry_ptr) } {
            TelemetryStore::from_shared_arena(arena, worker_id as usize)
        } else {
            TelemetryStore::single_worker()
        }
    } else {
        TelemetryStore::single_worker()
    };
    let _ = init_global_telemetry_store(Arc::new(telemetry_store));

    let worker_count = WORKER_COUNT.load(Ordering::Acquire).max(1) as usize;
    let topology = WorkerTopology::new(worker_id as usize, worker_count);

    *SHM_PATH.lock() = Some(path_str.to_string());
    match BundleShmReader::new(path_str) {
        Ok(reader) => {
            *SHM_READER.lock() = Some(reader);
        }
        Err(_) => return 1,
    }

    ensure_shadow_started(worker_id, topology);
    aurora_policy_sync();
    0
}

/// Initializes the worker's SHM reader, clock thread, and Shadow plugin supervisor
/// using the compiled-in canonical SHM path (`aurora_engine::BUNDLE_SHM_PATH`).
#[unsafe(no_mangle)]
pub extern "C" fn aurora_process_init(worker_id: u32) -> u32 {
    init_worker_with_shm_path(worker_id, BUNDLE_SHM_PATH)
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_process_exit() {
    *ACTIVE_SPACE.write() = None;
    *SHM_READER.lock() = None;
    if let Some(mut ctrl) = SHADOW_CTRL.lock().take() {
        let _ = ctrl.shutdown_tx.send(true);
        if let Some(t) = ctrl.thread.take() {
            let _ = t.join();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_policy_sync() {
    let mut reader_guard = SHM_READER.lock();
    let Some(reader) = reader_guard.as_mut() else {
        return;
    };

    let mut buf = SYNC_BUF.lock();
    let ShmReadStatus::Updated { seq, .. } = reader.try_read_into(&mut buf) else {
        return;
    };

    let prev_space = load_active_space();
    let prev_etps = prev_space.as_ref().map(|s| s.etp_registry.as_ref());
    let Ok(compiled) = compile_bundle_from_shm(&buf, prev_etps) else {
        return;
    };

    install_compiled_space(compiled);
    reader.commit_seq(seq);
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_policy_generation() -> u64 {
    load_active_space().map(|s| s.generation).unwrap_or(0)
}

/// Atomically publishes a compiled snapshot bundle into the inactive SHM bank.
///
/// # Safety
/// `data` must point to at least `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_shm_publish_bundle(
    generation: u64,
    data: *const u8,
    len: usize,
) -> u32 {
    if data.is_null() || len == 0 {
        return 1;
    }
    let Some(path) = SHM_PATH.lock().clone() else {
        return 1;
    };
    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    if BundleShmWriter::publish(&path, generation, slice).is_ok() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::init_worker_tracing;

    #[test]
    fn test_init_worker_tracing_is_idempotent_and_safe_when_global_already_set() {
        init_worker_tracing();
        init_worker_tracing();
        init_worker_tracing();

        // Global subscriber is already registered; a subsequent try_init() must return Err without panicking.
        let second_init = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .with_ansi(false)
            .try_init();
        assert!(second_init.is_err());

        init_worker_tracing();
    }
}
