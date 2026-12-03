//! Monomorphized Weighted Task Descriptor & Dispatch Functions (`aurora-plugin::task`).
//!
//! ```text
//!   Caller (plugin / ipc / reload / overload / mirror)
//!     └─► Task { name, task_weight: u8, fut: F }
//!           └─► spawn_task(&handle, task) / try_spawn_task(&handle, task)
//!                 ├─ aurora_engine::register_task_weight(&handle.load, task.task_weight)
//!                 └─ handle.rt_handle.spawn(async move { let _guard = guard; fut.await; })
//!                       └─► LLVM monomorphizes concrete F directly into Tokio's task frame
//! ```
//!
//! Pure data structs (`Task<F>`, `TaskHandle`) paired with free functions (zero OOP wrappers).
//! Delegates task-weight accounting directly to `aurora-engine` (`register_task_weight`,
//! `try_register_task_weight`, `unregister_task_weight`, `select_lightest_lane`).

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

#[repr(C, align(64))]
#[derive(Debug)]
pub struct LaneTaskLoad {
    pub active_weight: AtomicU32,
    pub active_tasks: AtomicU32,
}

#[inline]
pub const fn create_lane_task_load() -> LaneTaskLoad {
    LaneTaskLoad {
        active_weight: AtomicU32::new(0),
        active_tasks: AtomicU32::new(0),
    }
}

#[inline(always)]
fn register_task_weight(load: &LaneTaskLoad, task_weight: u8) {
    load.active_tasks.fetch_add(1, Ordering::AcqRel);
    if task_weight > 0 {
        load.active_weight
            .fetch_add(task_weight as u32, Ordering::AcqRel);
    }
}

#[inline(always)]
fn try_register_task_weight(load: &LaneTaskLoad, max_tasks: u32, task_weight: u8) -> bool {
    let reserved = load
        .active_tasks
        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
            (cur < max_tasks).then_some(cur + 1)
        });
    if reserved.is_err() {
        return false;
    }
    if task_weight > 0 {
        load.active_weight
            .fetch_add(task_weight as u32, Ordering::AcqRel);
    }
    true
}

#[inline(always)]
fn unregister_task_weight(load: &LaneTaskLoad, task_weight: u8) -> bool {
    if task_weight > 0 {
        load.active_weight
            .fetch_sub(task_weight as u32, Ordering::AcqRel);
    }
    load.active_tasks.fetch_sub(1, Ordering::AcqRel) == 1
}

#[inline]
fn select_lightest_lane<T>(items: &[T], load_of: impl Fn(&T) -> &LaneTaskLoad) -> Option<&T> {
    items.iter().min_by_key(|item| {
        let l = load_of(item);
        (
            l.active_weight.load(Ordering::Acquire),
            l.active_tasks.load(Ordering::Acquire),
        )
    })
}

/// Concrete, unboxed task handed off onto a [`TaskHandle`] (`Shadow` or `Supervisor`).
pub struct Task<F> {
    /// Static human-readable label for tracing and diagnostics.
    pub name: &'static str,
    /// Explicit scalar `u8` scheduling weight (`0..=100`; write `0` explicitly when zero).
    pub task_weight: u8,
    /// Concrete async future (never type-erased until Tokio allocates its task frame).
    pub fut: F,
}

impl<F> std::fmt::Debug for Task<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task")
            .field("name", &self.name)
            .field("task_weight", &self.task_weight)
            .finish_non_exhaustive()
    }
}

/// RAII weight/count release guard calling `aurora_engine::unregister_task_weight` on drop.
struct TaskWeightGuard {
    task_weight: u8,
    load: Arc<LaneTaskLoad>,
    drained: Arc<Notify>,
}

impl Drop for TaskWeightGuard {
    #[inline]
    fn drop(&mut self) {
        if unregister_task_weight(&self.load, self.task_weight) {
            self.drained.notify_waiters();
        }
    }
}

/// Zero-overhead wrapper polling `fut` directly without async-block state-machine duplication.
/// Field order (`fut` before `_guard`) ensures `fut` drops before `task_weight` is released.
struct GuardedFuture<F> {
    fut: F,
    _guard: TaskWeightGuard,
}

impl<F: Future<Output = ()>> Future for GuardedFuture<F> {
    type Output = ();

    #[inline(always)]
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        // SAFETY: `fut` is structurally pinned when `Self` is pinned; `_guard` is `Unpin`
        // and never exposed via `Pin`.
        let fut = unsafe { self.map_unchecked_mut(|s| &mut s.fut) };
        fut.poll(cx)
    }
}

/// Flat task submission handle targeting a worker's [`tokio::runtime::Handle`].
#[derive(Clone, Debug)]
pub struct TaskHandle {
    pub rt_handle: tokio::runtime::Handle,
    pub load: Arc<LaneTaskLoad>,
    pub drained: Arc<Notify>,
    pub max_tasks: u32,
}

