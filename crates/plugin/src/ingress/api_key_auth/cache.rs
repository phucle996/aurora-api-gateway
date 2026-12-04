use std::mem::MaybeUninit;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering, fence};

use aurora_engine::header::HeaderLookupKey;
use ring::rand::{SecureRandom, SystemRandom};
use rustc_hash::FxHashMap;

use super::arena::{InjectedHeaderPair, SharedInjectedHeaders};

const WAYS: usize = 4;
const MAX_INLINE_HEADERS_BYTES: usize = 232;
const OVERFLOW_HEADERS_LEN: u16 = u16::MAX;
const OVERFLOW_MAX_ENTRIES: usize = 1024;

const VERDICT_ALLOW: u8 = 1;
const VERDICT_UNAUTHORIZED: u8 = 2;

#[derive(Debug, Clone)]
pub enum ColdOutcome {
    Allow(Option<SharedInjectedHeaders>),
    Unauthorized,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupStatus {
    Hit { written_mask: u64 },
    Stale { written_mask: u64, way: u8 },
    Unauthorized,
    Miss,
}

pub(crate) struct PrehashedKey<'a> {
    pub name: &'a [u8],
    pub hash64: u64,
}

impl HeaderLookupKey for PrehashedKey<'_> {
    #[inline(always)]
    fn key_bytes(&self) -> &[u8] {
        self.name
    }

    #[inline(always)]
    fn is_pre_lowercased(&self) -> bool {
        true
    }

    #[inline(always)]
    fn prehashed(&self) -> Option<u64> {
        Some(self.hash64)
    }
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

fn alloc_zeroed_box_slice<T>(len: usize) -> Box<[T]> {
    let layout = std::alloc::Layout::array::<T>(len).expect("cache layout overflow");
    // SAFETY: `CacheSetMeta` and `WayPayload` consist solely of atomic integers and padding where all-zero is valid.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<T>();
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    let slice_ptr = std::ptr::slice_from_raw_parts_mut(ptr, len);
    // SAFETY: `slice_ptr` points to `len` zero-initialized elements allocated with `layout`.
    unsafe { Box::from_raw(slice_ptr) }
}

pub struct ApiKeyCache {
    boot_k0: u64,
    boot_k1: u64,
    boot_epoch: u64,
    positive_ttl: u64,
    negative_ttl: u64,
    set_mask: usize,
    metas: Box<[CacheSetMeta]>,
    payloads: Box<[WayPayload]>,
    write_lock: Mutex<()>,
    overflow: Mutex<FxHashMap<u128, (u64, SharedInjectedHeaders)>>,
}

impl ApiKeyCache {
    pub fn new(slots_target: usize, positive_ttl: u64, negative_ttl: u64) -> Self {
        let mut seed = [0u8; 16];
        let rng = SystemRandom::new();
        if rng.fill(&mut seed).is_err() {
            let now = aurora_engine::clock::coarse_sec();
            let pid = std::process::id() as u64;
            let addr = (&seed as *const [u8; 16]) as u64;
            let k0 = now ^ pid.rotate_left(17) ^ addr.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let k1 = addr ^ now.rotate_right(23) ^ 0xbf58_476d_1ce4_e5b9;
            seed[..8].copy_from_slice(&k0.to_le_bytes());
            seed[8..].copy_from_slice(&k1.to_le_bytes());
        }
        let boot_k0 = u64::from_le_bytes(seed[..8].try_into().unwrap());
        let boot_k1 = u64::from_le_bytes(seed[8..].try_into().unwrap());
        let boot_epoch = aurora_engine::clock::coarse_sec().saturating_sub(1);

        let sets = (slots_target / WAYS).clamp(64, 16_384).next_power_of_two();
        let metas = alloc_zeroed_box_slice::<CacheSetMeta>(sets);
        let payloads = alloc_zeroed_box_slice::<WayPayload>(sets * WAYS);

        Self {
            boot_k0,
            boot_k1,
            boot_epoch,
            positive_ttl,
            negative_ttl,
            set_mask: sets - 1,
            metas,
            payloads,
            write_lock: Mutex::new(()),
            overflow: Mutex::new(FxHashMap::default()),
        }
    }

