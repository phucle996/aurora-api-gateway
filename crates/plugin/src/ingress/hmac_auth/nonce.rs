use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, Ordering};

use ring::rand::{SecureRandom, SystemRandom};

const SETS: usize = 1024;
const WAYS: usize = 4;
const SET_MASK: usize = SETS - 1;

#[repr(C)]
struct NonceSetData {
    tags_lo: [u64; WAYS],
    expires: [u64; WAYS],
    tags_hi: [u64; WAYS],
    hand: u8,
}

#[repr(C, align(64))]
struct NonceSet {
    data: UnsafeCell<NonceSetData>,
    lock: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<NonceSet>() == 128);
const _: () = assert!(std::mem::align_of::<NonceSet>() == 64);

// SAFETY: Every read/write to `NonceSet::data` is serialized by `NonceSet::lock` with Acquire/Release ordering.
unsafe impl Send for NonceSet {}
// SAFETY: Every read/write to `NonceSet::data` is serialized by `NonceSet::lock` with Acquire/Release ordering.
unsafe impl Sync for NonceSet {}

struct SetGuard<'a>(&'a AtomicU32);

impl Drop for SetGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.store(0, Ordering::Release);
    }
}

impl NonceSet {
    #[inline(always)]
    fn acquire(&self) -> SetGuard<'_> {
        while self
            .lock
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        SetGuard(&self.lock)
    }
}

fn alloc_zeroed_sets() -> Box<[NonceSet]> {
    let layout = std::alloc::Layout::array::<NonceSet>(SETS).expect("nonce set layout overflow");
    // SAFETY: `NonceSet` consists solely of integers, `AtomicU32`, and padding where all-zero is valid.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<NonceSet>();
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    let slice_ptr = std::ptr::slice_from_raw_parts_mut(ptr, SETS);
    // SAFETY: `slice_ptr` points to `SETS` zero-initialized elements allocated with `layout`.
    unsafe { Box::from_raw(slice_ptr) }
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

struct SipHasher24 {
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    buf: u64,
    buf_len: usize,
    total_len: usize,
}

impl SipHasher24 {
    #[inline(always)]
    fn new(k0: u64, k1: u64) -> Self {
        Self {
            v0: 0x736f_6d65_7073_6575u64 ^ k0,
            v1: 0x646f_7261_6e64_6f6du64 ^ k1 ^ 0xee,
            v2: 0x6c79_6765_6e65_7261u64 ^ k0,
            v3: 0x7465_6462_7974_6573u64 ^ k1,
            buf: 0,
            buf_len: 0,
            total_len: 0,
        }
    }

    #[inline(always)]
    fn compress(&mut self, m: u64) {
        self.v3 ^= m;
        sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        self.v0 ^= m;
    }

    #[inline(always)]
    fn write(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len());
        if self.buf_len > 0 {
            let need = 8 - self.buf_len;
            let take = data.len().min(need);
            for &b in &data[..take] {
                self.buf |= (b as u64) << (self.buf_len * 8);
                self.buf_len += 1;
            }
            data = &data[take..];
            if self.buf_len == 8 {
                let m = self.buf;
                self.buf = 0;
                self.buf_len = 0;
                self.compress(m);
            }
        }
        let (chunks, tail) = data.as_chunks::<8>();
        for chunk in chunks {
            self.compress(u64::from_le_bytes(*chunk));
        }
        for &b in tail {
            self.buf |= (b as u64) << (self.buf_len * 8);
            self.buf_len += 1;
        }
    }

    #[inline(always)]
    fn write_byte(&mut self, b: u8) {
        self.total_len = self.total_len.wrapping_add(1);
        self.buf |= (b as u64) << (self.buf_len * 8);
        self.buf_len += 1;
        if self.buf_len == 8 {
            let m = self.buf;
            self.buf = 0;
            self.buf_len = 0;
            self.compress(m);
        }
    }

    #[inline(always)]
    fn finish128(mut self) -> u128 {
        let b = self.buf | ((self.total_len as u64) << 56);
        self.compress(b);

        self.v2 ^= 0xee;
        for _ in 0..4 {
            sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        }
        let h0 = self.v0 ^ self.v1 ^ self.v2 ^ self.v3;

        self.v1 ^= 0xdd;
        for _ in 0..4 {
            sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        }
        let h1 = self.v0 ^ self.v1 ^ self.v2 ^ self.v3;

        ((h1 as u128) << 64) | (h0 as u128)
    }
}

