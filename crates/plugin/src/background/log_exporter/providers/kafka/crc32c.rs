const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x82F63B78;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[cfg(any(test, not(all(target_arch = "x86_64", target_feature = "sse4.2"))))]
#[inline]
fn crc32c_table(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc = (crc >> 8) ^ CRC32C_TABLE[((crc ^ (b as u32)) & 0xFF) as usize];
    }
    !crc
}

#[cfg(target_arch = "x86_64")]
const CRC32C_STRIDE_K: usize = 256;

#[cfg(target_arch = "x86_64")]
const fn crc_shift_byte(mut crc: u32, zero_bytes: usize) -> u32 {
    let mut z = 0;
    while z < zero_bytes {
        crc = (crc >> 8) ^ CRC32C_TABLE[(crc & 0xFF) as usize];
        z += 1;
    }
    crc
}

#[cfg(target_arch = "x86_64")]
const SHIFT_K_TABLE: [[u32; 256]; 4] = {
    let mut table = [[0u32; 256]; 4];
    let mut b = 0;
    while b < 4 {
        let mut v = 0;
        while v < 256 {
            let crc = (v as u32) << (b * 8);
            table[b][v] = crc_shift_byte(crc, CRC32C_STRIDE_K);
            v += 1;
        }
        b += 1;
    }
    table
};

