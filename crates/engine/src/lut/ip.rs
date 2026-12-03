use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

#[inline(always)]
pub const fn encode_ip_u128(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(v4) => v4.to_ipv6_mapped().to_bits(),
        IpAddr::V6(v6) => v6.to_bits(),
    }
}

#[inline(always)]
pub const fn encode_upstream_ip_u32(ip: IpAddr) -> u32 {
    match ip {
        IpAddr::V4(v4) => v4.to_bits(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_bits(),
            None => {
                let octets = v6.octets();
                let mut h: u32 = 0x811c_9dc5;
                let mut i = 0;
                while i < 16 {
                    h ^= octets[i] as u32;
                    h = h.wrapping_mul(0x0100_0193);
                    i += 1;
                }
                h
            }
        },
    }
}

#[inline(always)]
pub const fn is_ipv4_mapped_u128(ip: u128) -> Option<u32> {
    if (ip >> 32) == 0xFFFF {
        Some(ip as u32)
    } else {
        None
    }
}

#[inline(always)]
pub const fn encode_ipv4_u128(ipv4_bits: u32) -> u128 {
    0x0000_FFFF_0000_0000u128 | (ipv4_bits as u128)
}

#[inline(always)]
pub const fn is_v4_u128(ip: u128) -> bool {
    (ip >> 32) == 0xFFFF
}

#[inline(always)]
pub const fn v4itoaddr(ip: u128, port_be: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::from_bits(ip as u32), u16::from_be(port_be))
}

#[inline(always)]
pub const fn v6itoaddr(ip: u128, port_be: u16) -> SocketAddrV6 {
    SocketAddrV6::new(Ipv6Addr::from_bits(ip), u16::from_be(port_be), 0, 0)
}

#[inline]
pub fn parse_ipv4_bytes(bytes: &[u8]) -> Option<u32> {
    std::str::from_utf8(bytes)
        .ok()?
        .parse::<Ipv4Addr>()
        .ok()
        .map(Ipv4Addr::to_bits)
}

#[inline]
pub fn parse_ipv6_u128(bytes: &[u8]) -> Option<u128> {
    std::str::from_utf8(bytes)
        .ok()?
        .parse::<Ipv6Addr>()
        .ok()
        .map(Ipv6Addr::to_bits)
}

#[inline]
pub fn parse_ip_u128(bytes: &[u8]) -> Option<u128> {
    let ip = std::str::from_utf8(bytes).ok()?.parse::<IpAddr>().ok()?;
    Some(encode_ip_u128(ip))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C, align(4))]
pub struct OctetEntry {
    pub bytes: [u8; 3],
    pub len: u8,
}

const fn make_octet_table() -> [OctetEntry; 256] {
    let mut table = [OctetEntry {
        bytes: [0; 3],
        len: 0,
    }; 256];
    let mut i = 0;
    while i < 256 {
        if i < 10 {
            table[i] = OctetEntry {
                bytes: [b'0' + i as u8, 0, 0],
                len: 1,
            };
        } else if i < 100 {
            table[i] = OctetEntry {
                bytes: [b'0' + (i / 10) as u8, b'0' + (i % 10) as u8, 0],
                len: 2,
            };
        } else {
            table[i] = OctetEntry {
                bytes: [
                    b'0' + (i / 100) as u8,
                    b'0' + ((i / 10) % 10) as u8,
                    b'0' + (i % 10) as u8,
                ],
                len: 3,
            };
        }
        i += 1;
    }
    table
}

pub const OCTET_TABLE: [OctetEntry; 256] = make_octet_table();
const _: () = assert!(std::mem::size_of::<[OctetEntry; 256]>() == 1024);

