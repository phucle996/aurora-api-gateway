//! Two-Tier L1D Control + Share-Nothing Per-Core L3 SIMD Integer Key Cache (`api_key_auth::cache`).
//!
//! ```text
//!                     TWO-TIER HARDWARE RESIDENCY KEY CACHE
//!
//!   Inbound Key ──► SHA-256(boot_salt || key) ──► fp: u128 + tag7: u8
//!        │
//!        ▼
//!   [L1D Control Header: 64B `ApiKeyCache` (`#[repr(C, align(64))]`)]
//!   +-----------------------------------------------------------------------+
//!   | 0x00..0x20  boot_salt: [u8; 32]   (CSPRNG salt preventing hash flood) |
//!   | 0x20..0x30  lanes: Option<Box<[CoreCacheLane]>> (`&lanes[lane & mask]`)
//!   | 0x30..0x38  cache_ttl_secs (u32) | negative_ttl_secs (u32)            |
//!   | 0x38..0x40  lane_mask | hot_group_mask | cold_group_mask | stale | en |
//!   +-----------------------------------------------------------------------+
//!        │
//!        ├──► [Tier 1: Hot L3 Cap (NUMA-Local, <= 4 MiB total across cores)]
//!        │      ├── `match_tag7_mask64` (AVX2/SSE2/NEON/SWAR) -> `keys[i] == fp`
//!        │      ├── Hit    ──► Apply `SharedInjectedHeaders` (<10 ns, 0 allocs)
//!        │      ├── Stale  ──► Apply + 1-shot `try_dispatch_shadow` revalidation
//!        │      ├── Reject ──► 401 (negative TTL; never demoted to Cold DRAM)
//!        │      └── Evict  ──► Demote valid (`Allow`) victim to Cold DRAM
//!        │
//!        └──► [Tier 2: Cold DRAM Spillover (Lazy, <= 2% RAM, max 256 MiB total)]
//!               └── Unexpired Hit ──► Promote/swap victim back into Hot L3
//! ```

use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard};

use http::header::HeaderValue;
use ring::rand::{SecureRandom, SystemRandom};
use aurora_engine::HeaderKey;

use super::arena::{SharedInjectedHeaders, hash_key_salted};
use crate::hook::current_worker_lane;
use crate::ingress::jwt_auth::simd::{
    GROUP_WIDTH, TagLine, empty_slot_mask64, match_tag7_mask64, prefetch_bucket_l3,
};

/// Maximum aggregate Hot L3 cache budget across all worker cores (`4 MiB`).
pub const MAX_HOT_L3_TOTAL_BYTES: usize = 4 * 1024 * 1024;

/// Maximum aggregate Cold DRAM spillover budget across all cores (`256 MiB`, capped at 2% RAM).
pub const MAX_COLD_DRAM_TOTAL_BYTES: usize = 256 * 1024 * 1024;

/// Percentage ceiling (`2%`) of host memory allowed for Cold DRAM spillover.
pub const COLD_DRAM_MEMORY_PERCENT: usize = 2;

const TAG_HASH_MASK: u8 = 0x7F;
const TAG_REJECT_BIT: u8 = 0x80;

const FLAG_VALID_PASS: u8 = 0x01;
const FLAG_UNAUTHORIZED: u8 = 0x04;
const FLAG_REVALIDATING: u8 = 0x80;

/// Computes Stale-While-Revalidate pre-expiry window:
/// `10%` of `cache_ttl_secs` clamped into `[3s ..= 10s]` (`0` when `ttl <= 3s`).
#[inline]
pub const fn compute_stale_refresh_secs(cache_ttl_secs: u64) -> u64 {
    if cache_ttl_secs <= 3 {
        0
    } else {
        let ten_pct = cache_ttl_secs / 10;
        if ten_pct < 3 {
            3
        } else if ten_pct > 10 {
            10
        } else {
            ten_pct
        }
    }
}

/// Computes maximum Cold DRAM spillover bytes (`min(2% RAM, 256 MiB)`).
#[inline]
pub const fn max_cold_dram_bytes_for(total_memory_bytes: usize) -> usize {
    let pct = (total_memory_bytes / 100).saturating_mul(COLD_DRAM_MEMORY_PERCENT);
    if pct > MAX_COLD_DRAM_TOTAL_BYTES {
        MAX_COLD_DRAM_TOTAL_BYTES
    } else {
        pct
    }
}

/// Outcome returned by fast sync cache lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheLookupKind {
    Miss,
    Hit,
    Stale,
    Unauthorized,
}

/// Cold/remote resolution result across `local` and `external` paths.
#[derive(Clone, Debug)]
pub enum ColdOutcome {
    Allow(Option<SharedInjectedHeaders>),
    Unauthorized,
    Unavailable,
}

