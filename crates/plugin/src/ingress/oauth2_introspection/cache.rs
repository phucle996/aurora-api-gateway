use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex};

use ring::rand::{SecureRandom, SystemRandom};
use rustc_hash::FxHashMap;

pub const MAX_OAUTH2_TOKEN_BYTES: usize = 16 * 1024;
const SETS: usize = 1024;
const WAYS: usize = 4;
const TOTAL_SLOTS: usize = SETS * WAYS;
const SET_MASK: usize = SETS - 1;
const MAX_INLINE_CLAIMS_BYTES: usize = 240;
const OVERFLOW_CLAIMS_LEN: u16 = u16::MAX;
const OVERFLOW_MAX_ENTRIES: usize = 1024;

const VERDICT_ALLOW: u8 = 1;
const VERDICT_FORBIDDEN: u8 = 2;
const VERDICT_UNAUTHORIZED: u8 = 3;

pub type ProjectedClaims = Arc<[(u8, Box<[u8]>)]>;

#[derive(Debug, Clone)]
pub enum ColdOutcome {
    Allow(Option<ProjectedClaims>),
    Forbidden,
    Unauthorized,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupStatus {
    Hit { written_mask: u64 },
    Stale { written_mask: u64, way: u8 },
    Forbidden,
    Unauthorized,
    Miss,
}

#[repr(C, align(64))]
struct CacheSetMeta {
    tags: [AtomicU64; WAYS],
    expires: [AtomicU32; WAYS],
    seq: AtomicU32,
    reval_mask: AtomicU32,
    clock_hand: AtomicU8,
    _pad: [u8; 7],
}

const _: () = assert!(std::mem::size_of::<CacheSetMeta>() == 64);

#[repr(C, align(64))]
struct WayPayload {
    words: [AtomicU64; 32],
}

const _: () = assert!(std::mem::size_of::<WayPayload>() == 256);

struct CacheStorage {
    metas: [CacheSetMeta; SETS],
    payloads: [WayPayload; TOTAL_SLOTS],
}

impl CacheStorage {
    #[cold]
    fn allocate_zeroed() -> Box<Self> {
        let layout = std::alloc::Layout::new::<Self>();
        // SAFETY: `CacheStorage` consists solely of atomic integers and padding bytes where all-zero is valid.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<Self>();
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        // SAFETY: `ptr` was allocated with `layout` via the global allocator and zero-initialized.
        unsafe { Box::from_raw(ptr) }
    }
}

pub struct IntrospectionCache {
    boot_k0: u64,
    boot_k1: u64,
    boot_epoch: u64,
    positive_ttl: u64,
    negative_ttl: u64,
    storage: Option<Box<CacheStorage>>,
    write_lock: Mutex<()>,
    overflow: Mutex<FxHashMap<u128, ProjectedClaims>>,
}

impl IntrospectionCache {
    pub fn new(positive_ttl: u64, negative_ttl: u64) -> Self {
        let mut seed = [0u8; 16];
        let rng = SystemRandom::new();
        if rng.fill(&mut seed).is_err() {
            let now = aurora_engine::clock::coarse_sec();
            seed[..8].copy_from_slice(&now.to_le_bytes());
            seed[8..].copy_from_slice(&(now ^ 0x9e37_79b9_7f4a_7c15).to_le_bytes());
        }
        let boot_k0 = u64::from_le_bytes(seed[..8].try_into().unwrap());
        let boot_k1 = u64::from_le_bytes(seed[8..].try_into().unwrap());
        let boot_epoch = aurora_engine::clock::coarse_sec().saturating_sub(1);

        let storage = (positive_ttl > 0 || negative_ttl > 0).then(CacheStorage::allocate_zeroed);

        Self {
            boot_k0,
            boot_k1,
            boot_epoch,
            positive_ttl,
            negative_ttl,
            storage,
            write_lock: Mutex::new(()),
            overflow: Mutex::new(FxHashMap::default()),
        }
    }

    #[inline(always)]
    pub fn is_enabled(&self) -> bool {
        self.storage.is_some()
    }

    #[inline(always)]
    pub fn token_to_u128(&self, token: &str) -> u128 {
        siphash24_128(self.boot_k0, self.boot_k1, token.as_bytes())
    }

    #[inline(always)]
    fn rel_sec(&self, now_sec: u64) -> u32 {
        now_sec.saturating_sub(self.boot_epoch).max(1) as u32
    }

