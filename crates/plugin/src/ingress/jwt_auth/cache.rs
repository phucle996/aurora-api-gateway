use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex};

use ring::rand::{SecureRandom, SystemRandom};
use rustc_hash::FxHashMap;

use super::store::JwksKeyTable;

pub const MAX_JWT_TOKEN_BYTES: usize = 16 * 1024;
const SETS: usize = 1024;
const WAYS: usize = 4;
const TOTAL_SLOTS: usize = SETS * WAYS;
const SET_MASK: usize = SETS - 1;
const MAX_INLINE_CLAIMS_BYTES: usize = 240;
const OVERFLOW_CLAIMS_LEN: u16 = 0x1FF;
const OVERFLOW_MAX_ENTRIES: usize = 1024;

const VERDICT_ALLOW: u8 = 1;
const VERDICT_FORBIDDEN: u8 = 2;
const VERDICT_UNAUTHORIZED: u8 = 3;

pub type ProjectedClaims = Arc<[(u8, Box<[u8]>)]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheHitKind {
    Positive { written_mask: u64 },
    Forbidden,
    Unauthorized,
    Miss,
}

#[inline]
pub fn is_plausible_jwt_shape(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.len() < 5 || bytes.len() > MAX_JWT_TOKEN_BYTES {
        return false;
    }
    let Some(first_dot) = bytes.iter().position(|&b| b == b'.') else {
        return false;
    };
    if first_dot == 0 {
        return false;
    }
    let rest = &bytes[first_dot + 1..];
    let Some(second_rel) = rest.iter().position(|&b| b == b'.') else {
        return false;
    };
    if second_rel == 0 {
        return false;
    }
    let sig = &rest[second_rel + 1..];
    !sig.is_empty() && !sig.contains(&b'.')
}

#[inline(always)]
const fn pack_way_meta(verdict: u8, claims_len: u16) -> u16 {
    ((verdict as u16) & 0x3) | ((claims_len & 0x1FF) << 2)
}

#[inline(always)]
const fn abs_sec_u32(sec: u64) -> u32 {
    let clamped = if sec == 0 {
        1
    } else if sec > u32::MAX as u64 {
        u32::MAX as u64
    } else {
        sec
    };
    clamped as u32
}

#[repr(C, align(64))]
struct CacheSetMeta {
    tags: [AtomicU64; WAYS],
    expires: [AtomicU32; WAYS],
    meta_packed: [AtomicU16; WAYS],
    seq: AtomicU32,
    clock_hand: AtomicU8,
    _pad: [u8; 3],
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

pub struct JwtCache {
    boot_salt: [u8; 32],
    boot_k0: u64,
    boot_k1: u64,
    positive_ttl: u64,
    negative_ttl: u64,
    storage: Option<Box<CacheStorage>>,
    write_lock: Mutex<()>,
    overflow: Mutex<FxHashMap<u128, ProjectedClaims>>,
}

impl JwtCache {
    pub fn new(positive_ttl: u64, negative_ttl: u64) -> Self {
        let mut boot_salt = [0u8; 32];
        let rng = SystemRandom::new();
        if rng.fill(&mut boot_salt).is_err() {
            let now = aurora_engine::clock::coarse_sec();
            for (i, chunk) in boot_salt.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let v = now ^ (0x9e37_79b9_7f4a_7c15u64.wrapping_mul((i as u64) + 1));
                *chunk = v.to_le_bytes();
            }
        }
        let boot_k0 = u64::from_le_bytes(boot_salt[..8].try_into().unwrap());
        let boot_k1 = u64::from_le_bytes(boot_salt[8..16].try_into().unwrap());

        let storage = (positive_ttl > 0 || negative_ttl > 0).then(CacheStorage::allocate_zeroed);

        Self {
            boot_salt,
            boot_k0,
            boot_k1,
            positive_ttl,
            negative_ttl,
            storage,
            write_lock: Mutex::new(()),
            overflow: Mutex::new(FxHashMap::default()),
        }
    }

    #[inline(always)]
    pub const fn boot_salt(&self) -> &[u8; 32] {
        &self.boot_salt
    }