/// Cache-line-aligned 64-entry SIMD integer associative set (3,264 bytes).
#[repr(C, align(64))]
struct BucketGroup {
    tags: TagLine,
    flags: [u8; GROUP_WIDTH],
    keys: [u128; GROUP_WIDTH],
    expiries: [u64; GROUP_WIDTH],
    reval_at: [u64; GROUP_WIDTH],
    headers: [Option<SharedInjectedHeaders>; GROUP_WIDTH],
    ref_mask: u64,
    clock_hand: u8,
}

impl BucketGroup {
    fn new() -> Self {
        Self {
            tags: TagLine([0u8; GROUP_WIDTH]),
            flags: [0u8; GROUP_WIDTH],
            keys: [0u128; GROUP_WIDTH],
            expiries: [0u64; GROUP_WIDTH],
            reval_at: [0u64; GROUP_WIDTH],
            headers: std::array::from_fn(|_| None),
            ref_mask: 0,
            clock_hand: 0,
        }
    }

    #[inline]
    fn select_slot(&mut self, fp: u128, tag7: u8, now_epoch: u64) -> usize {
        let mut hit_mask = match_tag7_mask64(&self.tags, tag7);
        while hit_mask != 0 {
            let idx = hit_mask.trailing_zeros() as usize;
            if self.keys[idx] == fp {
                return idx;
            }
            hit_mask &= hit_mask - 1;
        }

        let empty_mask = empty_slot_mask64(&self.tags);
        if empty_mask != 0 {
            return empty_mask.trailing_zeros() as usize;
        }

        let start = self.clock_hand as usize;
        for offset in 0..GROUP_WIDTH {
            let idx = (start + offset) & (GROUP_WIDTH - 1);
            if self.expiries[idx] <= now_epoch {
                self.clock_hand = ((idx + 1) & (GROUP_WIDTH - 1)) as u8;
                return idx;
            }
        }

        for offset in 0..GROUP_WIDTH {
            let idx = (start + offset) & (GROUP_WIDTH - 1);
            let bit = 1u64 << idx;
            if (self.ref_mask & bit) == 0 {
                self.clock_hand = ((idx + 1) & (GROUP_WIDTH - 1)) as u8;
                return idx;
            }
            self.ref_mask &= !bit;
        }

        let victim = start & (GROUP_WIDTH - 1);
        self.clock_hand = ((victim + 1) & (GROUP_WIDTH - 1)) as u8;
        victim
    }
}

struct LaneBuckets {
    hot: Option<Box<[BucketGroup]>>,
    cold: Option<Box<[BucketGroup]>>,
}

#[cold]
#[inline(never)]
fn alloc_bucket_groups(count: usize) -> Box<[BucketGroup]> {
    let mut vec = Vec::with_capacity(count);
    for _ in 0..count {
        vec.push(BucketGroup::new());
    }
    vec.into_boxed_slice()
}

#[repr(C, align(64))]
struct CoreCacheLane {
    hot_base: AtomicPtr<BucketGroup>,
    hot_groups_per_core: u16,
    cold_groups_per_core: u16,
    buckets: Mutex<LaneBuckets>,
}

impl CoreCacheLane {
    fn new(hot_groups_per_core: u16, cold_groups_per_core: u16) -> Self {
        Self {
            hot_base: AtomicPtr::new(std::ptr::null_mut()),
            hot_groups_per_core,
            cold_groups_per_core,
            buckets: Mutex::new(LaneBuckets {
                hot: None,
                cold: None,
            }),
        }
    }

    #[inline(always)]
    fn acquire_or_init(&self) -> MutexGuard<'_, LaneBuckets> {
        let mut prealloc = if self.hot_base.load(Ordering::Acquire).is_null() {
            Some(alloc_bucket_groups(self.hot_groups_per_core as usize))
        } else {
            None
        };
        let mut guard = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        if guard.hot.is_none() {
            let boxed = prealloc
                .take()
                .unwrap_or_else(|| alloc_bucket_groups(self.hot_groups_per_core as usize));
            self.hot_base
                .store(boxed.as_ptr() as *mut BucketGroup, Ordering::Release);
            guard.hot = Some(boxed);
        }
        guard
    }

    #[inline(always)]
    fn acquire_if_init(&self) -> Option<MutexGuard<'_, LaneBuckets>> {
        if self.hot_base.load(Ordering::Relaxed).is_null() {
            return None;
        }
        let guard = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        if guard.hot.is_some() {
            Some(guard)
        } else {
            None
        }
    }
}

struct DisplacedSlot {
    tag: u8,
    flag: u8,
    fp: u128,
    exp: u64,
    reval_at: u64,
    headers: Option<SharedInjectedHeaders>,
}

enum DemoteOutcome {
    Done(Option<SharedInjectedHeaders>),
    NeedColdAlloc(DisplacedSlot),
}

