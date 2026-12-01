//! Host Worker Thread, Core-Pinned Concurrency Registry & Watchdog Heartbeats (`crate::worker`).
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────────────────────┐
//! │                    FRONTLINE TRAFFIC vs SHADOW vs CONTROL PLANE                         │
//! ├─────────────────────────────────────────────────────────────────────────────────────────┤
//! │  Core N ──┬──► aurora-worker-{N}  (WorkerRole::Traffic, SCHED_OTHER, Request Hot Path)   │
//! │           └──► aurora-shadow-{N}  (WorkerRole::Shadow,  SCHED_IDLE,  Pool/DNS/Telemetry) │
//! │                                                                                         │
//! │  Supervisor ──► aurora-supervisor (SCHED_OTHER, UDS IPC Reload + Health/Watchdog Plane)  │
//! │                                                                                         │
//! │  WorkerRegistry     (OnceLock<RwLock<...>>): Process-wide SSOT for core & role state    │
//! │  WorkerHeartbeats   (#[repr(C, align(64))]): Isolated 64B cache-line watchdog array     │
//! └─────────────────────────────────────────────────────────────────────────────────────────┘
//! ```

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

/// Strongly-typed identifier for an OS worker thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkerId(pub u32);

/// Cache-line-aligned task counter & weight load record owned per worker lane.
#[repr(C, align(64))]
#[derive(Debug)]
pub struct LaneTaskLoad {
    pub active_weight: AtomicU32,
    pub active_tasks: AtomicU32,
}

/// Initializes a fresh zero-load counter pair for a worker lane.
#[inline]
pub const fn create_lane_task_load() -> LaneTaskLoad {
    LaneTaskLoad {
        active_weight: AtomicU32::new(0),
        active_tasks: AtomicU32::new(0),
    }
}

/// Unconditionally registers an active task and its explicit `task_weight` (`u8`) onto `load`.
#[inline(always)]
pub fn register_task_weight(load: &LaneTaskLoad, task_weight: u8) {
    load.active_tasks.fetch_add(1, Ordering::AcqRel);
    if task_weight > 0 {
        load.active_weight
            .fetch_add(task_weight as u32, Ordering::AcqRel);
    }
}

/// Attempts lock-free registration of `task_weight` onto `load` when `active_tasks < max_tasks`.
#[inline(always)]
pub fn try_register_task_weight(load: &LaneTaskLoad, max_tasks: u32, task_weight: u8) -> bool {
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

/// Unregisters a task's `task_weight` from `load`. Returns `true` when `active_tasks` hits zero.
#[inline(always)]
pub fn unregister_task_weight(load: &LaneTaskLoad, task_weight: u8) -> bool {
    if task_weight > 0 {
        load.active_weight
            .fetch_sub(task_weight as u32, Ordering::AcqRel);
    }
    load.active_tasks.fetch_sub(1, Ordering::AcqRel) == 1
}

/// Selects the lane item whose `(active_weight, active_tasks)` is minimal.
#[inline]
pub fn select_lightest_lane<T>(items: &[T], load_of: impl Fn(&T) -> &LaneTaskLoad) -> Option<&T> {
    items.iter().min_by_key(|item| {
        let l = load_of(item);
        (
            l.active_weight.load(Ordering::Acquire),
            l.active_tasks.load(Ordering::Acquire),
        )
    })
}

impl std::fmt::Display for WorkerId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "worker-{}", self.0)
    }
}

/// Operational role of a worker thread running in the Data Plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerRole {
    /// Primary Traffic Worker: Pinned to CPU core, normal priority (`SCHED_OTHER`), serves user traffic hot path.
    Traffic,
    /// Shadow Worker: Pinned to the same CPU core, lowest priority (`SCHED_IDLE`), executes all background logistics & plugin tasks.
    Shadow,
}

impl std::fmt::Display for WorkerRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Traffic => write!(f, "Traffic"),
            Self::Shadow => write!(f, "Shadow"),
        }
    }
}

