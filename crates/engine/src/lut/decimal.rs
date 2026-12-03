pub const DIGIT_PAIRS: &[u8; 200] = b"\
    00010203040506070809\
    10111213141516171819\
    20212223242526272829\
    30313233343536373839\
    40414243444546474849\
    50515253545556575859\
    60616263646566676869\
    70717273747576777879\
    80818283848586878889\
    90919293949596979899";

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn u32_10digits_sse2(n: u32) -> core::arch::x86_64::__m128i {
    use core::arch::x86_64::*;

    let q0 = ((n as u64 * 0x51EB_851F) >> 37) as u32;
    let p4 = n - q0 * 100;
    let q1 = ((q0 as u64 * 0x51EB_851F) >> 37) as u32;
    let p3 = q0 - q1 * 100;
    let q2 = ((q1 as u64 * 0x51EB_851F) >> 37) as u32;
    let p2 = q1 - q2 * 100;
    let q3 = ((q2 as u64 * 0x51EB_851F) >> 37) as u32;
    let p1 = q2 - q3 * 100;
    let p0 = q3;

    // SAFETY: SSE2 is baseline on x86_64.
    unsafe {
        let pairs = _mm_set_epi16(
            0, 0, 0, p4 as i16, p3 as i16, p2 as i16, p1 as i16, p0 as i16,
        );
        let tens = _mm_mulhi_epu16(pairs, _mm_set1_epi16(6554));
        let ones = _mm_sub_epi16(pairs, _mm_mullo_epi16(tens, _mm_set1_epi16(10)));
        let bytes = _mm_or_si128(tens, _mm_slli_epi16(ones, 8));
        _mm_add_epi8(bytes, _mm_set1_epi8(0x30))
    }
}

#[inline(always)]
pub fn format_u32_10digits_simd(n: u32, out: &mut [u8; 10]) {
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        let ascii = u32_10digits_sse2(n);
        // SAFETY: SSE2 is baseline on x86_64.
        let (lo, hi) = unsafe {
            (
                _mm_cvtsi128_si64(ascii) as u64,
                _mm_extract_epi16::<4>(ascii) as u16,
            )
        };
        out[..8].copy_from_slice(&lo.to_ne_bytes());
        out[8..10].copy_from_slice(&hi.to_ne_bytes());
    }

    #[cfg(not(target_arch = "x86_64"))]
    {
        let q0 = ((n as u64 * 0x51EB_851F) >> 37) as u32;
        let p4 = (n - q0 * 100) as usize * 2;
        let q1 = ((q0 as u64 * 0x51EB_851F) >> 37) as u32;
        let p3 = (q0 - q1 * 100) as usize * 2;
        let q2 = ((q1 as u64 * 0x51EB_851F) >> 37) as u32;
        let p2 = (q1 - q2 * 100) as usize * 2;
        let q3 = ((q2 as u64 * 0x51EB_851F) >> 37) as u32;
        let p1 = (q2 - q3 * 100) as usize * 2;
        let p0 = q3 as usize * 2;

        out[0] = DIGIT_PAIRS[p0];
        out[1] = DIGIT_PAIRS[p0 + 1];
        out[2] = DIGIT_PAIRS[p1];
        out[3] = DIGIT_PAIRS[p1 + 1];
        out[4] = DIGIT_PAIRS[p2];
        out[5] = DIGIT_PAIRS[p2 + 1];
        out[6] = DIGIT_PAIRS[p3];
        out[7] = DIGIT_PAIRS[p3 + 1];
        out[8] = DIGIT_PAIRS[p4];
        out[9] = DIGIT_PAIRS[p4 + 1];
    }
}

#[inline(always)]
unsafe fn format_u32_simd(n: u32, out: *mut u8) -> usize {
    if n < 10 {
        // SAFETY: Caller guarantees >= 10 writable bytes at `out`.
        unsafe {
            *out = b'0' + n as u8;
        }
        return 1;
    }

    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        let ascii = u32_10digits_sse2(n);
        let mut raw = [0u8; 16];
        // SAFETY: `raw` is 16 bytes, `n >= 10` implies `lz <= 8`, and caller guarantees >= 10 writable bytes at `out`.
        unsafe {
            _mm_storeu_si128(raw.as_mut_ptr().cast::<__m128i>(), ascii);
            let cmp = _mm_cmpeq_epi8(ascii, _mm_set1_epi8(0x30));
            let mask = _mm_movemask_epi8(cmp) as u32;
            let lz = (!mask).trailing_zeros() as usize;
            let len = 10 - lz;
            core::ptr::copy_nonoverlapping(raw.as_ptr().add(lz), out, len);
            len
        }
    }

    #[cfg(not(target_arch = "x86_64"))]
    {
        let mut rem_n = n;
        let mut temp = [0u8; 10];
        let mut curr = 10;
        while rem_n >= 100 {
            let rem = (rem_n % 100) as usize * 2;
            rem_n /= 100;
            curr -= 2;
            temp[curr] = DIGIT_PAIRS[rem];
            temp[curr + 1] = DIGIT_PAIRS[rem + 1];
        }
        if rem_n < 10 {
            curr -= 1;
            temp[curr] = b'0' + rem_n as u8;
        } else {
            let rem = rem_n as usize * 2;
            curr -= 2;
            temp[curr] = DIGIT_PAIRS[rem];
            temp[curr + 1] = DIGIT_PAIRS[rem + 1];
        }
        let len = 10 - curr;
        // SAFETY: Caller guarantees >= 10 writable bytes at `out` and `len <= 10`.
        unsafe {
            core::ptr::copy_nonoverlapping(temp.as_ptr().add(curr), out, len);
        }
        len
    }
}