#[inline]
fn write_cold_slot(
    cold_groups: &mut [BucketGroup],
    cold_group_mask: u16,
    victim: DisplacedSlot,
    now_epoch: u64,
) -> Option<SharedInjectedHeaders> {
    let cidx = ((victim.fp >> 20) as usize) & (cold_group_mask as usize);
    let Some(cgroup) = cold_groups.get_mut(cidx) else {
        return victim.headers;
    };
    let cslot = cgroup.select_slot(victim.fp, victim.tag & TAG_HASH_MASK, now_epoch);
    cgroup.tags.0[cslot] = victim.tag;
    cgroup.flags[cslot] = victim.flag & !FLAG_REVALIDATING;
    cgroup.keys[cslot] = victim.fp;
    cgroup.expiries[cslot] = victim.exp;
    cgroup.reval_at[cslot] = victim.reval_at;
    cgroup.ref_mask &= !(1u64 << cslot);
    std::mem::replace(&mut cgroup.headers[cslot], victim.headers)
}

#[inline]
fn try_demote_victim_if_valid(
    cold_opt: &mut Option<Box<[BucketGroup]>>,
    cold_groups_per_core: u16,
    cold_group_mask: u16,
    victim: DisplacedSlot,
    now_epoch: u64,
) -> DemoteOutcome {
    // Unauthorized 401 entries never demote to Cold DRAM so key-spray attacks cannot flush valid sessions.
    let eligible = victim.tag != 0
        && victim.exp > now_epoch
        && (victim.flag & FLAG_UNAUTHORIZED) == 0
        && (victim.flag & FLAG_VALID_PASS) != 0;
    if !eligible || cold_groups_per_core == 0 {
        return DemoteOutcome::Done(victim.headers);
    }
    let Some(cold_groups) = cold_opt.as_mut() else {
        return DemoteOutcome::NeedColdAlloc(victim);
    };
    DemoteOutcome::Done(write_cold_slot(
        cold_groups,
        cold_group_mask,
        victim,
        now_epoch,
    ))
}

#[cold]
#[inline(never)]
fn finish_deferred_cold_demote(
    lane: &CoreCacheLane,
    cold_group_mask: u16,
    victim: DisplacedSlot,
    now_epoch: u64,
) {
    let cold_alloc = alloc_bucket_groups(lane.cold_groups_per_core as usize);
    let dropped = {
        let mut guard = lane.buckets.lock().unwrap_or_else(|p| p.into_inner());
        let cold_groups = guard.cold.get_or_insert(cold_alloc);
        write_cold_slot(cold_groups, cold_group_mask, victim, now_epoch)
    };
    drop(dropped);
}

struct ColdPromoteResult {
    flag: u8,
    reval_at: u64,
    headers: Option<SharedInjectedHeaders>,
}

#[inline]
fn lookup_and_promote_cold(
    hot_group: &mut BucketGroup,
    cold_groups: &mut [BucketGroup],
    cold_group_mask: u16,
    fp: u128,
    tag7: u8,
    now_epoch: u64,
) -> Option<ColdPromoteResult> {
    let cidx = ((fp >> 20) as usize) & (cold_group_mask as usize);
    let cgroup = cold_groups.get_mut(cidx)?;
    let mut hit_mask = match_tag7_mask64(&cgroup.tags, tag7);

    while hit_mask != 0 {
        let cslot = hit_mask.trailing_zeros() as usize;
        if cgroup.keys[cslot] == fp {
            let exp = cgroup.expiries[cslot];
            let ctag = cgroup.tags.0[cslot];
            let flag = cgroup.flags[cslot];
            let reval = cgroup.reval_at[cslot];
            let hdrs = cgroup.headers[cslot].take();

            if exp <= now_epoch {
                cgroup.tags.0[cslot] = 0;
                cgroup.flags[cslot] = 0;
                cgroup.keys[cslot] = 0;
                cgroup.expiries[cslot] = 0;
                cgroup.reval_at[cslot] = 0;
                cgroup.ref_mask &= !(1u64 << cslot);
                return None;
            }

            let hslot = hot_group.select_slot(fp, tag7, now_epoch);
            let old_tag = hot_group.tags.0[hslot];
            let old_flag = hot_group.flags[hslot];
            let old_fp = hot_group.keys[hslot];
            let old_exp = hot_group.expiries[hslot];
            let old_reval = hot_group.reval_at[hslot];
            let old_hdrs = hot_group.headers[hslot].take();

            hot_group.tags.0[hslot] = ctag;
            hot_group.flags[hslot] = flag;
            hot_group.keys[hslot] = fp;
            hot_group.expiries[hslot] = exp;
            hot_group.reval_at[hslot] = reval;
            hot_group.headers[hslot] = hdrs.clone();
            hot_group.ref_mask |= 1u64 << hslot;

            // True 1:1 exchange: demote displaced valid Hot L3 entry into vacated Cold slot.
            let old_eligible = old_tag != 0
                && old_exp > now_epoch
                && (old_flag & FLAG_UNAUTHORIZED) == 0
                && (old_flag & FLAG_VALID_PASS) != 0;
            if old_eligible {
                cgroup.tags.0[cslot] = old_tag;
                cgroup.flags[cslot] = old_flag & !FLAG_REVALIDATING;
                cgroup.keys[cslot] = old_fp;
                cgroup.expiries[cslot] = old_exp;
                cgroup.reval_at[cslot] = old_reval;
                cgroup.headers[cslot] = old_hdrs;
            } else {
                cgroup.tags.0[cslot] = 0;
                cgroup.flags[cslot] = 0;
                cgroup.keys[cslot] = 0;
                cgroup.expiries[cslot] = 0;
                cgroup.reval_at[cslot] = 0;
            }
            cgroup.ref_mask &= !(1u64 << cslot);

            return Some(ColdPromoteResult {
                flag,
                reval_at: reval,
                headers: hdrs,
            });
        }
        hit_mask &= hit_mask - 1;
    }

    None
}