/// Lifecycle execution state of a worker thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerState {
    /// Worker thread has been spawned and is initializing its runtime event loop.
    Starting,
    /// Worker thread is actively polling I/O events and processing requests.
    Running,
    /// Worker thread received shutdown signal and is draining active streams/tasks.
    Draining,
    /// Worker thread terminated execution cleanly.
    Stopped,
    /// Worker thread terminated abnormally due to an unhandled panic.
    Panicked,
}

impl std::fmt::Display for WorkerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Starting => write!(f, "Starting"),
            Self::Running => write!(f, "Running"),
            Self::Draining => write!(f, "Draining"),
            Self::Stopped => write!(f, "Stopped"),
            Self::Panicked => write!(f, "Panicked"),
        }
    }
}

/// Point-in-time descriptor of an active worker thread on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerDescriptor {
    /// Unique identifier of this worker.
    pub id: WorkerId,
    /// Logical CPU core ID this worker is pinned to.
    pub core_id: usize,
    /// Operational role of this worker.
    pub role: WorkerRole,
    /// Current lifecycle execution state.
    pub state: WorkerState,
    /// Human-readable OS thread name (e.g. `aurora-worker-0`, `aurora-shadow-0`).
    pub thread_name: String,
}

/// Process-wide registry tracking active worker threads and core mappings.
#[derive(Debug, Default)]
pub struct WorkerRegistry {
    workers: RwLock<Vec<WorkerDescriptor>>,
}

static GLOBAL_WORKER_REGISTRY: OnceLock<WorkerRegistry> = OnceLock::new();

/// Returns the process-wide central WorkerRegistry instance.
pub fn global_worker_registry() -> &'static WorkerRegistry {
    GLOBAL_WORKER_REGISTRY.get_or_init(WorkerRegistry::new)
}

impl WorkerRegistry {
    /// Creates an empty worker registry.
    pub fn new() -> Self {
        Self {
            workers: RwLock::new(Vec::new()),
        }
    }

    /// Registers a newly spawned worker thread.
    pub fn register(
        &self,
        id: WorkerId,
        core_id: usize,
        role: WorkerRole,
        thread_name: impl Into<String>,
    ) {
        let descriptor = WorkerDescriptor {
            id,
            core_id,
            role,
            state: WorkerState::Starting,
            thread_name: thread_name.into(),
        };

        let mut workers = self.workers.write().unwrap();
        if let Some(pos) = workers.iter().position(|w| w.id == id && w.role == role) {
            workers[pos] = descriptor;
        } else {
            workers.push(descriptor);
        }
    }

    /// Updates the lifecycle state of a registered worker.
    pub fn set_state(&self, id: WorkerId, role: WorkerRole, state: WorkerState) {
        let Ok(mut workers) = self.workers.write() else {
            return;
        };
        if let Some(worker) = workers.iter_mut().find(|w| w.id == id && w.role == role) {
            worker.state = state;
        }
    }

    /// Returns a point-in-time snapshot of all registered workers.
    pub fn list(&self) -> Vec<WorkerDescriptor> {
        self.workers.read().unwrap().clone()
    }

    /// Returns the number of currently active (Running or Draining) workers.
    pub fn active_count(&self) -> usize {
        self.workers
            .read()
            .unwrap()
            .iter()
            .filter(|w| w.state == WorkerState::Running || w.state == WorkerState::Draining)
            .count()
    }

    /// Clears all worker descriptors (typically during shutdown or tests).
    pub fn clear(&self) {
        if let Ok(mut workers) = self.workers.write() {
            workers.clear();
        }
    }
}

