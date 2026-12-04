use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ingress::bot_detection::config::BotEscalationConfig;

const WAYS: usize = 4;
const MAX_STRIKE: u16 = 15;
const CAS_RETRIES: usize = 4;

// Each slot is a self-contained AtomicU64 (tag32 | epoch16 | strikes16); Relaxed ordering is sufficient.
#[repr(C, align(64))]
struct StrikeSet {
    ways: [AtomicU64; WAYS],
    _pad: [u64; 4],
}

const _: () = assert!(std::mem::size_of::<StrikeSet>() == 64);
const _: () = assert!(std::mem::align_of::<StrikeSet>() == 64);

impl StrikeSet {
    fn new() -> Self {
        Self {
            ways: std::array::from_fn(|_| AtomicU64::new(0)),
            _pad: [0; 4],
        }
    }
}

#[inline(always)]
const fn pack_slot(tag: u32, epoch: u16, strikes: u16) -> u64 {
    ((tag as u64) << 32) | ((epoch as u64) << 16) | (strikes as u64)
}

#[inline(always)]
const fn unpack_slot(word: u64) -> (u32, u16, u16) {
    ((word >> 32) as u32, (word >> 16) as u16, word as u16)
}

macro_rules! sipround {
    ($v0:expr, $v1:expr, $v2:expr, $v3:expr) => {
        $v0 = $v0.wrapping_add($v1);
        $v1 = $v1.rotate_left(13);
        $v1 ^= $v0;
        $v0 = $v0.rotate_left(32);
        $v2 = $v2.wrapping_add($v3);
        $v3 = $v3.rotate_left(16);
        $v3 ^= $v2;
        $v0 = $v0.wrapping_add($v3);
        $v3 = $v3.rotate_left(21);
        $v3 ^= $v0;
        $v2 = $v2.wrapping_add($v1);
        $v1 = $v1.rotate_left(17);
        $v1 ^= $v2;
        $v2 = $v2.rotate_left(32);
    };
}

#[inline(always)]
fn siphash24_ip_ja4(k0: u64, k1: u64, client_ip: u128, ja4: u64) -> u64 {
    let mut v0 = k0 ^ 0x736f_6d65_7073_6575;
    let mut v1 = k1 ^ 0x646f_7261_6e64_6f6d;
    let mut v2 = k0 ^ 0x6c79_6765_6e65_7261;
    let mut v3 = k1 ^ 0x7465_6462_7974_6573;

    let m0 = client_ip as u64;
    v3 ^= m0;
    sipround!(v0, v1, v2, v3);
    sipround!(v0, v1, v2, v3);
    v0 ^= m0;

    let m1 = (client_ip >> 64) as u64;
    v3 ^= m1;
    sipround!(v0, v1, v2, v3);
    sipround!(v0, v1, v2, v3);
    v0 ^= m1;

    v3 ^= ja4;
    sipround!(v0, v1, v2, v3);
    sipround!(v0, v1, v2, v3);
    v0 ^= ja4;

    let b = 24u64 << 56;
    v3 ^= b;
    sipround!(v0, v1, v2, v3);
    sipround!(v0, v1, v2, v3);
    v0 ^= b;

    v2 ^= 0xff;
    sipround!(v0, v1, v2, v3);
    sipround!(v0, v1, v2, v3);
    sipround!(v0, v1, v2, v3);
    sipround!(v0, v1, v2, v3);

    v0 ^ v1 ^ v2 ^ v3
}

pub(crate) struct EscalationArena {
    sets: Box<[StrikeSet]>,
    set_mask: usize,
    k0: u64,
    k1: u64,
    window_ticks: u16,
    decay_ticks: u16,
}

impl std::fmt::Debug for EscalationArena {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EscalationArena")
            .field("sets", &self.sets.len())
            .field("window_ticks", &self.window_ticks)
            .field("decay_ticks", &self.decay_ticks)
            .finish()
    }
}