/// # Safety
/// `ptr` must point to at least 15 contiguous writable bytes.
#[inline(always)]
pub unsafe fn fast_write_ipv4_ptr(mut ptr: *mut u8, ip: u32) -> usize {
    // SAFETY: Caller guarantees >= 15 writable bytes; octet indices are masked to 0..=255.
    unsafe {
        let start = ptr;
        let e0 = OCTET_TABLE.get_unchecked((ip >> 24) as usize);
        core::ptr::copy_nonoverlapping(e0.bytes.as_ptr(), ptr, 3);
        ptr = ptr.add(e0.len as usize);

        *ptr = b'.';
        let e1 = OCTET_TABLE.get_unchecked(((ip >> 16) & 0xFF) as usize);
        core::ptr::copy_nonoverlapping(e1.bytes.as_ptr(), ptr.add(1), 3);
        ptr = ptr.add(1 + e1.len as usize);

        *ptr = b'.';
        let e2 = OCTET_TABLE.get_unchecked(((ip >> 8) & 0xFF) as usize);
        core::ptr::copy_nonoverlapping(e2.bytes.as_ptr(), ptr.add(1), 3);
        ptr = ptr.add(1 + e2.len as usize);

        *ptr = b'.';
        let e3 = OCTET_TABLE.get_unchecked((ip & 0xFF) as usize);
        core::ptr::copy_nonoverlapping(e3.bytes.as_ptr(), ptr.add(1), 3);
        ptr = ptr.add(1 + e3.len as usize);

        ptr as usize - start as usize
    }
}

#[inline(always)]
pub fn format_ipv4_bytes(ip: u32) -> ([u8; 15], usize) {
    let mut buf = [0u8; 15];
    // SAFETY: `buf` has 15 writable bytes.
    let len = unsafe { fast_write_ipv4_ptr(buf.as_mut_ptr(), ip) };
    (buf, len)
}

const fn make_hex_octet_table() -> [[u8; 2]; 256] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut table = [[0u8; 2]; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = [HEX[i >> 4], HEX[i & 0x0F]];
        i += 1;
    }
    table
}

pub const HEX_OCTET_TABLE: [[u8; 2]; 256] = make_hex_octet_table();
const _: () = assert!(std::mem::size_of::<[[u8; 2]; 256]>() == 512);

#[inline(always)]
unsafe fn fast_write_hextet_ptr(ptr: *mut u8, w: u16) -> usize {
    // SAFETY: Caller guarantees >= 4 writable bytes; indices are 0..=255.
    unsafe {
        if w < 16 {
            *ptr = HEX_OCTET_TABLE.get_unchecked(w as usize)[1];
            1
        } else if w < 256 {
            let h = HEX_OCTET_TABLE.get_unchecked(w as usize);
            core::ptr::copy_nonoverlapping(h.as_ptr(), ptr, 2);
            2
        } else if w < 4096 {
            let hi = HEX_OCTET_TABLE.get_unchecked((w >> 8) as usize);
            let lo = HEX_OCTET_TABLE.get_unchecked((w & 0xFF) as usize);
            *ptr = hi[1];
            core::ptr::copy_nonoverlapping(lo.as_ptr(), ptr.add(1), 2);
            3
        } else {
            let hi = HEX_OCTET_TABLE.get_unchecked((w >> 8) as usize);
            let lo = HEX_OCTET_TABLE.get_unchecked((w & 0xFF) as usize);
            core::ptr::copy_nonoverlapping(hi.as_ptr(), ptr, 2);
            core::ptr::copy_nonoverlapping(lo.as_ptr(), ptr.add(2), 2);
            4
        }
    }
}

