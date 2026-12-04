use std::cell::RefCell;
use std::io;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
#[cfg(not(target_os = "linux"))]
use std::time::Instant;

use ring::rand::{SecureRandom, SystemRandom};

use crate::ingress::rate_limit::quota::{
    BucketState, QuotaSpec, RateDecision, TOKEN_SCALE, is_bucket_expired, lease_from_bucket,
};

pub const SOT_HEALTH_OK: u8 = 0;
pub const SOT_HEALTH_FAIL_OPEN: u8 = 1;
pub const SOT_HEALTH_FAIL_CLOSED: u8 = 2;

const SHM_MAGIC: u64 = 0x4155_524F_5241_524C;
const SHM_VERSION: u32 = 1;
const SET_WAYS: usize = 16;
const MAX_SHM_SETS: usize = 16_384;
const DIRTY_WORDS_CAP: usize = MAX_SHM_SETS / 64;
const MAX_PLUGIN_SLOTS: usize = 64;
const L1_SLOTS: usize = 64;

pub const DEFAULT_SHM_SETS: usize = MAX_SHM_SETS;

#[derive(Debug, Clone, Copy)]
pub struct DirtyKeyDelta {
    pub key_hash: u64,
    pub tier: u8,
    pub delta: u64,
    pub window_epoch: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct ReconciledClusterTotal {
    pub key_hash: u64,
    pub tier: u8,
    pub pushed_delta: u64,
    pub window_epoch: u64,
    pub cluster_total: u64,
}

#[repr(C, align(64))]
struct ShmPluginCtrl {
    plugin_hash: AtomicU64,
    control: AtomicU64,
    _pad: [u8; 48],
}

const _: () = assert!(std::mem::size_of::<ShmPluginCtrl>() == 64);

#[repr(C, align(64))]
struct ShmHeader {
    magic: u64,
    version: u32,
    worker_count: u32,
    num_sets: u32,
    dirty_words_len: u32,
    byte_len: u64,
    boot_salt: [u64; 2],
    _pad: [u8; 16],
    plugins: [ShmPluginCtrl; MAX_PLUGIN_SLOTS],
    dirty_set_words: [AtomicU64; DIRTY_WORDS_CAP],
}

const _: () = assert!(std::mem::align_of::<ShmHeader>() == 64);
const _: () = assert!(std::mem::size_of::<ShmHeader>().is_multiple_of(64));

#[repr(C, align(64))]
#[derive(Clone, Copy, Default)]
struct ShmSlot {
    plugin_hash: u64,
    key_hash: u64,
    used_milli: u64,
    cluster_milli: u64,
    last_ms: u64,
    epoch_sec: u64,
    prev_window_count: u32,
    dirty_delta: u32,
    node_synced_total: u32,
    tier: u8,
    _pad: [u8; 3],
}

impl ShmSlot {
    #[inline(always)]
    fn bucket_state(&self) -> BucketState {
        BucketState {
            used_milli: self.used_milli,
            cluster_milli: self.cluster_milli,
            last_ms: self.last_ms,
            epoch_sec: self.epoch_sec,
            prev_window_count: self.prev_window_count,
        }
    }

    #[inline(always)]
    fn set_bucket_state(&mut self, st: BucketState) {
        self.used_milli = st.used_milli;
        self.cluster_milli = st.cluster_milli;
        self.last_ms = st.last_ms;
        self.epoch_sec = st.epoch_sec;
        self.prev_window_count = st.prev_window_count;
    }
}

const _: () = assert!(std::mem::size_of::<ShmSlot>() == 64);

#[repr(C, align(64))]
struct ShmSlabSet {
    lock: AtomicU32,
    ref_mask: u16,
    dirty_mask: u16,
    clock_hand: u8,
    _pad: [u8; 55],
    hashes: [u64; SET_WAYS],
    slots: [ShmSlot; SET_WAYS],
}

const _: () = assert!(std::mem::align_of::<ShmSlabSet>() == 64);

pub struct SharedRateLimitPool {
    ptr: NonNull<u8>,
    byte_len: usize,
    num_sets: usize,
    set_mask: usize,
    worker_count: usize,
    unmap_on_drop: bool,
}

// SAFETY: `SharedRateLimitPool` points to a fixed `MAP_SHARED` (or owned aligned) region whose
// interior mutations are synchronized via per-set atomic spinlocks and atomic header words.
unsafe impl Send for SharedRateLimitPool {}
// SAFETY: Concurrent access across threads and forked processes uses atomic synchronization.
unsafe impl Sync for SharedRateLimitPool {}

impl Drop for SharedRateLimitPool {
    fn drop(&mut self) {
        if !self.unmap_on_drop {
            return;
        }
        #[cfg(unix)]
        // SAFETY: `self.ptr` and `self.byte_len` came directly from `libc::mmap` in `alloc_region`.
        unsafe {
            let _ = libc::munmap(self.ptr.as_ptr().cast(), self.byte_len);
        }
        #[cfg(not(unix))]
        // SAFETY: `self.ptr` was allocated with `Layout::from_size_align(self.byte_len, 64)`.
        unsafe {
            if let Ok(layout) = std::alloc::Layout::from_size_align(self.byte_len, 64) {
                std::alloc::dealloc(self.ptr.as_ptr(), layout);
            }
        }
    }
}

impl SharedRateLimitPool {
    pub fn allocate(worker_count: usize) -> Result<Self, io::Error> {
        Self::allocate_sets(worker_count, DEFAULT_SHM_SETS)
    }

