//! Contiguous `k * 4096`-Byte Page-Aligned Store & Multi-Target Integer Key Engine (`api_key_auth::arena`).
//!
//! ```text
//!                     DUAL-TIER INTEGER KEY VERIFICATION ENGINE
//!
//!   Inbound Secret Bytes (`1..=4096` B raw credential)
//!        │
//!        ├─► [Hot Cache Hash] Inline Multi-Target Keyed SIMD PRF (`hash_key_salted`)
//!        │     ├── x86_64 + avx2 : 256-bit `_mm256_mul_epu32` + `_mm256_permute4x64_epi64`
//!        │     ├── x86_64 + sse2 : dual 128-bit `_mm_mul_epu32` cross-lane mix
//!        │     ├── aarch64 NEON  : dual 128-bit `vmull_u32` + `vaddq_u64` cross-lane mix
//!        │     └── portable SWAR : 4x 64-bit u128 golden-ratio folded lanes
//!        │           └──► `(fp: u128, tag7: 1..=127)` (0 heap alloc, 0 indirect call)
//!        │
//!        ├─► [Local Store Miss] `SHA-256(key)` ──► `digest: [u64; 4]` (4x 64-bit words)
//!        │     └──► ContiguousKeyStore::lookup(&digest, now) (`KeySlotRecord` = 64B / line)
//!        │            └──► `ct_eq_u256`: Multi-Target Constant-Time 256-bit Integer Compare
//!        │
//!        └─► [External ETP Miss] `SHA-256(key)` ──► `format_hex64` ──► `[u8; 64]` ASCII hex
//! ```

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::str::FromStr;
use std::sync::Arc;

use http::header::{HeaderName, HeaderValue};
use ring::digest::{SHA256, digest};
use aurora_engine::HeaderKey;

use super::config::ApiKeyEntryConfig;
use crate::error::PluginError;
use crate::wire_baked::format_hex64;

/// System page size baseline (`4096` bytes).
pub const PAGE_SIZE: usize = 4096;

/// Sentinel header index indicating a key grants access without injecting additional headers.
const NO_HEADERS_IDX: u32 = u32::MAX;

/// Immutable, pre-hashed `(HeaderKey, HeaderValue)` slice emitted via `HeaderView` on match.
pub type SharedInjectedHeaders = Arc<[(HeaderKey, HeaderValue)]>;

/// Contiguous OS-page-aligned memory arena (`k * 4096` bytes) holding `Copy` POD records.
pub struct ContiguousPageRegion<T: Copy> {
    ptr: NonNull<T>,
    len: usize,
    layout: Layout,
}

unsafe impl<T: Copy + Send> Send for ContiguousPageRegion<T> {}
unsafe impl<T: Copy + Sync> Sync for ContiguousPageRegion<T> {}

impl<T: Copy> ContiguousPageRegion<T> {
    /// Allocates zeroed memory for `len` items rounded up to an exact `k * 4096`-byte multiple.
    pub fn alloc_zeroed_pages(len: usize) -> Result<Self, PluginError> {
        let count = len.max(1);
        let item_size = std::mem::size_of::<T>().max(1);
        let raw_bytes = count
            .checked_mul(item_size)
            .ok_or_else(|| PluginError::Config("api_key_auth arena byte overflow".to_string()))?;
        let padded_bytes = raw_bytes.div_ceil(PAGE_SIZE) * PAGE_SIZE;
        let align = std::mem::align_of::<T>().max(PAGE_SIZE);
        let layout = Layout::from_size_align(padded_bytes, align)
            .map_err(|e| PluginError::Config(format!("Invalid api_key_auth arena layout: {e}")))?;

        // SAFETY: `padded_bytes` is nonzero (`>= 4096`) and `align >= PAGE_SIZE` is a power of two.
        let raw_ptr = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw_ptr.cast::<T>()).ok_or_else(|| {
            PluginError::Config("Out of memory allocating api_key_auth page arena".to_string())
        })?;

