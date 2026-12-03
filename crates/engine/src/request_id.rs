#[inline(always)]
pub const fn timestamp_nanos(id: u128) -> u64 {
    (id >> 64) as u64
}

#[inline(always)]
pub const fn timestamp_secs(id: u128) -> u64 {
    ((id >> 64) as u64) / 1_000_000_000
}

#[inline(always)]
pub const fn entropy(id: u128) -> u64 {
    id as u64
}

#[inline(always)]
pub fn to_hex_bytes(id: u128) -> [u8; 32] {
    format_hex32_bytes(timestamp_nanos(id), entropy(id))
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn format_hex_16_simd(val: u64, out: &mut [u8; 16]) {
    use core::arch::x86_64::*;
    let be = val.to_be_bytes();
    // SAFETY: `be` is 8 bytes readable and `out` is 16 bytes writable; SSE2 is baseline on x86_64.
    unsafe {
        let bytes = _mm_loadl_epi64(be.as_ptr().cast::<__m128i>());
        let mask_0f = _mm_set1_epi8(0x0f);
        let hi = _mm_and_si128(_mm_srli_epi16(bytes, 4), mask_0f);
        let lo = _mm_and_si128(bytes, mask_0f);
        let nibbles = _mm_unpacklo_epi8(hi, lo);
        let gt9 = _mm_cmpgt_epi8(nibbles, _mm_set1_epi8(9));
        let alpha_offset = _mm_and_si128(gt9, _mm_set1_epi8((b'a' - 10 - b'0') as i8));
        let ascii = _mm_add_epi8(
            _mm_add_epi8(nibbles, _mm_set1_epi8(b'0' as i8)),
            alpha_offset,
        );
        _mm_storeu_si128(out.as_mut_ptr().cast::<__m128i>(), ascii);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn format_hex_16_simd(val: u64, out: &mut [u8; 16]) {
    use core::arch::aarch64::*;
    let be = val.to_be_bytes();
    // SAFETY: `be` is 8 bytes readable and `out` is 16 bytes writable; NEON is baseline on aarch64.
    unsafe {
        let bytes = vld1_u8(be.as_ptr());
        let hi = vshr_n_u8(bytes, 4);
        let lo = vand_u8(bytes, vdup_n_u8(0x0f));
        let zipped = vzip_u8(hi, lo);
        let nibbles = vcombine_u8(zipped.0, zipped.1);
        let gt9 = vcgtq_u8(nibbles, vdupq_n_u8(9));
        let alpha_offset = vandq_u8(gt9, vdupq_n_u8(b'a' - 10 - b'0'));
        let ascii = vaddq_u8(vaddq_u8(nibbles, vdupq_n_u8(b'0')), alpha_offset);
        vst1q_u8(out.as_mut_ptr(), ascii);
    }
}

#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[inline]
fn format_hex_16_swar(val: u64, out: &mut [u8; 16]) {
    #[inline(always)]
    fn swar_u32_to_hex8(x: u32) -> u64 {
        let mut v = x.to_be() as u64;
        v = ((v & 0x0000_0000_FFFF_0000) << 16) | (v & 0x0000_0000_0000_FFFF);
        v = ((v & 0x0000_FF00_0000_FF00) << 8) | (v & 0x0000_00FF_0000_00FF);
        v = ((v & 0x00F0_00F0_00F0_00F0) >> 4) | ((v & 0x000F_000F_000F_000F) << 8);
        let mask = ((v + 0x0606_0606_0606_0606) >> 4) & 0x0101_0101_0101_0101;
        v + 0x3030_3030_3030_3030 + mask * (b'a' - 10 - b'0') as u64
    }
    let hi_ascii = swar_u32_to_hex8((val >> 32) as u32);
    let lo_ascii = swar_u32_to_hex8(val as u32);
    out[0..8].copy_from_slice(&hi_ascii.to_ne_bytes());
    out[8..16].copy_from_slice(&lo_ascii.to_ne_bytes());
}

#[inline(always)]
pub fn format_hex_16(val: u64, out: &mut [u8; 16]) {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    format_hex_16_simd(val, out);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    format_hex_16_swar(val, out);
}

#[inline(always)]
pub fn format_hex32_bytes(hi: u64, lo: u64) -> [u8; 32] {
    let mut out = [0u8; 32];
    format_hex_16(hi, (&mut out[0..16]).try_into().unwrap());
    format_hex_16(lo, (&mut out[16..32]).try_into().unwrap());
    out
}

#[inline(always)]
pub fn fast_write_hex32(buf: &mut Vec<u8>, hi: u64, lo: u64) {
    let bytes = format_hex32_bytes(hi, lo);
    buf.extend_from_slice(&bytes);
}

#[inline(always)]
pub fn stamp_hex32_at(slice: &mut [u8], offset: usize, hi: u64, lo: u64) {
    let hex = format_hex32_bytes(hi, lo);
    assert!(offset + 32 <= slice.len());
    slice[offset..offset + 32].copy_from_slice(&hex);
}

#[inline(always)]
pub const fn mix_entropy(worker_id: u16, seq: u64) -> u64 {
    let w = ((worker_id as u64) ^ 0x517c_c1b7_2722_0a95).rotate_left(17);
    let mut z = seq.wrapping_add(w).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_hex() {
        for &val in &[0u64, 0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210, u64::MAX] {
            let expected = format!("{val:016x}");
            let mut simd = [0u8; 16];
            let mut swar = [0u8; 16];
            format_hex_16(val, &mut simd);
            format_hex_16_swar(val, &mut swar);
            assert_eq!(&simd, expected.as_bytes());
            assert_eq!(&swar, expected.as_bytes());
        }

        let hi = 0x4bf9_2f35_77b3_4da6_u64;
        let lo = mix_entropy(3, 1);
        let hex32 = format_hex32_bytes(hi, lo);
        let expected = format!("{hi:016x}{lo:016x}");
        assert_eq!(&hex32, expected.as_bytes());

        let mut slice = [0u8; 40];
        stamp_hex32_at(&mut slice, 4, hi, lo);
        assert_eq!(&slice[4..36], expected.as_bytes());
    }
}