/// Returns the logical CPU core IDs allowed for this process by the OS/cgroups.
pub fn get_allowed_cores() -> Vec<usize> {
    #[cfg(target_os = "linux")]
    {
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        let ret =
            unsafe { libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) };
        if ret == 0 {
            let mut cores = Vec::new();
            for i in 0..libc::CPU_SETSIZE as usize {
                if unsafe { libc::CPU_ISSET(i, &set) } {
                    cores.push(i);
                }
            }
            if !cores.is_empty() {
                return cores;
            }
        }
    }

    // Fallback if not on Linux or if sched_getaffinity returns empty
    let count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    (0..count).collect()
}

/// Pins the calling OS thread to the specified logical CPU core ID.
pub fn pin_current_thread_to_core(core_id: usize) -> bool {
    #[cfg(target_os = "linux")]
    {
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(core_id, &mut set);
            let ret = libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
            ret == 0
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = core_id;
        true
    }
}

/// Isolated 64-byte cache-line slab holding up to 8 worker watchdog timestamps (`AtomicU64`).
///
/// Stored separately from read-mostly hot-path data so periodic worker heartbeats never
/// trigger MESI invalidations on serving-path cache lines.
#[repr(C, align(64))]
#[derive(Debug)]
struct WatchdogCacheLine {
    slots: [AtomicU64; 8],
}

