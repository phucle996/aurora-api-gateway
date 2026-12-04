use crate::marshal::record_ffi_error;
use aurora_engine::{BUNDLE_SHM_PATH, BundleShmReader, BundleShmWriter, ShmReadStatus};
use aurora_observability::{
    MAX_METRIC_WORKERS, MetricsStore, SHARED_TELEMETRY_RING_CAPACITY, SharedMetricsArena,
    SharedTelemetryArena, TelemetryStore, global_metrics_ref, global_telemetry_store,
    init_global_metrics, init_global_telemetry_store,
};
use aurora_plugin::{
    CompiledGatewaySpace, LoadedPlugin, SharedRateLimitPool, WorkerTopology,
    compile_bundle_from_shm, create_plugin_task_state, create_task_handle,
    init_global_rate_limit_pool, reconcile_plugin_tasks_for_worker, set_core_shadow_handle,
    set_supervisor_handle, shutdown_plugin_tasks,
};
use parking_lot::{Mutex, RwLock};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use tokio::sync::{mpsc, watch};

static ACTIVE_SPACE: RwLock<Option<Arc<CompiledGatewaySpace>>> = RwLock::new(None);
static SPACE_EPOCH: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static TLS_SPACE: RefCell<(u64, Option<Arc<CompiledGatewaySpace>>)> = const { RefCell::new((0, None)) };
}

static SHM_PATH: Mutex<Option<String>> = Mutex::new(None);
static SHM_READER: Mutex<Option<BundleShmReader>> = Mutex::new(None);
static SYNC_BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());

static SHARED_METRICS_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static SHARED_TELEMETRY_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static SHARED_RATE_LIMIT_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static WORKER_COUNT: AtomicU32 = AtomicU32::new(1);
static WORKER_ID: AtomicU32 = AtomicU32::new(0);
static MASTER_ARENAS_MUTEX: Mutex<()> = Mutex::new(());
static TRACING_INIT: std::sync::Once = std::sync::Once::new();

struct ShadowController {
    reconcile_tx: mpsc::UnboundedSender<Vec<LoadedPlugin>>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<JoinHandle<()>>,
}

static SHADOW_CTRL: Mutex<Option<ShadowController>> = Mutex::new(None);

#[cold]
#[inline(never)]
fn refresh_tls_space(slot: &RefCell<(u64, Option<Arc<CompiledGatewaySpace>>)>, epoch: u64) {
    let next = ACTIVE_SPACE.read().as_ref().map(Arc::clone);
    let mut guard = slot.borrow_mut();
    guard.0 = epoch;
    guard.1 = next;
}

#[inline(always)]
pub(crate) fn with_active_space<R>(f: impl FnOnce(Option<&CompiledGatewaySpace>) -> R) -> R {
    let epoch = SPACE_EPOCH.load(Ordering::Acquire);
    TLS_SPACE.with(|slot| {
        if slot.borrow().0 != epoch {
            refresh_tls_space(slot, epoch);
        }
        let guard = slot.borrow();
        f(guard.1.as_deref())
    })
}

#[cold]
#[inline(never)]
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

#[cold]
#[inline(never)]
fn ensure_shadow_started(worker_id: u32, topology: WorkerTopology) {
    let mut guard = SHADOW_CTRL.lock();
    if guard.is_some() {
        return;
    }

    let (reconcile_tx, mut reconcile_rx) = mpsc::unbounded_channel::<Vec<LoadedPlugin>>();
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (ready_tx, ready_rx) =
        std::sync::mpsc::sync_channel::<(tokio::runtime::Handle, aurora_plugin::TaskHandle)>(1);

    let thread = std::thread::Builder::new()
        .name(format!("aurora-shadow-{worker_id}"))
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("aurora shadow tokio runtime");

            let rt_handle = rt.handle().clone();
            let sup_handle = create_task_handle(rt_handle.clone(), 64);
            let shadow_handle = create_task_handle(rt_handle.clone(), 512);
            set_supervisor_handle(sup_handle.clone());
            set_core_shadow_handle(shadow_handle.clone());
            let _ = ready_tx.send((rt_handle, shadow_handle.clone()));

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

    if let Ok((rt_handle, shadow_handle)) = ready_rx.recv() {
        set_core_shadow_handle(shadow_handle);
        crate::async_hub::init_async_hub(rt_handle);
    }

    *guard = Some(ShadowController {
        reconcile_tx,
        shutdown_tx,
        thread,
    });
}