    pub fn allocate_sets(worker_count: usize, requested_sets: usize) -> Result<Self, io::Error> {
        let workers = worker_count.max(1);
        let num_sets = requested_sets
            .clamp(1, MAX_SHM_SETS)
            .next_power_of_two()
            .min(MAX_SHM_SETS);
        let header_size = std::mem::size_of::<ShmHeader>();
        let sets_bytes = num_sets
            .checked_mul(std::mem::size_of::<ShmSlabSet>())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "shm size overflow"))?;
        let byte_len = header_size
            .checked_add(sets_bytes)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "shm size overflow"))?;

        let ptr = Self::alloc_region(byte_len)?;
        let salt = generate_boot_salt();
        // SAFETY: `ptr` is 64-byte aligned, zeroed, and covers `header_size` writable bytes.
        let hdr = unsafe { &mut *ptr.as_ptr().cast::<ShmHeader>() };
        hdr.magic = SHM_MAGIC;
        hdr.version = SHM_VERSION;
        hdr.worker_count = workers as u32;
        hdr.num_sets = num_sets as u32;
        hdr.dirty_words_len = num_sets.div_ceil(64) as u32;
        hdr.byte_len = byte_len as u64;
        hdr.boot_salt = salt;

        Ok(Self {
            ptr,
            byte_len,
            num_sets,
            set_mask: num_sets - 1,
            worker_count: workers,
            unmap_on_drop: true,
        })
    }

    pub fn into_raw(mut self) -> *mut u8 {
        self.unmap_on_drop = false;
        self.ptr.as_ptr()
    }

    /// # Safety
    /// `raw` must be a non-null pointer previously returned by [`Self::into_raw`] and owned exclusively.
    pub unsafe fn from_raw_owned(raw: *mut u8) -> Self {
        // SAFETY: Caller guarantees `raw` is a valid `ShmHeader` pointer returned by `into_raw`.
        let hdr = unsafe { &*raw.cast::<ShmHeader>() };
        let num_sets = (hdr.num_sets as usize).clamp(1, MAX_SHM_SETS);
        Self {
            // SAFETY: Caller guarantees `raw` is non-null.
            ptr: unsafe { NonNull::new_unchecked(raw) },
            byte_len: hdr.byte_len as usize,
            num_sets,
            set_mask: num_sets - 1,
            worker_count: (hdr.worker_count as usize).max(1),
            unmap_on_drop: true,
        }
    }

    /// # Safety
    /// `raw` must point to a live `MAP_SHARED` region initialized by `SharedRateLimitPool::allocate`
    /// in the master process before `fork()`.
    pub unsafe fn attach_inherited(raw: *mut u8) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `raw` points to a readable `ShmHeader` inherited from master.
        let hdr = unsafe { &*raw.cast::<ShmHeader>() };
        if hdr.magic != SHM_MAGIC || hdr.version != SHM_VERSION {
            return None;
        }
        let num_sets = hdr.num_sets as usize;
        if num_sets == 0 || !num_sets.is_power_of_two() || num_sets > MAX_SHM_SETS {
            return None;
        }
        Some(Self {
            // SAFETY: Non-null checked above.
            ptr: unsafe { NonNull::new_unchecked(raw) },
            byte_len: hdr.byte_len as usize,
            num_sets,
            set_mask: num_sets - 1,
            worker_count: (hdr.worker_count as usize).max(1),
            unmap_on_drop: false,
        })
    }

    #[cfg(unix)]
    fn alloc_region(byte_len: usize) -> Result<NonNull<u8>, io::Error> {
        // SAFETY: Anonymous `MAP_SHARED | MAP_ANON` returns zeroed page-aligned memory shared across `fork()`.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                byte_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED || raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Checked non-null and not `MAP_FAILED` above.
        Ok(unsafe { NonNull::new_unchecked(raw.cast::<u8>()) })
    }

    #[cfg(not(unix))]
    fn alloc_region(byte_len: usize) -> Result<NonNull<u8>, io::Error> {
        let layout = std::alloc::Layout::from_size_align(byte_len, 64)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid shm layout"))?;
        // SAFETY: Layout is valid and non-zero; `alloc_zeroed` initializes all bytes to zero.
        let raw = unsafe { std::alloc::alloc_zeroed(layout) };
        NonNull::new(raw).ok_or_else(|| io::Error::new(io::ErrorKind::OutOfMemory, "shm oom"))
    }

    #[inline(always)]
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    #[inline(always)]
    pub fn boot_salt(&self) -> [u64; 2] {
        self.header().boot_salt
    }

    #[inline(always)]
    fn header(&self) -> &ShmHeader {
        // SAFETY: `self.ptr` points to an initialized `ShmHeader` for the lifetime of `self`.
        unsafe { &*self.ptr.as_ptr().cast::<ShmHeader>() }
    }

    #[inline(always)]
    fn set_ptr(&self, set_idx: usize) -> *mut ShmSlabSet {
        debug_assert!(set_idx < self.num_sets);
        // SAFETY: `self.ptr` covers `ShmHeader` followed by `self.num_sets` contiguous `ShmSlabSet`s.
        unsafe {
            self.ptr
                .as_ptr()
                .add(std::mem::size_of::<ShmHeader>())
                .cast::<ShmSlabSet>()
                .add(set_idx)
        }
    }

    fn claim_plugin_slot(&self, plugin_hash: u64) -> usize {
        let hdr = self.header();
        let start = (plugin_hash as usize) & (MAX_PLUGIN_SLOTS - 1);
        for off in 0..MAX_PLUGIN_SLOTS {
            let idx = (start + off) & (MAX_PLUGIN_SLOTS - 1);
            let slot = &hdr.plugins[idx];
            let cur = slot.plugin_hash.load(Ordering::Acquire);
            if cur == plugin_hash {
                return idx;
            }
            if cur == 0 {
                match slot.plugin_hash.compare_exchange(
                    0,
                    plugin_hash,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return idx,
                    Err(existing) if existing == plugin_hash => return idx,
                    Err(_) => {}
                }
            }
        }
        start
    }

    #[inline(always)]
    fn lock_set(&self, set_idx: usize) -> ShmSetGuard<'_> {
        let ptr = self.set_ptr(set_idx);
        // SAFETY: `set_idx < self.num_sets`, so `ptr` points to a valid `ShmSlabSet`.
        let lock = unsafe { &(*ptr).lock };
        let mut spins = 0u32;
        let mut yields = 0u32;
        let mut observed = 0u32;
        loop {
            if lock
                .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return ShmSetGuard {
                    ptr,
                    _marker: PhantomData,
                };
            }
            if spins < 256 {
                spins += 1;
                std::hint::spin_loop();
                continue;
            }
            let cur = lock.load(Ordering::Relaxed);
            if cur == 0 {
                spins = 0;
                continue;
            }
            if yields < 2_000 {
                if yields == 0 {
                    observed = cur;
                }
                yields += 1;
                std::thread::yield_now();
                continue;
            }
            // QUIRK: Recover set spinlock if a peer worker process was SIGKILLed mid-critical-section.
            if lock
                .compare_exchange(observed, 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return ShmSetGuard {
                    ptr,
                    _marker: PhantomData,
                };
            }
            yields = 0;
            spins = 0;
        }
    }

    #[inline(always)]
    fn mark_set_dirty(&self, set_idx: usize) {
        let word_idx = set_idx >> 6;
        let bit = 1u64 << (set_idx & 63);
        let word = &self.header().dirty_set_words[word_idx];
        if (word.load(Ordering::Relaxed) & bit) == 0 {
            word.fetch_or(bit, Ordering::Release);
        }
    }

    #[inline(always)]
    fn clear_set_dirty_if_empty(&self, set_idx: usize, dirty_mask: u16) {
        if dirty_mask == 0 {
            let word_idx = set_idx >> 6;
            let bit = 1u64 << (set_idx & 63);
            self.header().dirty_set_words[word_idx].fetch_and(!bit, Ordering::Release);
        }
    }
}