#[inline(always)]
unsafe fn format_u16_simd(n: u16, out: *mut u8) -> usize {
    if n < 10 {
        // SAFETY: Caller guarantees >= 5 writable bytes at `out`.
        unsafe {
            *out = b'0' + n as u8;
        }
        return 1;
    }
    if n < 100 {
        let rem = n as usize * 2;
        // SAFETY: Caller guarantees >= 5 writable bytes at `out`.
        unsafe {
            *out = DIGIT_PAIRS[rem];
            *out.add(1) = DIGIT_PAIRS[rem + 1];
        }
        return 2;
    }
    // SAFETY: `n <= 65535` writes at most 5 bytes; caller guarantees >= 5 writable bytes at `out`.
    unsafe { format_u32_simd(n as u32, out) }
}

#[inline(always)]
unsafe fn format_u64_simd(n: u64, out: *mut u8) -> usize {
    const B1: u64 = 1_000_000_000;
    const B2: u64 = 1_000_000_000_000_000_000;

    if n < B1 {
        // SAFETY: Caller guarantees >= 20 writable bytes at `out`.
        return unsafe { format_u32_simd(n as u32, out) };
    }
    if n < B2 {
        let hi = (n / B1) as u32;
        let lo = (n % B1) as u32;
        let mut lo_buf = [0u8; 10];
        format_u32_10digits_simd(lo + B1 as u32, &mut lo_buf);
        // SAFETY: `hi_len <= 9`, so `hi_len + 9 <= 18 <= 20` writable bytes at `out`.
        unsafe {
            let hi_len = format_u32_simd(hi, out);
            core::ptr::copy_nonoverlapping(lo_buf.as_ptr().add(1), out.add(hi_len), 9);
            return hi_len + 9;
        }
    }

    let hi = (n / B2) as u32;
    let rem = n % B2;
    let mid = (rem / B1) as u32;
    let lo = (rem % B1) as u32;
    let mut mid_buf = [0u8; 10];
    let mut lo_buf = [0u8; 10];
    format_u32_10digits_simd(mid + B1 as u32, &mut mid_buf);
    format_u32_10digits_simd(lo + B1 as u32, &mut lo_buf);
    // SAFETY: `hi <= 18` (`hi_len <= 2`), so `hi_len + 18 <= 20` writable bytes at `out`.
    unsafe {
        let hi_len = format_u32_simd(hi, out);
        core::ptr::copy_nonoverlapping(mid_buf.as_ptr().add(1), out.add(hi_len), 9);
        core::ptr::copy_nonoverlapping(lo_buf.as_ptr().add(1), out.add(hi_len + 9), 9);
        hi_len + 18
    }
}

#[inline(always)]
unsafe fn format_u128_simd(n: u128, out: *mut u8) -> usize {
    if n <= u64::MAX as u128 {
        // SAFETY: Caller guarantees >= 40 writable bytes at `out`.
        return unsafe { format_u64_simd(n as u64, out) };
    }

    const B1: u64 = 1_000_000_000;
    const B2: u128 = 1_000_000_000_000_000_000;
    let hi = n / B2;
    let lo = (n % B2) as u64;
    let mut lo_hi_buf = [0u8; 10];
    let mut lo_lo_buf = [0u8; 10];
    format_u32_10digits_simd((lo / B1) as u32 + B1 as u32, &mut lo_hi_buf);
    format_u32_10digits_simd((lo % B1) as u32 + B1 as u32, &mut lo_lo_buf);

    // SAFETY: `u128::MAX` is 39 digits <= 40 writable bytes at `out`.
    unsafe {
        let hi_len = format_u128_simd(hi, out);
        core::ptr::copy_nonoverlapping(lo_hi_buf.as_ptr().add(1), out.add(hi_len), 9);
        core::ptr::copy_nonoverlapping(lo_lo_buf.as_ptr().add(1), out.add(hi_len + 9), 9);
        hi_len + 18
    }
}