        Ok(Self {
            ptr,
            len: count,
            layout,
        })
    }

    #[inline(always)]
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: `ptr` points to `len` zeroed `T` values within the allocated `padded_bytes` block.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline(always)]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: Exclusive `&mut self` guarantees unique mutable access to the arena slice.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Copy> Drop for ContiguousPageRegion<T> {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was allocated with `alloc_zeroed(self.layout)`.
        unsafe { dealloc(self.ptr.as_ptr().cast::<u8>(), self.layout) };
    }
}

/// Computes raw 32-byte SHA-256 digest of a raw API key byte slice.
#[inline]
pub fn sha256_bytes(raw: &[u8]) -> [u8; 32] {
    let d = digest(&SHA256, raw);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Converts an API key into 4x 64-bit integer words via SHA-256 (`SHA-256(key)` -> `[u64; 4]`).
#[inline]
pub fn sha256_words(raw: &[u8]) -> [u64; 4] {
    let bytes = sha256_bytes(raw);
    [
        u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
        u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]),
        u64::from_le_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]),
        u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]),
    ]
}

/// Computes 64 lowercase ASCII hex bytes from SHA-256(`raw`) for ETP storage keys / SQL queries.
#[inline]
pub fn encode_sha256_hex(raw: &[u8]) -> [u8; 64] {
    let bytes = sha256_bytes(raw);
    let mut hex = [0u8; 64];
    format_hex64(&bytes, &mut hex);
    hex
}