struct ShmSetGuard<'a> {
    ptr: *mut ShmSlabSet,
    _marker: PhantomData<&'a SharedRateLimitPool>,
}

impl ShmSetGuard<'_> {
    #[inline(always)]
    fn set_mut(&mut self) -> &mut ShmSlabSet {
        // SAFETY: This guard holds exclusive atomic ownership of `self.ptr` until `Drop`.
        unsafe { &mut *self.ptr }
    }
}

impl Drop for ShmSetGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is valid and owned by this guard; `Release` publishes all slot writes.
        unsafe { (*self.ptr).lock.store(0, Ordering::Release) };
    }
}

static GLOBAL_RL_POOL: OnceLock<SharedRateLimitPool> = OnceLock::new();

pub fn init_global_rate_limit_pool(pool: SharedRateLimitPool) {
    let _ = GLOBAL_RL_POOL.set(pool);
}

#[inline(always)]
pub fn global_rate_limit_pool() -> Option<&'static SharedRateLimitPool> {
    GLOBAL_RL_POOL.get()
}

#[derive(Clone, Copy)]
struct MicroSlot {
    key_hash: u64,
    plugin_hash: u64,
    epoch_sec: u64,
    blocked_ms: u64,
    invalidate_gen: u64,
    last_rem: u64,
    rem: u16,
    consumed: u16,
    tier: u8,
    exhausted: u8,
}

