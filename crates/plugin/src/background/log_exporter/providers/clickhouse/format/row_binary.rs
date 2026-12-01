//! ClickHouse RowBinary Format Serializer (`clickhouse_log_shipper::format::row_binary`).
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────────────────────────┐
//! │                    CLICKHOUSE ROWBINARY SERIALIZER SPECIFICATION                         │
//! ├────────────────────┬───────────────┬──────────────────────┬──────────────┬───────────────┤
//! │ Record Field       │ Wire Layout   │ Encoding Type        │ Wire Size    │ Stamping      │
//! ├────────────────────┼───────────────┼──────────────────────┼──────────────┼───────────────┤
//! │ ingress_time_nanos │ DateTime64(9) │ UInt64 LE            │ 8 bytes      │ write_unalign │
//! │ request_id         │ UInt64 LE     │ Binary Integer       │ 8 bytes      │ write_unalign │
//! │ duration_ns        │ UInt64 LE     │ Binary Integer       │ 8 bytes      │ write_unalign │
//! │ gateway_duration_ns│ UInt64 LE     │ Binary Integer       │ 8 bytes      │ write_unalign │
//! │ upstream_duration_n│ UInt64 LE     │ Binary Integer       │ 8 bytes      │ write_unalign │
//! │ peer_ip            │ String        │ 1B len + ASCII       │ 4..=40 bytes │ ip_ptr        │
//! │ route_id/http_stat │ Packed 2xU16  │ Binary Integer       │ 4 bytes      │ Packed 32b    │
//! │ source             │ String        │ 1B len + ASCII       │ 8..=9 bytes  │ fixed_str_ptr │
//! │ method             │ String        │ 1B len + ASCII       │ 4..=8 bytes  │ fixed_str_ptr │
//! │ url                │ String        │ Varint + ASCII       │ N + 1..5 B   │ leb128 + copy │
//! │ bytes_rx / tx      │ Packed 2xU32  │ Binary Integer       │ 8 bytes      │ Packed 64b    │
//! └────────────────────┴───────────────┴──────────────────────┴──────────────┴───────────────┘
//! ```
//!
//! # ClickHouse RowBinary Specification
//! - Integers: Little-endian primitive bytes (`to_le_bytes()`).
//! - Strings: Unsigned LEB128 varint byte length prefix followed by raw payload bytes (zero terminator).
//! - Zero heap allocation per record: Uses core-local pre-reserved buffers and direct pointer stamping.

use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_observability::{TelemetryBatch, TelemetryRecord};

/// Upper bound of one RowBinary row (184 B URL + IPv6 + enum names + 2 B packed over-store).
const MAX_ROW_BYTES: usize = 512;

/// Writes unsigned LEB128 variable-length integer (ClickHouse string length prefix).
#[inline(always)]
pub fn write_leb128_varint(buf: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        buf.push((value as u8 & 0x7F) | 0x80);
        value >>= 7;
    }
    buf.push(value as u8);
}

/// Writes unsigned LEB128 varint directly to `ptr`, returning number of bytes written.
///
/// # Safety
/// `ptr` must point to a buffer with at least 5 writable bytes.
#[inline(always)]
pub(crate) unsafe fn write_leb128_varint_ptr(mut ptr: *mut u8, mut value: usize) -> usize {
    unsafe {
        let start = ptr;
        while value >= 0x80 {
            *ptr = (value as u8 & 0x7F) | 0x80;
            ptr = ptr.add(1);
            value >>= 7;
        }
        *ptr = value as u8;
        ptr = ptr.add(1);
        ptr as usize - start as usize
    }
}

/// Writes a string slice (< 128 bytes) with ClickHouse RowBinary 1-byte LEB128 varint length prefix.
///
/// Directly writes `*ptr = s.len() as u8`, then copies payload bytes from `s`.
/// Designed for Core vocabulary enums whose ASCII representation never exceeds 127 bytes.
/// Returns total bytes written (`1 + s.len()`).
///
/// # Safety
/// `ptr` must point to a buffer with at least `1 + s.len()` writable bytes.
#[inline(always)]
pub(crate) unsafe fn write_fixed_str_ptr(ptr: *mut u8, s: &[u8]) -> usize {
    unsafe {
        *ptr = s.len() as u8;
        core::ptr::copy_nonoverlapping(s.as_ptr(), ptr.add(1), s.len());
        1 + s.len()
    }
}