#[cfg(target_arch = "x86_64")]
const SHIFT_2K_TABLE: [[u32; 256]; 4] = {
    let mut table = [[0u32; 256]; 4];
    let mut b = 0;
    while b < 4 {
        let mut v = 0;
        while v < 256 {
            let crc = (v as u32) << (b * 8);
            table[b][v] = crc_shift_byte(crc, 2 * CRC32C_STRIDE_K);
            v += 1;
        }
        b += 1;
    }
    table
};

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn shift_k(c: u32) -> u32 {
    SHIFT_K_TABLE[0][(c & 0xFF) as usize]
        ^ SHIFT_K_TABLE[1][((c >> 8) & 0xFF) as usize]
        ^ SHIFT_K_TABLE[2][((c >> 16) & 0xFF) as usize]
        ^ SHIFT_K_TABLE[3][((c >> 24) & 0xFF) as usize]
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn shift_2k(c: u32) -> u32 {
    SHIFT_2K_TABLE[0][(c & 0xFF) as usize]
        ^ SHIFT_2K_TABLE[1][((c >> 8) & 0xFF) as usize]
        ^ SHIFT_2K_TABLE[2][((c >> 16) & 0xFF) as usize]
        ^ SHIFT_2K_TABLE[3][((c >> 24) & 0xFF) as usize]
}

/// # Safety
///
/// Caller must ensure CPU target feature `sse4.2` is supported and enabled.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_sse42(data: &[u8]) -> u32 {
    // SAFETY: Each loop condition guarantees `len` covers every unaligned read and pointer
    // advance inside `data` (`CHUNK = 768`, `32`, `8`, `4`, `2`, `1`), and SSE4.2 is enabled
    // by the function contract.
    unsafe {
        let mut ptr = data.as_ptr();
        let mut len = data.len();
        let mut crc: u64 = !0u32 as u64;

        const CHUNK: usize = 3 * CRC32C_STRIDE_K;
        while len >= CHUNK {
            let p0 = ptr;
            let p1 = ptr.add(CRC32C_STRIDE_K);
            let p2 = ptr.add(2 * CRC32C_STRIDE_K);

            let mut crc0 = crc;
            let mut crc1: u64 = 0;
            let mut crc2: u64 = 0;

            let mut off = 0;
            while off < CRC32C_STRIDE_K {
                let d0_0 = (p0.add(off) as *const u64).read_unaligned();
                let d1_0 = (p1.add(off) as *const u64).read_unaligned();
                let d2_0 = (p2.add(off) as *const u64).read_unaligned();
                crc0 = core::arch::x86_64::_mm_crc32_u64(crc0, d0_0);
                crc1 = core::arch::x86_64::_mm_crc32_u64(crc1, d1_0);
                crc2 = core::arch::x86_64::_mm_crc32_u64(crc2, d2_0);

                let d0_1 = (p0.add(off + 8) as *const u64).read_unaligned();
                let d1_1 = (p1.add(off + 8) as *const u64).read_unaligned();
                let d2_1 = (p2.add(off + 8) as *const u64).read_unaligned();
                crc0 = core::arch::x86_64::_mm_crc32_u64(crc0, d0_1);
                crc1 = core::arch::x86_64::_mm_crc32_u64(crc1, d1_1);
                crc2 = core::arch::x86_64::_mm_crc32_u64(crc2, d2_1);

                let d0_2 = (p0.add(off + 16) as *const u64).read_unaligned();
                let d1_2 = (p1.add(off + 16) as *const u64).read_unaligned();
                let d2_2 = (p2.add(off + 16) as *const u64).read_unaligned();
                crc0 = core::arch::x86_64::_mm_crc32_u64(crc0, d0_2);
                crc1 = core::arch::x86_64::_mm_crc32_u64(crc1, d1_2);
                crc2 = core::arch::x86_64::_mm_crc32_u64(crc2, d2_2);

                let d0_3 = (p0.add(off + 24) as *const u64).read_unaligned();
                let d1_3 = (p1.add(off + 24) as *const u64).read_unaligned();
                let d2_3 = (p2.add(off + 24) as *const u64).read_unaligned();
                crc0 = core::arch::x86_64::_mm_crc32_u64(crc0, d0_3);
                crc1 = core::arch::x86_64::_mm_crc32_u64(crc1, d1_3);
                crc2 = core::arch::x86_64::_mm_crc32_u64(crc2, d2_3);

                off += 32;
            }

            crc = (shift_2k(crc0 as u32) ^ shift_k(crc1 as u32) ^ (crc2 as u32)) as u64;
            ptr = ptr.add(CHUNK);
            len -= CHUNK;
        }

        while len >= 32 {
            let c0 = (ptr as *const u64).read_unaligned();
            let c1 = (ptr.add(8) as *const u64).read_unaligned();
            let c2 = (ptr.add(16) as *const u64).read_unaligned();
            let c3 = (ptr.add(24) as *const u64).read_unaligned();
            crc = core::arch::x86_64::_mm_crc32_u64(crc, c0);
            crc = core::arch::x86_64::_mm_crc32_u64(crc, c1);
            crc = core::arch::x86_64::_mm_crc32_u64(crc, c2);
            crc = core::arch::x86_64::_mm_crc32_u64(crc, c3);
            ptr = ptr.add(32);
            len -= 32;
        }

        while len >= 8 {
            let chunk = (ptr as *const u64).read_unaligned();
            crc = core::arch::x86_64::_mm_crc32_u64(crc, chunk);
            ptr = ptr.add(8);
            len -= 8;
        }

        if len >= 4 {
            let chunk = (ptr as *const u32).read_unaligned();
            crc = core::arch::x86_64::_mm_crc32_u32(crc as u32, chunk) as u64;
            ptr = ptr.add(4);
            len -= 4;
        }

        if len >= 2 {
            let chunk = (ptr as *const u16).read_unaligned();
            crc = core::arch::x86_64::_mm_crc32_u16(crc as u32, chunk) as u64;
            ptr = ptr.add(2);
            len -= 2;
        }

        if len == 1 {
            crc = core::arch::x86_64::_mm_crc32_u8(crc as u32, *ptr) as u64;
        }

        !(crc as u32)
    }
}

#[inline(never)]
pub(super) fn crc32c(data: &[u8]) -> u32 {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
    {
        // SAFETY: Compiled only under `target_arch = "x86_64"` with `target_feature = "sse4.2"`.
        unsafe { crc32c_sse42(data) }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse4.2")))]
    {
        crc32c_table(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_vectors() {
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"123456789"), 0xe3069283);
        assert_eq!(crc32c_table(b"123456789"), 0xe3069283);

        let sample: Vec<u8> = (0..4096).map(|i| (i * 31 + 7) as u8).collect();
        for len in 0..=4096 {
            let slice = &sample[..len];
            assert_eq!(crc32c(slice), crc32c_table(slice), "Mismatch at len {len}");
        }
    }
}
