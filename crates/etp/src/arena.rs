use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::cell::UnsafeCell;
use std::fmt;
use std::mem::{MaybeUninit, align_of, size_of};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const PAGE_SIZE: usize = 4096;
pub const MAX_ARENA_SLOTS: usize = 128;
pub const MAX_BASELINE_SLOTS: usize = MAX_ARENA_SLOTS - 1;
const CONTROL_LINE_BYTES: usize = 64;

#[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
const AARCH64_PREFETCH_STRIDE: usize = 128;
#[cfg(all(target_arch = "aarch64", not(target_vendor = "apple")))]
const AARCH64_PREFETCH_STRIDE: usize = 64;

#[repr(C, align(64))]
pub struct ArenaControlLine {
    pub ready_bitmap: [AtomicU64; 2],
    pub busy_bitmap: [AtomicU64; 2],
    pub init_bitmap: [AtomicU64; 2],
    pub baseline_slots: u16,
    pub total_slots: u16,
    pub page_count: u16,
    pub replenishing: AtomicBool,
    pub replenish_pending: AtomicBool,
    _pad: [u8; 8],
}

const _: () = assert!(size_of::<ArenaControlLine>() == 64);
const _: () = assert!(align_of::<ArenaControlLine>() == 64);

#[repr(C, align(64))]
pub struct ArenaSlot<C> {
    conn: UnsafeCell<MaybeUninit<C>>,
    last_used_sec: UnsafeCell<u64>,
}