    #[inline(always)]
    pub const fn is_enabled(&self) -> bool {
        self.storage.is_some()
    }

    #[inline(always)]
    pub fn token_to_u128(&self, token: &str) -> u128 {
        siphash24_128(self.boot_k0, self.boot_k1, token.as_bytes())
    }

    #[inline]
    pub fn lookup_and_apply<F>(
        &self,
        fp: u128,
        now_sec: u64,
        table: &JwksKeyTable,
        mut apply: F,
    ) -> CacheHitKind
    where
        F: FnMut(u8, &[u8]),
    {
        let Some(storage) = self.storage.as_deref() else {
            return CacheHitKind::Miss;
        };
        let fp_lo = fp as u64;
        let fp_hi = (fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & SET_MASK;
        let now_u32 = abs_sec_u32(now_sec);

        let meta = &storage.metas[set_idx];
        let seq1 = meta.seq.load(Ordering::Acquire);
        if (seq1 & 1) != 0 {
            return self.lookup_retry(fp, now_u32, table, apply);
        }

        let mask = u32::from(meta.tags[0].load(Ordering::Relaxed) == fp_lo)
            | (u32::from(meta.tags[1].load(Ordering::Relaxed) == fp_lo) << 1)
            | (u32::from(meta.tags[2].load(Ordering::Relaxed) == fp_lo) << 2)
            | (u32::from(meta.tags[3].load(Ordering::Relaxed) == fp_lo) << 3);
        if mask == 0 {
            return CacheHitKind::Miss;
        }
        let way = (mask.trailing_zeros() as usize) & (WAYS - 1);

        let exp_u32 = meta.expires[way].load(Ordering::Relaxed);
        if exp_u32 <= now_u32 {
            return CacheHitKind::Miss;
        }

        let way_meta = meta.meta_packed[way].load(Ordering::Relaxed);
        let verdict = (way_meta & 0x3) as u8;
        let claims_len = (way_meta >> 2) & 0x1FF;

        let payload = &storage.payloads[(set_idx << 2) | way];
        let stored_hi = payload.words[0].load(Ordering::Relaxed);
        let stored_tag = payload.words[1].load(Ordering::Relaxed);
        if stored_hi != fp_hi {
            return CacheHitKind::Miss;
        }

        let tag_ok = if verdict == VERDICT_ALLOW {
            table.has_key_tag(stored_tag)
        } else {
            table.is_table_version(stored_tag)
        };
        if !tag_ok {
            return CacheHitKind::Miss;
        }

        let mut claim_words = MaybeUninit::<[u64; 30]>::uninit();
        let word_cnt = if verdict == VERDICT_ALLOW
            && claims_len > 0
            && (claims_len as usize) <= MAX_INLINE_CLAIMS_BYTES
        {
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
            return self.lookup_retry(fp, now_u32, table, apply);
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
                CacheHitKind::Positive { written_mask }
            }
            VERDICT_FORBIDDEN => CacheHitKind::Forbidden,
            VERDICT_UNAUTHORIZED => CacheHitKind::Unauthorized,
            _ => CacheHitKind::Miss,
        }
    }

