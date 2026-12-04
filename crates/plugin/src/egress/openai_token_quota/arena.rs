use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::marker::PhantomData;
use std::mem::{align_of, size_of};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering, fence};

use crate::egress::openai_token_quota::QuotaMode;
use crate::egress::openai_token_quota::scanner::TokenUsage;

pub const PAGE_SIZE: usize = 4096;
pub const MAX_PROBE: usize = 8;
pub const MAX_CONSUMER_KEY_LEN: usize = 56;

pub const HASH_EMPTY: u64 = 0;
pub const HASH_LOCKED: u64 = u64::MAX;

pub const FLAG_EXHAUSTED: u8 = 1 << 0;
pub const FLAG_NEEDS_REFILL: u8 = 1 << 1;

const FAST_DEDUCT_LIMIT: i64 = 1_000_000_000;
const INIT_SPIN_LIMIT: u32 = 64;

#[derive(Clone, Copy)]
pub struct Fnv1aHasher {
    state: u64,
}

impl Fnv1aHasher {
    #[inline(always)]
    pub const fn new() -> Self {
        Self::with_seed(0xcbf2_9ce4_8422_2325)
    }

    #[inline(always)]
    pub const fn with_seed(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline(always)]
    pub fn write_byte(&mut self, b: u8) {
        self.state ^= b as u64;
        self.state = self.state.wrapping_mul(0x0100_0000_01b3);
    }

    #[inline(always)]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_byte(b);
        }
    }

    #[inline(always)]
    pub const fn finish_non_zero(self) -> u64 {
        if self.state == HASH_EMPTY || self.state == HASH_LOCKED {
            1
        } else {
            self.state
        }
    }
}

impl Default for Fnv1aHasher {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

#[inline(always)]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = Fnv1aHasher::new();
    h.write_bytes(bytes);
    h.finish_non_zero()
}

struct ContiguousPageRegion<T> {
    ptr: NonNull<u8>,
    byte_size: usize,
    cap: usize,
    _marker: PhantomData<T>,
}

// SAFETY: `T` is `Send`/`Sync` (all fields are atomics) and `ptr` is exclusively owned by this region.
unsafe impl<T: Send> Send for ContiguousPageRegion<T> {}
// SAFETY: Shared references only expose `&[T]` over immutable pointer/length.
unsafe impl<T: Sync> Sync for ContiguousPageRegion<T> {}