#[inline(always)]
pub fn fast_format_u128_into(buf: &mut [u8; 40], n: u128) -> usize {
    // SAFETY: `buf` provides 40 writable bytes.
    unsafe { format_u128_simd(n, buf.as_mut_ptr()) }
}

#[inline(always)]
pub fn fast_write_u128(buf: &mut Vec<u8>, n: u128) {
    let mut temp = [0u8; 40];
    let len = fast_format_u128_into(&mut temp, n);
    buf.extend_from_slice(&temp[..len]);
}

#[inline(always)]
pub fn fast_format_ts_19digits_simd(now_nanos: u128, out: &mut [u8; 19]) {
    let sec = (now_nanos / 1_000_000_000) as u64;
    let rem = (now_nanos % 1_000_000_000) as u32;

    if (1_000_000_000..=9_999_999_999).contains(&sec) {
        out[0] = b'0' + (sec / 1_000_000_000) as u8;
        let mut sec_buf = [0u8; 10];
        format_u32_10digits_simd((sec % 1_000_000_000) as u32 + 1_000_000_000, &mut sec_buf);
        out[1..10].copy_from_slice(&sec_buf[1..10]);

        let mut rem_buf = [0u8; 10];
        format_u32_10digits_simd(rem + 1_000_000_000, &mut rem_buf);
        out[10..19].copy_from_slice(&rem_buf[1..10]);
        return;
    }

    let mut temp = [0u8; 40];
    let len = fast_format_u128_into(&mut temp, now_nanos);
    out.fill(b'0');
    if len <= 19 {
        out[19 - len..].copy_from_slice(&temp[..len]);
    } else {
        out.copy_from_slice(&temp[..19]);
    }
}

/// # Safety
/// `ptr` must point to at least 5 writable bytes.
#[inline(always)]
pub unsafe fn fast_write_u16_ptr(ptr: *mut u8, n: u16) -> usize {
    // SAFETY: Caller guarantees >= 5 writable bytes at `ptr`.
    unsafe { format_u16_simd(n, ptr) }
}

/// # Safety
/// `ptr` must point to at least 20 writable bytes.
#[inline(always)]
pub unsafe fn fast_write_u64_ptr(ptr: *mut u8, n: u64) -> usize {
    // SAFETY: Caller guarantees >= 20 writable bytes at `ptr`.
    unsafe { format_u64_simd(n, ptr) }
}

#[inline(always)]
pub fn fast_write_u64(buf: &mut Vec<u8>, n: u64) {
    let mut temp = [0u8; 20];
    // SAFETY: `temp` provides 20 writable bytes.
    let len = unsafe { format_u64_simd(n, temp.as_mut_ptr()) };
    buf.extend_from_slice(&temp[..len]);
}

#[inline(always)]
pub fn fast_write_u64_slice(out: &mut [u8; 24], n: u64) -> usize {
    // SAFETY: `out` provides 24 >= 20 writable bytes.
    unsafe { format_u64_simd(n, out.as_mut_ptr()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_ints() {
        for i in 0..100 {
            assert_eq!(DIGIT_PAIRS[i * 2], b'0' + (i / 10) as u8);
            assert_eq!(DIGIT_PAIRS[i * 2 + 1], b'0' + (i % 10) as u8);
        }

        for &v in &[0u16, 9, 10, 99, 100, 8080, u16::MAX] {
            let mut buf = [0u8; 8];
            let n = unsafe { fast_write_u16_ptr(buf.as_mut_ptr(), v) };
            assert_eq!(&buf[..n], v.to_string().as_bytes());
        }

        for &v in &[
            0u64,
            9,
            99,
            999_999_999,
            1_000_000_000,
            999_999_999_999_999_999,
            1_000_000_000_000_000_000,
            u64::MAX,
        ] {
            let mut slice = [0u8; 24];
            let n = fast_write_u64_slice(&mut slice, v);
            assert_eq!(&slice[..n], v.to_string().as_bytes());
        }

        for &v in &[0u128, u64::MAX as u128, 123_456_789_012_345_678_901_234_567_890, u128::MAX] {
            let mut out = Vec::new();
            fast_write_u128(&mut out, v);
            assert_eq!(out, v.to_string().as_bytes());
        }
    }

    #[test]
    fn format_ts19() {
        let mut out = [0u8; 19];
        fast_format_ts_19digits_simd(1_710_123_456_789_012_345, &mut out);
        assert_eq!(&out, b"1710123456789012345");
        fast_format_ts_19digits_simd(5_000_000_000_123_456_789, &mut out);
        assert_eq!(&out, b"5000000000123456789");
    }
}
