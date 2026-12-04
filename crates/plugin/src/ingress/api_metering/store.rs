use std::mem::{align_of, size_of};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::config::{CompiledTier, CompiledWindow, ExhaustedAction, QuotaAlgorithm, QuotaWindowConfig, TierConfig};
use super::plugin::{AccountKeyChain, pack_tagged_key};

pub const MICRO_CREDITS_PER_UNIT: u64 = 1_000_000;
pub const MAX_WINDOWS_PER_TIER: usize = 4;
pub const MAX_HIERARCHY_LEVELS: usize = 3;
pub const MAX_ACCOUNTS_PER_SHARD: usize = 32_768;

const INITIAL_RECORD_SLOTS: usize = 64;
const SLOT_EMPTY: u64 = 0;
const SLOT_TOMBSTONE: u64 = 1;
const MAX_CLOCK_EVICTION_PROBES: usize = 64;
const NUM_SHARDS: usize = 64;
const MAX_LANES: usize = 64;
const ACCOUNT_INACTIVITY_TTL_SEC: u64 = 30 * 86_400;
const NANO_TOKENS_PER_UNIT: u64 = 1_000_000_000;

static NEXT_CORE_LANE: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static LOCAL_CORE_LANE: usize = NEXT_CORE_LANE.fetch_add(1, Ordering::Relaxed);
}

#[inline(always)]
fn current_core_lane() -> usize {
    LOCAL_CORE_LANE.with(|&id| id & (MAX_LANES - 1))
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccountIndexSlot {
    pub key: u64,
    pub record_idx: u32,
    pub clock_ref: u8,
    pub _pad: [u8; 3],
}

const _: () = assert!(size_of::<AccountIndexSlot>() == 16);

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InlineWindowSlot {
    pub a: u64,
    pub b: u64,
    pub c: u64,
}

const _: () = assert!(size_of::<InlineWindowSlot>() == 24);

#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, Default)]
pub struct AccountState {
    pub account_hash: u64,
    pub tier_fingerprint: u64,
    pub last_access_sec: u64,
    pub balance_micro_credits: i64,
    pub delta_micro_credits_deducted: i64,
    pub in_flight_delta: i64,
    pub windows: [InlineWindowSlot; MAX_WINDOWS_PER_TIER],
    pub grace_credits_remaining: i64,
    pub grace_window_remaining: [u32; MAX_WINDOWS_PER_TIER],
    pub reconcile_epoch: u32,
    pub window_count: u8,
}

const _: () = assert!(size_of::<AccountState>() == 192);
const _: () = assert!(align_of::<AccountState>() == 64);

#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalAccountRecord {
    pub tagged_key: u64,
    pub raw_hash: u64,
    pub tier_fingerprint: u64,
    pub reconcile_epoch: u32,
    pub window_count: u8,
    pub _pad0: [u8; 3],
    pub local_credits_lease: i64,
    pub local_balance_snapshot: i64,
    pub local_credits_spent_unflushed: i64,
    pub local_window_lease: [u32; MAX_WINDOWS_PER_TIER],
    pub local_window_epoch: [u64; MAX_WINDOWS_PER_TIER],
    pub local_window_rem_hint: [u32; MAX_WINDOWS_PER_TIER],
}

const _: () = assert!(size_of::<LocalAccountRecord>() == 128);
const _: () = assert!(align_of::<LocalAccountRecord>() == 64);