/// Encodes batches of [`TelemetryRecord`] into ClickHouse RowBinary format.
///
/// Appends binary records directly into `out` buffer using direct pointer stamping
/// and Core vocabulary framing, eliminating per-field capacity checks and reallocation branching.
/// Employs `_MM_HINT_T1` prefetching to keep the record batch in L2 without polluting L1d cache.
/// Returns the number of records serialized into `out`.
#[inline(never)]
pub fn format_row_binary(batches: &[TelemetryBatch], out: &mut Vec<u8>) -> usize {
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    out.reserve(total_recs * 256);
    let mut serialized_count = 0;

    for batch in batches {
        let recs = batch.as_ref();
        for (idx, rec) in recs.iter().enumerate() {
            #[cfg(target_arch = "x86_64")]
            if idx + 4 < recs.len() {
                unsafe {
                    use core::arch::x86_64::*;
                    let next_rec =
                        recs.get_unchecked(idx + 4) as *const TelemetryRecord as *const i8;
                    _mm_prefetch(next_rec, _MM_HINT_T1);
                    _mm_prefetch(next_rec.add(64), _MM_HINT_T1);
                    _mm_prefetch(next_rec.add(128), _MM_HINT_T1);
                    _mm_prefetch(next_rec.add(192), _MM_HINT_T1);
                }
            }

            serialized_count += 1;

            // Per-row capacity guard: worst case row is ~380 B (184 B URL + IPv6 + enum names)
            // plus the 2-byte over-store of the packed u64 at field 7..9.
            out.reserve(MAX_ROW_BYTES);

            unsafe {
                let base_ptr = out.as_mut_ptr();
                let mut ptr = base_ptr.add(out.len());

                // 1. timestamp (DateTime64(9): UInt64 LE, 8B)
                core::ptr::write_unaligned(ptr as *mut u64, rec.ingress_time_nanos.to_le());
                ptr = ptr.add(8);

                // 2. request_id (UInt64 LE, 8B)
                core::ptr::write_unaligned(ptr as *mut u64, rec.request_id.to_le());
                ptr = ptr.add(8);

                // 3. duration_ns (UInt64 LE, 8B)
                core::ptr::write_unaligned(ptr as *mut u64, rec.duration_ns.to_le());
                ptr = ptr.add(8);

                // 4. gateway_duration_ns (UInt64 LE, 8B)
                core::ptr::write_unaligned(ptr as *mut u64, rec.gateway_duration_ns.to_le());
                ptr = ptr.add(8);

                // 5. upstream_duration_ns (UInt64 LE, 8B)
                core::ptr::write_unaligned(ptr as *mut u64, rec.upstream_duration_ns.to_le());
                ptr = ptr.add(8);

                // 6. peer_ip (String: 1B varint len + ASCII IP bytes)
                let ip_len = fast_write_ip_ptr(ptr.add(1), rec.peer_ip);
                *ptr = ip_len as u8;
                ptr = ptr.add(1 + ip_len);

                // 7, 8. route_id (2B) + http_status (2B) = 4B packed
                let route_status = (rec.route_id as u32) | ((rec.http_status as u32) << 16);
                core::ptr::write_unaligned(ptr as *mut u32, route_status.to_le());
                ptr = ptr.add(4);

                // 9. source (ResponseSource)
                ptr = ptr.add(write_fixed_str_ptr(ptr, rec.response_source.as_str().as_bytes()));

                // 10. method (HttpMethod)
                ptr = ptr.add(write_fixed_str_ptr(ptr, rec.method.as_bytes()));

                // 11. url (String: varint len + raw bytes)
                let url = rec.url().as_bytes();
                let v_len = write_leb128_varint_ptr(ptr, url.len());
                ptr = ptr.add(v_len);
                core::ptr::copy_nonoverlapping(url.as_ptr(), ptr, url.len());
                ptr = ptr.add(url.len());

                // 12 & 13. bytes_rx + bytes_tx (Packed 2x UInt32 into single 64-bit store, 8B)
                let bytes_rx_tx = (rec.bytes_rx as u64) | ((rec.bytes_tx as u64) << 32);
                core::ptr::write_unaligned(ptr as *mut u64, bytes_rx_tx.to_le());
                ptr = ptr.add(8);

                out.set_len(ptr as usize - base_ptr as usize);
            }
        }
    }

    serialized_count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};

    fn make_test_record() -> TelemetryRecord {
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_732_011_000_123_456_789;
        rec.request_id = 987654321;
        rec.duration_ns = 250_000;
        rec.gateway_duration_ns = 50_000;
        rec.upstream_duration_ns = 200_000;
        // IPv4-mapped IPv6: 192.168.1.100 -> (192<<24 | 168<<16 | 1<<8 | 100) = 0xC0A80164
        rec.peer_ip = 0x0000_0000_0000_0000_0000_FFFF_C0A8_0164;
        rec.route_id = 42;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.bytes_rx = 128;
        rec.bytes_tx = 4096;
        rec.set_url("/api/v1/orders?id=123");
        rec
    }

    #[test]
    fn test_row_binary_serialization() {
        let rec = make_test_record();
        let batch = TelemetryBatch::from_arc(Arc::new([rec]));
        let mut out = Vec::new();

        let count = format_row_binary(&[batch], &mut out);
        assert_eq!(count, 1);
        assert!(!out.is_empty());

        let mut offset = 0;

        // 1. timestamp: u64 LE
        let ts = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
        assert_eq!(ts, 1_732_011_000_123_456_789);
        offset += 8;

        // 2. request_id: u64 LE
        let req_id = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
        assert_eq!(req_id, 987654321);
        offset += 8;

        // 3. duration_ns: u64 LE
        let dur = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
        assert_eq!(dur, 250_000);
        offset += 8;

        // 4. gateway_duration_ns: u64 LE
        let gw_dur = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
        assert_eq!(gw_dur, 50_000);
        offset += 8;

        // 5. upstream_duration_ns: u64 LE
        let up_dur = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
        assert_eq!(up_dur, 200_000);
        offset += 8;

        // 6. peer_ip: varint len + string
        let ip_len = out[offset] as usize;
        offset += 1;
        let peer_ip_str = std::str::from_utf8(&out[offset..offset + ip_len]).unwrap();
        assert_eq!(peer_ip_str, "192.168.1.100");
        offset += ip_len;

        // 7. route_id: u16 LE
        let route = u16::from_le_bytes(out[offset..offset + 2].try_into().unwrap());
        assert_eq!(route, 42);
        offset += 2;

        // 8. http_status: u16 LE
        let http_status = u16::from_le_bytes(out[offset..offset + 2].try_into().unwrap());
        assert_eq!(http_status, 200);
        offset += 2;

        // 9. source
        let src_len = out[offset] as usize;
        offset += 1;
        let src_str = std::str::from_utf8(&out[offset..offset + src_len]).unwrap();
        assert_eq!(src_str, "upstream");
        offset += src_len;

        // 10. method
        let meth_len = out[offset] as usize;
        offset += 1;
        let meth_str = std::str::from_utf8(&out[offset..offset + meth_len]).unwrap();
        assert_eq!(meth_str, HttpMethod::Get.as_str());
        offset += meth_len;

        // 11. url
        let url_len = out[offset] as usize;
        offset += 1;
        let url_str = std::str::from_utf8(&out[offset..offset + url_len]).unwrap();
        assert_eq!(url_str, "/api/v1/orders?id=123");
        offset += url_len;

        // 12 & 13. bytes_rx & bytes_tx
        let bytes_rx = u32::from_le_bytes(out[offset..offset + 4].try_into().unwrap());
        assert_eq!(bytes_rx, 128);
        offset += 4;
        let bytes_tx = u32::from_le_bytes(out[offset..offset + 4].try_into().unwrap());
        assert_eq!(bytes_tx, 4096);
        offset += 4;
        assert_eq!(offset, out.len());
    }

    #[test]
    fn test_row_binary_full_serialization() {
        let mut ok_rec = make_test_record();
        ok_rec.request_id = 1;
        ok_rec.http_status = 200;

        let mut err_rec = make_test_record();
        err_rec.request_id = 2;
        err_rec.http_status = 502;
        err_rec.response_source = ResponseSource::Gateway;

        let batch = TelemetryBatch::from_arc(Arc::new([ok_rec, err_rec]));
        let mut out = Vec::new();

        let count = format_row_binary(std::slice::from_ref(&batch), &mut out);
        assert_eq!(count, 2);
        assert!(!out.is_empty());
    }
}