impl MicroSlot {
    const EMPTY: Self = Self {
        key_hash: 0,
        plugin_hash: 0,
        epoch_sec: 0,
        blocked_ms: 0,
        invalidate_gen: 0,
        last_rem: 0,
        rem: 0,
        consumed: 0,
        tier: 0,
        exhausted: 0,
    };
}

thread_local! {
    static L1_MICRO_CACHE: RefCell<[MicroSlot; L1_SLOTS]> =
        const { RefCell::new([MicroSlot::EMPTY; L1_SLOTS]) };
}

enum PoolBacking {
    Shared(&'static SharedRateLimitPool),
    Local(Arc<SharedRateLimitPool>),
}

impl PoolBacking {
    #[inline(always)]
    fn as_ref(&self) -> &SharedRateLimitPool {
        match self {
            Self::Shared(p) => p,
            Self::Local(p) => p,
        }
    }
}

pub struct RateLimitStore {
    backing: PoolBacking,
    plugin_hash: u64,
    plugin_slot: usize,
    spec: QuotaSpec,
    sync_cursor: AtomicUsize,
    anchor_unix_ms: u64,
    #[cfg(target_os = "linux")]
    anchor_mono_ms: u64,
    #[cfg(not(target_os = "linux"))]
    anchor_instant: Instant,
}

impl std::fmt::Debug for RateLimitStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimitStore")
            .field("plugin_hash", &self.plugin_hash)
            .field("spec", &self.spec)
            .field("sot_health", &self.sot_health())
            .finish()
    }
}

impl RateLimitStore {
    pub fn new(
        plugin_hash: u64,
        algorithm: crate::ingress::rate_limit::RateLimitAlgorithm,
        rate_per_second: u64,
        burst_capacity: u64,
        overdraft_percent: u8,
        max_entries: usize,
    ) -> Self {
        let backing = match global_rate_limit_pool() {
            Some(global) => PoolBacking::Shared(global),
            None => {
                let sets = max_entries.div_ceil(SET_WAYS).clamp(1, MAX_SHM_SETS);
                let local = SharedRateLimitPool::allocate_sets(1, sets)
                    .expect("local rate_limit slab allocation failed");
                PoolBacking::Local(Arc::new(local))
            }
        };
        Self::from_backing(
            backing,
            plugin_hash,
            algorithm,
            rate_per_second,
            burst_capacity,
            overdraft_percent,
        )
    }

    pub fn with_shared_pool(
        pool: Arc<SharedRateLimitPool>,
        plugin_hash: u64,
        algorithm: crate::ingress::rate_limit::RateLimitAlgorithm,
        rate_per_second: u64,
        burst_capacity: u64,
        overdraft_percent: u8,
    ) -> Self {
        Self::from_backing(
            PoolBacking::Local(pool),
            plugin_hash,
            algorithm,
            rate_per_second,
            burst_capacity,
            overdraft_percent,
        )
    }

    fn from_backing(
        backing: PoolBacking,
        plugin_hash: u64,
        algorithm: crate::ingress::rate_limit::RateLimitAlgorithm,
        rate_per_second: u64,
        burst_capacity: u64,
        overdraft_percent: u8,
    ) -> Self {
        let pool = backing.as_ref();
        let plugin_slot = pool.claim_plugin_slot(plugin_hash);
        let spec = QuotaSpec::new(
            algorithm,
            rate_per_second,
            burst_capacity,
            overdraft_percent,
            pool.worker_count() as u64,
        );
        let anchor_unix_ms = (aurora_engine::clock::now_unix_nanos() / 1_000_000).max(1000);
        Self {
            backing,
            plugin_hash,
            plugin_slot,
            spec,
            sync_cursor: AtomicUsize::new(0),
            anchor_unix_ms,
            #[cfg(target_os = "linux")]
            anchor_mono_ms: coarse_mono_ms(),
            #[cfg(not(target_os = "linux"))]
            anchor_instant: Instant::now(),
        }
    }

    #[inline(always)]
    pub fn boot_salt(&self) -> [u64; 2] {
        self.backing.as_ref().boot_salt()
    }

    #[inline(always)]
    pub fn spec(&self) -> QuotaSpec {
        self.spec
    }

    #[inline(always)]
    pub fn is_node_shared(&self) -> bool {
        matches!(self.backing, PoolBacking::Shared(_))
    }

    #[inline]
    pub fn now_ms(&self) -> u64 {
        #[cfg(target_os = "linux")]
        {
            let now = coarse_mono_ms();
            self.anchor_unix_ms
                .saturating_add(now.saturating_sub(self.anchor_mono_ms))
                .max(1000)
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.anchor_unix_ms
                .saturating_add(self.anchor_instant.elapsed().as_millis() as u64)
                .max(1000)
        }
    }