    #[cold]
    #[inline(never)]
    fn lookup_retry<F>(
        &self,
        fp: u128,
        now_u32: u32,
        table: &JwksKeyTable,
        mut apply: F,
    ) -> CacheHitKind
    where
        F: FnMut(u8, &[u8]),
    {
        let Some(storage) = self.storage.as_deref() else {
            return CacheHitKind::Miss;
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
                return CacheHitKind::Miss;
            }
            let way = (mask.trailing_zeros() as usize) & (WAYS - 1);
            let exp_u32 = meta.expires[way].load(Ordering::Relaxed);
            if exp_u32 <= now_u32 {
                return CacheHitKind::Miss;
            }
            let way_meta = meta.meta_packed[way].load(Ordering::Relaxed);
            let verdict = (way_meta & 0x3) as u8;
            let claims_len = (way_meta >> 2) & 0x1FF;

            let payload = &storage.payloads[(set_idx << 2) | way];
            let stored_hi = payload.words[0].load(Ordering::Relaxed);
            let stored_tag = payload.words[1].load(Ordering::Relaxed);
            if stored_hi != fp_hi {
                return CacheHitKind::Miss;
            }

            let tag_ok = if verdict == VERDICT_ALLOW {
                table.has_key_tag(stored_tag)
            } else {
                table.is_table_version(stored_tag)
            };
            if !tag_ok {
                return CacheHitKind::Miss;
            }

            let mut claim_words = MaybeUninit::<[u64; 30]>::uninit();
            let word_cnt = if verdict == VERDICT_ALLOW
                && claims_len > 0
                && (claims_len as usize) <= MAX_INLINE_CLAIMS_BYTES
            {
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
                    CacheHitKind::Positive { written_mask }
                }
                VERDICT_FORBIDDEN => CacheHitKind::Forbidden,
                VERDICT_UNAUTHORIZED => CacheHitKind::Unauthorized,
                _ => CacheHitKind::Miss,
            };
        }
        CacheHitKind::Miss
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
    pub fn store_positive(
        &self,
        fp: u128,
        now_sec: u64,
        exp_epoch_secs: u64,
        key_tag: u64,
        claims: Option<&ProjectedClaims>,
    ) {
        if self.storage.is_none() || self.positive_ttl == 0 {
            return;
        }
        let ttl = if exp_epoch_secs == u64::MAX {
            self.positive_ttl
        } else {
            let rem = exp_epoch_secs.saturating_sub(now_sec);
            if rem == 0 {
                return;
            }
            self.positive_ttl.min(rem)
        };
        self.write_entry(fp, now_sec, ttl, VERDICT_ALLOW, key_tag, claims);
    }

    #[cold]
    #[inline(never)]
    pub fn store_negative(
        &self,
        fp: u128,
        now_sec: u64,
        forbidden: bool,
        table_version_tag: u64,
    ) {
        if self.storage.is_none() || self.negative_ttl == 0 {
            return;
        }
        let verdict = if forbidden {
            VERDICT_FORBIDDEN
        } else {
            VERDICT_UNAUTHORIZED
        };
        self.write_entry(fp, now_sec, self.negative_ttl, verdict, table_version_tag, None);
    }

    fn write_entry(
        &self,
        fp: u128,
        now_sec: u64,
        ttl: u64,
        verdict: u8,
        tag_u64: u64,
        claims: Option<&ProjectedClaims>,
    ) {
        let Some(storage) = self.storage.as_deref() else {
            return;
        };
        let fp_lo = fp as u64;
        let fp_hi = (fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & SET_MASK;
        let now_u32 = abs_sec_u32(now_sec);
        let exp_u32 = now_u32.saturating_add(ttl.min(u32::MAX as u64) as u32);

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
            if meta.tags[i].load(Ordering::Relaxed) == fp_lo
                && storage.payloads[(set_idx << 2) | i].words[0].load(Ordering::Relaxed) == fp_hi
            {
                way = i;
                break;
            }
        }
        if way == WAYS {
            for i in 0..WAYS {
                if meta.expires[i].load(Ordering::Relaxed) <= now_u32 {
                    way = i;
                    break;
                }
            }
        }
        if way == WAYS {
            let hand = meta.clock_hand.load(Ordering::Relaxed);
            meta.clock_hand
                .store(hand.wrapping_add(1), Ordering::Relaxed);
            way = (hand as usize) & (WAYS - 1);
        }

        let seq = meta.seq.load(Ordering::Relaxed);
        meta.seq.store(seq.wrapping_add(1), Ordering::Release);

        let payload = &storage.payloads[(set_idx << 2) | way];
        payload.words[0].store(fp_hi, Ordering::Relaxed);
        payload.words[1].store(tag_u64, Ordering::Relaxed);
        if verdict == VERDICT_ALLOW && claims_len > 0 && claims_len != OVERFLOW_CLAIMS_LEN {
            let word_cnt = (claims_len as usize + 7) >> 3;
            for w in 0..word_cnt {
                let off = w * 8;
                let word = u64::from_le_bytes(inline_buf[off..off + 8].try_into().unwrap());
                payload.words[2 + w].store(word, Ordering::Relaxed);
            }
        }
        meta.tags[way].store(fp_lo, Ordering::Relaxed);
        meta.expires[way].store(exp_u32, Ordering::Relaxed);
        meta.meta_packed[way].store(pack_way_meta(verdict, claims_len), Ordering::Relaxed);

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
        if val.len() > u16::MAX as usize || pos + 3 + val.len() > MAX_INLINE_CLAIMS_BYTES {
            return None;
        }
        let vlen = (val.len() as u16).to_le_bytes();
        out[pos] = *idx;
        out[pos + 1] = vlen[0];
        out[pos + 2] = vlen[1];
        out[pos + 3..pos + 3 + val.len()].copy_from_slice(val);
        pos += 3 + val.len();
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
    while pos + 3 <= len {
        let idx = bytes[pos];
        let vlen = u16::from_le_bytes([bytes[pos + 1], bytes[pos + 2]]) as usize;
        pos += 3;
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
fn siphash24_128(k0: u64, k1: u64, data: &[u8]) -> u128 {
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
    use crate::ingress::jwt_auth::crypto::{JwtAlgorithm, VerifierKey};

    #[test]
    fn cache_roundtrip_and_rotation_invalidation() {
        let cache = JwtCache::new(60, 10);
        let key1 = VerifierKey::new(JwtAlgorithm::HS256, Some("sec-1"), None).unwrap();
        let key2 = VerifierKey::new(JwtAlgorithm::HS256, Some("sec-2"), None).unwrap();
        let t1 = JwksKeyTable::with_static_key(key1, JwtAlgorithm::HS256, cache.boot_salt());
        let t2 = JwksKeyTable::with_static_key(key2, JwtAlgorithm::HS256, cache.boot_salt());

        let fp = cache.token_to_u128("aaa.bbb.ccc");
        let now = 1_700_000_000u64;
        let claims: ProjectedClaims = Arc::from([
            (0u8, b"u42".to_vec().into_boxed_slice()),
            (2u8, b"admin".to_vec().into_boxed_slice()),
        ]);
        cache.store_positive(fp, now, now + 30, t1.key_tags.0[0], Some(&claims));

        let mut got = Vec::new();
        assert_eq!(
            cache.lookup_and_apply(fp, now + 5, &t1, |i, v| got.push((i, v.to_vec()))),
            CacheHitKind::Positive {
                written_mask: 0b101
            }
        );
        assert_eq!(got, vec![(0, b"u42".to_vec()), (2, b"admin".to_vec())]);

        assert_eq!(
            cache.lookup_and_apply(fp, now + 5, &t2, |_, _| {}),
            CacheHitKind::Miss
        );
        assert_eq!(
            cache.lookup_and_apply(fp, now + 30, &t1, |_, _| {}),
            CacheHitKind::Miss
        );

        let neg_fp = cache.token_to_u128("bad.tok.sig");
        cache.store_negative(neg_fp, now, false, t1.dir.table_version_tag);
        assert_eq!(
            cache.lookup_and_apply(neg_fp, now + 1, &t1, |_, _| {}),
            CacheHitKind::Unauthorized
        );
        assert_eq!(
            cache.lookup_and_apply(neg_fp, now + 1, &t2, |_, _| {}),
            CacheHitKind::Miss
        );
    }

    #[test]
    fn cache_overflow_claims() {
        let cache = JwtCache::new(60, 10);
        let key = VerifierKey::new(JwtAlgorithm::HS256, Some("sec"), None).unwrap();
        let table = JwksKeyTable::with_static_key(key, JwtAlgorithm::HS256, cache.boot_salt());
        let big = vec![b'x'; 300].into_boxed_slice();
        let claims: ProjectedClaims = Arc::from([(1u8, big.clone())]);
        let fp = cache.token_to_u128("h.p.s");
        cache.store_positive(fp, 1000, 1060, table.key_tags.0[0], Some(&claims));

        let mut got = Vec::new();
        assert_eq!(
            cache.lookup_and_apply(fp, 1010, &table, |i, v| got.push((i, v.to_vec()))),
            CacheHitKind::Positive { written_mask: 0b10 }
        );
        assert_eq!(got, vec![(1, big.to_vec())]);
    }
}
