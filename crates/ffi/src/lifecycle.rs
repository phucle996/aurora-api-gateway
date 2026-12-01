//! Lifecycle, ActiveSpace Management, SHM A/B Sync, and Shadow Supervisor (`ffi::lifecycle`).

use aurora_observability::global_telemetry_store;
use aurora_engine::{
    BUNDLE_SHM_PATH, BundleShmReader, BundleShmWriter, ShmReadStatus, hardware::probe_kernel,
};
use aurora_observability::global_metrics_ref;
use aurora_plugin::{
    CompiledGatewaySpace, LoadedPlugin, compile_bundle_from_shm, create_plugin_task_state,
    create_task_handle, reconcile_plugin_tasks, set_core_shadow_handle, set_supervisor_handle,
    shutdown_plugin_tasks,
};
use libc::c_void;
use parking_lot::{Mutex, RwLock};
use std::sync::Arc;
use std::thread::JoinHandle;
use tokio::sync::{mpsc, watch};

pub(crate) static ACTIVE_SPACE: RwLock<Option<Arc<CompiledGatewaySpace>>> = RwLock::new(None);
static SHM_PATH: Mutex<Option<String>> = Mutex::new(None);
static SHM_READER: Mutex<Option<BundleShmReader>> = Mutex::new(None);
static SYNC_BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());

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

fn ensure_shadow_started(worker_id: u32) {
    let mut guard = SHADOW_CTRL.lock();
    if guard.is_some() {
        return;
    }

    let (reconcile_tx, mut reconcile_rx) = mpsc::unbounded_channel::<Vec<LoadedPlugin>>();
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let thread = std::thread::Builder::new()
        .name(format!("aurora-shadow-{worker_id}"))
        .spawn(move || {
            let _ = aurora_engine::set_current_thread_idle_priority();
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
                    tokio::time::interval(std::time::Duration::from_millis(50));
                let shadow_slice = [shadow_handle];

                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown_rx.changed() => {
                            shutdown_plugin_tasks(&mut task_state).await;
                            break;
                        }
                        Some(plugins) = reconcile_rx.recv() => {
                            reconcile_plugin_tasks(
                                &mut task_state,
                                &plugins,
                                &sup_handle,
                                &shadow_slice,
                            )
                            .await;
                        }
                        _ = telemetry_tick.tick() => {
                            let store = global_telemetry_store();
                            for lane in 0..store.active_cores {
                                store.flush_lane(lane, 256);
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
    global_metrics_ref().global().set_active_generation(space.generation);

    if let Some(ctrl) = SHADOW_CTRL.lock().as_ref() {
        let _ = ctrl.reconcile_tx.send(space.background.clone());
    }

    *ACTIVE_SPACE.write() = Some(Arc::new(space));
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_abi_version() -> u32 {
    crate::abi::AURORA_ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_probe_kernel() -> u32 {
    let kp = probe_kernel();
    ((kp.version.major & 0xff) << 16) | ((kp.version.minor & 0xff) << 8) | (kp.version.patch & 0xff)
}

pub(crate) fn init_worker_with_shm_path(worker_id: u32, path_str: &str) -> u32 {
    aurora_engine::clock::init_clock();
    *SHM_PATH.lock() = Some(path_str.to_string());
    match BundleShmReader::new(path_str) {
        Ok(reader) => {
            *SHM_READER.lock() = Some(reader);
        }
        Err(_) => return 1,
    }

    ensure_shadow_started(worker_id);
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

#[unsafe(no_mangle)]
pub extern "C" fn aurora_release_conn_token(_token: u64) {}

/// Releases a previously pinned cache entry pointer.
///
/// # Safety
/// `cache_pin_ptr` must be null or a pointer previously obtained from `AuroraIngressOutcome`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_release_cache_pin(_cache_pin_ptr: *mut c_void) {}