impl<T> ContiguousPageRegion<T> {
    fn with_min_elements(min_elems: usize) -> Self {
        assert!(size_of::<T>() > 0);
        assert!(align_of::<T>() <= PAGE_SIZE);

        let raw_bytes = min_elems
            .max(1)
            .checked_mul(size_of::<T>())
            .expect("ContiguousPageRegion byte size overflow");
        let byte_size = raw_bytes.div_ceil(PAGE_SIZE) * PAGE_SIZE;
        let cap = byte_size / size_of::<T>();

        let layout = Layout::from_size_align(byte_size, PAGE_SIZE)
            .expect("Invalid ContiguousPageRegion layout");
        // SAFETY: `byte_size > 0` and `PAGE_SIZE` is a valid power-of-two alignment.
        let raw_ptr = unsafe { alloc_zeroed(layout) };
        let ptr = match NonNull::new(raw_ptr) {
            Some(p) => p,
            None => handle_alloc_error(layout),
        };

        Self {
            ptr,
            byte_size,
            cap,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    fn as_slice(&self) -> &[T] {
        // SAFETY: `ptr` is `PAGE_SIZE`-aligned, zero-initialized, and valid for `cap` elements of `T`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().cast::<T>(), self.cap) }
    }
}

impl<T> Drop for ContiguousPageRegion<T> {
    fn drop(&mut self) {
        let layout = Layout::from_size_align(self.byte_size, PAGE_SIZE)
            .expect("Invalid ContiguousPageRegion layout on drop");
        // SAFETY: Allocated with the identical `layout` in `with_min_elements`.
        unsafe { dealloc(self.ptr.as_ptr(), layout) };
    }
}

#[repr(C, align(64))]
pub struct UsageSlot {
    pub consumer_hash: AtomicU64,
    pub local_remaining: AtomicI64,
    pub prompt_tokens: AtomicU64,
    pub completion_tokens: AtomicU64,
    pub total_tokens: AtomicU64,
    pub cached_tokens: AtomicU64,
    pub last_access_sec: AtomicU64,
    pub slot_gen: AtomicU32,
    pub flags: AtomicU8,
    pub key_len: AtomicU8,
    _pad: [u8; 2],
    pub next_refill_sec: AtomicU64,
    pub key_bytes: [AtomicU8; MAX_CONSUMER_KEY_LEN],
}

const _: () = assert!(size_of::<UsageSlot>() == 128);
const _: () = assert!(align_of::<UsageSlot>() == 64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordOutcome {
    pub local_remaining: i64,
    pub needs_refill: bool,
    pub exhausted: bool,
}

pub struct SharedUsageArena {
    region: ContiguousPageRegion<UsageSlot>,
    slot_mask: usize,
    mode: QuotaMode,
    pub initial_local_quota: i64,
    pub refill_watermark: i64,
    dirty_words: Box<[AtomicU64]>,
    dirty_summary: Box<[AtomicU64]>,
}

impl SharedUsageArena {
    pub fn new(
        mode: QuotaMode,
        ledger_slots: usize,
        initial_local_quota: i64,
        refill_watermark: i64,
    ) -> Self {
        let slots = ledger_slots.next_power_of_two().max(64);
        let region = ContiguousPageRegion::with_min_elements(slots);
        let word_count = slots / 64;
        let summary_count = word_count.div_ceil(64);
        let dirty_words = (0..word_count)
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let dirty_summary = (0..summary_count)
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            region,
            slot_mask: slots - 1,
            mode,
            initial_local_quota,
            refill_watermark,
            dirty_words,
            dirty_summary,
        }
    }

    #[inline(always)]
    pub fn slots(&self) -> &[UsageSlot] {
        self.region.as_slice()
    }

    #[inline(always)]
    pub fn mark_dirty(&self, slot_idx: usize) {
        let word_idx = slot_idx >> 6;
        let bit = 1u64 << (slot_idx & 63);
        let Some(word) = self.dirty_words.get(word_idx) else {
            return;
        };
        if (word.load(Ordering::Relaxed) & bit) == 0 {
            word.fetch_or(bit, Ordering::Release);
            let sum_idx = word_idx >> 6;
            let sum_bit = 1u64 << (word_idx & 63);
            if let Some(sum) = self.dirty_summary.get(sum_idx) {
                sum.fetch_or(sum_bit, Ordering::Release);
            }
        }
    }

    pub fn drain_dirty_slots(&self, out: &mut Vec<usize>) {
        out.clear();
        for (sum_idx, sum_atom) in self.dirty_summary.iter().enumerate() {
            let mut summary = sum_atom.swap(0, Ordering::AcqRel);
            while summary != 0 {
                let s_bit = summary.trailing_zeros() as usize;
                summary &= summary - 1;
                let word_idx = (sum_idx << 6) | s_bit;
                let Some(word_atom) = self.dirty_words.get(word_idx) else {
                    continue;
                };
                let mut word = word_atom.swap(0, Ordering::AcqRel);
                while word != 0 {
                    let w_bit = word.trailing_zeros() as usize;
                    word &= word - 1;
                    out.push((word_idx << 6) | w_bit);
                }
            }
        }
    }

    #[inline]
    fn init_locked_slot(
        &self,
        slot: &UsageSlot,
        idx: usize,
        consumer_hash: u64,
        consumer_key: &[u8],
        usage: TokenUsage,
        now_sec: u64,
    ) -> RecordOutcome {
        let g = slot.slot_gen.load(Ordering::Relaxed);
        slot.slot_gen.store(g.wrapping_add(1), Ordering::Release);

        let len = consumer_key.len().min(MAX_CONSUMER_KEY_LEN);
        for (i, &b) in consumer_key[..len].iter().enumerate() {
            slot.key_bytes[i].store(b, Ordering::Relaxed);
        }
        slot.key_len.store(len as u8, Ordering::Relaxed);

        let deduct = usage.total_tokens.min(i64::MAX as u64) as i64;
        let rem = self.initial_local_quota.saturating_sub(deduct);
        slot.local_remaining.store(rem, Ordering::Relaxed);
        slot.prompt_tokens
            .store(usage.prompt_tokens, Ordering::Relaxed);
        slot.completion_tokens
            .store(usage.completion_tokens, Ordering::Relaxed);
        slot.total_tokens
            .store(usage.total_tokens, Ordering::Relaxed);
        slot.cached_tokens
            .store(usage.cached_prompt_tokens, Ordering::Relaxed);
        slot.last_access_sec.store(now_sec, Ordering::Relaxed);
        slot.next_refill_sec.store(0, Ordering::Relaxed);

        let needs_refill = self.mode == QuotaMode::Distributed && rem <= self.refill_watermark;
        let init_flags = if needs_refill { FLAG_NEEDS_REFILL } else { 0 };
        slot.flags.store(init_flags, Ordering::Relaxed);

        slot.slot_gen.store(g.wrapping_add(2), Ordering::Release);
        slot.consumer_hash.store(consumer_hash, Ordering::Release);

        if needs_refill {
            self.mark_dirty(idx);
        }

        let exhausted = self.mode == QuotaMode::Local && self.initial_local_quota > 0 && rem <= 0;
        RecordOutcome {
            local_remaining: rem,
            needs_refill,
            exhausted,
        }
    }

    #[inline]
    pub fn record(
        &self,
        consumer_hash: u64,
        consumer_key: &[u8],
        usage: TokenUsage,
        now_sec: u64,
    ) -> RecordOutcome {
        let hash = if consumer_hash == HASH_EMPTY || consumer_hash == HASH_LOCKED {
            1
        } else {
            consumer_hash
        };
        let slice = self.region.as_slice();
        let base = (hash as usize) & self.slot_mask;

        let mut victim_idx = base;
        let mut victim_hash = HASH_EMPTY;
        let mut oldest_sec = u64::MAX;

        for step in 0..MAX_PROBE {
            let idx = (base + step) & self.slot_mask;
            // SAFETY: `idx = (base + step) & self.slot_mask < slots <= slice.len()`.
            let slot = unsafe { slice.get_unchecked(idx) };
            let mut cur = slot.consumer_hash.load(Ordering::Acquire);

            if cur == HASH_LOCKED {
                for _ in 0..INIT_SPIN_LIMIT {
                    std::hint::spin_loop();
                    cur = slot.consumer_hash.load(Ordering::Acquire);
                    if cur != HASH_LOCKED {
                        break;
                    }
                }
            }

            if cur == hash {
                return self.update_existing_slot(slot, idx, usage, now_sec);
            }

            if cur == HASH_EMPTY {
                match slot.consumer_hash.compare_exchange(
                    HASH_EMPTY,
                    HASH_LOCKED,
                    Ordering::Acquire,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        return self.init_locked_slot(slot, idx, hash, consumer_key, usage, now_sec);
                    }
                    Err(mut actual) => {
                        if actual == HASH_LOCKED {
                            for _ in 0..INIT_SPIN_LIMIT {
                                std::hint::spin_loop();
                                actual = slot.consumer_hash.load(Ordering::Acquire);
                                if actual != HASH_LOCKED {
                                    break;
                                }
                            }
                        }
                        if actual == hash {
                            return self.update_existing_slot(slot, idx, usage, now_sec);
                        }
                        cur = actual;
                    }
                }
            }

            if cur != HASH_LOCKED {
                let seen_sec = slot.last_access_sec.load(Ordering::Relaxed);
                if seen_sec < oldest_sec {
                    oldest_sec = seen_sec;
                    victim_idx = idx;
                    victim_hash = cur;
                }
            }
        }

        // SAFETY: `victim_idx` was bounded by `& self.slot_mask`.
        let slot = unsafe { slice.get_unchecked(victim_idx) };
        if victim_hash != HASH_EMPTY
            && slot
                .consumer_hash
                .compare_exchange(
                    victim_hash,
                    HASH_LOCKED,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
        {
            return self.init_locked_slot(slot, victim_idx, hash, consumer_key, usage, now_sec);
        }

        let deduct = usage.total_tokens.min(i64::MAX as u64) as i64;
        let rem = self.initial_local_quota.saturating_sub(deduct);
        RecordOutcome {
            local_remaining: rem,
            needs_refill: false,
            exhausted: self.mode == QuotaMode::Local && self.initial_local_quota > 0 && rem <= 0,
        }
    }

    #[inline(always)]
    fn update_existing_slot(
        &self,
        slot: &UsageSlot,
        idx: usize,
        usage: TokenUsage,
        now_sec: u64,
    ) -> RecordOutcome {
        let deduct = usage.total_tokens.min(i64::MAX as u64) as i64;
        let cur_rem = slot.local_remaining.load(Ordering::Relaxed);
        let new_rem = if deduct <= FAST_DEDUCT_LIMIT && cur_rem > i64::MIN / 2 {
            slot.local_remaining
                .fetch_sub(deduct, Ordering::Relaxed)
                .saturating_sub(deduct)
        } else {
            let prev = slot
                .local_remaining
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(deduct))
                })
                .unwrap_or(cur_rem);
            prev.saturating_sub(deduct)
        };