impl WatchdogCacheLine {
    fn zeroed() -> Self {
        Self {
            slots: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

/// Lock-free worker watchdog heartbeat array shared between traffic workers and `health_probe`.
#[derive(Debug)]
pub struct WorkerHeartbeats {
    lines: Box<[WatchdogCacheLine]>,
    worker_count: usize,
}

impl WorkerHeartbeats {
    /// Allocates an isolated cache-line-aligned heartbeat table for `worker_count` traffic workers.
    pub fn new(worker_count: usize) -> Self {
        let count = worker_count.max(1);
        let num_lines = count.div_ceil(8);
        let lines = (0..num_lines)
            .map(|_| WatchdogCacheLine::zeroed())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            lines,
            worker_count: count,
        }
    }

    /// Returns the number of monitored traffic workers.
    #[inline(always)]
    pub const fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Updates `worker_id`'s latest observed monotonic/unix nanosecond tick (`Relaxed` single store).
    #[inline(always)]
    pub fn touch(&self, worker_id: usize, now_ns: u64) {
        if worker_id < self.worker_count {
            self.lines[worker_id >> 3].slots[worker_id & 7].store(now_ns, Ordering::Relaxed);
        }
    }

    /// Initializes or refreshes all worker slots to `now_ns` when arming the watchdog.
    pub fn stamp_all(&self, now_ns: u64) {
        for id in 0..self.worker_count {
            self.touch(id, now_ns);
        }
    }

    /// Returns `true` iff every monitored worker ticked within `max_stall_ns` of `now_ns`.
    #[inline]
    pub fn all_alive(&self, now_ns: u64, max_stall_ns: u64) -> bool {
        for id in 0..self.worker_count {
            let last = self.lines[id >> 3].slots[id & 7].load(Ordering::Relaxed);
            if last == 0 || now_ns.saturating_sub(last) > max_stall_ns {
                return false;
            }
        }
        true
    }
}

/// Core allocation strategy mapping host hardware cores directly to Data Plane traffic workers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorePartition {
    /// Full list of logical CPU core IDs permitted by the host OS and container cgroups.
    pub allowed_cores: Vec<usize>,

    /// Logical core IDs dedicated strictly to Data Plane traffic workers (100% of allowed cores).
    ///
    /// # Invariant
    /// Every allowed core is assigned a traffic worker thread affined via `sched_setaffinity`.
    /// Worker threads execute single-threaded Tokio event loops to maximize network I/O throughput.
    pub traffic_cores: Vec<usize>,
}

impl CorePartition {
    /// Derives the zero-waste hardware core partitioning plan from allowed OS/cgroups core IDs.
    ///
    /// # Sizing Rules
    /// - **Empty input**: Defaults safely to `[0]` (1 traffic worker on Core 0).
    /// - **N Cores**: Allocates all `N` cores to `traffic_cores` (100% edge capacity).
    ///   Shadow logistics tasks run on companion threads utilizing idle CPU cycles.
    pub fn plan(allowed: &[usize]) -> Self {
        let cores = if allowed.is_empty() {
            vec![0]
        } else {
            allowed.to_vec()
        };

        Self {
            allowed_cores: cores.clone(),
            traffic_cores: cores,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_core_partition_empty_fallback() {
        let p = CorePartition::plan(&[]);
        assert_eq!(p.allowed_cores, vec![0]);
        assert_eq!(p.traffic_cores, vec![0]);
    }

    #[test]
    fn test_core_partition_single_core() {
        let p = CorePartition::plan(&[0]);
        assert_eq!(p.allowed_cores, vec![0]);
        assert_eq!(p.traffic_cores, vec![0]);
    }

    #[test]
    fn test_core_partition_two_cores_all_traffic() {
        let p = CorePartition::plan(&[0, 1]);
        assert_eq!(p.allowed_cores, vec![0, 1]);
        assert_eq!(p.traffic_cores, vec![0, 1]);
    }

    #[test]
    fn test_core_partition_four_cores_all_traffic() {
        let p = CorePartition::plan(&[0, 1, 2, 3]);
        assert_eq!(p.allowed_cores, vec![0, 1, 2, 3]);
        assert_eq!(p.traffic_cores, vec![0, 1, 2, 3]);
    }

    #[test]
    fn test_core_partition_eight_cores_all_traffic_with_arbitrary_ids() {
        let allowed = vec![10, 11, 12, 13, 14, 15, 16, 17];
        let p = CorePartition::plan(&allowed);
        assert_eq!(p.allowed_cores, allowed);
        assert_eq!(p.traffic_cores, allowed);
    }

    #[test]
    fn test_worker_registry_lifecycle() {
        let reg = WorkerRegistry::new();
        let w_id = WorkerId(0);

        reg.register(w_id, 2, WorkerRole::Traffic, "aurora-worker-0");
        reg.register(w_id, 2, WorkerRole::Shadow, "velda-shadow-0");

        assert_eq!(reg.list().len(), 2);

        reg.set_state(w_id, WorkerRole::Traffic, WorkerState::Running);
        assert_eq!(reg.active_count(), 1);

        reg.set_state(w_id, WorkerRole::Shadow, WorkerState::Running);
        assert_eq!(reg.active_count(), 2);

        reg.set_state(w_id, WorkerRole::Traffic, WorkerState::Stopped);
        assert_eq!(reg.active_count(), 1);
    }

    #[test]
    fn test_get_allowed_cores_and_pin() {
        let cores = get_allowed_cores();
        assert!(!cores.is_empty(), "allowed cores must not be empty");

        let target_core = cores[0];
        let ok = pin_current_thread_to_core(target_core);
        assert!(ok, "pinning to first allowed core must succeed");
    }

    #[test]
    fn test_worker_heartbeats_cache_line_and_stall_detection() {
        assert_eq!(std::mem::align_of::<WatchdogCacheLine>(), 64);
        assert_eq!(std::mem::size_of::<WatchdogCacheLine>(), 64);

        let hb = WorkerHeartbeats::new(4);
        assert_eq!(hb.lines.len(), 1);
        assert_eq!(hb.worker_count(), 4);
        assert!(!hb.all_alive(1_000_000, 500_000));

        hb.stamp_all(1_000_000);
        assert!(hb.all_alive(1_400_000, 500_000));

        // Workers 0, 1, 3 advance; worker 2 stalls past threshold.
        hb.touch(0, 2_000_000);
        hb.touch(1, 2_000_000);
        hb.touch(3, 2_000_000);
        assert!(!hb.all_alive(2_000_000, 500_000));

        // Worker 2 recovers.
        hb.touch(2, 1_900_000);
        assert!(hb.all_alive(2_000_000, 500_000));
    }
}