    #[inline]
    pub fn lookup_and_apply<F>(&self, fp: u128, now_sec: u64, mut apply: F) -> LookupStatus
    where
        F: FnMut(u8, &[u8]),
    {
        let Some(storage) = self.storage.as_deref() else {
            return LookupStatus::Miss;
        };
        let fp_lo = fp as u64;
        let fp_hi = (fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & SET_MASK;
        let now_rel = self.rel_sec(now_sec);

        let meta = &storage.metas[set_idx];
        let seq1 = meta.seq.load(Ordering::Acquire);
        if (seq1 & 1) != 0 {
            return self.lookup_retry(fp, now_rel, apply);
        }

        let mask = u32::from(meta.tags[0].load(Ordering::Relaxed) == fp_lo)
            | (u32::from(meta.tags[1].load(Ordering::Relaxed) == fp_lo) << 1)
            | (u32::from(meta.tags[2].load(Ordering::Relaxed) == fp_lo) << 2)
            | (u32::from(meta.tags[3].load(Ordering::Relaxed) == fp_lo) << 3);
        if mask == 0 {
            return LookupStatus::Miss;
        }
        let matched_way = (mask.trailing_zeros() as usize) & (WAYS - 1);

        let exp_rel = meta.expires[matched_way].load(Ordering::Relaxed);
        if exp_rel <= now_rel {
            return LookupStatus::Miss;
        }

        let payload = &storage.payloads[(set_idx << 2) | matched_way];
        let stored_hi = payload.words[0].load(Ordering::Relaxed);
        let packed = payload.words[1].load(Ordering::Relaxed);
        if stored_hi != fp_hi {
            return LookupStatus::Miss;
        }

        let stale_rel = packed as u32;
        let claims_len = (packed >> 32) as u16;
        let verdict = (packed >> 48) as u8;

        let mut claim_words = MaybeUninit::<[u64; 30]>::uninit();
        let word_cnt = if claims_len > 0 && (claims_len as usize) <= MAX_INLINE_CLAIMS_BYTES {
            let n = (claims_len as usize + 7) >> 3;
            let dst = claim_words.as_mut_ptr().cast::<u64>();
            let mut w = 0usize;
            while w < n {
                // SAFETY: `w < n <= 30`, so `dst.add(w)` is within `claim_words`.
                unsafe {
                    dst.add(w)
                        .write(payload.words[2 + w].load(Ordering::Relaxed));
                }
                w += 1;
            }
            n
        } else {
            0
        };

        fence(Ordering::Acquire);
        if meta.seq.load(Ordering::Relaxed) != seq1 {
            return self.lookup_retry(fp, now_rel, apply);
        }

        match verdict {
            VERDICT_ALLOW => {
                let written_mask = if claims_len == 0 {
                    0u64
                } else if claims_len == OVERFLOW_CLAIMS_LEN {
                    self.apply_overflow(fp, &mut apply)
                } else {
                    // SAFETY: First `word_cnt` words (`>= claims_len` bytes) were initialized above.
                    unsafe {
                        decode_inline_claims_ptr(
                            claim_words.as_ptr().cast::<u64>(),
                            word_cnt,
                            claims_len as usize,
                            &mut apply,
                        )
                    }
                };
                if now_rel >= stale_rel {
                    LookupStatus::Stale {
                        written_mask,
                        way: matched_way as u8,
                    }
                } else {
                    LookupStatus::Hit { written_mask }
                }
            }
            VERDICT_FORBIDDEN => LookupStatus::Forbidden,
            VERDICT_UNAUTHORIZED => LookupStatus::Unauthorized,
            _ => LookupStatus::Miss,
        }
    }

    #[cold]
    #[inline(never)]
    fn lookup_retry<F>(&self, fp: u128, now_rel: u32, mut apply: F) -> LookupStatus
    where
        F: FnMut(u8, &[u8]),
    {
        let Some(storage) = self.storage.as_deref() else {
            return LookupStatus::Miss;
        };
        let fp_lo = fp as u64;
        let fp_hi = (fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & SET_MASK;
        let meta = &storage.metas[set_idx];

        for _ in 0..4 {
            let seq1 = meta.seq.load(Ordering::Acquire);
            if (seq1 & 1) != 0 {
                std::hint::spin_loop();
                continue;
            }
            let mask = u32::from(meta.tags[0].load(Ordering::Relaxed) == fp_lo)
                | (u32::from(meta.tags[1].load(Ordering::Relaxed) == fp_lo) << 1)
                | (u32::from(meta.tags[2].load(Ordering::Relaxed) == fp_lo) << 2)
                | (u32::from(meta.tags[3].load(Ordering::Relaxed) == fp_lo) << 3);
            if mask == 0 {
                return LookupStatus::Miss;
            }
            let way = (mask.trailing_zeros() as usize) & (WAYS - 1);
            let exp_rel = meta.expires[way].load(Ordering::Relaxed);
            if exp_rel <= now_rel {
                return LookupStatus::Miss;
            }
            let payload = &storage.payloads[(set_idx << 2) | way];
            let stored_hi = payload.words[0].load(Ordering::Relaxed);
            let packed = payload.words[1].load(Ordering::Relaxed);
            if stored_hi != fp_hi {
                return LookupStatus::Miss;
            }
            let stale_rel = packed as u32;
            let claims_len = (packed >> 32) as u16;
            let verdict = (packed >> 48) as u8;

            let mut claim_words = MaybeUninit::<[u64; 30]>::uninit();
            let word_cnt = if claims_len > 0 && (claims_len as usize) <= MAX_INLINE_CLAIMS_BYTES {
                let n = (claims_len as usize + 7) >> 3;
                let dst = claim_words.as_mut_ptr().cast::<u64>();
                for w in 0..n {
                    // SAFETY: `w < n <= 30`, so `dst.add(w)` is within `claim_words`.
                    unsafe {
                        dst.add(w)
                            .write(payload.words[2 + w].load(Ordering::Relaxed));
                    }
                }
                n
            } else {
                0
            };
            fence(Ordering::Acquire);
            if meta.seq.load(Ordering::Relaxed) != seq1 {
                continue;
            }
            return match verdict {
                VERDICT_ALLOW => {
                    let written_mask = if claims_len == 0 {
                        0u64
                    } else if claims_len == OVERFLOW_CLAIMS_LEN {
                        self.apply_overflow(fp, &mut apply)
                    } else {
                        // SAFETY: First `word_cnt` words (`>= claims_len` bytes) were initialized above.
                        unsafe {
                            decode_inline_claims_ptr(
                                claim_words.as_ptr().cast::<u64>(),
                                word_cnt,
                                claims_len as usize,
                                &mut apply,
                            )
                        }
                    };
                    if now_rel >= stale_rel {
                        LookupStatus::Stale {
                            written_mask,
                            way: way as u8,
                        }
                    } else {
                        LookupStatus::Hit { written_mask }
                    }
                }
                VERDICT_FORBIDDEN => LookupStatus::Forbidden,
                VERDICT_UNAUTHORIZED => LookupStatus::Unauthorized,
                _ => LookupStatus::Miss,
            };
        }
        LookupStatus::Miss
    }

    #[cold]
    #[inline(never)]
    fn apply_overflow<F>(&self, fp: u128, apply: &mut F) -> u64
    where
        F: FnMut(u8, &[u8]),
    {
        let mut mask = 0u64;
        if let Ok(guard) = self.overflow.lock()
            && let Some(pairs) = guard.get(&fp)
        {
            for (idx, val) in pairs.iter() {
                if *idx < 64 {
                    mask |= 1u64 << (*idx as u32);
                }
                apply(*idx, val);
            }
        }
        mask
    }

    #[cold]
    #[inline(never)]
    pub fn try_claim_revalidation(&self, fp: u128, way: u8) -> bool {
        let Some(storage) = self.storage.as_deref() else {
            return false;
        };
        if (way as usize) >= WAYS {
            return false;
        }
        let set_idx = (fp as usize) & SET_MASK;
        let bit = 1u32 << (way as u32);
        (storage.metas[set_idx]
            .reval_mask
            .fetch_or(bit, Ordering::AcqRel)
            & bit)
            == 0
    }

    #[cold]
    #[inline(never)]
    pub fn finish_revalidation(&self, fp: u128) {
        let Some(storage) = self.storage.as_deref() else {
            return;
        };
        let fp_lo = fp as u64;
        let set_idx = (fp_lo as usize) & SET_MASK;
        let meta = &storage.metas[set_idx];
        for i in 0..WAYS {
            if meta.tags[i].load(Ordering::Relaxed) == fp_lo {
                meta.reval_mask.fetch_and(!(1u32 << i), Ordering::Release);
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub fn store_positive(
        &self,
        fp: u128,
        now_sec: u64,
        token_exp_sec: Option<u64>,
        claims: Option<&ProjectedClaims>,
    ) {
        if self.storage.is_none() || self.positive_ttl == 0 {
            return;
        }
        let ttl = match token_exp_sec {
            Some(exp) => {
                let rem = exp.saturating_sub(now_sec);
                if rem == 0 {
                    return;
                }
                self.positive_ttl.min(rem)
            }
            None => self.positive_ttl,
        };
        self.write_entry(fp, now_sec, ttl, VERDICT_ALLOW, claims);
    }

    #[cold]
    #[inline(never)]
    pub fn store_negative(&self, fp: u128, now_sec: u64, forbidden: bool) {
        if self.storage.is_none() || self.negative_ttl == 0 {
            return;
        }
        let verdict = if forbidden {
            VERDICT_FORBIDDEN
        } else {
            VERDICT_UNAUTHORIZED
        };
        self.write_entry(fp, now_sec, self.negative_ttl, verdict, None);
    }

    fn write_entry(
        &self,
        fp: u128,
        now_sec: u64,
        ttl: u64,
        verdict: u8,
        claims: Option<&ProjectedClaims>,
    ) {
        let Some(storage) = self.storage.as_deref() else {
            return;
        };
        let fp_lo = fp as u64;
        let fp_hi = (fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & SET_MASK;
        let now_rel = self.rel_sec(now_sec);
        let exp_rel = now_rel.saturating_add(ttl.min(u32::MAX as u64) as u32);
        let stale_rel = if verdict == VERDICT_ALLOW && ttl >= 10 {
            exp_rel.saturating_sub((ttl as u32 / 10).max(1))
        } else {
            exp_rel
        };

        let mut inline_buf = [0u8; MAX_INLINE_CLAIMS_BYTES];
        let claims_len = match claims {
            None => 0u16,
            Some(pairs) if pairs.is_empty() => 0u16,
            Some(pairs) => match encode_inline_claims(pairs, &mut inline_buf) {
                Some(len) => len as u16,
                None => {
                    if let Ok(mut guard) = self.overflow.lock() {
                        if guard.len() >= OVERFLOW_MAX_ENTRIES {
                            guard.clear();
                        }
                        guard.insert(fp, Arc::clone(pairs));
                    }
                    OVERFLOW_CLAIMS_LEN
                }
            },
        };

        let Ok(_wguard) = self.write_lock.lock() else {
            return;
        };
        let meta = &storage.metas[set_idx];
        let mut way = WAYS;
        for i in 0..WAYS {
            let t = meta.tags[i].load(Ordering::Relaxed);
            if t == fp_lo
                && storage.payloads[(set_idx << 2) | i].words[0].load(Ordering::Relaxed) == fp_hi
            {
                way = i;
                break;
            }
        }
        if way == WAYS {
            for i in 0..WAYS {
                if meta.expires[i].load(Ordering::Relaxed) <= now_rel {
                    way = i;
                    break;
                }
            }
        }
        if way == WAYS {
            way = (meta.clock_hand.fetch_add(1, Ordering::Relaxed) as usize) & (WAYS - 1);
        }

        let seq = meta.seq.load(Ordering::Relaxed);
        meta.seq.store(seq.wrapping_add(1), Ordering::Release);

        let payload = &storage.payloads[(set_idx << 2) | way];
        payload.words[0].store(fp_hi, Ordering::Relaxed);
        let packed = (stale_rel as u64) | ((claims_len as u64) << 32) | ((verdict as u64) << 48);
        payload.words[1].store(packed, Ordering::Relaxed);
        if claims_len > 0 && claims_len != OVERFLOW_CLAIMS_LEN {
            let word_cnt = (claims_len as usize + 7) >> 3;
            for w in 0..word_cnt {
                let off = w * 8;
                let word = u64::from_le_bytes(inline_buf[off..off + 8].try_into().unwrap());
                payload.words[2 + w].store(word, Ordering::Relaxed);
            }
        }
        meta.tags[way].store(fp_lo, Ordering::Relaxed);
        meta.expires[way].store(exp_rel, Ordering::Relaxed);
        meta.reval_mask.fetch_and(!(1u32 << way), Ordering::Relaxed);

        meta.seq.store(seq.wrapping_add(2), Ordering::Release);
    }
}

#[inline]
fn encode_inline_claims(
    pairs: &[(u8, Box<[u8]>)],
    out: &mut [u8; MAX_INLINE_CLAIMS_BYTES],
) -> Option<usize> {
    let mut pos = 0usize;
    for (idx, val) in pairs {
        if val.len() > 255 || pos + 2 + val.len() > MAX_INLINE_CLAIMS_BYTES {
            return None;
        }
        out[pos] = *idx;
        out[pos + 1] = val.len() as u8;
        out[pos + 2..pos + 2 + val.len()].copy_from_slice(val);
        pos += 2 + val.len();
    }
    Some(pos)
}

#[inline]
unsafe fn decode_inline_claims_ptr<F>(
    words_ptr: *const u64,
    word_cnt: usize,
    len: usize,
    apply: &mut F,
) -> u64
where
    F: FnMut(u8, &[u8]),
{
    #[cfg(target_endian = "little")]
    let bytes: &[u8] = {
        let _ = word_cnt;
        // SAFETY: Little-endian `u64` words match `to_le_bytes()` layout and caller initialized `>= len` bytes.
        unsafe { std::slice::from_raw_parts(words_ptr.cast::<u8>(), len) }
    };

    #[cfg(target_endian = "big")]
    let mut tmp = [0u8; MAX_INLINE_CLAIMS_BYTES];
    #[cfg(target_endian = "big")]
    let bytes: &[u8] = {
        for w in 0..word_cnt {
            // SAFETY: Caller initialized `word_cnt` words at `words_ptr`.
            let val = unsafe { *words_ptr.add(w) };
            tmp[w * 8..w * 8 + 8].copy_from_slice(&val.to_le_bytes());
        }
        &tmp[..len]
    };

    let mut mask = 0u64;
    let mut pos = 0usize;
    while pos + 2 <= len {
        let idx = bytes[pos];
        let vlen = bytes[pos + 1] as usize;
        pos += 2;
        if pos + vlen > len {
            break;
        }
        if idx < 64 {
            mask |= 1u64 << (idx as u32);
        }
        apply(idx, &bytes[pos..pos + vlen]);
        pos += vlen;
    }
    mask
}

#[inline(always)]
fn sipround(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13);
    *v1 ^= *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16);
    *v3 ^= *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21);
    *v3 ^= *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17);
    *v1 ^= *v2;
    *v2 = v2.rotate_left(32);
}

#[inline]
pub(crate) fn siphash24_128(k0: u64, k1: u64, data: &[u8]) -> u128 {
    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1 ^ 0xee;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    let (chunks, tail) = data.as_chunks::<8>();
    for chunk in chunks {
        let m = u64::from_le_bytes(*chunk);
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }

    let mut b = (data.len() as u64) << 56;
    let rem = tail.len();
    if rem >= 4 {
        b |= u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as u64;
        if rem >= 6 {
            b |= (u16::from_le_bytes([tail[4], tail[5]]) as u64) << 32;
            if rem == 7 {
                b |= (tail[6] as u64) << 48;
            }
        } else if rem == 5 {
            b |= (tail[4] as u64) << 32;
        }
    } else if rem >= 2 {
        b |= u16::from_le_bytes([tail[0], tail[1]]) as u64;
        if rem == 3 {
            b |= (tail[2] as u64) << 16;
        }
    } else if rem == 1 {
        b |= tail[0] as u64;
    }

    v3 ^= b;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xee;
    for _ in 0..4 {
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    let h0 = v0 ^ v1 ^ v2 ^ v3;

    v1 ^= 0xdd;
    for _ in 0..4 {
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    let h1 = v0 ^ v1 ^ v2 ^ v3;

    ((h1 as u128) << 64) | (h0 as u128)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_roundtrip() {
        let cache = IntrospectionCache::new(60, 10);
        let fp = cache.token_to_u128("tok-alpha");
        let now = aurora_engine::clock::coarse_sec().max(100);
        let claims: Arc<[(u8, Box<[u8]>)]> = Arc::from([
            (0u8, b"user-42".to_vec().into_boxed_slice()),
            (1u8, b"read write".to_vec().into_boxed_slice()),
        ]);
        cache.store_positive(fp, now, Some(now + 60), Some(&claims));

        let mut got = Vec::new();
        let st = cache.lookup_and_apply(fp, now + 5, |idx, val| {
            got.push((idx, val.to_vec()));
        });
        assert_eq!(st, LookupStatus::Hit { written_mask: 0b11 });
        assert_eq!(got, vec![(0, b"user-42".to_vec()), (1, b"read write".to_vec())]);

        let st_stale = cache.lookup_and_apply(fp, now + 56, |_, _| {});
        assert!(matches!(st_stale, LookupStatus::Stale { written_mask: 0b11, .. }));

        let st_exp = cache.lookup_and_apply(fp, now + 61, |_, _| {});
        assert_eq!(st_exp, LookupStatus::Miss);
    }

    #[test]
    fn siphash128_avalanche() {
        let a = siphash24_128(1, 2, b"token-a");
        let b = siphash24_128(1, 2, b"token-b");
        assert_ne!(a, b);
        assert_ne!(a as u64, b as u64);
        assert_ne!((a >> 64) as u64, (b >> 64) as u64);
    }
}