impl LocalAccountRecord {
    #[inline(always)]
    fn reset(tagged_key: u64, raw_hash: u64) -> Self {
        Self {
            tagged_key,
            raw_hash,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompiledDecision {
    Allowed {
        min_remaining: u64,
        min_window_idx: Option<usize>,
        balance_micro_credits: i64,
    },
    Exhausted {
        action: ExhaustedAction,
        window_idx: Option<usize>,
        reset_seconds: u64,
    },
    OverageAllowed {
        negative_balance: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeteringDecision {
    Allowed {
        min_remaining: u64,
        window_name: String,
        balance_micro_credits: i64,
    },
    Exhausted {
        action: ExhaustedAction,
        window_name: String,
        reset_seconds: u64,
    },
    OverageAllowed {
        negative_balance: i64,
    },
}

struct ShardArena {
    index: Vec<AccountIndexSlot>,
    records: Vec<AccountState>,
    index_mask: usize,
    next_record_idx: usize,
    live_len: usize,
    occupied_len: usize,
    clock_hand: usize,
}

impl ShardArena {
    fn new() -> Self {
        let record_cap = INITIAL_RECORD_SLOTS;
        let index_cap = record_cap * 2;
        Self {
            index: vec![AccountIndexSlot::default(); index_cap],
            records: vec![AccountState::default(); record_cap],
            index_mask: index_cap - 1,
            next_record_idx: 0,
            live_len: 0,
            occupied_len: 0,
            clock_hand: 0,
        }
    }

    #[inline(always)]
    fn start_slot(&self, account_hash: u64) -> usize {
        ((account_hash >> 6) as usize) & self.index_mask
    }

    #[inline(always)]
    fn get_mut(&mut self, account_hash: u64) -> Option<&mut AccountState> {
        let mut idx = self.start_slot(account_hash);
        for _ in 0..self.index.len() {
            let slot = self.index[idx];
            if slot.key == account_hash {
                return self.records.get_mut(slot.record_idx as usize);
            }
            if slot.key == SLOT_EMPTY {
                return None;
            }
            idx = (idx + 1) & self.index_mask;
        }
        None
    }

    #[inline(always)]
    fn find_index_slot(&self, account_hash: u64) -> Result<(usize, usize), Option<usize>> {
        let mut idx = self.start_slot(account_hash);
        let mut first_tombstone: Option<usize> = None;
        for _ in 0..self.index.len() {
            let slot = self.index[idx];
            if slot.key == account_hash {
                return Ok((idx, slot.record_idx as usize));
            }
            if slot.key == SLOT_EMPTY {
                return Err(Some(first_tombstone.unwrap_or(idx)));
            }
            if slot.key == SLOT_TOMBSTONE && first_tombstone.is_none() {
                first_tombstone = Some(idx);
            }
            idx = (idx + 1) & self.index_mask;
        }
        Err(first_tombstone)
    }

    #[inline(always)]
    fn get_or_insert_slot(
        &mut self,
        account_hash: u64,
        inactivity_ttl_sec: u64,
        now_sec: u64,
    ) -> (&mut AccountState, bool) {
        match self.find_index_slot(account_hash) {
            Ok((idx_pos, record_idx)) => {
                self.index[idx_pos].clock_ref = 1;
                (&mut self.records[record_idx], false)
            }
            Err(insert_idx) => {
                self.insert_cold_or_rehash(account_hash, insert_idx, inactivity_ttl_sec, now_sec)
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn insert_cold_or_rehash(
        &mut self,
        account_hash: u64,
        mut insert_idx: Option<usize>,
        inactivity_ttl_sec: u64,
        now_sec: u64,
    ) -> (&mut AccountState, bool) {
        let record_cap = self.records.len();
        if self.next_record_idx >= record_cap
            || insert_idx.is_none()
            || self.occupied_len * 4 >= self.index.len() * 3
        {
            if record_cap < MAX_ACCOUNTS_PER_SHARD {
                self.grow_and_compact(inactivity_ttl_sec, now_sec);
                insert_idx = self.find_index_slot(account_hash).err().flatten();
            } else {
                let (evicted_idx, ridx) = self.evict_one_clock_slot(inactivity_ttl_sec, now_sec);
                let target_idx = insert_idx.unwrap_or(evicted_idx);
                if self.index[target_idx].key == SLOT_EMPTY {
                    self.occupied_len += 1;
                }
                self.index[target_idx] = AccountIndexSlot {
                    key: account_hash,
                    record_idx: ridx as u32,
                    clock_ref: 1,
                    _pad: [0; 3],
                };
                self.live_len += 1;
                let rec = &mut self.records[ridx];
                *rec = AccountState::default();
                rec.account_hash = account_hash;
                return (rec, true);
            }
        }

        let target_idx = match insert_idx {
            Some(i) => i,
            None => {
                self.grow_and_compact(inactivity_ttl_sec, now_sec);
                self.find_index_slot(account_hash)
                    .err()
                    .flatten()
                    .unwrap_or(0)
            }
        };

        let ridx = if self.next_record_idx < self.records.len() {
            let r = self.next_record_idx;
            self.next_record_idx += 1;
            r
        } else {
            let (_, r) = self.evict_one_clock_slot(inactivity_ttl_sec, now_sec);
            r
        };

        if self.index[target_idx].key == SLOT_EMPTY {
            self.occupied_len += 1;
        }
        self.index[target_idx] = AccountIndexSlot {
            key: account_hash,
            record_idx: ridx as u32,
            clock_ref: 1,
            _pad: [0; 3],
        };
        self.live_len += 1;

        let rec = &mut self.records[ridx];
        *rec = AccountState::default();
        rec.account_hash = account_hash;
        (rec, true)
    }

    #[cold]
    #[inline(never)]
    fn grow_and_compact(&mut self, inactivity_ttl_sec: u64, now_sec: u64) {
        let mut active_live = 0usize;
        for slot in &mut self.index {
            if slot.key >= 2 {
                let rec = &mut self.records[slot.record_idx as usize];
                if now_sec.saturating_sub(rec.last_access_sec) >= inactivity_ttl_sec {
                    slot.key = SLOT_TOMBSTONE;
                    rec.account_hash = SLOT_TOMBSTONE;
                } else {
                    active_live += 1;
                }
            }
        }

        let cur_cap = self.records.len();
        let next_record_cap = if active_live * 4 >= cur_cap * 3 && cur_cap < MAX_ACCOUNTS_PER_SHARD
        {
            (cur_cap * 2).min(MAX_ACCOUNTS_PER_SHARD)
        } else {
            cur_cap
        };
        let next_index_cap = next_record_cap * 2;
        let next_mask = next_index_cap - 1;

        let mut new_index = vec![AccountIndexSlot::default(); next_index_cap];
        let mut new_records = vec![AccountState::default(); next_record_cap];
        let mut new_live = 0usize;

        for old_idx in &self.index {
            if old_idx.key >= 2 && new_live < next_record_cap {
                new_records[new_live] = self.records[old_idx.record_idx as usize];
                let mut pos = ((old_idx.key >> 6) as usize) & next_mask;
                for _ in 0..next_index_cap {
                    if new_index[pos].key == SLOT_EMPTY {
                        new_index[pos] = AccountIndexSlot {
                            key: old_idx.key,
                            record_idx: new_live as u32,
                            clock_ref: old_idx.clock_ref,
                            _pad: [0; 3],
                        };
                        break;
                    }
                    pos = (pos + 1) & next_mask;
                }
                new_live += 1;
            }
        }

        self.index = new_index;
        self.records = new_records;
        self.index_mask = next_mask;
        self.next_record_idx = new_live;
        self.live_len = new_live;
        self.occupied_len = new_live;
        self.clock_hand = 0;
    }

    #[cold]
    #[inline(never)]
    fn evict_one_clock_slot(&mut self, inactivity_ttl_sec: u64, now_sec: u64) -> (usize, usize) {
        let cap = self.index.len();
        let mut fallback: Option<(usize, usize)> = None;

        for _ in 0..MAX_CLOCK_EVICTION_PROBES.min(cap) {
            let pos = self.clock_hand & self.index_mask;
            self.clock_hand = (self.clock_hand + 1) & self.index_mask;
            let slot = &mut self.index[pos];
            if slot.key >= 2 {
                let ridx = slot.record_idx as usize;
                let rec = &mut self.records[ridx];
                if now_sec.saturating_sub(rec.last_access_sec) >= inactivity_ttl_sec
                    || slot.clock_ref == 0
                {
                    slot.key = SLOT_TOMBSTONE;
                    rec.account_hash = SLOT_TOMBSTONE;
                    self.live_len = self.live_len.saturating_sub(1);
                    return (pos, ridx);
                }
                slot.clock_ref = 0;
                fallback = Some((pos, ridx));
            }
        }

        if let Some((pos, ridx)) = fallback {
            self.index[pos].key = SLOT_TOMBSTONE;
            self.records[ridx].account_hash = SLOT_TOMBSTONE;
            self.live_len = self.live_len.saturating_sub(1);
            return (pos, ridx);
        }

        for i in 0..cap {
            let pos = (self.clock_hand + i) & self.index_mask;
            let slot = &mut self.index[pos];
            if slot.key >= 2 {
                let ridx = slot.record_idx as usize;
                slot.key = SLOT_TOMBSTONE;
                self.records[ridx].account_hash = SLOT_TOMBSTONE;
                self.live_len = self.live_len.saturating_sub(1);
                return (pos, ridx);
            }
        }

        (0, 0)
    }

    #[inline(always)]
    fn records_mut(&mut self) -> &mut [AccountState] {
        &mut self.records[..self.next_record_idx]
    }
}

pub(crate) struct LevelArena {
    index: Vec<AccountIndexSlot>,
    records: Vec<LocalAccountRecord>,
    index_mask: usize,
    max_records: usize,
    next_record_idx: usize,
    occupied_len: usize,
    clock_hand: usize,
}

impl LevelArena {
    fn new() -> Self {
        Self::with_limits(INITIAL_RECORD_SLOTS, MAX_ACCOUNTS_PER_SHARD)
    }

    fn with_limits(initial_records: usize, max_records: usize) -> Self {
        let record_cap = initial_records.max(2).next_power_of_two();
        let max_records = max_records.max(record_cap).next_power_of_two();
        let index_cap = record_cap * 2;
        Self {
            index: vec![AccountIndexSlot::default(); index_cap],
            records: vec![LocalAccountRecord::default(); record_cap],
            index_mask: index_cap - 1,
            max_records,
            next_record_idx: 0,
            occupied_len: 0,
            clock_hand: 0,
        }
    }

    #[inline(always)]
    fn start_slot(&self, tagged_key: u64) -> usize {
        ((tagged_key >> 1) as usize) & self.index_mask
    }

    #[inline(always)]
    fn record_mut_by_idx(&mut self, record_idx: usize) -> Option<&mut LocalAccountRecord> {
        self.records.get_mut(record_idx)
    }

    #[inline(always)]
    fn get_mut_by_tagged(&mut self, tagged_key: u64) -> Option<&mut LocalAccountRecord> {
        let mut idx = self.start_slot(tagged_key);
        for _ in 0..self.index.len() {
            let slot = self.index[idx];
            if slot.key == tagged_key {
                return self.records.get_mut(slot.record_idx as usize);
            }
            if slot.key == SLOT_EMPTY {
                return None;
            }
            idx = (idx + 1) & self.index_mask;
        }
        None
    }

    #[inline(always)]
    fn get_or_insert_local(
        &mut self,
        tagged_key: u64,
        raw_hash: u64,
    ) -> (usize, &mut LocalAccountRecord, bool, Option<(u64, i64)>) {
        let mut idx = self.start_slot(tagged_key);
        let mut first_tombstone: Option<usize> = None;

        for _ in 0..self.index.len() {
            let slot = self.index[idx];
            if slot.key == tagged_key {
                let ridx = slot.record_idx as usize;
                self.index[idx].clock_ref = 1;
                return (ridx, &mut self.records[ridx], false, None);
            }
            if slot.key == SLOT_EMPTY {
                let insert_at = first_tombstone.unwrap_or(idx);
                return self.insert_local_cold(tagged_key, raw_hash, Some(insert_at));
            }
            if slot.key == SLOT_TOMBSTONE && first_tombstone.is_none() {
                first_tombstone = Some(idx);
            }
            idx = (idx + 1) & self.index_mask;
        }

        self.insert_local_cold(tagged_key, raw_hash, first_tombstone)
    }

    #[cold]
    #[inline(never)]
    fn insert_local_cold(
        &mut self,
        tagged_key: u64,
        raw_hash: u64,
        mut insert_idx: Option<usize>,
    ) -> (usize, &mut LocalAccountRecord, bool, Option<(u64, i64)>) {
        let mut evicted_delta: Option<(u64, i64)> = None;
        let record_cap = self.records.len();

        if self.next_record_idx >= record_cap
            || insert_idx.is_none()
            || self.occupied_len * 4 >= self.index.len() * 3
        {
            if record_cap < self.max_records {
                self.grow_local();
                insert_idx = self.find_local_insert_slot(tagged_key);
            } else {
                let (ev_idx, ridx, ev_delta) = self.evict_local_clock();
                let target_idx = insert_idx.unwrap_or(ev_idx);
                if self.index[target_idx].key == SLOT_EMPTY {
                    self.occupied_len += 1;
                }
                self.index[target_idx] = AccountIndexSlot {
                    key: tagged_key,
                    record_idx: ridx as u32,
                    clock_ref: 1,
                    _pad: [0; 3],
                };
                self.records[ridx] = LocalAccountRecord::reset(tagged_key, raw_hash);
                return (ridx, &mut self.records[ridx], true, ev_delta);
            }
        }

        let target_idx = match insert_idx {
            Some(i) => i,
            None => {
                let (ev_idx, ridx, ev_delta) = self.evict_local_clock();
                self.index[ev_idx] = AccountIndexSlot {
                    key: tagged_key,
                    record_idx: ridx as u32,
                    clock_ref: 1,
                    _pad: [0; 3],
                };
                self.records[ridx] = LocalAccountRecord::reset(tagged_key, raw_hash);
                return (ridx, &mut self.records[ridx], true, ev_delta);
            }
        };

        let ridx = if self.next_record_idx < self.records.len() {
            let r = self.next_record_idx;
            self.next_record_idx += 1;
            r
        } else {
            let (_, r, ev_delta) = self.evict_local_clock();
            evicted_delta = ev_delta;
            r
        };

        if self.index[target_idx].key == SLOT_EMPTY {
            self.occupied_len += 1;
        }
        self.index[target_idx] = AccountIndexSlot {
            key: tagged_key,
            record_idx: ridx as u32,
            clock_ref: 1,
            _pad: [0; 3],
        };
        self.records[ridx] = LocalAccountRecord::reset(tagged_key, raw_hash);
        (ridx, &mut self.records[ridx], true, evicted_delta)
    }

    fn find_local_insert_slot(&self, tagged_key: u64) -> Option<usize> {
        let mut idx = self.start_slot(tagged_key);
        for _ in 0..self.index.len() {
            if self.index[idx].key < 2 {
                return Some(idx);
            }
            idx = (idx + 1) & self.index_mask;
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn grow_local(&mut self) {
        let next_record_cap = (self.records.len() * 2).min(self.max_records);
        let next_index_cap = next_record_cap * 2;
        let next_mask = next_index_cap - 1;

        let mut new_index = vec![AccountIndexSlot::default(); next_index_cap];
        let mut new_records = vec![LocalAccountRecord::default(); next_record_cap];
        let mut new_live = 0usize;

        for old_idx in &self.index {
            if old_idx.key >= 2 && new_live < next_record_cap {
                new_records[new_live] = self.records[old_idx.record_idx as usize];
                let mut pos = ((old_idx.key >> 1) as usize) & next_mask;
                for _ in 0..next_index_cap {
                    if new_index[pos].key == SLOT_EMPTY {
                        new_index[pos] = AccountIndexSlot {
                            key: old_idx.key,
                            record_idx: new_live as u32,
                            clock_ref: old_idx.clock_ref,
                            _pad: [0; 3],
                        };
                        break;
                    }
                    pos = (pos + 1) & next_mask;
                }
                new_live += 1;
            }
        }

        self.index = new_index;
        self.records = new_records;
        self.index_mask = next_mask;
        self.next_record_idx = new_live;
        self.occupied_len = new_live;
        self.clock_hand = 0;
    }

    #[cold]
    #[inline(never)]
    fn evict_local_clock(&mut self) -> (usize, usize, Option<(u64, i64)>) {
        let cap = self.index.len();
        let mut fallback: Option<(usize, usize)> = None;

        for _ in 0..MAX_CLOCK_EVICTION_PROBES.min(cap) {
            let pos = self.clock_hand & self.index_mask;
            self.clock_hand = (self.clock_hand + 1) & self.index_mask;
            let slot = &mut self.index[pos];
            if slot.key >= 2 {
                let ridx = slot.record_idx as usize;
                if slot.clock_ref == 0 {
                    slot.key = SLOT_TOMBSTONE;
                    let ev = extract_unflushed(&mut self.records[ridx]);
                    return (pos, ridx, ev);
                }
                slot.clock_ref = 0;
                fallback = Some((pos, ridx));
            }
        }

        if let Some((pos, ridx)) = fallback {
            self.index[pos].key = SLOT_TOMBSTONE;
            let ev = extract_unflushed(&mut self.records[ridx]);
            return (pos, ridx, ev);
        }

        for i in 0..cap {
            let pos = (self.clock_hand + i) & self.index_mask;
            let slot = &mut self.index[pos];
            if slot.key >= 2 {
                let ridx = slot.record_idx as usize;
                slot.key = SLOT_TOMBSTONE;
                let ev = extract_unflushed(&mut self.records[ridx]);
                return (pos, ridx, ev);
            }
        }

        unreachable!("evict_local_clock called on empty LevelArena")
    }

    #[inline(always)]
    fn records_mut(&mut self) -> &mut [LocalAccountRecord] {
        &mut self.records[..self.next_record_idx]
    }
}

#[inline(always)]
fn extract_unflushed(rec: &mut LocalAccountRecord) -> Option<(u64, i64)> {
    let spent = rec.local_credits_spent_unflushed;
    rec.local_credits_spent_unflushed = 0;
    if rec.tagged_key >= 2 && spent != 0 {
        Some((rec.raw_hash, spent))
    } else {
        None
    }
}

struct LaneArena {
    levels: [Option<LevelArena>; MAX_HIERARCHY_LEVELS],
}

impl LaneArena {
    const fn new() -> Self {
        Self {
            levels: [None, None, None],
        }
    }

    #[inline(always)]
    fn level_mut(&mut self, level: usize) -> &mut LevelArena {
        self.levels[level].get_or_insert_with(LevelArena::new)
    }
}

#[inline(always)]
fn init_inline_windows(
    slots: &mut [InlineWindowSlot; MAX_WINDOWS_PER_TIER],
    windows: &[CompiledWindow],
    now_sec: u64,
    now_ns: u64,
) {
    for (slot, w) in slots.iter_mut().zip(windows.iter()) {
        let cfg = &w.cfg;
        *slot = match cfg.algorithm {
            QuotaAlgorithm::SlidingWindow | QuotaAlgorithm::FixedWindow => InlineWindowSlot {
                a: now_sec / cfg.window_seconds,
                b: 0,
                c: 0,
            },
            QuotaAlgorithm::TokenBucket => InlineWindowSlot {
                a: now_ns,
                b: cfg.limit.saturating_mul(NANO_TOKENS_PER_UNIT),
                c: 0,
            },
        };
    }
}

#[inline(always)]
fn sliding_current_weight_bp(elapsed_in_window: u64, window_seconds: u64) -> u64 {
    if elapsed_in_window <= u64::MAX / 10_000 {
        (elapsed_in_window * 10_000) / window_seconds
    } else {
        ((elapsed_in_window as u128).saturating_mul(10_000) / (window_seconds as u128)) as u64
    }
}

fn peek_node_window_capacity(
    slot: &mut InlineWindowSlot,
    cfg: &QuotaWindowConfig,
    now_sec: u64,
    now_ns: u64,
    grace_rem: &mut u32,
    grace_limit: u64,
) -> (bool, u64, u64) {
    if cfg.window_seconds == 0 {
        return (true, cfg.limit, 0);
    }

    match cfg.algorithm {
        QuotaAlgorithm::SlidingWindow => {
            let actual_epoch = now_sec / cfg.window_seconds;
            if actual_epoch > slot.a {
                let steps = actual_epoch - slot.a;
                slot.c = if steps == 1 { slot.b } else { 0 };
                slot.b = 0;
                slot.a = actual_epoch;
                *grace_rem = grace_limit.min(u32::MAX as u64) as u32;
            }
            let elapsed_in_window = now_sec % cfg.window_seconds;
            let current_weight_bp =
                sliding_current_weight_bp(elapsed_in_window, cfg.window_seconds);
            let prev_weight_bp = 10_000u64.saturating_sub(current_weight_bp);
            let estimated_prev =
                ((slot.c as u128).saturating_mul(prev_weight_bp as u128) / 10_000) as u64;
            let total_estimated = slot.b.saturating_add(estimated_prev);
            let reset_seconds = cfg.window_seconds.saturating_sub(elapsed_in_window).max(1);

            if total_estimated < cfg.limit {
                (
                    true,
                    cfg.limit.saturating_sub(total_estimated.saturating_add(1)),
                    reset_seconds,
                )
            } else if *grace_rem > 0 {
                (true, 0, reset_seconds)
            } else {
                (false, 0, reset_seconds)
            }
        }
        QuotaAlgorithm::FixedWindow => {
            let actual_epoch = now_sec / cfg.window_seconds;
            if actual_epoch > slot.a {
                slot.b = 0;
                slot.a = actual_epoch;
                *grace_rem = grace_limit.min(u32::MAX as u64) as u32;
            }
            let elapsed_in_window = now_sec % cfg.window_seconds;
            let reset_seconds = cfg.window_seconds.saturating_sub(elapsed_in_window).max(1);

            if slot.b < cfg.limit {
                (
                    true,
                    cfg.limit.saturating_sub(slot.b.saturating_add(1)),
                    reset_seconds,
                )
            } else if *grace_rem > 0 {
                (true, 0, reset_seconds)
            } else {
                (false, 0, reset_seconds)
            }
        }
        QuotaAlgorithm::TokenBucket => {
            let delta_ns = now_ns.saturating_sub(slot.a) as u128;
            let window_secs = cfg.window_seconds.max(1) as u128;
            let max_nano = cfg.limit.saturating_mul(NANO_TOKENS_PER_UNIT);
            let refill_nano_u128 = delta_ns.saturating_mul(cfg.limit as u128) / window_secs;
            if refill_nano_u128 > 0 {
                let refill_nano = refill_nano_u128.min(u64::MAX as u128) as u64;
                slot.b = slot.b.saturating_add(refill_nano).min(max_nano);
                slot.a = now_ns;
            }
            if slot.b >= NANO_TOKENS_PER_UNIT {
                (
                    true,
                    (slot.b - NANO_TOKENS_PER_UNIT) / NANO_TOKENS_PER_UNIT,
                    0,
                )
            } else if *grace_rem > 0 {
                (true, 0, 0)
            } else {
                let needed_nano = NANO_TOKENS_PER_UNIT.saturating_sub(slot.b);
                let wait_secs = if cfg.limit > 0 {
                    let denom = (cfg.limit as u128).saturating_mul(NANO_TOKENS_PER_UNIT as u128);
                    ((needed_nano as u128)
                        .saturating_mul(window_secs)
                        .div_ceil(denom)
                        .min(u64::MAX as u128) as u64)
                        .max(1)
                } else {
                    cfg.window_seconds
                };
                (false, 0, wait_secs)
            }
        }
    }
}

fn apply_node_window_lease(
    slot: &mut InlineWindowSlot,
    cfg: &QuotaWindowConfig,
    now_sec: u64,
    count: u64,
    grace_rem: &mut u32,
) -> u64 {
    if cfg.window_seconds == 0 {
        return cfg.limit;
    }

    match cfg.algorithm {
        QuotaAlgorithm::SlidingWindow => {
            let elapsed_in_window = now_sec % cfg.window_seconds;
            let current_weight_bp =
                sliding_current_weight_bp(elapsed_in_window, cfg.window_seconds);
            let prev_weight_bp = 10_000u64.saturating_sub(current_weight_bp);
            let estimated_prev =
                ((slot.c as u128).saturating_mul(prev_weight_bp as u128) / 10_000) as u64;
            let before = slot.b.saturating_add(estimated_prev);
            if before >= cfg.limit && *grace_rem > 0 {
                *grace_rem = grace_rem.saturating_sub(1);
            }
            slot.b = slot.b.saturating_add(count);
            cfg.limit.saturating_sub(slot.b.saturating_add(estimated_prev))
        }
        QuotaAlgorithm::FixedWindow => {
            if slot.b >= cfg.limit && *grace_rem > 0 {
                *grace_rem = grace_rem.saturating_sub(1);
            }
            slot.b = slot.b.saturating_add(count);
            cfg.limit.saturating_sub(slot.b)
        }
        QuotaAlgorithm::TokenBucket => {
            let cost_nano = count.saturating_mul(NANO_TOKENS_PER_UNIT);
            if slot.b < cost_nano && *grace_rem > 0 {
                *grace_rem = grace_rem.saturating_sub(1);
            }
            slot.b = slot.b.saturating_sub(cost_nano);
            slot.b / NANO_TOKENS_PER_UNIT
        }
    }
}

enum LevelLeaseOutcome {
    Ready {
        in_overage: bool,
        min_remaining: u64,
        min_window_idx: Option<usize>,
        balance_after: i64,
    },
    Exhausted {
        action: ExhaustedAction,
        window_idx: Option<usize>,
        reset_seconds: u64,
    },
}

#[derive(Clone, Copy)]
struct PendingLevelLease {
    record_idx: usize,
    min_remaining: u64,
    min_window_idx: Option<usize>,
    balance_after: i64,
    in_overage: bool,
}

struct RefillContext<'a> {
    tier: &'a CompiledTier,
    windows: &'a [CompiledWindow],
    initial_balance_micro: i64,
    now_sec: u64,
    now_ns: u64,
    inactivity_ttl_sec: u64,
}

#[inline(always)]
fn local_lease_covers_request(
    rec: &LocalAccountRecord,
    windows: &[CompiledWindow],
    cost: i64,
    now_sec: u64,
) -> bool {
    if cost > 0 && rec.local_credits_lease < cost {
        return false;
    }
    for (i, w) in windows.iter().enumerate() {
        let expected_epoch = now_sec.checked_div(w.cfg.window_seconds).unwrap_or(0);
        if rec.local_window_epoch[i] != expected_epoch || rec.local_window_lease[i] == 0 {
            return false;
        }
    }
    true
}

#[inline(always)]
fn compute_local_hit_preview(
    rec: &LocalAccountRecord,
    windows: &[CompiledWindow],
    cost: i64,
) -> LevelLeaseOutcome {
    let mut min_rem = u64::MAX;
    let mut min_idx = None;
    for (i, _) in windows.iter().enumerate() {
        let rem = (rec.local_window_rem_hint[i] as u64).saturating_sub(1);
        if min_idx.is_none() || rem < min_rem {
            min_rem = rem;
            min_idx = Some(i);
        }
    }
    LevelLeaseOutcome::Ready {
        in_overage: false,
        min_remaining: if min_idx.is_some() { min_rem } else { 0 },
        min_window_idx: min_idx,
        balance_after: rec.local_balance_snapshot.saturating_sub(cost),
    }
}

#[inline(always)]
fn commit_local_deduction(
    rec: &mut LocalAccountRecord,
    windows: &[CompiledWindow],
    cost: i64,
) {
    if cost > 0 {
        rec.local_credits_lease = rec.local_credits_lease.saturating_sub(cost);
        rec.local_balance_snapshot = rec.local_balance_snapshot.saturating_sub(cost);
        rec.local_credits_spent_unflushed = rec.local_credits_spent_unflushed.saturating_add(cost);
    }
    for (i, _) in windows.iter().enumerate() {
        rec.local_window_lease[i] = rec.local_window_lease[i].saturating_sub(1);
        rec.local_window_rem_hint[i] = rec.local_window_rem_hint[i].saturating_sub(1);
    }
}

#[cold]
#[inline(never)]
fn refill_from_node_shard(
    shard: &mut ShardArena,
    rec: &mut LocalAccountRecord,
    is_new_local: bool,
    ctx: &RefillContext<'_>,
) -> LevelLeaseOutcome {
    let tier = ctx.tier;
    let windows = ctx.windows;
    let now_sec = ctx.now_sec;
    let now_ns = ctx.now_ns;

    let (node, is_new_node) =
        shard.get_or_insert_slot(rec.raw_hash, ctx.inactivity_ttl_sec, now_sec);

    if is_new_node || node.tier_fingerprint != tier.tier_fingerprint {
        if is_new_node {
            node.balance_micro_credits = ctx.initial_balance_micro;
            node.delta_micro_credits_deducted = 0;
            node.in_flight_delta = 0;
            node.reconcile_epoch = 0;
        }
        node.tier_fingerprint = tier.tier_fingerprint;
        node.window_count = windows.len() as u8;
        node.grace_credits_remaining = if tier.node_grace_requests > 0 && tier.cost_i64 > 0 {
            (tier.node_grace_requests as i64).saturating_mul(tier.cost_i64)
        } else {
            0
        };
        init_inline_windows(&mut node.windows, windows, now_sec, now_ns);
        for (g, w) in node.grace_window_remaining.iter_mut().zip(windows.iter()) {
            *g = w.node_grace_limit.min(u32::MAX as u64) as u32;
        }
    }
    node.last_access_sec = now_sec;

    if !is_new_local && rec.local_credits_spent_unflushed != 0 {
        let spent = rec.local_credits_spent_unflushed;
        node.balance_micro_credits = node.balance_micro_credits.saturating_sub(spent);
        node.delta_micro_credits_deducted = node.delta_micro_credits_deducted.saturating_add(spent);
        rec.local_credits_spent_unflushed = 0;
    }
    if is_new_local || rec.reconcile_epoch != node.reconcile_epoch {
        rec.local_credits_lease = 0;
        rec.local_credits_spent_unflushed = 0;
        rec.local_balance_snapshot = node.balance_micro_credits;
        rec.reconcile_epoch = node.reconcile_epoch;
    }
    rec.tier_fingerprint = tier.tier_fingerprint;
    rec.window_count = windows.len() as u8;

    let cost = tier.cost_i64;
    if cost > 0 && node.balance_micro_credits < cost {
        if node.grace_credits_remaining >= cost {
            if let Err((win_idx, reset)) =
                check_node_windows_single(node, windows, now_sec, now_ns)
            {
                if matches!(tier.exhausted_action, ExhaustedAction::Passthrough) {
                    return grant_overage_single(rec, node, windows, cost, now_sec);
                }
                return LevelLeaseOutcome::Exhausted {
                    action: tier.exhausted_action,
                    window_idx: Some(win_idx),
                    reset_seconds: reset,
                };
            }
            node.grace_credits_remaining = node.grace_credits_remaining.saturating_sub(cost);
            consume_node_windows_single(node, windows, now_sec);
            rec.local_credits_lease = cost;
            rec.local_balance_snapshot = node.balance_micro_credits;
            sync_local_single_window_grant(rec, windows, now_sec);
            return LevelLeaseOutcome::Ready {
                in_overage: false,
                min_remaining: 0,
                min_window_idx: if windows.is_empty() { None } else { Some(0) },
                balance_after: node.balance_micro_credits.saturating_sub(cost),
            };
        }
        if matches!(tier.exhausted_action, ExhaustedAction::Passthrough) {
            return grant_overage_single(rec, node, windows, cost, now_sec);
        }
        return LevelLeaseOutcome::Exhausted {
            action: tier.exhausted_action,
            window_idx: None,
            reset_seconds: 0,
        };
    }

    let mut min_win_avail = u64::MAX;
    let mut min_win_idx = 0usize;
    let mut hit_window_shortfall = None;

    for (i, ((slot, w), grace_rem)) in node
        .windows
        .iter_mut()
        .zip(windows.iter())
        .zip(node.grace_window_remaining.iter_mut())
        .enumerate()
    {
        let (allowed, rem_after, reset_secs) = peek_node_window_capacity(
            slot,
            &w.cfg,
            now_sec,
            now_ns,
            grace_rem,
            w.node_grace_limit,
        );
        if !allowed {
            hit_window_shortfall = Some((i, reset_secs));
            break;
        }
        let avail_including_current = rem_after.saturating_add(1);
        if avail_including_current < min_win_avail {
            min_win_avail = avail_including_current;
            min_win_idx = i;
        }
    }

    if let Some((widx, reset_secs)) = hit_window_shortfall {
        if matches!(tier.exhausted_action, ExhaustedAction::Passthrough) {
            return grant_overage_single(rec, node, windows, cost, now_sec);
        }
        return LevelLeaseOutcome::Exhausted {
            action: tier.exhausted_action,
            window_idx: Some(widx),
            reset_seconds: reset_secs,
        };
    }

    let bal_reqs = if cost > 0 {
        (node.balance_micro_credits / cost).max(0) as u64
    } else {
        u64::MAX
    };
    let avail_reqs = min_win_avail.min(bal_reqs);
    let lease_reqs = if tier.has_token_bucket || avail_reqs < 256 {
        1
    } else {
        (avail_reqs / 128).clamp(1, 32)
    };

    let mut min_rem_after_first = u64::MAX;
    for (((((slot, w), grace_rem), local_lease), local_epoch), local_hint) in node
        .windows
        .iter_mut()
        .zip(windows.iter())
        .zip(node.grace_window_remaining.iter_mut())
        .zip(rec.local_window_lease.iter_mut())
        .zip(rec.local_window_epoch.iter_mut())
        .zip(rec.local_window_rem_hint.iter_mut())
    {
        let rem_after_batch =
            apply_node_window_lease(slot, &w.cfg, now_sec, lease_reqs, grace_rem);
        let epoch = now_sec.checked_div(w.cfg.window_seconds).unwrap_or(0);
        let rem_before_commit = rem_after_batch.saturating_add(lease_reqs);
        *local_lease = lease_reqs.min(u32::MAX as u64) as u32;
        *local_epoch = epoch;
        *local_hint = rem_before_commit.min(u32::MAX as u64) as u32;
        let after_first = rem_before_commit.saturating_sub(1);
        if after_first < min_rem_after_first {
            min_rem_after_first = after_first;
        }
    }

    rec.local_credits_lease = if cost > 0 {
        cost.saturating_mul(lease_reqs as i64)
    } else {
        0
    };
    rec.local_balance_snapshot = node.balance_micro_credits;

    LevelLeaseOutcome::Ready {
        in_overage: false,
        min_remaining: if windows.is_empty() {
            0
        } else {
            min_rem_after_first
        },
        min_window_idx: if windows.is_empty() {
            None
        } else {
            Some(min_win_idx)
        },
        balance_after: node.balance_micro_credits.saturating_sub(cost),
    }
}

#[cold]
#[inline(never)]
fn grant_overage_single(
    rec: &mut LocalAccountRecord,
    node: &mut AccountState,
    windows: &[CompiledWindow],
    cost: i64,
    now_sec: u64,
) -> LevelLeaseOutcome {
    consume_node_windows_single(node, windows, now_sec);
    rec.local_credits_lease = cost;
    rec.local_balance_snapshot = node.balance_micro_credits;
    sync_local_single_window_grant(rec, windows, now_sec);
    LevelLeaseOutcome::Ready {
        in_overage: true,
        min_remaining: 0,
        min_window_idx: if windows.is_empty() { None } else { Some(0) },
        balance_after: node.balance_micro_credits.saturating_sub(cost),
    }
}

#[inline(always)]
fn sync_local_single_window_grant(
    rec: &mut LocalAccountRecord,
    windows: &[CompiledWindow],
    now_sec: u64,
) {
    for (i, w) in windows.iter().enumerate() {
        rec.local_window_lease[i] = 1;
        rec.local_window_epoch[i] = now_sec.checked_div(w.cfg.window_seconds).unwrap_or(0);
        rec.local_window_rem_hint[i] = 1;
    }
}

fn check_node_windows_single(
    node: &mut AccountState,
    windows: &[CompiledWindow],
    now_sec: u64,
    now_ns: u64,
) -> Result<(), (usize, u64)> {
    for (i, (slot, w)) in node.windows.iter_mut().zip(windows.iter()).enumerate() {
        let (allowed, _, reset) = peek_node_window_capacity(
            slot,
            &w.cfg,
            now_sec,
            now_ns,
            &mut node.grace_window_remaining[i],
            w.node_grace_limit,
        );
        if !allowed {
            return Err((i, reset));
        }
    }
    Ok(())
}

fn consume_node_windows_single(
    node: &mut AccountState,
    windows: &[CompiledWindow],
    now_sec: u64,
) {
    for (i, (slot, w)) in node.windows.iter_mut().zip(windows.iter()).enumerate() {
        apply_node_window_lease(
            slot,
            &w.cfg,
            now_sec,
            1,
            &mut node.grace_window_remaining[i],
        );
    }
}

#[repr(align(64))]
struct CacheAlignedLane {
    arena: std::sync::Mutex<LaneArena>,
}

#[repr(align(64))]
struct CacheAlignedShard {
    arena: std::sync::Mutex<Option<ShardArena>>,
}

pub struct ShardedMeteringState {
    lanes: Box<[CacheAlignedLane; MAX_LANES]>,
    shards: Box<[CacheAlignedShard; NUM_SHARDS]>,
}

impl Default for ShardedMeteringState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShardedMeteringState {
    pub fn new() -> Self {
        let lanes: Vec<CacheAlignedLane> = (0..MAX_LANES)
            .map(|_| CacheAlignedLane {
                arena: std::sync::Mutex::new(LaneArena::new()),
            })
            .collect();
        let shards: Vec<CacheAlignedShard> = (0..NUM_SHARDS)
            .map(|_| CacheAlignedShard {
                arena: std::sync::Mutex::new(None),
            })
            .collect();

        Self {
            lanes: lanes
                .into_boxed_slice()
                .try_into()
                .unwrap_or_else(|_| unreachable!()),
            shards: shards
                .into_boxed_slice()
                .try_into()
                .unwrap_or_else(|_| unreachable!()),
        }
    }

    #[inline]
    pub fn evaluate_compiled(
        &self,
        account_hash: u64,
        tier: &CompiledTier,
        initial_balance_micro: i64,
        now_sec: u64,
        now_ns: u64,
    ) -> CompiledDecision {
        let raw = account_hash.max(2);
        let chain = AccountKeyChain {
            tagged_keys: [pack_tagged_key(raw, false), 0, 0],
            raw_hashes: [raw, 0, 0],
            depth: 1,
        };
        self.evaluate_chain_compiled(&chain, tier, initial_balance_micro, now_sec, now_ns)
    }

    #[inline]
    pub fn evaluate_chain_compiled(
        &self,
        chain: &AccountKeyChain,
        tier: &CompiledTier,
        initial_balance_micro: i64,
        now_sec: u64,
        now_ns: u64,
    ) -> CompiledDecision {
        let windows_slice = tier
            .windows
            .get(..MAX_WINDOWS_PER_TIER)
            .unwrap_or(&tier.windows);
        let lane_idx = current_core_lane();
        let mut lane = self.lanes[lane_idx]
            .arena
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let depth = chain.depth.min(MAX_HIERARCHY_LEVELS);
        let mut pending = [PendingLevelLease {
            record_idx: 0,
            min_remaining: 0,
            min_window_idx: None,
            balance_after: 0,
            in_overage: false,
        }; MAX_HIERARCHY_LEVELS];
        let mut active_levels = 0usize;

        for (lvl, slot_pending) in pending.iter_mut().enumerate().take(depth) {
            let tagged = chain.tagged_keys[lvl];
            let raw_hash = chain.raw_hashes[lvl];
            let level_arena = lane.level_mut(lvl);
            let (record_idx, rec, is_new, evicted) =
                level_arena.get_or_insert_local(tagged, raw_hash);

            if let Some((ev_hash, ev_spent)) = evicted {
                let ev_shard_idx = (ev_hash as usize) & (NUM_SHARDS - 1);
                let mut ev_guard = self.shards[ev_shard_idx]
                    .arena
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(ev_shard) = ev_guard.as_mut()
                    && let Some(ev_node) = ev_shard.get_mut(ev_hash)
                {
                    ev_node.balance_micro_credits =
                        ev_node.balance_micro_credits.saturating_sub(ev_spent);
                    ev_node.delta_micro_credits_deducted =
                        ev_node.delta_micro_credits_deducted.saturating_add(ev_spent);
                }
            }

            let outcome = if !is_new
                && rec.tier_fingerprint == tier.tier_fingerprint
                && local_lease_covers_request(rec, windows_slice, tier.cost_i64, now_sec)
            {
                compute_local_hit_preview(rec, windows_slice, tier.cost_i64)
            } else {
                let ctx = RefillContext {
                    tier,
                    windows: windows_slice,
                    initial_balance_micro,
                    now_sec,
                    now_ns,
                    inactivity_ttl_sec: ACCOUNT_INACTIVITY_TTL_SEC,
                };
                let shard_idx = (rec.raw_hash as usize) & (NUM_SHARDS - 1);
                let mut shard_guard = self.shards[shard_idx]
                    .arena
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let shard = shard_guard.get_or_insert_with(ShardArena::new);
                refill_from_node_shard(shard, rec, is_new, &ctx)
            };

            match outcome {
                LevelLeaseOutcome::Ready {
                    in_overage,
                    min_remaining,
                    min_window_idx,
                    balance_after,
                } => {
                    *slot_pending = PendingLevelLease {
                        record_idx,
                        min_remaining,
                        min_window_idx,
                        balance_after,
                        in_overage,
                    };
                    active_levels = lvl + 1;
                    if (tagged & 1) == 0 {
                        break;
                    }
                }
                LevelLeaseOutcome::Exhausted {
                    action,
                    window_idx,
                    reset_seconds,
                } => {
                    return CompiledDecision::Exhausted {
                        action,
                        window_idx,
                        reset_seconds,
                    };
                }
            }
        }

        let mut leaf_min_rem = u64::MAX;
        let mut leaf_min_win_idx = None;
        let mut leaf_balance = 0i64;
        let mut any_overage = false;

        for (lvl, p) in pending.iter().enumerate().take(active_levels) {
            if let Some(rec) = lane.level_mut(lvl).record_mut_by_idx(p.record_idx) {
                commit_local_deduction(rec, windows_slice, tier.cost_i64);
            }

            leaf_balance = p.balance_after;
            if p.in_overage {
                any_overage = true;
            }
            if let Some(widx) = p.min_window_idx
                && (leaf_min_win_idx.is_none() || p.min_remaining < leaf_min_rem)
            {
                leaf_min_rem = p.min_remaining;
                leaf_min_win_idx = Some(widx);
            }
        }

        if any_overage {
            CompiledDecision::OverageAllowed {
                negative_balance: leaf_balance,
            }
        } else {
            CompiledDecision::Allowed {
                min_remaining: if leaf_min_win_idx.is_some() {
                    leaf_min_rem
                } else {
                    0
                },
                min_window_idx: leaf_min_win_idx,
                balance_micro_credits: leaf_balance,
            }
        }
    }

    pub fn evaluate(
        &self,
        account_hash: u64,
        tier_cfg: &TierConfig,
        initial_balance_micro: i64,
        now_sec: u64,
        now_ns: u64,
    ) -> MeteringDecision {
        let compiled = CompiledTier::compile(tier_cfg);
        match self.evaluate_compiled(
            account_hash,
            &compiled,
            initial_balance_micro,
            now_sec,
            now_ns,
        ) {
            CompiledDecision::Allowed {
                min_remaining,
                min_window_idx,
                balance_micro_credits,
            } => {
                let window_name = min_window_idx
                    .and_then(|idx| compiled.windows.get(idx))
                    .map(|w| w.cfg.name.clone())
                    .unwrap_or_default();
                MeteringDecision::Allowed {
                    min_remaining,
                    window_name,
                    balance_micro_credits,
                }
            }
            CompiledDecision::Exhausted {
                action,
                window_idx,
                reset_seconds,
            } => {
                let window_name = window_idx
                    .and_then(|idx| compiled.windows.get(idx))
                    .map(|w| w.cfg.name.clone())
                    .unwrap_or_else(|| "credit_balance".to_string());
                MeteringDecision::Exhausted {
                    action,
                    window_name,
                    reset_seconds,
                }
            }
            CompiledDecision::OverageAllowed { negative_balance } => {
                MeteringDecision::OverageAllowed { negative_balance }
            }
        }
    }

    pub fn collect_deltas(&self) -> Vec<(u64, i64)> {
        for lane_cell in self.lanes.iter() {
            let mut lane = lane_cell.arena.lock().unwrap_or_else(|e| e.into_inner());
            for lvl_opt in lane.levels.iter_mut() {
                let Some(lvl) = lvl_opt.as_mut() else {
                    continue;
                };
                for rec in lvl.records_mut() {
                    if rec.tagged_key >= 2 && rec.local_credits_spent_unflushed != 0 {
                        let spent = rec.local_credits_spent_unflushed;
                        rec.local_credits_spent_unflushed = 0;
                        let shard_idx = (rec.raw_hash as usize) & (NUM_SHARDS - 1);
                        let mut shard_guard = self.shards[shard_idx]
                            .arena
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if let Some(shard) = shard_guard.as_mut()
                            && let Some(node) = shard.get_mut(rec.raw_hash)
                        {
                            node.balance_micro_credits =
                                node.balance_micro_credits.saturating_sub(spent);
                            node.delta_micro_credits_deducted =
                                node.delta_micro_credits_deducted.saturating_add(spent);
                        }
                    }
                }
            }
        }

        let mut batch = Vec::new();
        for shard_cell in self.shards.iter() {
            let mut shard_guard = shard_cell.arena.lock().unwrap_or_else(|e| e.into_inner());
            let Some(arena) = shard_guard.as_mut() else {
                continue;
            };
            for state in arena.records_mut() {
                if state.account_hash >= 2 && state.delta_micro_credits_deducted > 0 {
                    let delta = state.delta_micro_credits_deducted;
                    state.in_flight_delta = state.in_flight_delta.saturating_add(delta);
                    state.delta_micro_credits_deducted = 0;
                    batch.push((state.account_hash, delta));
                }
            }
        }
        batch
    }

    pub fn revert_in_flight_deltas(&self, failed: &[(u64, i64)]) {
        for &(acc_hash, delta) in failed {
            let key = acc_hash.max(2);
            let shard_idx = (key as usize) & (NUM_SHARDS - 1);
            let mut shard_guard = self.shards[shard_idx]
                .arena
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(arena) = shard_guard.as_mut()
                && let Some(state) = arena.get_mut(key)
            {
                let restore = state.in_flight_delta.min(delta);
                state.in_flight_delta = state.in_flight_delta.saturating_sub(restore);
                state.delta_micro_credits_deducted =
                    state.delta_micro_credits_deducted.saturating_add(restore);
            }
        }
    }

    pub fn clear_in_flight_deltas(&self, ambiguous: &[(u64, i64)]) {
        for &(acc_hash, delta) in ambiguous {
            let key = acc_hash.max(2);
            let shard_idx = (key as usize) & (NUM_SHARDS - 1);
            let mut shard_guard = self.shards[shard_idx]
                .arena
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(arena) = shard_guard.as_mut()
                && let Some(state) = arena.get_mut(key)
            {
                let clear = state.in_flight_delta.min(delta);
                state.in_flight_delta = state.in_flight_delta.saturating_sub(clear);
            }
        }
    }

    pub fn reconcile_balances(&self, updates: &[(u64, i64)]) {
        if updates.is_empty() {
            return;
        }
        let mut synced = Vec::with_capacity(updates.len());
        for &(acc_hash, global_balance) in updates {
            let key = acc_hash.max(2);
            let shard_idx = (key as usize) & (NUM_SHARDS - 1);
            let mut shard_guard = self.shards[shard_idx]
                .arena
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(arena) = shard_guard.as_mut()
                && let Some(state) = arena.get_mut(key)
            {
                let eff_balance = global_balance.saturating_sub(state.delta_micro_credits_deducted);
                state.balance_micro_credits = eff_balance;
                state.in_flight_delta = 0;
                state.reconcile_epoch = state.reconcile_epoch.wrapping_add(1);
                synced.push((key, eff_balance, state.reconcile_epoch));
            }
        }

        if synced.is_empty() {
            return;
        }

        for lane_cell in self.lanes.iter() {
            let mut lane = lane_cell.arena.lock().unwrap_or_else(|e| e.into_inner());
            for lvl_opt in lane.levels.iter_mut() {
                let Some(lvl) = lvl_opt.as_mut() else {
                    continue;
                };
                for &(key, eff_balance, epoch) in &synced {
                    for has_child in [false, true] {
                        let tagged = pack_tagged_key(key, has_child);
                        if let Some(rec) = lvl.get_mut_by_tagged(tagged)
                            && rec.reconcile_epoch != epoch
                        {
                            let remaining =
                                eff_balance.saturating_sub(rec.local_credits_spent_unflushed);
                            rec.local_balance_snapshot = remaining;
                            rec.local_credits_lease =
                                rec.local_credits_lease.min(remaining.max(0));
                            rec.reconcile_epoch = epoch;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grace_credits_do_not_leak_on_window_exhaustion() {
        let state = ShardedMeteringState::new();
        let tier = CompiledTier::compile(&TierConfig {
            name: "paid".into(),
            windows: vec![QuotaWindowConfig {
                name: "sec".into(),
                window_seconds: 60,
                limit: 1,
                algorithm: QuotaAlgorithm::FixedWindow,
            }],
            cost_per_req_micro_credits: 100,
            exhausted_action: ExhaustedAction::Reject402,
            grace_enabled: false,
            grace_requests: Some(2),
        });

        let acc = 9001u64;
        assert!(matches!(
            state.evaluate_compiled(acc, &tier, 100, 1000, 1000 * 1_000_000_000),
            CompiledDecision::Allowed { .. }
        ));
        assert!(matches!(
            state.evaluate_compiled(acc, &tier, 100, 1000, 1000 * 1_000_000_000),
            CompiledDecision::Allowed { .. }
        ));
        assert!(matches!(
            state.evaluate_compiled(acc, &tier, 100, 1000, 1000 * 1_000_000_000),
            CompiledDecision::Allowed { .. }
        ));
        assert!(matches!(
            state.evaluate_compiled(acc, &tier, 100, 1000, 1000 * 1_000_000_000),
            CompiledDecision::Exhausted {
                window_idx: None,
                ..
            }
        ));

        let shard_idx = (acc as usize) & (NUM_SHARDS - 1);
        let mut guard = state.shards[shard_idx].arena.lock().unwrap();
        let node = guard.as_mut().unwrap().get_mut(acc).unwrap();
        assert_eq!(node.grace_credits_remaining, 0);

        node.grace_credits_remaining = 500;
        drop(guard);
        assert!(matches!(
            state.evaluate_compiled(acc, &tier, 100, 1000, 1000 * 1_000_000_000),
            CompiledDecision::Exhausted {
                window_idx: Some(0),
                ..
            }
        ));
        let mut guard = state.shards[shard_idx].arena.lock().unwrap();
        let node = guard.as_mut().unwrap().get_mut(acc).unwrap();
        assert_eq!(node.grace_credits_remaining, 500);
    }

    #[test]
    fn token_bucket_refills_from_ingress_nanos() {
        let state = ShardedMeteringState::new();
        let tier = CompiledTier::compile(&TierConfig {
            name: "tb".into(),
            windows: vec![QuotaWindowConfig {
                name: "rps".into(),
                window_seconds: 1,
                limit: 2,
                algorithm: QuotaAlgorithm::TokenBucket,
            }],
            cost_per_req_micro_credits: 0,
            exhausted_action: ExhaustedAction::Reject429,
            grace_enabled: false,
            grace_requests: None,
        });

        let t0 = 1_700_000_000u64 * 1_000_000_000;
        assert!(matches!(
            state.evaluate_compiled(42, &tier, 0, t0 / 1_000_000_000, t0),
            CompiledDecision::Allowed { .. }
        ));
        assert!(matches!(
            state.evaluate_compiled(42, &tier, 0, t0 / 1_000_000_000, t0),
            CompiledDecision::Allowed { .. }
        ));
        assert!(matches!(
            state.evaluate_compiled(42, &tier, 0, t0 / 1_000_000_000, t0),
            CompiledDecision::Exhausted {
                action: ExhaustedAction::Reject429,
                ..
            }
        ));

        let t1 = t0 + 500_000_000;
        assert!(matches!(
            state.evaluate_compiled(42, &tier, 0, t1 / 1_000_000_000, t1),
            CompiledDecision::Allowed { .. }
        ));
    }

    #[test]
    fn level_arena_eviction_flushes_unflushed_without_aliasing() {
        let mut arena = LevelArena::with_limits(4, 4);
        let mut inserted_ridx = Vec::new();
        for i in 10u64..14 {
            let tagged = pack_tagged_key(i, false);
            let (ridx, rec, is_new, ev) = arena.get_or_insert_local(tagged, i);
            assert!(is_new);
            assert!(ev.is_none());
            rec.local_credits_spent_unflushed = (i as i64) * 10;
            inserted_ridx.push(ridx);
        }
        assert_eq!(inserted_ridx, vec![0, 1, 2, 3]);

        let tagged5 = pack_tagged_key(99, false);
        let (ridx5, _rec5, is_new5, ev5) = arena.get_or_insert_local(tagged5, 99);
        assert!(is_new5);
        let (ev_hash, ev_spent) = ev5.expect("evicted record must return unflushed delta");
        assert!((10..14).contains(&ev_hash));
        assert_eq!(ev_spent, (ev_hash as i64) * 10);

        let mut seen = [false; 4];
        seen[ridx5] = true;
        for i in 10u64..14 {
            if i == ev_hash {
                continue;
            }
            let tagged = pack_tagged_key(i, false);
            let (ridx, rec, is_new, ev) = arena.get_or_insert_local(tagged, i);
            assert!(!is_new);
            assert!(ev.is_none());
            assert_eq!(rec.raw_hash, i);
            assert!(!seen[ridx], "record index {ridx} aliased");
            seen[ridx] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn reconcile_updates_target_only_without_invalidating_others() {
        let state = ShardedMeteringState::new();
        let tier = CompiledTier::compile(&TierConfig {
            name: "paid".into(),
            windows: vec![QuotaWindowConfig {
                name: "m".into(),
                window_seconds: 3600,
                limit: 100_000,
                algorithm: QuotaAlgorithm::FixedWindow,
            }],
            cost_per_req_micro_credits: 10,
            exhausted_action: ExhaustedAction::Reject402,
            grace_enabled: false,
            grace_requests: None,
        });

        let a1 = 1001u64;
        let a2 = 2002u64;
        assert!(matches!(
            state.evaluate_compiled(a1, &tier, 100_000, 1000, 0),
            CompiledDecision::Allowed { .. }
        ));
        assert!(matches!(
            state.evaluate_compiled(a2, &tier, 100_000, 1000, 0),
            CompiledDecision::Allowed { .. }
        ));

        let lane_idx = current_core_lane();
        let before_lease_a2 = {
            let mut lane = state.lanes[lane_idx].arena.lock().unwrap();
            lane.level_mut(0)
                .get_mut_by_tagged(pack_tagged_key(a2, false))
                .unwrap()
                .local_credits_lease
        };
        assert!(before_lease_a2 > 0);

        state.reconcile_balances(&[(a1, 0)]);

        let (after_lease_a1, after_lease_a2) = {
            let mut lane = state.lanes[lane_idx].arena.lock().unwrap();
            let l1 = lane
                .level_mut(0)
                .get_mut_by_tagged(pack_tagged_key(a1, false))
                .unwrap()
                .local_credits_lease;
            let l2 = lane
                .level_mut(0)
                .get_mut_by_tagged(pack_tagged_key(a2, false))
                .unwrap()
                .local_credits_lease;
            (l1, l2)
        };
        assert_eq!(after_lease_a1, 0);
        assert_eq!(after_lease_a2, before_lease_a2);
    }
}