impl EscalationArena {
    pub(crate) fn new(cfg: &BotEscalationConfig) -> Self {
        let num_sets = cfg.max_entries.div_ceil(WAYS).max(1).next_power_of_two();
        let sets = (0..num_sets)
            .map(|_| StrikeSet::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let rs = RandomState::new();
        let k0 = rs.hash_one(0x243f_6a88_85a3_08d3u64);
        let k1 = rs.hash_one(0x1319_8a2e_0370_7344u64);
        Self {
            sets,
            set_mask: num_sets - 1,
            k0,
            k1,
            window_ticks: (cfg.window_secs * 10).min(u16::MAX as u64) as u16,
            decay_ticks: (cfg.decay_secs * 10).clamp(1, u16::MAX as u64) as u16,
        }
    }

    #[inline]
    pub(crate) fn observe(
        &self,
        client_ip: u128,
        ja4: u64,
        suspicious: bool,
        now_tick_100ms: u64,
    ) -> (u8, bool) {
        let h = siphash24_ip_ja4(self.k0, self.k1, client_ip, ja4);
        let set = &self.sets[(h as usize) & self.set_mask];
        let raw_tag = (h >> 32) as u32;
        let tag = if raw_tag == 0 { 1 } else { raw_tag };
        let now = now_tick_100ms as u16;

        let mut snapshot = [0u64; WAYS];
        let mut matched_way: Option<usize> = None;
        let mut empty_way: Option<usize> = None;
        let mut victim_way: usize = 0;
        let mut max_age: u16 = 0;

        for (w, slot) in set.ways.iter().enumerate() {
            let val = slot.load(Ordering::Relaxed);
            snapshot[w] = val;
            if val == 0 {
                if empty_way.is_none() {
                    empty_way = Some(w);
                }
                continue;
            }
            let (slot_tag, slot_epoch, _) = unpack_slot(val);
            if slot_tag == tag {
                matched_way = Some(w);
                break;
            }
            let age = now.wrapping_sub(slot_epoch);
            if age >= max_age {
                max_age = age;
                victim_way = w;
            }
        }

        if let Some(w) = matched_way {
            let old = snapshot[w];
            let (_, slot_epoch, slot_strikes) = unpack_slot(old);
            let elapsed = now.wrapping_sub(slot_epoch);
            if elapsed >= self.window_ticks {
                if !suspicious {
                    let _ =
                        set.ways[w].compare_exchange(old, 0, Ordering::Relaxed, Ordering::Relaxed);
                    return (0, false);
                }
                let desired = pack_slot(tag, now, 0);
                let _ = set.ways[w].compare_exchange(
                    old,
                    desired,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
                return (0, true);
            }

            let decay_steps = (elapsed / self.decay_ticks).min(MAX_STRIKE);
            let decayed = slot_strikes.saturating_sub(decay_steps).min(MAX_STRIKE);

            if !suspicious {
                return (decayed as u8, decayed > 0);
            }

            let fallback_next = decayed.saturating_add(1).min(MAX_STRIKE) as u8;
            let mut cur = old;
            for _ in 0..CAS_RETRIES {
                let (cur_tag, cur_epoch, cur_strikes) = unpack_slot(cur);
                if cur_tag != tag {
                    break;
                }
                let cur_elapsed = now.wrapping_sub(cur_epoch);
                let next_strike = if cur_elapsed >= self.window_ticks {
                    0u16
                } else {
                    let steps = (cur_elapsed / self.decay_ticks).min(MAX_STRIKE);
                    cur_strikes
                        .saturating_sub(steps)
                        .saturating_add(1)
                        .min(MAX_STRIKE)
                };
                let desired = pack_slot(tag, now, next_strike);
                match set.ways[w].compare_exchange_weak(
                    cur,
                    desired,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return (next_strike as u8, true),
                    Err(actual) => cur = actual,
                }
            }
            return (fallback_next, true);
        }

        if !suspicious {
            return (0, false);
        }

        let target = empty_way.unwrap_or(victim_way);
        let desired = pack_slot(tag, now, 0);
        let _ = set.ways[target].compare_exchange(
            snapshot[target],
            desired,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        (0, true)
    }
}

#[inline(always)]
pub(crate) fn monotonic_tick_100ms() -> u64 {
    aurora_engine::clock::coarse_millis() / 100
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strike_arena() {
        let cfg = BotEscalationConfig {
            window_secs: 30,
            decay_secs: 10,
            max_entries: 256,
            strike_block_threshold: Some(4),
        };
        let arena = EscalationArena::new(&cfg);
        assert_eq!(arena.observe(0x0a00_0001, 0xabcd, false, 100), (0, false));
        assert_eq!(arena.observe(0x0a00_0001, 0xabcd, true, 101), (0, true));
        assert_eq!(arena.observe(0x0a00_0001, 0xabcd, true, 102), (1, true));
        assert_eq!(arena.observe(0x0a00_0001, 0xabcd, true, 103), (2, true));
        assert_eq!(arena.observe(0x0a00_0001, 0xabcd, false, 104), (2, true));
        assert_eq!(arena.observe(0x0a00_0002, 0xabcd, false, 105), (0, false));
        assert_eq!(arena.observe(0x0a00_0001, 0xabcd, false, 203), (1, true));
        assert_eq!(arena.observe(0x0a00_0001, 0xabcd, false, 500), (0, false));
    }
}