#[cold]
#[inline(never)]
fn install_compiled_space(space: CompiledGatewaySpace) {
    let global = global_metrics_ref().global();
    global.set_active_generation(space.generation);

    aurora_engine::catalog::set_global_route_catalog(Arc::clone(&space.route_catalog));

    if let Some(ctrl) = SHADOW_CTRL.lock().as_ref() {
        let _ = ctrl.reconcile_tx.send(space.background.clone());
    }

    let next_space = Arc::new(space);
    let (had_prev, new_epoch) = {
        let mut active = ACTIVE_SPACE.write();
        let prev = active.replace(Arc::clone(&next_space)).is_some();
        let epoch = SPACE_EPOCH.fetch_add(1, Ordering::Release).wrapping_add(1);
        (prev, epoch)
    };
    TLS_SPACE.with(|slot| {
        let mut guard = slot.borrow_mut();
        guard.0 = new_epoch;
        guard.1 = Some(next_space);
    });

    if WORKER_ID.load(Ordering::Relaxed) == 0 && had_prev {
        global.config_reload();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_abi_version() -> u32 {
    crate::abi::AURORA_ABI_VERSION
}

#[cold]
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
    let Ok(rate_limit_pool) = SharedRateLimitPool::allocate(workers) else {
        return 1;
    };

    let _guard = MASTER_ARENAS_MUTEX.lock();
    WORKER_COUNT.store(workers as u32, Ordering::Release);

    let prev_metrics = SHARED_METRICS_PTR.swap(metrics_arena.into_raw(), Ordering::AcqRel);
    if !prev_metrics.is_null() {
        // SAFETY: `prev_metrics` came from `SharedMetricsArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedMetricsArena::from_raw_owned(prev_metrics) });
    }

    let prev_telemetry = SHARED_TELEMETRY_PTR.swap(telemetry_arena.into_raw(), Ordering::AcqRel);
    if !prev_telemetry.is_null() {
        // SAFETY: `prev_telemetry` came from `SharedTelemetryArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedTelemetryArena::from_raw_owned(prev_telemetry) });
    }

    let prev_rl = SHARED_RATE_LIMIT_PTR.swap(rate_limit_pool.into_raw(), Ordering::AcqRel);
    if !prev_rl.is_null() {
        // SAFETY: `prev_rl` came from `SharedRateLimitPool::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedRateLimitPool::from_raw_owned(prev_rl) });
    }

    0
}

#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn aurora_master_exit() {
    let _guard = MASTER_ARENAS_MUTEX.lock();
    let prev_metrics = SHARED_METRICS_PTR.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !prev_metrics.is_null() {
        // SAFETY: `prev_metrics` came from `SharedMetricsArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedMetricsArena::from_raw_owned(prev_metrics) });
    }
    let prev_telemetry = SHARED_TELEMETRY_PTR.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !prev_telemetry.is_null() {
        // SAFETY: `prev_telemetry` came from `SharedTelemetryArena::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedTelemetryArena::from_raw_owned(prev_telemetry) });
    }
    let prev_rl = SHARED_RATE_LIMIT_PTR.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !prev_rl.is_null() {
        // SAFETY: `prev_rl` came from `SharedRateLimitPool::into_raw` under `MASTER_ARENAS_MUTEX`.
        drop(unsafe { SharedRateLimitPool::from_raw_owned(prev_rl) });
    }
}

#[cold]
#[inline(never)]
pub(crate) fn init_worker_with_shm_path(worker_id: u32, path_str: &str) -> u32 {
    // QUIRK: Initialize worker stderr tracing strictly post-fork to avoid inheriting a locked master mutex.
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

    let rl_ptr = SHARED_RATE_LIMIT_PTR.load(Ordering::Acquire);
    if !rl_ptr.is_null() {
        // SAFETY: Master allocated `rl_ptr` via `SharedRateLimitPool::into_raw` prior to `fork()`.
        if let Some(pool) = unsafe { SharedRateLimitPool::attach_inherited(rl_ptr) } {
            init_global_rate_limit_pool(pool);
        }
    }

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

#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn aurora_process_init(worker_id: u32) -> u32 {
    init_worker_with_shm_path(worker_id, BUNDLE_SHM_PATH)
}

#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn aurora_process_begin_shutdown() {
    if let Some(ctrl) = SHADOW_CTRL.lock().as_ref() {
        let _ = ctrl.shutdown_tx.send(true);
    }
}

#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn aurora_process_exit() {
    let new_epoch = {
        let mut active = ACTIVE_SPACE.write();
        *active = None;
        SPACE_EPOCH.fetch_add(1, Ordering::Release).wrapping_add(1)
    };
    TLS_SPACE.with(|slot| {
        let mut guard = slot.borrow_mut();
        guard.0 = new_epoch;
        guard.1 = None;
    });
    *SHM_READER.lock() = None;
    if let Some(mut ctrl) = SHADOW_CTRL.lock().take() {
        let _ = ctrl.shutdown_tx.send(true);
        if let Some(t) = ctrl.thread.take() {
            let _ = t.join();
        }
    }
    crate::async_hub::shutdown_async_hub();
}

#[cold]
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

    let prev_space = ACTIVE_SPACE.read().as_ref().map(Arc::clone);
    let prev_etps = prev_space.as_ref().map(|s| s.etp_registry.as_ref());
    let compiled = match compile_bundle_from_shm(&buf, prev_etps) {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(seq, error = %err, "Failed to compile SHM bundle; keeping previous space");
            record_ffi_error();
            return;
        }
    };

    install_compiled_space(compiled);
    reader.commit_seq(seq);
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_policy_generation() -> u64 {
    with_active_space(|space| space.map_or(0, |s| s.generation))
}

/// # Safety
/// `data` must be null or readable for `len` bytes.
#[cold]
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
    // SAFETY: Caller guarantees `data` is readable for `len` bytes.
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
    fn tracing_init_idempotent() {
        init_worker_tracing();
        init_worker_tracing();

        let second = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .with_ansi(false)
            .try_init();
        assert!(second.is_err());
    }
}