/// # Safety
/// `ptr` must point to at least 39 contiguous writable bytes.
#[inline(always)]
pub unsafe fn fast_write_ipv6_ptr(mut ptr: *mut u8, ip: u128) -> usize {
    // SAFETY: Caller guarantees >= 39 writable bytes.
    unsafe {
        let start = ptr;
        let words = [
            (ip >> 112) as u16,
            (ip >> 96) as u16,
            (ip >> 80) as u16,
            (ip >> 64) as u16,
            (ip >> 48) as u16,
            (ip >> 32) as u16,
            (ip >> 16) as u16,
            ip as u16,
        ];

        let mut best_start = 8usize;
        let mut best_len = 0usize;
        let mut cur_start = 0usize;
        let mut cur_len = 0usize;

        let mut i = 0;
        while i < 8 {
            if words[i] == 0 {
                if cur_len == 0 {
                    cur_start = i;
                }
                cur_len += 1;
            } else if cur_len > 0 {
                if cur_len > best_len {
                    best_start = cur_start;
                    best_len = cur_len;
                }
                cur_len = 0;
            }
            i += 1;
        }
        if cur_len > best_len {
            best_start = cur_start;
            best_len = cur_len;
        }
        if best_len < 2 {
            best_start = 8;
            best_len = 0;
        }

        i = 0;
        while i < 8 {
            if i == best_start {
                *ptr = b':';
                *ptr.add(1) = b':';
                ptr = ptr.add(2);
                i += best_len;
                if i == 8 {
                    break;
                }
            } else if i > 0 && i != best_start + best_len {
                *ptr = b':';
                ptr = ptr.add(1);
            }
            ptr = ptr.add(fast_write_hextet_ptr(ptr, words[i]));
            i += 1;
        }

        ptr as usize - start as usize
    }
}

#[inline(always)]
pub fn format_ipv6_bytes(ip: u128) -> ([u8; 39], usize) {
    let mut buf = [0u8; 39];
    // SAFETY: `buf` has 39 writable bytes.
    let len = unsafe { fast_write_ipv6_ptr(buf.as_mut_ptr(), ip) };
    (buf, len)
}

/// # Safety
/// `ptr` must point to at least 45 contiguous writable bytes.
#[inline(always)]
pub unsafe fn fast_write_ip_ptr(ptr: *mut u8, ip: u128) -> usize {
    // SAFETY: Caller guarantees >= 45 writable bytes.
    unsafe {
        if (ip >> 32) == 0xFFFF {
            fast_write_ipv4_ptr(ptr, ip as u32)
        } else if ip == 1 {
            core::ptr::copy_nonoverlapping(b"::1".as_ptr(), ptr, 3);
            3
        } else if ip == 0 {
            core::ptr::copy_nonoverlapping(b"::".as_ptr(), ptr, 2);
            2
        } else {
            fast_write_ipv6_ptr(ptr, ip)
        }
    }
}

#[inline(always)]
pub fn format_ip_bytes(ip: u128) -> ([u8; 45], usize) {
    let mut buf = [0u8; 45];
    // SAFETY: `buf` has 45 writable bytes.
    let len = unsafe { fast_write_ip_ptr(buf.as_mut_ptr(), ip) };
    (buf, len)
}

#[inline(always)]
pub fn fast_write_ip(buf: &mut Vec<u8>, ip: u128) {
    buf.reserve(45);
    let cur = buf.len();
    // SAFETY: `buf` has >= 45 reserved writable bytes past `cur`.
    unsafe {
        let len = fast_write_ip_ptr(buf.as_mut_ptr().add(cur), ip);
        buf.set_len(cur + len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_codec_and_format() {
        let v4 = parse_ip_u128(b"192.168.1.42").unwrap();
        assert!(is_v4_u128(v4));
        assert_eq!(is_ipv4_mapped_u128(v4), Some(0xC0A8_012A));
        let mut out = Vec::new();
        fast_write_ip(&mut out, v4);
        assert_eq!(out, b"192.168.1.42");

        let v6 = parse_ip_u128(b"2001:db8::1").unwrap();
        assert!(!is_v4_u128(v6));
        out.clear();
        fast_write_ip(&mut out, v6);
        assert_eq!(out, b"2001:db8::1");

        out.clear();
        fast_write_ip(&mut out, 1);
        assert_eq!(out, b"::1");
        assert!(parse_ip_u128(b"not-an-ip").is_none());
    }
}
