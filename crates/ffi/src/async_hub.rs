use std::collections::VecDeque;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use aurora_plugin::{AsyncIngressJob, AsyncIngressOutcome};
use parking_lot::Mutex;

use crate::abi::AURORA_ASYNC_MAX_PENDING;

const SLOT_MASK: usize = AURORA_ASYNC_MAX_PENDING - 1;
const _: () = assert!(AURORA_ASYNC_MAX_PENDING.is_power_of_two() && AURORA_ASYNC_MAX_PENDING <= 65536);

pub(crate) struct CompletedIngress {
    pub plan_id: u32,
    pub next_idx: usize,
    pub targets: u32,
    pub outcome: AsyncIngressOutcome,
}

struct PendingSlot {
    generation: u32,
    in_use: bool,
    plan_id: u32,
    next_idx: u16,
    targets: u32,
    outcome: Option<AsyncIngressOutcome>,
}

struct HubState {
    free_list: Vec<u16>,
    slots: Box<[PendingSlot]>,
    ready: VecDeque<u64>,
}

struct AsyncHub {
    eventfd: AtomicI32,
    rt_handle: tokio::runtime::Handle,
    state: Mutex<HubState>,
}

impl Drop for AsyncHub {
    fn drop(&mut self) {
        let fd = self.eventfd.swap(-1, Ordering::AcqRel);
        if fd >= 0 {
            // SAFETY: `fd` is owned exclusively by this `AsyncHub` and swapped out once.
            unsafe {
                libc::close(fd);
            }
        }
    }
}

static ASYNC_HUB: Mutex<Option<Arc<AsyncHub>>> = Mutex::new(None);

#[cold]
#[inline(never)]
pub(crate) fn init_async_hub(rt_handle: tokio::runtime::Handle) -> RawFd {
    // SAFETY: `eventfd` with non-blocking and close-on-exec flags takes no pointers.
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return -1;
    }

    let mut free_list = Vec::with_capacity(AURORA_ASYNC_MAX_PENDING);
    for i in (0..AURORA_ASYNC_MAX_PENDING).rev() {
        free_list.push(i as u16);
    }
    let slots = (0..AURORA_ASYNC_MAX_PENDING)
        .map(|_| PendingSlot {
            generation: 0,
            in_use: false,
            plan_id: 0,
            next_idx: 0,
            targets: 0,
            outcome: None,
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();

    let hub = Arc::new(AsyncHub {
        eventfd: AtomicI32::new(fd),
        rt_handle,
        state: Mutex::new(HubState {
            free_list,
            slots,
            ready: VecDeque::with_capacity(256),
        }),
    });
    *ASYNC_HUB.lock() = Some(hub);
    fd
}

#[cold]
#[inline(never)]
pub(crate) fn shutdown_async_hub() {
    *ASYNC_HUB.lock() = None;
}

#[cold]
#[inline(never)]
pub(crate) fn submit_pending(
    plan_id: u32,
    next_idx: usize,
    targets: u32,
    job: AsyncIngressJob,
) -> Option<u64> {
    let hub = ASYNC_HUB.lock().as_ref().map(Arc::clone)?;

    let (slot_idx, epoch) = {
        let mut st = hub.state.lock();
        let idx = st.free_list.pop()? as usize;
        let slot = &mut st.slots[idx];
        let mut next_gen = slot.generation.wrapping_add(1);
        if next_gen == 0 {
            next_gen = 1;
        }
        slot.generation = next_gen;
        slot.in_use = true;
        slot.plan_id = plan_id;
        slot.next_idx = next_idx as u16;
        slot.targets = targets;
        slot.outcome = None;
        (idx, next_gen)
    };

    let pending_id = ((epoch as u64) << 16) | (slot_idx as u64);
    let hub_bg = Arc::clone(&hub);
    hub.rt_handle.spawn(async move {
        let outcome = job.await;
        let should_notify = {
            let mut st = hub_bg.state.lock();
            let slot = &mut st.slots[slot_idx];
            if slot.in_use && slot.generation == epoch {
                slot.outcome = Some(outcome);
                st.ready.push_back(pending_id);
                true
            } else {
                false
            }
        };
        if should_notify {
            let fd = hub_bg.eventfd.load(Ordering::Acquire);
            if fd >= 0 {
                let inc: u64 = 1;
                // SAFETY: `inc` is an 8-byte stack u64 written to a valid `eventfd`.
                let _ = unsafe {
                    libc::write(fd, (&inc as *const u64).cast::<libc::c_void>(), 8)
                };
            }
        }
    });

    Some(pending_id)
}

#[cold]
#[inline(never)]
pub(crate) fn take_completed(pending_id: u64) -> Option<CompletedIngress> {
    if pending_id == 0 {
        return None;
    }
    let hub = ASYNC_HUB.lock().as_ref().map(Arc::clone)?;
    let slot_idx = (pending_id as usize) & SLOT_MASK;
    let epoch = (pending_id >> 16) as u32;

    let mut st = hub.state.lock();
    let slot = &mut st.slots[slot_idx];
    if !slot.in_use || slot.generation != epoch {
        return None;
    }
    let outcome = slot.outcome.take()?;
    let res = CompletedIngress {
        plan_id: slot.plan_id,
        next_idx: slot.next_idx as usize,
        targets: slot.targets,
        outcome,
    };
    slot.in_use = false;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    st.free_list.push(slot_idx as u16);
    Some(res)
}

#[cold]
#[inline(never)]
pub(crate) fn cancel_pending(pending_id: u64) {
    if pending_id == 0 {
        return;
    }
    let Some(hub) = ASYNC_HUB.lock().as_ref().map(Arc::clone) else {
        return;
    };
    let slot_idx = (pending_id as usize) & SLOT_MASK;
    let epoch = (pending_id >> 16) as u32;

    let mut st = hub.state.lock();
    let slot = &mut st.slots[slot_idx];
    if slot.in_use && slot.generation == epoch {
        slot.in_use = false;
        slot.outcome = None;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        st.free_list.push(slot_idx as u16);
    }
}

#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn aurora_async_eventfd() -> i32 {
    ASYNC_HUB
        .lock()
        .as_ref()
        .map_or(-1, |h| h.eventfd.load(Ordering::Acquire))
}