#[inline]
fn probe_per_core_l3_bytes() -> usize {
    #[cfg(target_os = "linux")]
    {
        for idx in (0..=4).rev() {
            let level_p = format!("/sys/devices/system/cpu/cpu0/cache/index{idx}/level");
            if let Ok(level) = std::fs::read_to_string(&level_p)
                && level.trim() == "3"
            {
                let size_p = format!("/sys/devices/system/cpu/cpu0/cache/index{idx}/size");
                let shared_p =
                    format!("/sys/devices/system/cpu/cpu0/cache/index{idx}/shared_cpu_list");
                if let (Ok(sz), Ok(cpus)) = (
                    std::fs::read_to_string(&size_p),
                    std::fs::read_to_string(&shared_p),
                ) {
                    let total = parse_sysfs_size(&sz);
                    let share_cnt = count_cpulist(&cpus).max(1);
                    if total >= 256 * 1024 {
                        return (total / share_cnt).max(256 * 1024);
                    }
                }
            }
        }
    }
    2 * 1024 * 1024
}

#[cfg(target_os = "linux")]
fn parse_sysfs_size(raw: &str) -> usize {
    let s = raw.trim();
    if let Some(kb) = s.strip_suffix('K') {
        kb.trim().parse::<usize>().unwrap_or(0) * 1024
    } else if let Some(mb) = s.strip_suffix('M') {
        mb.trim().parse::<usize>().unwrap_or(0) * 1024 * 1024
    } else {
        s.parse::<usize>().unwrap_or(0)
    }
}

#[cfg(target_os = "linux")]
fn count_cpulist(raw: &str) -> usize {
    let mut cnt = 0usize;
    for part in raw.trim().split(',') {
        let p = part.trim();
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(s), Ok(e)) = (a.parse::<usize>(), b.parse::<usize>()) {
                cnt += e.saturating_sub(s) + 1;
            }
        } else if !p.is_empty() && p.parse::<usize>().is_ok() {
            cnt += 1;
        }
    }
    cnt
}

/// Share-Nothing Per-Core Two-Tier Integer Key Cache (`Hot L3 + Cold DRAM`, 64B L1D control).
#[repr(C, align(64))]
pub struct ApiKeyCache {
    boot_salt: [u8; 32],
    lanes: Option<Box<[CoreCacheLane]>>,
    cache_ttl_secs: u32,
    negative_ttl_secs: u32,
    lane_mask: u16,
    hot_group_mask: u16,
    cold_group_mask: u16,
    stale_refresh_secs: u8,
    enabled: u8,
}

const _: () = assert!(std::mem::size_of::<ApiKeyCache>() == 64);
const _: () = assert!(std::mem::align_of::<ApiKeyCache>() == 64);
const _: () = assert!(std::mem::size_of::<BucketGroup>() == 3264);
const _: () = assert!(std::mem::align_of::<BucketGroup>() == 64);
const _: () = assert!(std::mem::offset_of!(BucketGroup, tags) == 0);
const _: () = assert!(std::mem::align_of::<CoreCacheLane>() == 64);
const _: () = assert!(std::mem::size_of::<CoreCacheLane>().is_multiple_of(64));

impl ApiKeyCache {
    /// Constructs a hardware-sized Per-Core Two-Tier cache respecting `slots_per_core`,
    /// L3 LLC cap (`<= 4 MiB`), Cold DRAM cap (`<= 2% RAM`, max `256 MiB`), and stale refresh policy.
    pub fn new(
        cache_ttl_secs: u64,
        negative_ttl_secs: u64,
        slots_per_core: usize,
        enable_stale_revalidation: bool,
    ) -> Self {
        let cores = aurora_engine::worker::get_allowed_cores().len().max(1);
        let mem = aurora_engine::hardware::global_hardware_topology().memory_bytes();
        Self::hardware_sized(
            cores,
            mem,
            cache_ttl_secs,
            negative_ttl_secs,
            slots_per_core,
            enable_stale_revalidation,
        )
    }