        slot.prompt_tokens
            .fetch_add(usage.prompt_tokens, Ordering::Relaxed);
        slot.completion_tokens
            .fetch_add(usage.completion_tokens, Ordering::Relaxed);
        slot.total_tokens
            .fetch_add(usage.total_tokens, Ordering::Relaxed);
        slot.cached_tokens
            .fetch_add(usage.cached_prompt_tokens, Ordering::Relaxed);
        slot.last_access_sec.store(now_sec, Ordering::Relaxed);

        let flags = slot.flags.load(Ordering::Relaxed);
        let in_cooldown = (flags & FLAG_EXHAUSTED) != 0
            && now_sec < slot.next_refill_sec.load(Ordering::Relaxed);
        let needs_refill =
            self.mode == QuotaMode::Distributed && new_rem <= self.refill_watermark && !in_cooldown;
        if needs_refill {
            if (flags & FLAG_NEEDS_REFILL) == 0 {
                slot.flags.fetch_or(FLAG_NEEDS_REFILL, Ordering::Relaxed);
            }
            self.mark_dirty(idx);
        }

        let exhausted = match self.mode {
            QuotaMode::Local => self.initial_local_quota > 0 && new_rem <= 0,
            QuotaMode::Distributed => new_rem <= 0 && (flags & FLAG_EXHAUSTED) != 0,
        };