    #[inline(always)]
    pub fn key_to_u128(&self, key: &[u8]) -> u128 {
        siphash24_128(self.boot_k0, self.boot_k1, key)
    }

    #[inline(always)]
    fn rel_sec(&self, now_sec: u64) -> u32 {
        now_sec.saturating_sub(self.boot_epoch).max(1) as u32
    }

    #[inline]
    pub fn lookup_and_apply<F>(&self, fp: u128, now_sec: u64, mut apply: F) -> LookupStatus
    where
        F: FnMut(PrehashedKey<'_>, &[u8]),
    {
        let fp_lo = fp as u64;
        let fp_hi = (fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & self.set_mask;
        let now_rel = self.rel_sec(now_sec);

        // SAFETY: `self.set_mask == self.metas.len() - 1` (power of two >= 64).
        let meta = unsafe { self.metas.get_unchecked(set_idx) };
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

        // SAFETY: `(set_idx << 2) | matched_way < self.metas.len() * 4 == self.payloads.len()`.
        let payload = unsafe { self.payloads.get_unchecked((set_idx << 2) | matched_way) };
        let stored_hi = payload.words[0].load(Ordering::Relaxed);
        let packed = payload.words[1].load(Ordering::Relaxed);
        if stored_hi != fp_hi {
            return LookupStatus::Miss;
        }

        let written_mask = payload.words[2].load(Ordering::Relaxed);
        let stale_rel = packed as u32;
        let headers_len = (packed >> 32) as u16;
        let verdict = (packed >> 48) as u8;

        let mut hdr_words = MaybeUninit::<[u64; 29]>::uninit();
        let word_cnt = if headers_len > 0 && (headers_len as usize) <= MAX_INLINE_HEADERS_BYTES {
            let n = (headers_len as usize + 7) >> 3;
            let dst = hdr_words.as_mut_ptr().cast::<u64>();
            let mut w = 0usize;
            while w < n {
                // SAFETY: `w < n <= 29`, so `dst.add(w)` is within `hdr_words` and `3 + w < 32`.
                unsafe {
                    dst.add(w)
                        .write(payload.words.get_unchecked(3 + w).load(Ordering::Relaxed));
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
                let effective_mask = if headers_len == 0 {
                    written_mask
                } else if headers_len == OVERFLOW_HEADERS_LEN {
                    self.apply_overflow(fp, &mut apply)
                } else {
                    // SAFETY: First `word_cnt` words (`>= headers_len` bytes) were initialized above.
                    unsafe {
                        decode_inline_headers_ptr(
                            hdr_words.as_ptr().cast::<u64>(),
                            word_cnt,
                            headers_len as usize,
                            &mut apply,
                        );
                    }
                    written_mask
                };
                if stale_rel > 0 && now_rel >= stale_rel {
                    LookupStatus::Stale {
                        written_mask: effective_mask,
                        way: matched_way as u8,
                    }
                } else {
                    LookupStatus::Hit {
                        written_mask: effective_mask,
                    }
                }
            }
            VERDICT_UNAUTHORIZED => LookupStatus::Unauthorized,
            _ => LookupStatus::Miss,
        }
    }

    #[cold]
    #[inline(never)]
    fn lookup_retry<F>(&self, fp: u128, now_rel: u32, mut apply: F) -> LookupStatus
    where
        F: FnMut(PrehashedKey<'_>, &[u8]),
    {
        let fp_lo = fp as u64;
        let fp_hi = (fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & self.set_mask;
        // SAFETY: `self.set_mask == self.metas.len() - 1`.
        let meta = unsafe { self.metas.get_unchecked(set_idx) };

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
            // SAFETY: `(set_idx << 2) | way < self.payloads.len()`.
            let payload = unsafe { self.payloads.get_unchecked((set_idx << 2) | way) };
            let stored_hi = payload.words[0].load(Ordering::Relaxed);
            let packed = payload.words[1].load(Ordering::Relaxed);
            if stored_hi != fp_hi {
                return LookupStatus::Miss;
            }
            let written_mask = payload.words[2].load(Ordering::Relaxed);
            let stale_rel = packed as u32;
            let headers_len = (packed >> 32) as u16;
            let verdict = (packed >> 48) as u8;

            let mut hdr_words = MaybeUninit::<[u64; 29]>::uninit();
            let word_cnt = if headers_len > 0 && (headers_len as usize) <= MAX_INLINE_HEADERS_BYTES {
                let n = (headers_len as usize + 7) >> 3;
                let dst = hdr_words.as_mut_ptr().cast::<u64>();
                for w in 0..n {
                    // SAFETY: `w < n <= 29`.
                    unsafe {
                        dst.add(w)
                            .write(payload.words.get_unchecked(3 + w).load(Ordering::Relaxed));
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
                    let effective_mask = if headers_len == 0 {
                        written_mask
                    } else if headers_len == OVERFLOW_HEADERS_LEN {
                        self.apply_overflow(fp, &mut apply)
                    } else {
                        // SAFETY: First `word_cnt` words were initialized above.
                        unsafe {
                            decode_inline_headers_ptr(
                                hdr_words.as_ptr().cast::<u64>(),
                                word_cnt,
                                headers_len as usize,
                                &mut apply,
                            );
                        }
                        written_mask
                    };
                    if stale_rel > 0 && now_rel >= stale_rel {
                        LookupStatus::Stale {
                            written_mask: effective_mask,
                            way: way as u8,
                        }
                    } else {
                        LookupStatus::Hit {
                            written_mask: effective_mask,
                        }
                    }
                }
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
        F: FnMut(PrehashedKey<'_>, &[u8]),
    {
        let guard = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
        let Some((written_mask, hdrs)) = guard.get(&fp) else {
            return 0;
        };
        for (hk, val) in hdrs.iter() {
            apply(
                PrehashedKey {
                    name: hk.as_bytes(),
                    hash64: hk.hash64,
                },
                val,
            );
        }
        *written_mask
    }

    #[inline]
    pub fn try_claim_revalidation(&self, fp: u128, way: u8) -> bool {
        let set_idx = (fp as usize) & self.set_mask;
        let bit = 1u32 << (way & 3);
        // SAFETY: `self.set_mask == self.metas.len() - 1`.
        let prev = unsafe { self.metas.get_unchecked(set_idx) }
            .reval_mask
            .fetch_or(bit, Ordering::AcqRel);
        (prev & bit) == 0
    }

    #[inline]
    pub fn finish_revalidation(&self, fp: u128, way: u8) {
        let set_idx = (fp as usize) & self.set_mask;
        let bit = 1u32 << (way & 3);
        // SAFETY: `self.set_mask == self.metas.len() - 1`.
        unsafe { self.metas.get_unchecked(set_idx) }
            .reval_mask
            .fetch_and(!bit, Ordering::Release);
    }

    pub fn insert_allow(
        &self,
        fp: u128,
        now_sec: u64,
        key_exp: Option<u64>,
        written_mask: u64,
        headers: Option<&[InjectedHeaderPair]>,
        enable_swr: bool,
    ) {
        let mut ttl = self.positive_ttl;
        if let Some(exp) = key_exp {
            if exp <= now_sec {
                return;
            }
            ttl = ttl.min(exp - now_sec);
        }
        if ttl == 0 {
            return;
        }
        let now_rel = self.rel_sec(now_sec);
        let exp_rel = now_rel.saturating_add(ttl.min(u32::MAX as u64) as u32);
        let stale_rel = if enable_swr {
            let swr_delta = ((ttl * 4) / 5).max(1);
            now_rel.saturating_add(swr_delta.min(u32::MAX as u64) as u32)
        } else {
            0
        };

        let mut inline_buf = [0u8; MAX_INLINE_HEADERS_BYTES];
        let headers_len = match headers {
            None | Some([]) => 0u16,
            Some(slice) => match encode_inline_headers(slice, &mut inline_buf) {
                Some(len) => len as u16,
                None => {
                    let shared: SharedInjectedHeaders = slice.to_vec().into();
                    let mut guard = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.len() >= OVERFLOW_MAX_ENTRIES && !guard.contains_key(&fp) {
                        guard.clear();
                    }
                    guard.insert(fp, (written_mask, shared));
                    OVERFLOW_HEADERS_LEN
                }
            },
        };

        self.write_entry_spec(EntryWrite {
            fp,
            now_rel,
            exp_rel,
            stale_rel,
            verdict: VERDICT_ALLOW,
            written_mask,
            headers_len,
            inline_buf: &inline_buf,
        });
    }

    pub fn insert_negative(&self, fp: u128, now_sec: u64) {
        if self.negative_ttl == 0 {
            return;
        }
        let now_rel = self.rel_sec(now_sec);
        let exp_rel = now_rel.saturating_add(self.negative_ttl.min(u32::MAX as u64) as u32);
        self.write_entry_spec(EntryWrite {
            fp,
            now_rel,
            exp_rel,
            stale_rel: 0,
            verdict: VERDICT_UNAUTHORIZED,
            written_mask: 0,
            headers_len: 0,
            inline_buf: &[0u8; MAX_INLINE_HEADERS_BYTES],
        });
    }
}

struct EntryWrite<'a> {
    fp: u128,
    now_rel: u32,
    exp_rel: u32,
    stale_rel: u32,
    verdict: u8,
    written_mask: u64,
    headers_len: u16,
    inline_buf: &'a [u8; MAX_INLINE_HEADERS_BYTES],
}

impl ApiKeyCache {
    fn write_entry_spec(&self, spec: EntryWrite<'_>) {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let fp_lo = spec.fp as u64;
        let fp_hi = (spec.fp >> 64) as u64;
        let set_idx = (fp_lo as usize) & self.set_mask;
        // SAFETY: `self.set_mask == self.metas.len() - 1`.
        let meta = unsafe { self.metas.get_unchecked(set_idx) };

        let mut target_way = None;
        for w in 0..WAYS {
            if meta.tags[w].load(Ordering::Relaxed) == fp_lo {
                target_way = Some(w);
                break;
            }
        }
        let way = match target_way {
            Some(w) => w,
            None => {
                let mut empty_or_exp = None;
                for w in 0..WAYS {
                    let exp = meta.expires[w].load(Ordering::Relaxed);
                    if exp == 0 || exp <= spec.now_rel {
                        empty_or_exp = Some(w);
                        break;
                    }
                }
                match empty_or_exp {
                    Some(w) => w,
                    None => {
                        let hand = (meta.clock_hand.load(Ordering::Relaxed) as usize) & (WAYS - 1);
                        meta.clock_hand
                            .store(((hand + 1) & (WAYS - 1)) as u8, Ordering::Relaxed);
                        hand
                    }
                }
            }
        };

        let prev_seq = meta.seq.load(Ordering::Relaxed);
        meta.seq.store(prev_seq.wrapping_add(1), Ordering::Release);
        fence(Ordering::Release);

        meta.tags[way].store(fp_lo, Ordering::Relaxed);
        meta.expires[way].store(spec.exp_rel, Ordering::Relaxed);

        // SAFETY: `(set_idx << 2) | way < self.payloads.len()`.
        let payload = unsafe { self.payloads.get_unchecked((set_idx << 2) | way) };
        let packed = (spec.stale_rel as u64)
            | ((spec.headers_len as u64) << 32)
            | ((spec.verdict as u64) << 48);
        payload.words[0].store(fp_hi, Ordering::Relaxed);
        payload.words[1].store(packed, Ordering::Relaxed);
        payload.words[2].store(spec.written_mask, Ordering::Relaxed);

        if spec.headers_len > 0 && (spec.headers_len as usize) <= MAX_INLINE_HEADERS_BYTES {
            let word_cnt = (spec.headers_len as usize + 7) >> 3;
            for w in 0..word_cnt {
                let off = w * 8;
                let mut tmp = [0u8; 8];
                let copy_len = (spec.headers_len as usize).saturating_sub(off).min(8);
                tmp[..copy_len].copy_from_slice(&spec.inline_buf[off..off + copy_len]);
                payload.words[3 + w].store(u64::from_le_bytes(tmp), Ordering::Relaxed);
            }
        }

        meta.reval_mask
            .fetch_and(!(1u32 << (way & 3)), Ordering::Relaxed);
        meta.seq.store(prev_seq.wrapping_add(2), Ordering::Release);
    }
}

fn encode_inline_headers(
    headers: &[InjectedHeaderPair],
    out: &mut [u8; MAX_INLINE_HEADERS_BYTES],
) -> Option<usize> {
    let mut pos = 0usize;
    for (hk, val) in headers {
        let name = hk.as_bytes();
        if name.is_empty() || name.len() > u8::MAX as usize || val.len() > u16::MAX as usize {
            return None;
        }
        let need = 11 + name.len() + val.len();
        if pos + need > out.len() {
            return None;
        }
        out[pos] = name.len() as u8;
        let vl = (val.len() as u16).to_le_bytes();
        out[pos + 1] = vl[0];
        out[pos + 2] = vl[1];
        out[pos + 3..pos + 11].copy_from_slice(&hk.hash64.to_le_bytes());
        out[pos + 11..pos + 11 + name.len()].copy_from_slice(name);
        out[pos + 11 + name.len()..pos + need].copy_from_slice(val);
        pos += need;
    }
    Some(pos)
}

#[inline]
unsafe fn decode_inline_headers_ptr<F>(
    words_ptr: *const u64,
    word_cnt: usize,
    total_len: usize,
    apply: &mut F,
) where
    F: FnMut(PrehashedKey<'_>, &[u8]),
{
    let byte_cap = word_cnt * 8;
    let len = total_len.min(byte_cap);
    // SAFETY: Caller initialized at least `word_cnt` `u64` words (`>= len` bytes).
    let buf = unsafe { std::slice::from_raw_parts(words_ptr.cast::<u8>(), len) };
    let mut pos = 0usize;
    while pos + 11 <= len {
        // SAFETY: `pos + 11 <= len == buf.len()`.
        let (nlen, vlen, hash64) = unsafe {
            let p = buf.as_ptr().add(pos);
            let nlen = *p as usize;
            let vlen = u16::from_le_bytes([*p.add(1), *p.add(2)]) as usize;
            let hash64 = std::ptr::read_unaligned(p.add(3).cast::<u64>()).to_le();
            (nlen, vlen, hash64)
        };
        let name_start = pos + 11;
        let val_start = name_start + nlen;
        let end = val_start + vlen;
        if end > len {
            break;
        }
        // SAFETY: `name_start <= val_start <= end <= len == buf.len()`.
        let (name, val) = unsafe {
            (
                buf.get_unchecked(name_start..val_start),
                buf.get_unchecked(val_start..end),
            )
        };
        apply(PrehashedKey { name, hash64 }, val);
        pos = end;
    }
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
    let mut v1 = (0x646f_7261_6e64_6f6du64 ^ k1) ^ 0xee;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    let (chunks, rem) = data.as_chunks::<8>();
    for chunk in chunks {
        let m = u64::from_le_bytes(*chunk);
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }

    let mut b = ((data.len() as u64) & 0xff) << 56;
    let rlen = rem.len();
    if rlen >= 4 {
        b |= u32::from_le_bytes([rem[0], rem[1], rem[2], rem[3]]) as u64;
        if rlen >= 6 {
            b |= (u16::from_le_bytes([rem[4], rem[5]]) as u64) << 32;
            if rlen == 7 {
                b |= (rem[6] as u64) << 48;
            }
        } else if rlen == 5 {
            b |= (rem[4] as u64) << 32;
        }
    } else if rlen >= 2 {
        b |= u16::from_le_bytes([rem[0], rem[1]]) as u64;
        if rlen == 3 {
            b |= (rem[2] as u64) << 16;
        }
    } else if rlen == 1 {
        b |= rem[0] as u64;
    }

    v3 ^= b;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xee;
    for _ in 0..4 {
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    let lo = v0 ^ v1 ^ v2 ^ v3;

    v1 ^= 0xdd;
    for _ in 0..4 {
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    let hi = v0 ^ v1 ^ v2 ^ v3;

    (lo as u128) | ((hi as u128) << 64)
}