/// Creates a [`TaskHandle`] bound to `rt_handle` with concurrency limit `max_tasks`.
#[inline]
pub fn create_task_handle(rt_handle: tokio::runtime::Handle, max_tasks: u32) -> TaskHandle {
    TaskHandle {
        rt_handle,
        load: Arc::new(create_lane_task_load()),
        drained: Arc::new(Notify::new()),
        max_tasks,
    }
}

/// Creates an unbounded [`TaskHandle`] bound to the current Tokio runtime (control/tests).
#[inline]
pub fn current_task_handle() -> TaskHandle {
    create_task_handle(tokio::runtime::Handle::current(), u32::MAX)
}

/// Picks the handle with the lowest live `(active_weight, active_tasks)` via `aurora-engine`.
#[inline]
pub fn select_lightest_handle(handles: &[TaskHandle]) -> Option<&TaskHandle> {
    select_lightest_lane(handles, |h| &h.load)
}

/// Unconditionally registers `task.task_weight` in `aurora-engine` and spawns `task.fut`
/// directly onto `handle.rt_handle`.
#[inline(always)]
pub fn spawn_task<F>(handle: &TaskHandle, task: Task<F>) -> JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    register_task_weight(&handle.load, task.task_weight);
    let guard = TaskWeightGuard {
        task_weight: task.task_weight,
        load: Arc::clone(&handle.load),
        drained: Arc::clone(&handle.drained),
    };
    handle.rt_handle.spawn(GuardedFuture {
        fut: task.fut,
        _guard: guard,
    })
}

/// Lock-free bounded registration in `aurora-engine` + direct monomorphized spawn on `handle`.
#[inline(always)]
pub fn try_spawn_task<F>(handle: &TaskHandle, task: Task<F>) -> Result<JoinHandle<()>, Task<F>>
where
    F: Future<Output = ()> + Send + 'static,
{
    if !try_register_task_weight(&handle.load, handle.max_tasks, task.task_weight) {
        return Err(task);
    }
    let guard = TaskWeightGuard {
        task_weight: task.task_weight,
        load: Arc::clone(&handle.load),
        drained: Arc::clone(&handle.drained),
    };
    Ok(handle.rt_handle.spawn(GuardedFuture {
        fut: task.fut,
        _guard: guard,
    }))
}

/// Waits until every active task registered against `handle.load` completes and unregisters.
pub async fn wait_tasks_idle(handle: &TaskHandle) {
    use std::sync::atomic::Ordering;
    loop {
        let notified = handle.drained.notified();
        if handle.load.active_tasks.load(Ordering::Acquire) == 0 {
            return;
        }
        notified.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use tokio::sync::watch;

    #[tokio::test]
    async fn test_task_handle_tracks_weight_cap_and_drains() {
        let handle = create_task_handle(tokio::runtime::Handle::current(), 2);
        let (gate_tx, mut g1) = watch::channel(false);
        let mut g2 = gate_tx.subscribe();

        let j1 = try_spawn_task(
            &handle,
            Task {
                name: "w30",
                task_weight: 30,
                fut: async move {
                    let _ = g1.changed().await;
                },
            },
        )
        .unwrap();
        let j2 = try_spawn_task(
            &handle,
            Task {
                name: "w20",
                task_weight: 20,
                fut: async move {
                    let _ = g2.changed().await;
                },
            },
        )
        .unwrap();

        assert_eq!(handle.load.active_tasks.load(Ordering::Acquire), 2);
        assert_eq!(handle.load.active_weight.load(Ordering::Acquire), 50);

        assert!(
            try_spawn_task(
                &handle,
                Task {
                    name: "w10",
                    task_weight: 10,
                    fut: async {},
                },
            )
            .is_err()
        );

        let _ = gate_tx.send(true);
        let _ = (j1.await, j2.await);
        wait_tasks_idle(&handle).await;

        assert_eq!(handle.load.active_tasks.load(Ordering::Acquire), 0);
        assert_eq!(handle.load.active_weight.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn test_select_lightest_picks_minimum_active_weight() {
        let rt = tokio::runtime::Handle::current();
        let h0 = create_task_handle(rt.clone(), 16);
        let h1 = create_task_handle(rt, 16);

        let (gate_tx, mut g) = watch::channel(false);
        let j = spawn_task(
            &h0,
            Task {
                name: "heavy",
                task_weight: 80,
                fut: async move {
                    let _ = g.changed().await;
                },
            },
        );

        let handles = [h0.clone(), h1.clone()];
        let picked = select_lightest_handle(&handles).unwrap();
        assert_eq!(picked.load.active_weight.load(Ordering::Acquire), 0);

        let _ = gate_tx.send(true);
        let _ = j.await;
        wait_tasks_idle(&h0).await;
        assert_eq!(h0.load.active_weight.load(Ordering::Acquire), 0);
    }
}
