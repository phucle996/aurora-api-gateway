//! Host Worker Thread Load Tracking, Allowed Cores & Watchdog Heartbeats (`crate::worker`).
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────────────────────┐
//! │                    WORKER LANE LOAD TRACKING & WATCHDOG HEARTBEATS                      │
//! ├─────────────────────────────────────────────────────────────────────────────────────────┤
//! │  LaneTaskLoad       (#[repr(C, align(64))]): Per-lane atomic weight & task counters     │
//! │  WorkerHeartbeats   (#[repr(C, align(64))]): Isolated 64B cache-line watchdog array     │
//! │  get_allowed_cores(): OS/cgroups CPU affinity mask query                                │
//! └─────────────────────────────────────────────────────────────────────────────────────────┘
//! ```

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_allowed_cores() {
        let cores = get_allowed_cores();
        assert!(!cores.is_empty(), "allowed cores must not be empty");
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