    #[inline(always)]
    pub fn now_ms_from_ingress(&self, ingress_time_nanos: u64) -> u64 {
        if ingress_time_nanos != 0 {
            (ingress_time_nanos / 1_000_000).max(1000)
        } else {
            self.now_ms()
        }
    }

    #[inline(always)]
    fn load_control(&self) -> (u8, u64) {
        let word = self.backing.as_ref().header().plugins[self.plugin_slot]
            .control
            .load(Ordering::Relaxed);
        ((word & 0b11) as u8, word >> 2)
    }

    #[inline(always)]
    pub fn sot_health(&self) -> u8 {
        self.load_control().0
    }

    #[inline]
    pub fn set_sot_health(&self, health: u8) {
        let ctrl = &self.backing.as_ref().header().plugins[self.plugin_slot].control;
        let h = u64::from(health & 0b11);
        let mut cur = ctrl.load(Ordering::Relaxed);
        loop {
            let next = (cur & !0b11) | h;
            match ctrl.compare_exchange_weak(cur, next, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn bump_invalidate_gen(&self) {
        let ctrl = &self.backing.as_ref().header().plugins[self.plugin_slot].control;
        ctrl.fetch_add(1u64 << 2, Ordering::Release);
    }

    #[inline]
    pub fn is_l1_exhausted(&self, key_hash: u64, now_ms: u64) -> bool {
        let key_hash = key_hash.max(1);
        let now_ms = now_ms.max(1000);
        let epoch_sec = now_ms / 1000;
        let (_, inv_gen) = self.load_control();
        let idx = (key_hash as usize) & (L1_SLOTS - 1);
        L1_MICRO_CACHE.with(|cell| {
            let cache = cell.borrow();
            let s = &cache[idx];
            if s.plugin_hash != self.plugin_hash
                || s.key_hash != key_hash
                || s.epoch_sec != epoch_sec
                || s.invalidate_gen != inv_gen
                || s.exhausted == 0
            {
                return false;
            }
            matches!(
                self.spec.algorithm,
                crate::ingress::rate_limit::RateLimitAlgorithm::FixedWindow
            ) || s.blocked_ms == now_ms
        })
    }

    #[inline]
    pub fn evaluate_key(&self, key_hash: u64, tier: u8, now_ms: u64) -> RateDecision {
        let key_hash = key_hash.max(1);
        let now_ms = now_ms.max(1000);
        let epoch_sec = now_ms / 1000;
        let (_, inv_gen) = self.load_control();
        let idx = (key_hash as usize) & (L1_SLOTS - 1);

        let mut evicted_to_settle: Option<MicroSlot> = None;
        let mut same_key_consumed: u16 = 0;

        let fast_hit = L1_MICRO_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let s = &mut cache[idx];
            let same_entry = s.plugin_hash == self.plugin_hash
                && s.key_hash == key_hash
                && s.tier == tier;

            if same_entry && s.epoch_sec == epoch_sec && s.invalidate_gen == inv_gen {
                if s.exhausted != 0 {
                    let blocked = matches!(
                        self.spec.algorithm,
                        crate::ingress::rate_limit::RateLimitAlgorithm::FixedWindow
                    ) || s.blocked_ms == now_ms;
                    if blocked {
                        return Some(RateDecision {
                            allowed: false,
                            remaining: 0,
                            in_overdraft: true,
                            retry_after_secs: 1,
                        });
                    }
                    s.exhausted = 0;
                    return None;
                }
                if s.rem > 0 {
                    s.rem -= 1;
                    s.consumed = s.consumed.saturating_add(1);
                    let in_overdraft = s.last_rem == 0;
                    s.last_rem = s.last_rem.saturating_sub(1);
                    return Some(RateDecision {
                        allowed: true,
                        remaining: s.last_rem,
                        in_overdraft,
                        retry_after_secs: 0,
                    });
                }
                same_key_consumed = s.consumed;
                s.consumed = 0;
                return None;
            }

            if s.plugin_hash == self.plugin_hash && (s.consumed > 0 || s.rem > 0) {
                evicted_to_settle = Some(*s);
            }
            *s = MicroSlot::EMPTY;
            None
        });

        if let Some(dec) = fast_hit {
            return dec;
        }

        if let Some(evicted) = evicted_to_settle {
            self.settle_micro_slot(evicted);
        }

        let (dec, granted) =
            self.refill_from_shm(key_hash, tier, now_ms, u64::from(same_key_consumed));

        L1_MICRO_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let s = &mut cache[idx];
            if !dec.allowed {
                *s = MicroSlot {
                    key_hash,
                    plugin_hash: self.plugin_hash,
                    epoch_sec,
                    blocked_ms: now_ms,
                    invalidate_gen: inv_gen,
                    last_rem: 0,
                    rem: 0,
                    consumed: 0,
                    tier,
                    exhausted: 1,
                };
            } else if granted > 1 {
                *s = MicroSlot {
                    key_hash,
                    plugin_hash: self.plugin_hash,
                    epoch_sec,
                    blocked_ms: 0,
                    invalidate_gen: inv_gen,
                    last_rem: dec.remaining,
                    rem: (granted - 1).min(u16::MAX as u64) as u16,
                    consumed: 0,
                    tier,
                    exhausted: 0,
                };
            }
        });