    pub fn hardware_sized(
        lane_count: usize,
        total_memory_bytes: usize,
        cache_ttl_secs: u64,
        negative_ttl_secs: u64,
        slots_per_core: usize,
        enable_stale_revalidation: bool,
    ) -> Self {
        let num_lanes = lane_count.clamp(1, 512).next_power_of_two();
        let per_core_l3 = probe_per_core_l3_bytes();
        let group_bytes = std::mem::size_of::<BucketGroup>().max(1);

        let requested_groups = slots_per_core
            .div_ceil(GROUP_WIDTH)
            .clamp(1, 256)
            .next_power_of_two();
        let global_hot_cap = (MAX_HOT_L3_TOTAL_BYTES / num_lanes).max(group_bytes);
        let hot_budget_bytes = (per_core_l3 / 16)
            .clamp(16 * 1024, 256 * 1024)
            .min(global_hot_cap);
        let max_hot_groups = 1usize << (hot_budget_bytes / group_bytes).clamp(1, 64).ilog2();
        let hot_groups = requested_groups.min(max_hot_groups).max(1);

        let dram_ceiling = max_cold_dram_bytes_for(total_memory_bytes).max(group_bytes);
        let per_core_cold_bytes = (dram_ceiling / num_lanes).max(group_bytes);
        let raw_cold = (per_core_cold_bytes / group_bytes).clamp(1, 1024);
        let cold_groups = 1usize << raw_cold.ilog2();

        Self::with_tier_sizes(
            num_lanes,
            hot_groups,
            cold_groups,
            cache_ttl_secs,
            negative_ttl_secs,
            enable_stale_revalidation,
        )
    }

    pub fn with_tier_sizes(
        lane_count: usize,
        hot_groups_per_core: usize,
        cold_groups_per_core: usize,
        cache_ttl_secs: u64,
        negative_ttl_secs: u64,
        enable_stale_revalidation: bool,
    ) -> Self {
        let mut boot_salt = [0u8; 32];
        if SystemRandom::new().fill(&mut boot_salt).is_err() {
            let seed = aurora_engine::clock::now_unix_nanos();
            for (i, b) in boot_salt.iter_mut().enumerate() {
                *b = ((seed >> ((i & 7) * 8)) as u8) ^ ((i as u8).wrapping_mul(0x9E));
            }
        }

        let pos_ttl = cache_ttl_secs.min(u32::MAX as u64) as u32;
        let neg_ttl = negative_ttl_secs.min(u32::MAX as u64) as u32;
        let stale_secs = if enable_stale_revalidation {
            compute_stale_refresh_secs(pos_ttl as u64) as u8
        } else {
            0
        };

        if pos_ttl == 0 && neg_ttl == 0 {
            return Self {
                boot_salt,
                lanes: None,
                cache_ttl_secs: 0,
                negative_ttl_secs: 0,
                lane_mask: 0,
                hot_group_mask: 0,
                cold_group_mask: 0,
                stale_refresh_secs: 0,
                enabled: 0,
            };
        }

        let num_lanes = lane_count.clamp(1, 512).next_power_of_two();
        let hot_groups = hot_groups_per_core.clamp(1, 256).next_power_of_two();
        let cold_groups = if cold_groups_per_core == 0 {
            0usize
        } else {
            cold_groups_per_core.clamp(1, 1024).next_power_of_two()
        };

        let mut lanes = Vec::with_capacity(num_lanes);
        for _ in 0..num_lanes {
            lanes.push(CoreCacheLane::new(hot_groups as u16, cold_groups as u16));
        }

        Self {
            boot_salt,
            lanes: Some(lanes.into_boxed_slice()),
            cache_ttl_secs: pos_ttl,
            negative_ttl_secs: neg_ttl,
            lane_mask: (num_lanes - 1) as u16,
            hot_group_mask: (hot_groups - 1) as u16,
            cold_group_mask: cold_groups.saturating_sub(1) as u16,
            stale_refresh_secs: stale_secs,
            enabled: 1,
        }
    }

    #[inline(always)]
    pub const fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    #[inline(always)]
    pub const fn positive_ttl_secs(&self) -> u64 {
        self.cache_ttl_secs as u64
    }

    #[inline(always)]
    pub fn current_lane_idx(&self) -> usize {
        current_worker_lane() & (self.lane_mask as usize)
    }