const _: () = assert!(size_of::<ArenaSlot<tokio::net::UdpSocket>>() == 64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyAcquire {
    Hit(usize),
    Empty { discarded: bool },
}

#[inline(always)]
pub fn prefetch_l1_control(ptr: *const u8) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `_mm_prefetch` is a non-faulting hint even on unmapped or null pointers.
    unsafe {
        core::arch::x86_64::_mm_prefetch(ptr as *const i8, core::arch::x86_64::_MM_HINT_T0);
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: `prfm` is a non-faulting cache prefetch hint instruction.
    unsafe {
        core::arch::asm!(
            "prfm pldl1keep, [{0}]",
            in(reg) ptr,
            options(nostack, preserves_flags, readonly)
        );
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = ptr;
    }
}

#[inline(always)]
pub fn prefetch_l2_slot(ptr: *const u8, size: usize) {
    #[cfg(target_arch = "x86_64")]
    {
        let mut offset = 0usize;
        while offset < size {
            // SAFETY: `_mm_prefetch` is a non-faulting hint.
            unsafe {
                core::arch::x86_64::_mm_prefetch(
                    ptr.wrapping_add(offset) as *const i8,
                    core::arch::x86_64::_MM_HINT_T1,
                );
            }
            offset += 64;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let mut offset = 0usize;
        while offset < size {
            let target = ptr.wrapping_add(offset);
            // SAFETY: `prfm` is a non-faulting prefetch hint.
            unsafe {
                core::arch::asm!(
                    "prfm pldl2keep, [{0}]",
                    in(reg) target,
                    options(nostack, preserves_flags, readonly)
                );
            }
            offset += AARCH64_PREFETCH_STRIDE;
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = (ptr, size);
    }
}

#[inline(always)]
pub fn prefetch_l1_slot(ptr: *const u8, size: usize) {
    #[cfg(target_arch = "x86_64")]
    {
        let mut offset = 0usize;
        while offset < size {
            // SAFETY: `_mm_prefetch` is a non-faulting hint.
            unsafe {
                core::arch::x86_64::_mm_prefetch(
                    ptr.wrapping_add(offset) as *const i8,
                    core::arch::x86_64::_MM_HINT_T0,
                );
            }
            offset += 64;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let mut offset = 0usize;
        while offset < size {
            let target = ptr.wrapping_add(offset);
            // SAFETY: `prfm` is a non-faulting prefetch hint.
            unsafe {
                core::arch::asm!(
                    "prfm pldl1keep, [{0}]",
                    in(reg) target,
                    options(nostack, preserves_flags, readonly)
                );
            }
            offset += AARCH64_PREFETCH_STRIDE;
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = (ptr, size);
    }
}

pub struct EtpPageArena<C> {
    base: NonNull<u8>,
    layout: Layout,
    pub(crate) baseline_slots: usize,
    pub(crate) total_slots: usize,
    pub(crate) page_count: usize,
    _marker: std::marker::PhantomData<ArenaSlot<C>>,
}

// SAFETY: `EtpPageArena` provides exclusive per-slot ownership via atomic bitmap transitions.
unsafe impl<C: Send> Send for EtpPageArena<C> {}
// SAFETY: Shared `&EtpPageArena` accesses coordinate slot initialization and lease handoff atomically.
unsafe impl<C: Send> Sync for EtpPageArena<C> {}

impl<C> fmt::Debug for EtpPageArena<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EtpPageArena")
            .field("arena_ptr", &format_args!("0x{:x}", self.base.as_ptr() as usize))
            .field("page_count", &self.page_count)
            .field("byte_len", &self.layout.size())
            .field("baseline_slots", &self.baseline_slots)
            .field("total_slots", &self.total_slots)
            .finish()
    }
}

impl<C> EtpPageArena<C> {
    const SLOTS_OFFSET: usize = if align_of::<ArenaSlot<C>>() > CONTROL_LINE_BYTES {
        align_of::<ArenaSlot<C>>()
    } else {
        CONTROL_LINE_BYTES
    };

    pub fn new(pool_size: usize) -> Self {
        let baseline_slots = pool_size.clamp(1, MAX_BASELINE_SLOTS);
        let slot_size = size_of::<ArenaSlot<C>>();

        let min_bytes = Self::SLOTS_OFFSET + baseline_slots * slot_size;
        let required_pages = min_bytes.div_ceil(PAGE_SIZE).max(1);
        let total_pages = required_pages + 1;
        let byte_len = total_pages * PAGE_SIZE;

        let raw_slots = (byte_len - Self::SLOTS_OFFSET) / slot_size;
        let total_slots = raw_slots.clamp(baseline_slots + 1, MAX_ARENA_SLOTS);
        debug_assert!(total_slots > baseline_slots);

        let layout = Layout::from_size_align(byte_len, PAGE_SIZE).expect("valid arena layout");
        // SAFETY: `layout` has non-zero page-aligned size.
        let raw_ptr = unsafe { alloc_zeroed(layout) };
        let Some(base) = NonNull::new(raw_ptr) else {
            handle_alloc_error(layout);
        };

        let ctrl_ptr = base.as_ptr() as *mut ArenaControlLine;
        // SAFETY: `base` points to `byte_len >= PAGE_SIZE` 4096-aligned writable allocation.
        unsafe {
            ctrl_ptr.write(ArenaControlLine {
                ready_bitmap: [AtomicU64::new(0), AtomicU64::new(0)],
                busy_bitmap: [AtomicU64::new(0), AtomicU64::new(0)],
                init_bitmap: [AtomicU64::new(0), AtomicU64::new(0)],
                baseline_slots: baseline_slots as u16,
                total_slots: total_slots as u16,
                page_count: total_pages as u16,
                replenishing: AtomicBool::new(false),
                replenish_pending: AtomicBool::new(false),
                _pad: [0u8; 8],
            });
        }

        Self {
            base,
            layout,
            baseline_slots,
            total_slots,
            page_count: total_pages,
            _marker: std::marker::PhantomData,
        }
    }

    #[inline(always)]
    pub fn control(&self) -> &ArenaControlLine {
        // SAFETY: offset 0 holds the initialized `ArenaControlLine` for the lifetime of `self`.
        unsafe { &*(self.base.as_ptr() as *const ArenaControlLine) }
    }

    // SAFETY: caller must ensure `idx < self.total_slots`.
    #[inline(always)]
    unsafe fn slot_ptr(&self, idx: usize) -> *mut ArenaSlot<C> {
        debug_assert!(idx < self.total_slots);
        // SAFETY: caller ensures `idx < self.total_slots`, within the allocated `self.layout`.
        unsafe {
            if size_of::<ArenaSlot<C>>() == 64 && Self::SLOTS_OFFSET == 64 {
                // QUIRK: separate `(idx << 6).add(64)` folds `[base + idx*64 + 64]` into a single AGU uop.
                self.base.as_ptr().add(idx << 6).add(64) as *mut ArenaSlot<C>
            } else {
                let slots_base = self.base.as_ptr().add(Self::SLOTS_OFFSET) as *mut ArenaSlot<C>;
                slots_base.add(idx)
            }
        }
    }

    #[inline(always)]
    fn word_mask(limit: usize, word: usize) -> u64 {
        let start = word * 64;
        if limit <= start {
            0
        } else {
            let bits = (limit - start).min(64);
            if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 }
        }
    }

    #[inline]
    pub fn ready_count(&self) -> usize {
        let ctrl = self.control();
        let w0 = ctrl.ready_bitmap[0].load(Ordering::Relaxed).count_ones() as usize;
        let w1 = ctrl.ready_bitmap[1].load(Ordering::Relaxed).count_ones() as usize;
        w0 + w1
    }

    #[inline]
    pub fn baseline_active_count(&self) -> usize {
        let ctrl = self.control();
        let mut total = 0usize;
        for w in 0..2 {
            let mask = Self::word_mask(self.baseline_slots, w);
            if mask == 0 {
                continue;
            }
            let active = (ctrl.ready_bitmap[w].load(Ordering::Acquire)
                | ctrl.busy_bitmap[w].load(Ordering::Acquire)
                | ctrl.init_bitmap[w].load(Ordering::Acquire))
                & mask;
            total += active.count_ones() as usize;
        }
        total
    }

    pub fn try_acquire_ready_slot(&self, idle_timeout_secs: u64) -> ReadyAcquire {
        prefetch_l1_control(self.base.as_ptr());
        let ctrl = self.control();
        let mut discarded = false;

        'scan: loop {
            let mut saw_any = false;
            for w in 0..2 {
                let valid_mask = Self::word_mask(self.total_slots, w);
                if valid_mask == 0 {
                    continue;
                }
                let mut bits = ctrl.ready_bitmap[w].load(Ordering::Acquire) & valid_mask;
                while bits != 0 {
                    saw_any = true;
                    let tz = bits.trailing_zeros() as usize;
                    let bit = 1u64 << tz;
                    bits &= !bit;

                    let prev = ctrl.ready_bitmap[w].fetch_and(!bit, Ordering::Acquire);
                    if (prev & bit) == 0 {
                        continue;
                    }

                    let idx = w * 64 + tz;
                    // SAFETY: clearing `ready_bitmap[idx]` transfers exclusive access to this thread while `init[idx] == 1`.
                    let slot = unsafe { &*self.slot_ptr(idx) };
                    prefetch_l1_slot(slot as *const ArenaSlot<C> as *const u8, size_of::<ArenaSlot<C>>());
                    ctrl.busy_bitmap[w].fetch_or(bit, Ordering::Relaxed);

                    // SAFETY: `busy_bitmap[idx] == 1` guarantees exclusive access to `last_used_sec`.
                    let last_used = unsafe { *slot.last_used_sec.get() };
                    let now = aurora_engine::clock::coarse_sec();
                    if now.saturating_sub(last_used) > idle_timeout_secs {
                        // SAFETY: this thread exclusively holds `busy` on an initialized slot.
                        unsafe { self.drop_expired_slot_in_place(w, bit, slot) };
                        discarded = true;
                        continue 'scan;
                    }

                    return ReadyAcquire::Hit(idx);
                }
            }
            if !saw_any {
                break;
            }
        }

        ReadyAcquire::Empty { discarded }
    }

    // SAFETY: caller must hold exclusive busy ownership of initialized `slot` at `(w, bit)`.
    #[cold]
    #[inline(never)]
    unsafe fn drop_expired_slot_in_place(&self, w: usize, bit: u64, slot: &ArenaSlot<C>) {
        let w = w & 1;
        let ctrl = self.control();
        // SAFETY: caller owns exclusive busy bit on an initialized `slot.conn`.
        unsafe { (*slot.conn.get()).assume_init_drop() };
        ctrl.init_bitmap[w].fetch_and(!bit, Ordering::Release);
        ctrl.busy_bitmap[w].fetch_and(!bit, Ordering::Release);
    }

    pub fn claim_empty_slot(&self, allow_spare: bool) -> Option<ClaimedSlotGuard<'_, C>> {
        prefetch_l1_control(self.base.as_ptr());
        let ctrl = self.control();
        let limit = if allow_spare { self.total_slots } else { self.baseline_slots };

        for w in 0..2 {
            let limit_mask = Self::word_mask(limit, w);
            if limit_mask == 0 {
                continue;
            }
            loop {
                let occupied = ctrl.init_bitmap[w].load(Ordering::Acquire)
                    | ctrl.busy_bitmap[w].load(Ordering::Acquire)
                    | ctrl.ready_bitmap[w].load(Ordering::Acquire);
                let mut free = (!occupied) & limit_mask;
                if free == 0 {
                    break;
                }
                while free != 0 {
                    let tz = free.trailing_zeros() as usize;
                    let bit = 1u64 << tz;
                    free &= !bit;

                    let prev_busy = ctrl.busy_bitmap[w].fetch_or(bit, Ordering::Acquire);
                    if (prev_busy & bit) != 0 {
                        continue;
                    }

                    let still_occupied = (ctrl.init_bitmap[w].load(Ordering::Acquire)
                        | ctrl.ready_bitmap[w].load(Ordering::Acquire))
                        & bit;
                    if still_occupied != 0 {
                        ctrl.busy_bitmap[w].fetch_and(!bit, Ordering::Release);
                        continue;
                    }

                    return Some(ClaimedSlotGuard {
                        arena: self,
                        slot_idx: w * 64 + tz,
                    });
                }
            }
        }

        None
    }

    pub fn write_leased_slot(&self, idx: usize, conn: C) {
        let w = (idx >> 6) & 1;
        let bit = 1u64 << (idx & 63);
        let ctrl = self.control();
        // SAFETY: caller exclusively holds empty `busy` slot `idx < self.total_slots`.
        let slot = unsafe { &*self.slot_ptr(idx) };
        // SAFETY: slot `idx` is uninitialized and exclusively claimed via `ClaimedSlotGuard`.
        unsafe {
            (*slot.conn.get()).write(conn);
            *slot.last_used_sec.get() = aurora_engine::clock::coarse_sec();
        }
        ctrl.init_bitmap[w].fetch_or(bit, Ordering::Release);
        prefetch_l1_slot(slot as *const ArenaSlot<C> as *const u8, size_of::<ArenaSlot<C>>());
    }

    pub fn finish_warm_slot(&self, idx: usize, conn: C) {
        let w = (idx >> 6) & 1;
        let bit = 1u64 << (idx & 63);
        let ctrl = self.control();
        // SAFETY: caller exclusively holds empty `busy` slot `idx < self.total_slots`.
        let slot = unsafe { &*self.slot_ptr(idx) };
        // SAFETY: slot `idx` is uninitialized and exclusively claimed via `ClaimedSlotGuard`.
        unsafe {
            (*slot.conn.get()).write(conn);
            *slot.last_used_sec.get() = aurora_engine::clock::coarse_sec();
        }
        ctrl.init_bitmap[w].fetch_or(bit, Ordering::Release);
        prefetch_l2_slot(slot as *const ArenaSlot<C> as *const u8, size_of::<ArenaSlot<C>>());
        ctrl.busy_bitmap[w].fetch_and(!bit, Ordering::Release);
        ctrl.ready_bitmap[w].fetch_or(bit, Ordering::Release);
    }

    #[inline]
    pub fn release_empty_slot(&self, idx: usize) {
        let w = (idx >> 6) & 1;
        let bit = 1u64 << (idx & 63);
        self.control().busy_bitmap[w].fetch_and(!bit, Ordering::Release);
    }

    pub fn release_healthy_slot(&self, idx: usize) {
        let w = (idx >> 6) & 1;
        let bit = 1u64 << (idx & 63);
        let ctrl = self.control();
        // SAFETY: caller holds exclusive lease (`busy = 1, init = 1`) for `idx < self.total_slots`.
        let slot = unsafe { &*self.slot_ptr(idx) };

        if idx < self.baseline_slots {
            // SAFETY: exclusive lease ownership guards `last_used_sec` before clearing `busy`.
            unsafe {
                *slot.last_used_sec.get() = aurora_engine::clock::coarse_sec();
            }
            prefetch_l2_slot(slot as *const ArenaSlot<C> as *const u8, size_of::<ArenaSlot<C>>());
            ctrl.busy_bitmap[w].fetch_and(!bit, Ordering::Release);
            ctrl.ready_bitmap[w].fetch_or(bit, Ordering::Release);
        } else {
            // SAFETY: burst spare slot decays on release while `busy` prevents concurrent access.
            unsafe {
                (*slot.conn.get()).assume_init_drop();
            }
            ctrl.init_bitmap[w].fetch_and(!bit, Ordering::Release);
            ctrl.busy_bitmap[w].fetch_and(!bit, Ordering::Release);
        }
    }

    #[cold]
    #[inline(never)]
    pub fn discard_broken_slot(&self, idx: usize) {
        let w = (idx >> 6) & 1;
        let bit = 1u64 << (idx & 63);
        let ctrl = self.control();
        // SAFETY: caller holds exclusive lease (`busy = 1, init = 1`) for `idx < self.total_slots`.
        let slot = unsafe { &*self.slot_ptr(idx) };
        // SAFETY: exclusive lease ownership allows dropping `conn` prior to clearing `init`/`busy`.
        unsafe {
            (*slot.conn.get()).assume_init_drop();
        }
        ctrl.init_bitmap[w].fetch_and(!bit, Ordering::Release);
        ctrl.busy_bitmap[w].fetch_and(!bit, Ordering::Release);
    }

    #[inline]
    pub fn replace_leased_slot(&self, idx: usize, fresh: C) {
        // SAFETY: caller holds exclusive lease (`busy = 1, init = 1`) for `idx < self.total_slots`.
        let slot = unsafe { &*self.slot_ptr(idx) };
        // SAFETY: exclusive lease ownership allows overwriting initialized `conn` in-place.
        unsafe {
            *(*slot.conn.get()).assume_init_mut() = fresh;
            *slot.last_used_sec.get() = aurora_engine::clock::coarse_sec();
        }
        prefetch_l1_slot(slot as *const ArenaSlot<C> as *const u8, size_of::<ArenaSlot<C>>());
    }

    /// # Safety
    ///
    /// Caller must hold an exclusive lease owning initialized `idx < self.total_slots`.
    #[inline(always)]
    pub(crate) unsafe fn slot_ref(&self, idx: usize) -> &C {
        // SAFETY: caller holds exclusive lease (`busy = 1, init = 1`) for `idx < self.total_slots`.
        let slot = unsafe { &*self.slot_ptr(idx) };
        // SAFETY: `init_bitmap[idx] == 1` guarantees `slot.conn` is initialized.
        unsafe { (*slot.conn.get()).assume_init_ref() }
    }

    /// # Safety
    ///
    /// Caller must hold unique mutable ownership of initialized `idx < self.total_slots`.
    #[inline(always)]
    pub(crate) unsafe fn slot_mut_ptr(&self, idx: usize) -> *mut C {
        // SAFETY: caller holds exclusive lease (`busy = 1, init = 1`) for `idx < self.total_slots`.
        let slot = unsafe { &*self.slot_ptr(idx) };
        // SAFETY: caller holds `&mut` exclusivity over the lease before dereferencing pointer.
        unsafe { (*slot.conn.get()).as_mut_ptr() }
    }

    #[inline]
    pub fn try_begin_replenish(&self) -> bool {
        let ctrl = self.control();
        ctrl.replenish_pending.store(true, Ordering::Release);
        ctrl.replenishing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    #[inline]
    pub fn clear_replenish_pending(&self) {
        self.control().replenish_pending.store(false, Ordering::Release);
    }

    #[inline]
    pub fn try_finish_replenish(&self) -> bool {
        let ctrl = self.control();
        if ctrl.replenish_pending.load(Ordering::Acquire) {
            return false;
        }
        ctrl.replenishing.store(false, Ordering::Release);
        if ctrl.replenish_pending.swap(false, Ordering::AcqRel)
            && ctrl
                .replenishing
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            return false;
        }
        true
    }

    #[inline]
    pub fn abort_replenish(&self) {
        self.control().replenishing.store(false, Ordering::Release);
    }
}