        dec
    }

    fn settle_micro_slot(&self, evicted: MicroSlot) {
        let pool = self.backing.as_ref();
        let set_idx = (evicted.key_hash as usize) & pool.set_mask;
        let mut guard = pool.lock_set(set_idx);
        let set = guard.set_mut();
        let Some(way) = find_slot_way(set, evicted.plugin_hash, evicted.key_hash, evicted.tier)
        else {
            return;
        };
        let slot = &mut set.slots[way];
        if slot.epoch_sec != evicted.epoch_sec {
            return;
        }
        if evicted.rem > 0 {
            let refund_milli = u64::from(evicted.rem).saturating_mul(TOKEN_SCALE);
            slot.used_milli = slot.used_milli.saturating_sub(refund_milli);
        }
        if evicted.consumed > 0 {
            let was_clean = slot.dirty_delta == 0;
            slot.dirty_delta = slot.dirty_delta.saturating_add(u32::from(evicted.consumed));
            if was_clean {
                set.dirty_mask |= 1u16 << way;
                pool.mark_set_dirty(set_idx);
            }
        }
    }

    fn refill_from_shm(
        &self,
        key_hash: u64,
        tier: u8,
        now_ms: u64,
        prior_consumed: u64,
    ) -> (RateDecision, u64) {
        let pool = self.backing.as_ref();
        let set_idx = (key_hash as usize) & pool.set_mask;
        let mut guard = pool.lock_set(set_idx);
        let set = guard.set_mut();
        let way = find_or_evict_way(set, self.plugin_hash, key_hash, tier, &self.spec, now_ms);
        let slot = &mut set.slots[way];

        let mut st = slot.bucket_state();
        let (dec, granted, epoch_advanced) = lease_from_bucket(&self.spec, now_ms, &mut st);
        slot.set_bucket_state(st);
        if epoch_advanced {
            slot.node_synced_total = 0;
            slot.dirty_delta = 0;
            set.dirty_mask &= !(1u16 << way);
        }

        let report_delta = if dec.allowed {
            prior_consumed.saturating_add(1)
        } else {
            prior_consumed
        };
        if report_delta > 0 {
            let was_clean = slot.dirty_delta == 0;
            slot.dirty_delta = slot
                .dirty_delta
                .saturating_add(report_delta.min(u32::MAX as u64) as u32);
            if was_clean {
                set.dirty_mask |= 1u16 << way;
                pool.mark_set_dirty(set_idx);
            }
        }
        pool.clear_set_dirty_if_empty(set_idx, set.dirty_mask);
        (dec, granted)
    }

    pub fn collect_dirty_deltas(&self, max_items: usize) -> Vec<DirtyKeyDelta> {
        if max_items == 0 {
            return Vec::new();
        }
        let pool = self.backing.as_ref();
        let words_len = pool.header().dirty_words_len as usize;
        let start_word = self.sync_cursor.load(Ordering::Relaxed) % words_len.max(1);
        let mut batch = Vec::with_capacity(max_items.min(2048));
        let mut next_word = start_word;

        for off in 0..words_len {
            if batch.len() >= max_items {
                break;
            }
            let word_idx = (start_word + off) % words_len;
            let mut bits = pool.header().dirty_set_words[word_idx].load(Ordering::Acquire);
            while bits != 0 {
                if batch.len() >= max_items {
                    next_word = word_idx;
                    self.sync_cursor.store(next_word, Ordering::Relaxed);
                    return batch;
                }
                let s_bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let set_idx = (word_idx << 6) + s_bit;
                if set_idx >= pool.num_sets {
                    break;
                }

                let mut guard = pool.lock_set(set_idx);
                let set = guard.set_mut();
                let mut dm = set.dirty_mask;
                let mut remaining_mask = 0u16;
                while dm != 0 {
                    let way = dm.trailing_zeros() as usize;
                    let wbit = 1u16 << way;
                    dm &= dm - 1;
                    let slot = &mut set.slots[way];
                    if slot.plugin_hash == self.plugin_hash && slot.dirty_delta > 0 {
                        if batch.len() >= max_items {
                            remaining_mask |= wbit | dm;
                            break;
                        }
                        let delta = u64::from(slot.dirty_delta);
                        slot.dirty_delta = 0;
                        batch.push(DirtyKeyDelta {
                            key_hash: slot.key_hash,
                            tier: slot.tier,
                            delta,
                            window_epoch: slot.epoch_sec,
                        });
                    } else if slot.dirty_delta > 0 {
                        remaining_mask |= wbit;
                    }
                }
                set.dirty_mask = remaining_mask;
                pool.clear_set_dirty_if_empty(set_idx, remaining_mask);
            }
            next_word = (word_idx + 1) % words_len.max(1);
        }

        self.sync_cursor.store(next_word, Ordering::Relaxed);
        batch
    }

    pub fn requeue_failed_deltas(&self, deltas: &[DirtyKeyDelta]) {
        let pool = self.backing.as_ref();
        for d in deltas {
            if d.delta == 0 {
                continue;
            }
            let key_hash = d.key_hash.max(1);
            let set_idx = (key_hash as usize) & pool.set_mask;
            let mut guard = pool.lock_set(set_idx);
            let set = guard.set_mut();
            let Some(way) = find_slot_way(set, self.plugin_hash, key_hash, d.tier) else {
                continue;
            };
            let slot = &mut set.slots[way];
            if slot.epoch_sec == d.window_epoch {
                slot.dirty_delta = slot
                    .dirty_delta
                    .saturating_add(d.delta.min(u32::MAX as u64) as u32);
                set.dirty_mask |= 1u16 << way;
                pool.mark_set_dirty(set_idx);
            }
        }
    }

    pub fn reconcile_cluster_totals(&self, results: &[ReconciledClusterTotal]) {
        let pool = self.backing.as_ref();
        let eff_cap = self.spec.effective_capacity;
        let mut any_overflow = false;

        for res in results {
            let key_hash = res.key_hash.max(1);
            let set_idx = (key_hash as usize) & pool.set_mask;
            let mut guard = pool.lock_set(set_idx);
            let set = guard.set_mut();
            let Some(way) = find_slot_way(set, self.plugin_hash, key_hash, res.tier) else {
                continue;
            };
            let slot = &mut set.slots[way];
            if slot.epoch_sec == res.window_epoch {
                slot.node_synced_total = slot
                    .node_synced_total
                    .saturating_add(res.pushed_delta.min(u32::MAX as u64) as u32);
                let peer_used = res
                    .cluster_total
                    .saturating_sub(u64::from(slot.node_synced_total));
                let capped_peer = peer_used.min(eff_cap.saturating_mul(2));
                slot.cluster_milli = capped_peer.saturating_mul(TOKEN_SCALE);
                if res.cluster_total >= eff_cap {
                    any_overflow = true;
                }
            }
        }

        if any_overflow && self.spec.max_micro_lease > 1 {
            self.bump_invalidate_gen();
        }
    }
}