/// # Safety
/// `out_ids` must be null or writable for `cap` `u64` elements.
#[cold]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_async_poll_ready(out_ids: *mut u64, cap: u32) -> u32 {
    if out_ids.is_null() || cap == 0 {
        return 0;
    }
    let Some(hub) = ASYNC_HUB.lock().as_ref().map(Arc::clone) else {
        return 0;
    };

    let mut st = hub.state.lock();
    let max_n = (cap as usize).min(st.ready.len());
    for i in 0..max_n {
        if let Some(pid) = st.ready.pop_front() {
            // SAFETY: Caller guarantees `out_ids` has capacity for at least `cap` elements.
            unsafe {
                *out_ids.add(i) = pid;
            }
        }
    }
    max_n as u32
}

#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn aurora_async_cancel(pending_id: u64) {
    cancel_pending(pending_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::LocalResponse;

    #[test]
    fn async_hub_roundtrip() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let efd = init_async_hub(rt.handle().clone());
        assert!(efd >= 0);
        assert_eq!(aurora_async_eventfd(), efd);

        let job: AsyncIngressJob = Box::pin(async {
            AsyncIngressOutcome::Respond {
                response: LocalResponse::from_static(401, br#"{"error":"unauthorized"}"#),
                headers: vec![(b"cache-control", b"no-store")],
            }
        });
        let pid = submit_pending(3, 2, 7, job).unwrap();
        assert_ne!(pid, 0);

        let mut ready = [0u64; 8];
        let mut got = 0u32;
        for _ in 0..100 {
            got = unsafe { aurora_async_poll_ready(ready.as_mut_ptr(), 8) };
            if got > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(got, 1);
        assert_eq!(ready[0], pid);

        let completed = take_completed(pid).unwrap();
        assert_eq!(completed.plan_id, 3);
        assert_eq!(completed.next_idx, 2);
        assert_eq!(completed.targets, 7);
        assert!(take_completed(pid).is_none());

        shutdown_async_hub();
        assert_eq!(aurora_async_eventfd(), -1);
    }
}
