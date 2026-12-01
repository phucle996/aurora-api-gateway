//! Core-Local Task Dispatch Hooks (`aurora-plugin::hook`).
//!
//! ```text
//!   aurora-worker-{i} (SCHED_OTHER Hot Path)
//!     └─► try_dispatch_shadow(Task { name, task_weight, fut })
//!           └─► aurora_engine::try_register_task_weight + rt_handle.spawn(fut)
//! ```
//!
//! Stores thread-local [`TaskHandle`] slots so sporadic offloads dispatch via
//! `try_spawn_task` cleanly without `Box::pin(dyn Future)` or SPSC intermediate pumps.

use std::cell::Cell;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use crate::task::{Task, TaskHandle, try_spawn_task};

/// Thread-safe runtime handle slot populated when a Traffic Worker boots.
pub type TrafficHandleSlot = Arc<OnceLock<tokio::runtime::Handle>>;

static TRAFFIC_RUNTIME_HANDLES: OnceLock<RwLock<Vec<TrafficHandleSlot>>> = OnceLock::new();
static NEXT_WORKER_LANE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static LOCAL_SHADOW_HANDLE: std::cell::RefCell<Option<TaskHandle>> = const { std::cell::RefCell::new(None) };
    static LOCAL_SUPERVISOR_HANDLE: std::cell::RefCell<Option<TaskHandle>> = const { std::cell::RefCell::new(None) };
    static LOCAL_WORKER_LANE: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Registers the active Data Plane traffic worker runtime handles so `health_probe` can probe
/// event-loop responsiveness directly when active.
pub fn register_traffic_runtime_handles(handles: Vec<TrafficHandleSlot>) {
    let lock = TRAFFIC_RUNTIME_HANDLES.get_or_init(|| RwLock::new(Vec::new()));
    if let Ok(mut guard) = lock.write() {
        *guard = handles;
    }
}

/// Returns a snapshot of the registered Data Plane traffic worker runtime handles.
pub fn traffic_runtime_handles() -> Vec<TrafficHandleSlot> {
    TRAFFIC_RUNTIME_HANDLES
        .get()
        .and_then(|lock| lock.read().ok().map(|g| g.clone()))
        .unwrap_or_default()
}

/// Sets the explicit zero-based traffic worker lane ID for the calling OS worker thread.
#[inline]
pub fn set_current_worker_lane(lane: usize) {
    LOCAL_WORKER_LANE.with(|cell| cell.set(Some(lane)));
}

/// Returns the calling thread's traffic worker lane ID (falling back to monotonic assignment for tests).
#[inline(always)]
pub fn current_worker_lane() -> usize {
    LOCAL_WORKER_LANE.with(|cell| match cell.get() {
        Some(lane) => lane,
        None => {
            let lane = NEXT_WORKER_LANE.fetch_add(1, Ordering::Relaxed);
            cell.set(Some(lane));
            lane
        }
    })
}

/// Installs the paired Shadow Worker [`TaskHandle`] into the calling Traffic Worker thread.
pub fn set_core_shadow_handle(handle: TaskHandle) {
    LOCAL_SHADOW_HANDLE.with(|cell| {
        *cell.borrow_mut() = Some(handle);
    });
}

/// Dispatches a concrete, unboxed `Task<F>` onto this core's paired Shadow Worker.
#[inline(always)]
pub fn try_dispatch_shadow<F>(task: Task<F>) -> Result<(), Task<F>>
where
    F: Future<Output = ()> + Send + 'static,
{
    LOCAL_SHADOW_HANDLE.with(|c| {
        let borrow = c.borrow();
        match borrow.as_ref() {
            Some(handle) => try_spawn_task(handle, task).map(|_| ()),
            None => Err(task),
        }
    })
}

/// Installs the `aurora-supervisor` [`TaskHandle`] into the calling control-plane thread.
pub fn set_supervisor_handle(handle: TaskHandle) {
    LOCAL_SUPERVISOR_HANDLE.with(|cell| {
        *cell.borrow_mut() = Some(handle);
    });
}

/// Dispatches a concrete control-plane `Task<F>` onto `aurora-supervisor` (`SCHED_OTHER`).
#[inline(always)]
pub fn try_dispatch_supervisor<F>(task: Task<F>) -> Result<(), Task<F>>
where
    F: Future<Output = ()> + Send + 'static,
{
    LOCAL_SUPERVISOR_HANDLE.with(|c| {
        let borrow = c.borrow();
        match borrow.as_ref() {
            Some(handle) => try_spawn_task(handle, task).map(|_| ()),
            None => Err(task),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::create_task_handle;

    #[tokio::test]
    async fn test_shadow_hook_dispatch() {
        let handle = create_task_handle(tokio::runtime::Handle::current(), 16);
        set_core_shadow_handle(handle);

        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag_clone = flag.clone();
        assert!(
            try_dispatch_shadow(Task {
                name: "test_hook",
                task_weight: 1,
                fut: async move {
                    flag_clone.store(true, Ordering::Release);
                },
            })
            .is_ok()
        );

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(flag.load(Ordering::Acquire));
    }
}