        RecordOutcome {
            local_remaining: new_rem,
            needs_refill,
            exhausted,
        }
    }

    pub fn read_consumer(&self, consumer_id: &str) -> Option<(u64, u64, u64, u64, i64)> {
        let hash = fnv1a_64(consumer_id.as_bytes());
        let slice = self.region.as_slice();
        let base = (hash as usize) & self.slot_mask;

        for step in 0..MAX_PROBE {
            let idx = (base + step) & self.slot_mask;
            let slot = &slice[idx];
            let cur = slot.consumer_hash.load(Ordering::Acquire);
            if cur == hash {
                return Some((
                    slot.prompt_tokens.load(Ordering::Relaxed),
                    slot.completion_tokens.load(Ordering::Relaxed),
                    slot.total_tokens.load(Ordering::Relaxed),
                    slot.cached_tokens.load(Ordering::Relaxed),
                    slot.local_remaining.load(Ordering::Relaxed),
                ));
            }
            if cur == HASH_EMPTY {
                return None;
            }
        }
        None
    }

    pub fn read_slot_key<'a>(
        slot: &UsageSlot,
        out: &'a mut [u8; MAX_CONSUMER_KEY_LEN],
    ) -> Option<&'a str> {
        for _ in 0..4 {
            let g1 = slot.slot_gen.load(Ordering::Acquire);
            if (g1 & 1) != 0 {
                return None;
            }
            let h = slot.consumer_hash.load(Ordering::Acquire);
            if h == HASH_EMPTY || h == HASH_LOCKED {
                return None;
            }
            let len = (slot.key_len.load(Ordering::Relaxed) as usize).min(MAX_CONSUMER_KEY_LEN);
            for (i, dst) in out[..len].iter_mut().enumerate() {
                *dst = slot.key_bytes[i].load(Ordering::Relaxed);
            }
            fence(Ordering::Acquire);
            if slot.slot_gen.load(Ordering::Relaxed) == g1 {
                return Some(std::str::from_utf8(&out[..len]).unwrap_or("anonymous"));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_local_exhaustion_and_clamp() {
        let arena = SharedUsageArena::new(QuotaMode::Local, 64, 100, 10);
        let u1 = TokenUsage {
            prompt_tokens: 40,
            completion_tokens: 20,
            total_tokens: 60,
            cached_prompt_tokens: 0,
        };
        let o1 = arena.record(fnv1a_64(b"t1"), b"t1", u1, 1);
        assert_eq!(o1.local_remaining, 40);
        assert!(!o1.exhausted);
        assert!(!o1.needs_refill);

        let o2 = arena.record(fnv1a_64(b"t1"), b"t1", u1, 2);
        assert_eq!(o2.local_remaining, -20);
        assert!(o2.exhausted);

        let huge = TokenUsage {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: u64::MAX,
            cached_prompt_tokens: 0,
        };
        let o3 = arena.record(fnv1a_64(b"t1"), b"t1", huge, 3);
        assert!(o3.local_remaining < 0);
        assert!(o3.exhausted);

        let o4 = arena.record(fnv1a_64(b"t2"), b"t2", huge, 4);
        assert!(o4.local_remaining < 0);
        assert!(o4.exhausted);
    }

    #[test]
    fn arena_dirty_bitmap_and_cooldown() {
        let arena = SharedUsageArena::new(QuotaMode::Distributed, 256, 0, 10);
        let u = TokenUsage {
            prompt_tokens: 1,
            completion_tokens: 1,
            total_tokens: 2,
            cached_prompt_tokens: 0,
        };
        let o1 = arena.record(fnv1a_64(b"d1"), b"d1", u, 10);
        assert!(o1.needs_refill);
        assert!(!o1.exhausted);

        let mut dirty = Vec::new();
        arena.drain_dirty_slots(&mut dirty);
        assert_eq!(dirty.len(), 1);
        let idx = dirty[0];

        let slot = &arena.slots()[idx];
        slot.next_refill_sec.store(15, Ordering::Relaxed);
        slot.flags.fetch_or(FLAG_EXHAUSTED, Ordering::Relaxed);
        slot.flags.fetch_and(!FLAG_NEEDS_REFILL, Ordering::Relaxed);

        let o2 = arena.record(fnv1a_64(b"d1"), b"d1", u, 12);
        assert!(o2.exhausted);
        assert!(!o2.needs_refill);
        arena.drain_dirty_slots(&mut dirty);
        assert!(dirty.is_empty());

        let o3 = arena.record(fnv1a_64(b"d1"), b"d1", u, 16);
        assert!(o3.exhausted);
        assert!(o3.needs_refill);
        arena.drain_dirty_slots(&mut dirty);
        assert_eq!(dirty, vec![idx]);
    }
}