#[inline]
fn find_slot_way(set: &ShmSlabSet, plugin_hash: u64, key_hash: u64, tier: u8) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    // SAFETY: `avx2` is enabled at compile time; 256-bit unaligned loads stay within `[u64; 16]`.
    unsafe {
        use core::arch::x86_64::*;
        let target = _mm256_set1_epi64x(key_hash as i64);
        for chunk in 0..4 {
            let ptr = set.hashes.as_ptr().add(chunk * 4).cast::<__m256i>();
            let vec = _mm256_loadu_si256(ptr);
            let cmp = _mm256_cmpeq_epi64(vec, target);
            let mut mask = _mm256_movemask_pd(_mm256_castsi256_pd(cmp)) as u32;
            while mask != 0 {
                let way = chunk * 4 + mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let s = &set.slots[way];
                if s.plugin_hash == plugin_hash && s.tier == tier {
                    return Some(way);
                }
            }
        }
        None
    }

    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    {
        for way in 0..SET_WAYS {
            if set.hashes[way] == key_hash {
                let s = &set.slots[way];
                if s.plugin_hash == plugin_hash && s.tier == tier {
                    return Some(way);
                }
            }
        }
        None
    }
}

#[inline]
fn find_or_evict_way(
    set: &mut ShmSlabSet,
    plugin_hash: u64,
    key_hash: u64,
    tier: u8,
    spec: &QuotaSpec,
    now_ms: u64,
) -> usize {
    if let Some(way) = find_slot_way(set, plugin_hash, key_hash, tier) {
        set.ref_mask |= 1u16 << way;
        return way;
    }

    let mut first_empty: Option<usize> = None;
    let mut first_expired_clean: Option<usize> = None;
    for way in 0..SET_WAYS {
        let h = set.hashes[way];
        if h == 0 {
            if first_empty.is_none() {
                first_empty = Some(way);
            }
        } else if first_expired_clean.is_none()
            && (set.dirty_mask & (1u16 << way)) == 0
            && is_bucket_expired(spec, &set.slots[way].bucket_state(), now_ms)
        {
            first_expired_clean = Some(way);
        }
    }

    let target = if let Some(w) = first_empty {
        w
    } else if let Some(w) = first_expired_clean {
        w
    } else {
        let mut hand = set.clock_hand as usize;
        let mut chosen = None;
        if set.dirty_mask != u16::MAX {
            for _ in 0..=SET_WAYS {
                let bit = 1u16 << hand;
                if (set.dirty_mask & bit) == 0 && (set.ref_mask & bit) == 0 {
                    chosen = Some(hand);
                    hand = (hand + 1) & (SET_WAYS - 1);
                    break;
                }
                set.ref_mask &= !bit;
                hand = (hand + 1) & (SET_WAYS - 1);
            }
        }
        let way = chosen.unwrap_or_else(|| {
            let mut fb = None;
            for _ in 0..=SET_WAYS {
                let bit = 1u16 << hand;
                if set.slots[hand].tier > 0 && (set.ref_mask & bit) == 0 {
                    fb = Some(hand);
                    hand = (hand + 1) & (SET_WAYS - 1);
                    break;
                }
                set.ref_mask &= !bit;
                hand = (hand + 1) & (SET_WAYS - 1);
            }
            fb.unwrap_or_else(|| {
                let w = hand;
                hand = (hand + 1) & (SET_WAYS - 1);
                w
            })
        });
        set.clock_hand = hand as u8;
        way
    };

    set.hashes[target] = key_hash;
    set.slots[target] = ShmSlot {
        plugin_hash,
        key_hash,
        used_milli: 0,
        cluster_milli: 0,
        last_ms: now_ms,
        epoch_sec: now_ms / 1000,
        prev_window_count: 0,
        dirty_delta: 0,
        node_synced_total: 0,
        tier,
        _pad: [0; 3],
    };
    set.ref_mask |= 1u16 << target;
    set.dirty_mask &= !(1u16 << target);
    target
}