pub struct NonceCache {
    k0: u64,
    k1: u64,
    sets: Box<[NonceSet]>,
}

impl Default for NonceCache {
    fn default() -> Self {
        Self::new()
    }
}

impl NonceCache {
    pub fn new() -> Self {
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
        let k0 = u64::from_le_bytes(seed[..8].try_into().unwrap());
        let k1 = u64::from_le_bytes(seed[8..].try_into().unwrap());

        Self {
            k0,
            k1,
            sets: alloc_zeroed_sets(),
        }
    }

    #[inline(always)]
    pub fn fingerprint(&self, access_key_id: &[u8], nonce: &[u8]) -> u128 {
        let mut h = SipHasher24::new(self.k0, self.k1);
        h.write(access_key_id);
        h.write_byte(0x00);
        h.write(nonce);
        h.finish128()
    }

    #[inline]
    pub fn check_and_record_fp(&self, fp: u128, expiry_epoch_secs: u64, now: u64) -> bool {
        let set_idx = (fp as usize) & SET_MASK;
        let lo = fp as u64;
        let hi = (fp >> 64) as u64;
        let stored_exp = expiry_epoch_secs.max(1);

        // SAFETY: `self.sets.len() == SETS == SET_MASK + 1`, so `set_idx < self.sets.len()`.
        let set = unsafe { self.sets.get_unchecked(set_idx) };
        let _guard = set.acquire();
        // SAFETY: `_guard` holds exclusive access to `set.data`.
        let data = unsafe { &mut *set.data.get() };

        let mut free_way = WAYS;
        for w in 0..WAYS {
            let exp = data.expires[w];
            if exp != 0 && exp >= now {
                if data.tags_lo[w] == lo && data.tags_hi[w] == hi {
                    return false;
                }
            } else if free_way == WAYS {
                free_way = w;
            }
        }

        let target = if free_way < WAYS {
            free_way
        } else {
            let victim = (data.hand as usize) & (WAYS - 1);
            data.hand = data.hand.wrapping_add(1);
            victim
        };

        data.tags_lo[target] = lo;
        data.tags_hi[target] = hi;
        data.expires[target] = stored_exp;
        true
    }

    #[inline]
    pub fn check_and_record(
        &self,
        access_key_id: &[u8],
        nonce: &[u8],
        expiry_epoch_secs: u64,
        now: u64,
    ) -> bool {
        let fp = self.fingerprint(access_key_id, nonce);
        self.check_and_record_fp(fp, expiry_epoch_secs, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_and_boundary() {
        let cache = NonceCache::new();
        let now = 1000;
        let exp = now + 60;

        assert!(cache.check_and_record(b"key_a", b"nonce-1", exp, now));
        assert!(!cache.check_and_record(b"key_a", b"nonce-1", exp, now + 5));
        assert!(!cache.check_and_record(b"key_a", b"nonce-1", exp, exp));
        assert!(cache.check_and_record(b"key_b", b"nonce-1", exp, now + 5));
        assert!(cache.check_and_record(b"key_a", b"nonce-1", exp + 60, exp + 1));
    }

    #[test]
    fn siphash_streaming() {
        let mut h_split = SipHasher24::new(0x0102_0304_0506_0708, 0x1112_1314_1516_1718);
        h_split.write(b"tenant_key_01");
        h_split.write_byte(0x00);
        h_split.write(b"nonce-value-987654321");

        let mut h_flat = SipHasher24::new(0x0102_0304_0506_0708, 0x1112_1314_1516_1718);
        h_flat.write(b"tenant_key_01\0nonce-value-987654321");

        assert_eq!(h_split.finish128(), h_flat.finish128());
    }
}