impl<C> Drop for EtpPageArena<C> {
    fn drop(&mut self) {
        let ctrl = self.control();
        for idx in 0..self.total_slots {
            let w = (idx >> 6) & 1;
            let bit = 1u64 << (idx & 63);
            if (ctrl.init_bitmap[w].load(Ordering::Acquire) & bit) != 0 {
                // SAFETY: `Drop` has `&mut self` (no live leases exist); initialized slots must be dropped.
                unsafe {
                    let slot = &*self.slot_ptr(idx);
                    (*slot.conn.get()).assume_init_drop();
                }
                ctrl.init_bitmap[w].fetch_and(!bit, Ordering::Release);
            }
        }
        // SAFETY: `self.base` was allocated via `alloc_zeroed(self.layout)`.
        unsafe {
            dealloc(self.base.as_ptr(), self.layout);
        }
    }
}

pub struct ClaimedSlotGuard<'a, C> {
    arena: &'a EtpPageArena<C>,
    pub slot_idx: usize,
}

impl<C> ClaimedSlotGuard<'_, C> {
    #[inline]
    pub fn commit_leased(self, conn: C) -> usize {
        let idx = self.slot_idx;
        let arena = self.arena;
        std::mem::forget(self);
        arena.write_leased_slot(idx, conn);
        idx
    }

    #[inline]
    pub fn commit_warm(self, conn: C) {
        let idx = self.slot_idx;
        let arena = self.arena;
        std::mem::forget(self);
        arena.finish_warm_slot(idx, conn);
    }
}

impl<C> Drop for ClaimedSlotGuard<'_, C> {
    #[inline]
    fn drop(&mut self) {
        self.arena.release_empty_slot(self.slot_idx);
    }
}