    /// Prefetches the 64B `ApiKeyCache` control header into L1D (`_MM_HINT_T0` / `prfm`).
    #[inline(always)]
    pub fn prefetch_control_header(&self) {
        prefetch_bucket_l3(self as *const Self as *const u8);
    }

    /// Computes process-salted 128-bit integer cache key and 7-bit SIMD tag (`1..=127`).
    #[inline]
    pub fn hash_key(&self, raw: &[u8]) -> (u128, u8) {
        hash_key_salted(&self.boot_salt, raw)
    }

    /// Prefetches the target core's Hot L3 `BucketGroup` tag cache line prior to lookup.
    #[inline(always)]
    pub fn prefetch_bucket_on_lane(&self, lane_idx: usize, fp: u128) {
        let Some(lanes) = self.lanes.as_deref() else {
            return;
        };
        let lane = &lanes[lane_idx & (self.lane_mask as usize)];
        let base = lane.hot_base.load(Ordering::Relaxed);
        if !base.is_null() {
            let gidx = (fp as usize) & (self.hot_group_mask as usize);
            // SAFETY: `gidx < lane.hot_groups_per_core`, verified during lane initialization.
            let target = unsafe { base.add(gidx) };
            prefetch_bucket_l3(target as *const u8);
        }
    }

    /// Looks up `(fp, tag7)` on the current worker core's L3 + Cold DRAM tiers using purely
    /// integer comparisons (`tag7` SIMD scan + `u128` equality) and executes `apply` on hit.
    #[inline]
    pub fn lookup_and_apply<F>(
        &self,
        fp: u128,
        tag7: u8,
        now_epoch: u64,
        apply: F,
    ) -> CacheLookupKind
    where
        F: FnOnce(&[(HeaderKey, HeaderValue)]),
    {
        self.lookup_and_apply_on_lane(self.current_lane_idx(), fp, tag7, now_epoch, apply)
    }

    /// Looks up `(fp, tag7)` on an already-resolved `lane_idx` to avoid duplicate TLS resolution.
    #[inline]
    pub fn lookup_and_apply_on_lane<F>(
        &self,
        lane_idx: usize,
        fp: u128,
        tag7: u8,
        now_epoch: u64,
        apply: F,
    ) -> CacheLookupKind
    where
        F: FnOnce(&[(HeaderKey, HeaderValue)]),
    {
        if self.enabled == 0 {
            return CacheLookupKind::Miss;
        }
        let Some(lanes) = self.lanes.as_deref() else {
            return CacheLookupKind::Miss;
        };
        let lane = &lanes[lane_idx & (self.lane_mask as usize)];
        let Some(mut guard) = lane.acquire_if_init() else {
            return CacheLookupKind::Miss;
        };

        let gidx = (fp as usize) & (self.hot_group_mask as usize);
        let mut stale_evict = false;

        let hot_hit = {
            let Some(hot_groups) = guard.hot.as_deref_mut() else {
                return CacheLookupKind::Miss;
            };
            let group = &mut hot_groups[gidx];
            let mut hit_mask = match_tag7_mask64(&group.tags, tag7);
            let mut res: Option<(CacheLookupKind, Option<SharedInjectedHeaders>)> = None;

            while hit_mask != 0 {
                let idx = hit_mask.trailing_zeros() as usize;
                if group.keys[idx] == fp {
                    let exp = group.expiries[idx];
                    if exp > now_epoch {
                        let flag = group.flags[idx];
                        group.ref_mask |= 1u64 << idx;
                        if (flag & FLAG_VALID_PASS) != 0 {
                            let kind = if self.stale_refresh_secs > 0
                                && now_epoch >= group.reval_at[idx]
                            {
                                CacheLookupKind::Stale
                            } else {
                                CacheLookupKind::Hit
                            };
                            res = Some((kind, group.headers[idx].clone()));
                        } else if (flag & FLAG_UNAUTHORIZED) != 0 {
                            res = Some((CacheLookupKind::Unauthorized, None));
                        }
                    } else {
                        // Purge expired slot greedily.
                        group.tags.0[idx] = 0;
                        group.flags[idx] = 0;
                        group.keys[idx] = 0;
                        group.expiries[idx] = 0;
                        group.reval_at[idx] = 0;
                        group.headers[idx] = None;
                        group.ref_mask &= !(1u64 << idx);
                        stale_evict = true;
                    }
                    break;
                }
                hit_mask &= hit_mask - 1;
            }
            res
        };

        if let Some((kind, hdr_opt)) = hot_hit {
            drop(guard);
            if let Some(hdrs) = hdr_opt {
                apply(&hdrs);
            }
            return kind;
        }

        if stale_evict {
            drop(guard);
            return CacheLookupKind::Miss;
        }

        let cold_promoted = {
            let LaneBuckets { hot, cold } = &mut *guard;
            match (hot.as_deref_mut(), cold.as_deref_mut()) {
                (Some(hot_groups), Some(cold_groups)) => lookup_and_promote_cold(
                    &mut hot_groups[gidx],
                    cold_groups,
                    self.cold_group_mask,
                    fp,
                    tag7,
                    now_epoch,
                ),
                _ => None,
            }
        };

        drop(guard);

        if let Some(promoted) = cold_promoted
            && (promoted.flag & FLAG_VALID_PASS) != 0
        {
            if let Some(hdrs) = promoted.headers {
                apply(&hdrs);
            }
            if self.stale_refresh_secs > 0 && now_epoch >= promoted.reval_at {
                return CacheLookupKind::Stale;
            }
            return CacheLookupKind::Hit;
        }

        CacheLookupKind::Miss
    }