#[inline(always)]
fn fold_state256_to_fp(words: [u64; 4], len: usize) -> (u128, u8) {
    const P1: u128 = 0x9e37_79b1_85eb_ca87_c2b2_ae3d_27d4_eb4f;
    const P2: u128 = 0x1656_67b1_9e37_79f9_85eb_ca77_c2b2_ae63;

    let l0 = u128::from(words[0]) | (u128::from(words[1]) << 64);
    let l1 = u128::from(words[2]) | (u128::from(words[3]) << 64);
    let len_tag = (len as u128).wrapping_mul(P2);

    let m0 = (l0 ^ len_tag).wrapping_mul(P1);
    let m1 = (l1 ^ m0.rotate_left(53)).wrapping_mul(P2);
    let fp = m0 ^ m1.rotate_left(61) ^ (m1 >> 47);

    let t =
        (words[3] ^ words[1].rotate_left(29) ^ (len as u64)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    let tag7 = (((t ^ (t >> 33)) as u8) & 0x7F).max(1);
    (fp, tag7)
}

#[inline(always)]
unsafe fn read_tail_32_padded(ptr: *const u8, len: usize) -> [u8; 32] {
    let mut buf = [0u8; 32];
    if len >= 16 {
        // SAFETY: Caller guarantees `len` is valid for reads from `ptr`, and `16 <= len < 32`.
        unsafe {
            let head = core::ptr::read_unaligned(ptr as *const [u8; 16]);
            let tail = core::ptr::read_unaligned(ptr.add(len - 16) as *const [u8; 16]);
            core::ptr::copy_nonoverlapping(head.as_ptr(), buf.as_mut_ptr(), 16);
            core::ptr::copy_nonoverlapping(tail.as_ptr(), buf.as_mut_ptr().add(16), 16);
        }
    } else if len >= 8 {
        // SAFETY: `8 <= len < 16`.
        unsafe {
            let head = core::ptr::read_unaligned(ptr as *const u64);
            let tail = core::ptr::read_unaligned(ptr.add(len - 8) as *const u64);
            core::ptr::write_unaligned(buf.as_mut_ptr().cast::<u64>(), head);
            core::ptr::write_unaligned(buf.as_mut_ptr().add(8).cast::<u64>(), tail);
        }
    } else if len >= 4 {
        // SAFETY: `4 <= len < 8`.
        unsafe {
            let head = core::ptr::read_unaligned(ptr as *const u32);
            let tail = core::ptr::read_unaligned(ptr.add(len - 4) as *const u32);
            core::ptr::write_unaligned(buf.as_mut_ptr().cast::<u32>(), head);
            core::ptr::write_unaligned(buf.as_mut_ptr().add(4).cast::<u32>(), tail);
        }
    } else if len > 0 {
        // SAFETY: `1 <= len <= 3`.
        unsafe {
            buf[0] = *ptr;
            buf[1] = *ptr.add(len >> 1);
            buf[2] = *ptr.add(len - 1);
        }
    }
    buf[31] ^= len as u8;
    buf[24] ^= (len >> 8) as u8;
    buf
}

/// Computes inline process-salted integer cache fingerprint (`fp: u128`) and nonzero
/// 7-bit SIMD tag (`tag7: 1..=127`) using compile-time selected vector instructions
/// (zero `ring::Context` stack spill, zero indirect function pointer calls).
#[inline]
pub fn hash_key_salted(salt: &[u8; 32], raw: &[u8]) -> (u128, u8) {
    let len = raw.len();
    let ptr = raw.as_ptr();

    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    {
        use core::arch::x86_64::*;
        const P0: i64 = 0x9e37_79b1_u32 as i64;
        const P1: i64 = 0xc2b2_ae3d_u32 as i64;
        // SAFETY: AVX2 enabled at compile time; all pointers bounded inside `[0..len)`.
        unsafe {
            let primes = _mm256_set_epi64x(P1, P0, P1, P0);
            let mut acc = _mm256_xor_si256(
                _mm256_loadu_si256(salt.as_ptr().cast::<__m256i>()),
                _mm256_set1_epi64x((len as i64).wrapping_mul(0x517c_c1b7_2722_0a95u64 as i64)),
            );

            #[inline(always)]
            unsafe fn avx2_step(acc: __m256i, primes: __m256i, blk: __m256i) -> __m256i {
                unsafe {
                    let sum = _mm256_xor_si256(acc, blk);
                    let hi32 = _mm256_shuffle_epi32(sum, 0x31);
                    let prod = _mm256_mul_epu32(sum, _mm256_add_epi64(hi32, primes));
                    let perm = _mm256_permute4x64_epi64(acc, 0x4E);
                    _mm256_add_epi64(perm, _mm256_xor_si256(prod, _mm256_slli_epi64(sum, 13)))
                }
            }

            if len >= 32 {
                let mut offset = 0usize;
                while offset + 32 <= len {
                    acc = avx2_step(
                        acc,
                        primes,
                        _mm256_loadu_si256(ptr.add(offset).cast::<__m256i>()),
                    );
                    offset += 32;
                }
                if offset < len {
                    acc = avx2_step(
                        acc,
                        primes,
                        _mm256_loadu_si256(ptr.add(len - 32).cast::<__m256i>()),
                    );
                }
            } else {
                let tail_blk = read_tail_32_padded(ptr, len);
                acc = avx2_step(
                    acc,
                    primes,
                    _mm256_loadu_si256(tail_blk.as_ptr().cast::<__m256i>()),
                );
            }
            // Cross-lane permutation ensuring 256-bit avalanche on short inputs.
            acc = avx2_step(acc, primes, _mm256_permute4x64_epi64(acc, 0x93));

            let mut words = [0u64; 4];
            _mm256_storeu_si256(words.as_mut_ptr().cast::<__m256i>(), acc);
            fold_state256_to_fp(words, len)
        }
    }

    #[cfg(all(target_arch = "x86_64", not(target_feature = "avx2")))]
    {
        use core::arch::x86_64::*;
        const P0: i64 = 0x9e37_79b1_u32 as i64;
        const P1: i64 = 0xc2b2_ae3d_u32 as i64;
        // SAFETY: SSE2 baseline on x86_64; split 256-bit state into two __m128i lanes.
        unsafe {
            let primes = _mm_set_epi64x(P1, P0);
            let len_v = _mm_set1_epi64x((len as i64).wrapping_mul(0x517c_c1b7_2722_0a95u64 as i64));
            let mut acc_lo = _mm_xor_si128(_mm_loadu_si128(salt.as_ptr().cast::<__m128i>()), len_v);
            let mut acc_hi = _mm_xor_si128(
                _mm_loadu_si128(salt.as_ptr().add(16).cast::<__m128i>()),
                len_v,
            );

            #[inline(always)]
            unsafe fn sse2_step(
                acc_lo: __m128i,
                acc_hi: __m128i,
                primes: __m128i,
                blk_lo: __m128i,
                blk_hi: __m128i,
            ) -> (__m128i, __m128i) {
                unsafe {
                    let s_lo = _mm_xor_si128(acc_lo, blk_lo);
                    let s_hi = _mm_xor_si128(acc_hi, blk_hi);
                    let p_lo =
                        _mm_mul_epu32(s_lo, _mm_add_epi64(_mm_shuffle_epi32(s_lo, 0x31), primes));
                    let p_hi =
                        _mm_mul_epu32(s_hi, _mm_add_epi64(_mm_shuffle_epi32(s_hi, 0x31), primes));
                    let next_lo = _mm_add_epi64(
                        _mm_shuffle_epi32(acc_hi, 0x4E),
                        _mm_xor_si128(p_lo, _mm_slli_epi64(s_lo, 13)),
                    );
                    let next_hi = _mm_add_epi64(
                        _mm_shuffle_epi32(acc_lo, 0x4E),
                        _mm_xor_si128(p_hi, _mm_slli_epi64(s_hi, 13)),
                    );
                    (next_lo, next_hi)
                }
            }

            if len >= 32 {
                let mut offset = 0usize;
                while offset + 32 <= len {
                    (acc_lo, acc_hi) = sse2_step(
                        acc_lo,
                        acc_hi,
                        primes,
                        _mm_loadu_si128(ptr.add(offset).cast::<__m128i>()),
                        _mm_loadu_si128(ptr.add(offset + 16).cast::<__m128i>()),
                    );
                    offset += 32;
                }
                if offset < len {
                    (acc_lo, acc_hi) = sse2_step(
                        acc_lo,
                        acc_hi,
                        primes,
                        _mm_loadu_si128(ptr.add(len - 32).cast::<__m128i>()),
                        _mm_loadu_si128(ptr.add(len - 16).cast::<__m128i>()),
                    );
                }
            } else {
                let tail_blk = read_tail_32_padded(ptr, len);
                (acc_lo, acc_hi) = sse2_step(
                    acc_lo,
                    acc_hi,
                    primes,
                    _mm_loadu_si128(tail_blk.as_ptr().cast::<__m128i>()),
                    _mm_loadu_si128(tail_blk.as_ptr().add(16).cast::<__m128i>()),
                );
            }
            (acc_lo, acc_hi) = sse2_step(
                acc_lo,
                acc_hi,
                primes,
                _mm_shuffle_epi32(acc_hi, 0xB1),
                _mm_shuffle_epi32(acc_lo, 0xB1),
            );

            let mut words = [0u64; 4];
            _mm_storeu_si128(words.as_mut_ptr().cast::<__m128i>(), acc_lo);
            _mm_storeu_si128(words.as_mut_ptr().add(2).cast::<__m128i>(), acc_hi);
            fold_state256_to_fp(words, len)
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use core::arch::aarch64::*;
        // SAFETY: NEON baseline on aarch64; dual uint64x2 vector lanes.
        unsafe {
            let len_v = vdupq_n_u64((len as u64).wrapping_mul(0x517c_c1b7_2722_0a95));
            let mut acc_lo = veorq_u64(vreinterpretq_u64_u8(vld1q_u8(salt.as_ptr())), len_v);
            let mut acc_hi =
                veorq_u64(vreinterpretq_u64_u8(vld1q_u8(salt.as_ptr().add(16))), len_v);
            let primes32 = vdup_n_u32(0x9e37_79b1);

            #[inline(always)]
            unsafe fn neon_step(
                acc_lo: uint64x2_t,
                acc_hi: uint64x2_t,
                primes32: uint32x2_t,
                blk_lo: uint64x2_t,
                blk_hi: uint64x2_t,
            ) -> (uint64x2_t, uint64x2_t) {
                unsafe {
                    let s_lo = veorq_u64(acc_lo, blk_lo);
                    let s_hi = veorq_u64(acc_hi, blk_hi);
                    let p_lo = vmull_u32(vmovn_u64(s_lo), primes32);
                    let p_hi = vmull_u32(vmovn_u64(s_hi), primes32);
                    let swp_hi = vextq_u64(acc_hi, acc_hi, 1);
                    let swp_lo = vextq_u64(acc_lo, acc_lo, 1);
                    (
                        vaddq_u64(swp_hi, veorq_u64(p_lo, vshlq_n_u64(s_lo, 13))),
                        vaddq_u64(swp_lo, veorq_u64(p_hi, vshlq_n_u64(s_hi, 13))),
                    )
                }
            }

            if len >= 32 {
                let mut offset = 0usize;
                while offset + 32 <= len {
                    (acc_lo, acc_hi) = neon_step(
                        acc_lo,
                        acc_hi,
                        primes32,
                        vreinterpretq_u64_u8(vld1q_u8(ptr.add(offset))),
                        vreinterpretq_u64_u8(vld1q_u8(ptr.add(offset + 16))),
                    );
                    offset += 32;
                }
                if offset < len {
                    (acc_lo, acc_hi) = neon_step(
                        acc_lo,
                        acc_hi,
                        primes32,
                        vreinterpretq_u64_u8(vld1q_u8(ptr.add(len - 32))),
                        vreinterpretq_u64_u8(vld1q_u8(ptr.add(len - 16))),
                    );
                }
            } else {
                let tail_blk = read_tail_32_padded(ptr, len);
                (acc_lo, acc_hi) = neon_step(
                    acc_lo,
                    acc_hi,
                    primes32,
                    vreinterpretq_u64_u8(vld1q_u8(tail_blk.as_ptr())),
                    vreinterpretq_u64_u8(vld1q_u8(tail_blk.as_ptr().add(16))),
                );
            }
            (acc_lo, acc_hi) = neon_step(acc_lo, acc_hi, primes32, acc_hi, acc_lo);

            let mut words = [0u64; 4];
            vst1q_u64(words.as_mut_ptr(), acc_lo);
            vst1q_u64(words.as_mut_ptr().add(2), acc_hi);
            fold_state256_to_fp(words, len)
        }
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        const P0: u64 = 0x9e37_79b1_85eb_ca87;
        const P1: u64 = 0xc2b2_ae3d_27d4_eb4f;
        let len_m = (len as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        let mut acc = [
            u64::from_le_bytes(salt[0..8].try_into().unwrap()) ^ len_m,
            u64::from_le_bytes(salt[8..16].try_into().unwrap()) ^ len_m,
            u64::from_le_bytes(salt[16..24].try_into().unwrap()) ^ len_m,
            u64::from_le_bytes(salt[24..32].try_into().unwrap()) ^ len_m,
        ];
        let step_swar = |acc: &mut [u64; 4], blk: &[u8; 32]| {
            let w0 = u64::from_le_bytes(blk[0..8].try_into().unwrap()) ^ acc[0];
            let w1 = u64::from_le_bytes(blk[8..16].try_into().unwrap()) ^ acc[1];
            let w2 = u64::from_le_bytes(blk[16..24].try_into().unwrap()) ^ acc[2];
            let w3 = u64::from_le_bytes(blk[24..32].try_into().unwrap()) ^ acc[3];
            let m0 = (u128::from(w0) * u128::from(P0)) as u64 ^ w1.rotate_left(13);
            let m1 = (u128::from(w1) * u128::from(P1)) as u64 ^ w2.rotate_left(13);
            let m2 = (u128::from(w2) * u128::from(P0)) as u64 ^ w3.rotate_left(13);
            let m3 = (u128::from(w3) * u128::from(P1)) as u64 ^ w0.rotate_left(13);
            acc[0] = acc[2].wrapping_add(m0);
            acc[1] = acc[3].wrapping_add(m1);
            acc[2] = acc[0].wrapping_add(m2);
            acc[3] = acc[1].wrapping_add(m3);
        };
        if len >= 32 {
            let mut offset = 0usize;
            while offset + 32 <= len {
                let blk: &[u8; 32] = raw[offset..offset + 32].try_into().unwrap();
                step_swar(&mut acc, blk);
                offset += 32;
            }
            if offset < len {
                let blk: &[u8; 32] = raw[len - 32..len].try_into().unwrap();
                step_swar(&mut acc, blk);
            }
        } else {
            // SAFETY: `len < 32`, `ptr` readable for `len`.
            let blk = unsafe { read_tail_32_padded(ptr, len) };
            step_swar(&mut acc, &blk);
        }
        let rot_blk: [u8; 32] = [0u8; 32];
        step_swar(&mut acc, &rot_blk);
        fold_state256_to_fp(acc, len)
    }
}

/// Constant-time equality over two 256-bit integer digests (`[u64; 4]`).
/// Uses full-width bitwise XOR/OR without early exit branches so compiler optimization
/// cannot leak prefix bit mismatches through short-circuiting.
#[inline]
pub fn ct_eq_u256(a: &[u64; 4], b: &[u64; 4]) -> bool {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    {
        use core::arch::x86_64::*;
        // SAFETY: Both `a` and `b` are valid aligned `[u64; 4]` references of 32 bytes; AVX2 enabled by cfg.
        unsafe {
            let va = _mm256_loadu_si256(a.as_ptr().cast::<__m256i>());
            let vb = _mm256_loadu_si256(b.as_ptr().cast::<__m256i>());
            let diff = _mm256_xor_si256(va, vb);
            let zero = _mm256_testz_si256(diff, diff) != 0;
            core::hint::black_box(zero)
        }
    }

    #[cfg(all(target_arch = "x86_64", not(target_feature = "avx2")))]
    {
        use core::arch::x86_64::*;
        // SAFETY: SSE2 is mandatory on x86_64; each `[u64; 4]` covers two 128-bit lanes.
        unsafe {
            let a0 = _mm_loadu_si128(a.as_ptr().cast::<__m128i>());
            let b0 = _mm_loadu_si128(b.as_ptr().cast::<__m128i>());
            let a1 = _mm_loadu_si128(a.as_ptr().add(2).cast::<__m128i>());
            let b1 = _mm_loadu_si128(b.as_ptr().add(2).cast::<__m128i>());
            let diff = _mm_or_si128(_mm_xor_si128(a0, b0), _mm_xor_si128(a1, b1));
            let cmp = _mm_cmpeq_epi8(diff, _mm_setzero_si128());
            let equal = _mm_movemask_epi8(cmp) == 0xFFFF;
            core::hint::black_box(equal)
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use core::arch::aarch64::*;
        // SAFETY: NEON is baseline on aarch64; reads 32 valid bytes across two uint8x16 vectors.
        unsafe {
            let a0 = vld1q_u8(a.as_ptr().cast::<u8>());
            let b0 = vld1q_u8(b.as_ptr().cast::<u8>());
            let a1 = vld1q_u8(a.as_ptr().add(2).cast::<u8>());
            let b1 = vld1q_u8(b.as_ptr().add(2).cast::<u8>());
            let diff = vorrq_u8(veorq_u8(a0, b0), veorq_u8(a1, b1));
            let max_diff = vmaxvq_u8(diff);
            core::hint::black_box(max_diff == 0)
        }
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let diff = core::hint::black_box((a[0] ^ b[0]) | (a[1] ^ b[1]))
            | core::hint::black_box((a[2] ^ b[2]) | (a[3] ^ b[3]));
        diff == 0
    }
}

/// 64-byte cache-line aligned POD slot in `ContiguousKeyStore` storing hashed key words.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct KeySlotRecord {
    digest: [u64; 4],
    expires_at: u64,
    hdr_idx: u32,
    occupied: u32,
    _pad: [u64; 2],
}

const _: () = assert!(std::mem::size_of::<KeySlotRecord>() == 64);
const _: () = assert!(std::mem::align_of::<KeySlotRecord>() == 64);

/// Result from looking up a hashed key in [`ContiguousKeyStore`].
#[derive(Clone, Debug)]
pub struct LocalMatch<'a> {
    pub expires_at: u64,
    pub headers: Option<&'a SharedInjectedHeaders>,
}

/// Static open-addressed SHA-256 integer table backed by `k * 4096`-byte aligned pages.
pub struct ContiguousKeyStore {
    slots: ContiguousPageRegion<KeySlotRecord>,
    table_mask: usize,
    headers: Box<[SharedInjectedHeaders]>,
    len: usize,
}

impl ContiguousKeyStore {
    /// Compiles static `local` keys into a page-aligned integer hash table with pre-hashed headers.
    pub fn compile(entries: &[ApiKeyEntryConfig]) -> Result<Self, PluginError> {
        let len = entries.len();
        let cap = (len.saturating_mul(2)).max(8).next_power_of_two();
        let table_mask = cap - 1;
        let mut slots = ContiguousPageRegion::<KeySlotRecord>::alloc_zeroed_pages(cap)?;
        let mut headers_vec = Vec::new();

        {
            let slice = slots.as_mut_slice();
            for entry in entries {
                let digest = sha256_words(entry.key.as_bytes());
                let hdr_idx = if entry.inject_headers.is_empty() {
                    NO_HEADERS_IDX
                } else {
                    let compiled = compile_inject_headers(&entry.inject_headers)?;
                    let idx = u32::try_from(headers_vec.len()).map_err(|_| {
                        PluginError::Config("Exceeded u32::MAX injected header sets".to_string())
                    })?;
                    headers_vec.push(compiled);
                    idx
                };

                let mut pos = (digest[0] as usize) & table_mask;
                for _ in 0..cap {
                    if slice[pos].occupied == 0 {
                        slice[pos] = KeySlotRecord {
                            digest,
                            expires_at: entry.expires_at,
                            hdr_idx,
                            occupied: 1,
                            _pad: [0; 2],
                        };
                        break;
                    }
                    pos = (pos + 1) & table_mask;
                }
            }
        }

        Ok(Self {
            slots,
            table_mask,
            headers: headers_vec.into_boxed_slice(),
            len,
        })
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Probes the O(1) SHA-256 integer hash table without any string comparisons.
    #[inline]
    pub fn lookup(&self, digest: &[u64; 4], now_epoch: u64) -> Option<LocalMatch<'_>> {
        if self.len == 0 {
            return None;
        }
        let slice = self.slots.as_slice();
        let mut pos = (digest[0] as usize) & self.table_mask;

        for _ in 0..=self.table_mask {
            // SAFETY: `pos` is always masked into `0..slice.len()`.
            let rec = unsafe { slice.get_unchecked(pos) };
            if rec.occupied == 0 {
                return None;
            }
            if ct_eq_u256(&rec.digest, digest) {
                if rec.expires_at != 0 && now_epoch >= rec.expires_at {
                    return None;
                }
                let headers = if rec.hdr_idx == NO_HEADERS_IDX {
                    None
                } else {
                    self.headers.get(rec.hdr_idx as usize)
                };
                return Some(LocalMatch {
                    expires_at: rec.expires_at,
                    headers,
                });
            }
            pos = (pos + 1) & self.table_mask;
        }
        None
    }
}

/// Converts validated string header maps into deterministic `SharedInjectedHeaders`.
pub fn compile_inject_headers(
    raw: &HashMap<String, String>,
) -> Result<SharedInjectedHeaders, PluginError> {
    let mut pairs: Vec<(HeaderKey, HeaderValue)> = Vec::with_capacity(raw.len());
    let mut sorted: Vec<(&String, &String)> = raw.iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));

    for (k, v) in sorted {
        let name = HeaderName::from_str(k)
            .map_err(|e| PluginError::Config(format!("Invalid inject_header name '{k}': {e}")))?;
        let val = HeaderValue::from_str(v).map_err(|e| {
            PluginError::Config(format!("Invalid inject_header value for '{k}': {e}"))
        })?;
        pairs.push((HeaderKey::from_bytes(name.as_str().as_bytes()), val));
    }

    Ok(Arc::from(pairs.into_boxed_slice()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ct_eq_u256_and_contiguous_key_store_lookup() {
        let a = sha256_words(b"velda-secret-key-alpha");
        let b = sha256_words(b"velda-secret-key-alpha");
        let c = sha256_words(b"velda-secret-key-beta");
        assert!(ct_eq_u256(&a, &b));
        assert!(!ct_eq_u256(&a, &c));

        let long_key = "k".repeat(4096);
        let mut h1 = HashMap::new();
        h1.insert("x-tenant-id".to_string(), "acme".to_string());
        let entries = vec![
            ApiKeyEntryConfig {
                key: "sk-live-1".to_string(),
                expires_at: 0,
                inject_headers: h1,
            },
            ApiKeyEntryConfig {
                key: long_key.clone(),
                expires_at: 2000,
                inject_headers: HashMap::new(),
            },
        ];

        let store = ContiguousKeyStore::compile(&entries).unwrap();
        let hit1 = store.lookup(&sha256_words(b"sk-live-1"), 1500).unwrap();
        assert_eq!(hit1.headers.unwrap().len(), 1);
        assert!(
            store
                .lookup(&sha256_words(long_key.as_bytes()), 1999)
                .is_some()
        );
        assert!(
            store
                .lookup(&sha256_words(long_key.as_bytes()), 2000)
                .is_none()
        );
        assert!(store.lookup(&sha256_words(b"wrong-key"), 1500).is_none());
    }

    #[test]
    fn test_simd_hash_key_salted_avalanche_and_no_collisions() {
        let mut salt1 = [0u8; 32];
        let mut salt2 = [0u8; 32];
        for (i, b) in salt1.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37).wrapping_add(11);
        }
        salt2.copy_from_slice(&salt1);
        salt2[0] ^= 0x01;

        // 1. Different lengths & 1-bit flip avalanche across short, boundary, and 4096B sizes
        for len in [1usize, 2, 3, 7, 15, 16, 31, 32, 33, 63, 64, 128, 4096] {
            let mut key = vec![0x61u8; len];
            for (i, b) in key.iter_mut().enumerate() {
                *b = b'a' + ((i % 26) as u8);
            }
            let (fp1, tag1) = hash_key_salted(&salt1, &key);
            let (fp_salt2, _) = hash_key_salted(&salt2, &key);
            assert!((1..=127).contains(&tag1));
            assert_ne!(fp1, fp_salt2, "salt isolation failed at len={len}");

            let mut flipped = key.clone();
            flipped[len / 2] ^= 0x01;
            let (fp2, _) = hash_key_salted(&salt1, &flipped);
            let diff_bits = (fp1 ^ fp2).count_ones();
            assert!(
                diff_bits >= 32,
                "weak avalanche at len={len}: only {diff_bits}/128 bits flipped"
            );
        }

        // 2. Zero collisions over 100,000 sequential keys
        let mut seen = std::collections::HashSet::with_capacity(100_000);
        for i in 0..100_000u32 {
            let k = format!("sk-simd-key-{i:06}");
            let (fp, tag) = hash_key_salted(&salt1, k.as_bytes());
            assert!((1..=127).contains(&tag));
            assert!(seen.insert(fp), "collision at i={i}");
        }
    }
}