fn generate_boot_salt() -> [u64; 2] {
    let mut raw = [0u8; 16];
    if SystemRandom::new().fill(&mut raw).is_err() {
        return [0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9];
    }
    let a = u64::from_le_bytes(raw[0..8].try_into().unwrap_or([1; 8]));
    let b = u64::from_le_bytes(raw[8..16].try_into().unwrap_or([2; 8]));
    [a | 1, b | 1]
}

#[cfg(target_os = "linux")]
#[inline]
fn coarse_mono_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable stack `timespec`.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, &mut ts) };
    if rc == 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1000)
            .saturating_add((ts.tv_nsec as u64) / 1_000_000)
    } else {
        aurora_engine::clock::now_unix_nanos() / 1_000_000
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingress::rate_limit::RateLimitAlgorithm;

    #[test]
    fn shared_pool_enforces_exact_total_across_workers() {
        let pool = Arc::new(SharedRateLimitPool::allocate_sets(4, 64).unwrap());
        let s1 = Arc::new(RateLimitStore::with_shared_pool(
            Arc::clone(&pool),
            0xAA,
            RateLimitAlgorithm::FixedWindow,
            100,
            100,
            5,
        ));
        let now = s1.now_ms();
        let allowed = Arc::new(AtomicU64::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let store = Arc::clone(&s1);
            let cnt = Arc::clone(&allowed);
            handles.push(std::thread::spawn(move || {
                for _ in 0..120 {
                    if store.evaluate_key(0x1234_5678, 0, now).allowed {
                        cnt.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(allowed.load(Ordering::Relaxed), 105);
    }

    #[test]
    fn micro_lease_never_inflates_dirty_delta() {
        let pool = Arc::new(SharedRateLimitPool::allocate_sets(1, 64).unwrap());
        let store = RateLimitStore::with_shared_pool(
            pool,
            0xBB,
            RateLimitAlgorithm::FixedWindow,
            1000,
            1000,
            0,
        );
        let now = store.now_ms();
        assert!(store.evaluate_key(0x5555, 0, now).allowed);
        let deltas = store.collect_dirty_deltas(16);
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0].delta, 1);
    }

    #[test]
    fn reconcile_never_evicts_hot_keys() {
        let pool = Arc::new(SharedRateLimitPool::allocate_sets(1, 1).unwrap());
        let store = RateLimitStore::with_shared_pool(
            pool,
            0xCC,
            RateLimitAlgorithm::FixedWindow,
            10,
            10,
            0,
        );
        let now = store.now_ms();
        let epoch = now / 1000;
        for i in 1..=16u64 {
            assert!(store.evaluate_key(i, 0, now).allowed);
        }
        store.reconcile_cluster_totals(&[ReconciledClusterTotal {
            key_hash: 9999,
            tier: 0,
            pushed_delta: 1,
            window_epoch: epoch,
            cluster_total: 100,
        }]);
        for i in 1..=16u64 {
            let dec = store.evaluate_key(i, 0, now);
            assert!(dec.allowed);
            assert_eq!(dec.remaining, 8);
        }
    }
}