    /// Atomically claims stale revalidation ownership (`FLAG_REVALIDATING`) so only 1 Shadow task runs.
    #[inline]
    pub fn mark_revalidating(&self, fp: u128, tag7: u8, now_epoch: u64) -> bool {
        self.mark_revalidating_on_lane(self.current_lane_idx(), fp, tag7, now_epoch)
    }

    /// Atomically claims stale revalidation ownership on an explicit `lane_idx`.
    #[inline]
    pub fn mark_revalidating_on_lane(
        &self,
        lane_idx: usize,
        fp: u128,
        tag7: u8,
        now_epoch: u64,
    ) -> bool {
        if self.enabled == 0 || self.stale_refresh_secs == 0 {
            return false;
        }
        let Some(lanes) = self.lanes.as_deref() else {
            return false;
        };
        let lane = &lanes[lane_idx & (self.lane_mask as usize)];
        let Some(mut guard) = lane.acquire_if_init() else {
            return false;
        };
        let Some(hot_groups) = guard.hot.as_deref_mut() else {
            return false;
        };
        let group = &mut hot_groups[(fp as usize) & (self.hot_group_mask as usize)];
        let mut hit_mask = match_tag7_mask64(&group.tags, tag7);
        while hit_mask != 0 {
            let idx = hit_mask.trailing_zeros() as usize;
            if group.keys[idx] == fp && group.expiries[idx] > now_epoch {
                if (group.flags[idx] & FLAG_REVALIDATING) != 0 {
                    return false;
                }
                group.flags[idx] |= FLAG_REVALIDATING;
                return true;
            }
            hit_mask &= hit_mask - 1;
        }
        false
    }

    /// Clears `FLAG_REVALIDATING` when shadow revalidation fails or is aborted.
    #[inline]
    pub fn finish_revalidation_on_lane(&self, lane_idx: usize, fp: u128, tag7: u8) {
        let Some(lanes) = self.lanes.as_deref() else {
            return;
        };
        let lane = &lanes[lane_idx & (self.lane_mask as usize)];
        let Some(mut guard) = lane.acquire_if_init() else {
            return;
        };
        let Some(hot_groups) = guard.hot.as_deref_mut() else {
            return;
        };
        let group = &mut hot_groups[(fp as usize) & (self.hot_group_mask as usize)];
        let mut hit_mask = match_tag7_mask64(&group.tags, tag7);
        while hit_mask != 0 {
            let idx = hit_mask.trailing_zeros() as usize;
            if group.keys[idx] == fp {
                group.flags[idx] &= !FLAG_REVALIDATING;
                break;
            }
            hit_mask &= hit_mask - 1;
        }
    }

    /// Commits a [`ColdOutcome`] onto the calling worker's cache lane.
    #[inline]
    pub fn commit_outcome(
        &self,
        fp: u128,
        tag7: u8,
        record_exp: Option<u64>,
        outcome: &ColdOutcome,
        now_epoch: u64,
    ) {
        self.commit_outcome_on_lane(
            self.current_lane_idx(),
            fp,
            tag7,
            record_exp,
            outcome,
            now_epoch,
        );
    }

    /// Commits a [`ColdOutcome`] onto an explicit `lane_idx` (e.g. origin core from Shadow task).
    pub fn commit_outcome_on_lane(
        &self,
        lane_idx: usize,
        fp: u128,
        tag7: u8,
        record_exp: Option<u64>,
        outcome: &ColdOutcome,
        now_epoch: u64,
    ) {
        if self.enabled == 0 {
            return;
        }
        let Some(lanes) = self.lanes.as_deref() else {
            return;
        };

        let (tag_byte, flag_byte, ttl_secs, headers) = match outcome {
            ColdOutcome::Allow(hdrs) => {
                if self.cache_ttl_secs == 0 {
                    return;
                }
                let max_exp = now_epoch.saturating_add(self.cache_ttl_secs as u64);
                let eff_exp = match record_exp.filter(|&e| e > 0) {
                    Some(e) if e <= now_epoch => return,
                    Some(e) => max_exp.min(e),
                    None => max_exp,
                };
                let eff_ttl = eff_exp - now_epoch;
                (tag7 & TAG_HASH_MASK, FLAG_VALID_PASS, eff_ttl, hdrs.clone())
            }
            ColdOutcome::Unauthorized => {
                if self.negative_ttl_secs == 0 {
                    return;
                }
                (
                    (tag7 & TAG_HASH_MASK) | TAG_REJECT_BIT,
                    FLAG_UNAUTHORIZED,
                    self.negative_ttl_secs as u64,
                    None,
                )
            }
            ColdOutcome::Unavailable => {
                self.finish_revalidation_on_lane(lane_idx, fp, tag7);
                return;
            }
        };

        let exp = now_epoch.saturating_add(ttl_secs);
        let reval_at = if flag_byte == FLAG_VALID_PASS && self.stale_refresh_secs > 0 {
            exp.saturating_sub(self.stale_refresh_secs as u64)
        } else {
            u64::MAX
        };

        let lane = &lanes[lane_idx & (self.lane_mask as usize)];
        let mut guard = lane.acquire_or_init();
        let gidx = (fp as usize) & (self.hot_group_mask as usize);

        let (dropped_opt, demote_out) = {
            let LaneBuckets { hot, cold } = &mut *guard;
            let Some(hot_groups) = hot.as_deref_mut() else {
                return;
            };
            let group = &mut hot_groups[gidx];
            let slot = group.select_slot(fp, tag7, now_epoch);

            let old_tag = group.tags.0[slot];
            let old_flag = group.flags[slot];
            let old_fp = group.keys[slot];
            let old_exp = group.expiries[slot];
            let old_reval = group.reval_at[slot];
            let old_hdrs = group.headers[slot].take();

            group.tags.0[slot] = tag_byte;
            group.flags[slot] = flag_byte;
            group.keys[slot] = fp;
            group.expiries[slot] = exp;
            group.reval_at[slot] = reval_at;
            group.headers[slot] = headers;
            group.ref_mask |= 1u64 << slot;

            if old_fp == fp {
                (old_hdrs, None)
            } else {
                let victim = DisplacedSlot {
                    tag: old_tag,
                    flag: old_flag,
                    fp: old_fp,
                    exp: old_exp,
                    reval_at: old_reval,
                    headers: old_hdrs,
                };
                match try_demote_victim_if_valid(
                    cold,
                    lane.cold_groups_per_core,
                    self.cold_group_mask,
                    victim,
                    now_epoch,
                ) {
                    DemoteOutcome::Done(d) => (d, None),
                    DemoteOutcome::NeedColdAlloc(v) => (None, Some(v)),
                }
            }
        };

        drop(guard);
        drop(dropped_opt);

        if let Some(victim) = demote_out {
            finish_deferred_cold_demote(lane, self.cold_group_mask, victim, now_epoch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn test_cache_hit_negative_anti_spray_and_stale() {
        let cache = ApiKeyCache::with_tier_sizes(2, 1, 1, 10, 5, true);
        let (fp, tag7) = cache.hash_key(b"secret-key-1");
        let now = 1_000_000;

        let hdr_key = HeaderKey::from_static("x-tenant-id");
        let hdrs: SharedInjectedHeaders =
            Arc::from(vec![(hdr_key.clone(), HeaderValue::from_static("acme"))]);

        assert_eq!(
            cache.lookup_and_apply(fp, tag7, now, |_| {}),
            CacheLookupKind::Miss
        );

        cache.commit_outcome(fp, tag7, None, &ColdOutcome::Allow(Some(hdrs)), now);

        let mut seen = None;
        let k = cache.lookup_and_apply(fp, tag7, now + 5, |pairs| {
            seen = Some(pairs[0].1.to_str().unwrap().to_string());
        });
        assert_eq!(k, CacheLookupKind::Hit);
        assert_eq!(seen.as_deref(), Some("acme"));

        // Stale window (`10%` of 10s = 3s min -> reval_at = now + 7).
        assert_eq!(
            cache.lookup_and_apply(fp, tag7, now + 8, |_| {}),
            CacheLookupKind::Stale
        );
        assert!(cache.mark_revalidating(fp, tag7, now + 8));
        assert!(!cache.mark_revalidating(fp, tag7, now + 8));

        // Expired past TTL.
        assert_eq!(
            cache.lookup_and_apply(fp, tag7, now + 11, |_| {}),
            CacheLookupKind::Miss
        );

        // Negative cache hit.
        let (bad_fp, bad_tag) = cache.hash_key(b"bad-key");
        cache.commit_outcome(bad_fp, bad_tag, None, &ColdOutcome::Unauthorized, now);
        assert_eq!(
            cache.lookup_and_apply(bad_fp, bad_tag, now + 2, |_| {}),
            CacheLookupKind::Unauthorized
        );
    }
}
