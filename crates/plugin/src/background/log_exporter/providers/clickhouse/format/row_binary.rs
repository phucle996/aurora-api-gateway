//! ClickHouse RowBinary Format Serializer (`clickhouse_log_shipper::format::row_binary`).
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────────────────────────┐
//! │                    CLICKHOUSE ROWBINARY SERIALIZER SPECIFICATION                         │
//! ├────────────────────┬──────────────────────┬───────────────────────┬────────┬─────────────┤
//! │ Record Field       │ Wire Layout          │ Encoding Type         │ Size   │ Stamping    │
//! ├────────────────────┼──────────────────────┼───────────────────────┼────────┼─────────────┤
//! │ timestamp          │ DateTime64(9)        │ Int64 LE              │ 8 B    │ write_unali │
//! │ request_id         │ FixedString(32)      │ 32 ASCII hex (no len) │ 32 B   │ copy_nonovl │
//! │ duration_ns        │ UInt64               │ Binary Integer LE     │ 8 B    │ write_unali │
//! │ gateway_duration_ns│ UInt64               │ Binary Integer LE     │ 8 B    │ write_unali │
//! │ upstream_duration_n│ UInt64               │ Binary Integer LE     │ 8 B    │ write_unali │
//! │ peer_ip            │ String               │ 1B len + ASCII        │ 4..40B │ ip_ptr      │
//! │ route              │ LowCardinality(Str)  │ Varint + UTF-8        │ N+1..5 │ leb128+copy │
//! │ http_status        │ UInt16               │ Binary Integer LE     │ 2 B    │ write_unali │
//! │ source             │ LowCardinality(Str)  │ 1B len + ASCII        │ 8..9 B │ fixed_str   │
//! │ method             │ LowCardinality(Str)  │ 1B len + ASCII        │ 4..8 B │ fixed_str   │
//! │ url                │ String               │ Varint + ASCII        │ N+1..5 │ leb128+copy │
//! │ bytes_rx / tx      │ Packed 2xUInt32      │ Binary Integer LE     │ 8 B    │ Packed 64b  │
//! └────────────────────┴──────────────────────┴───────────────────────┴────────┴─────────────┘
//! ```
//!
//! # ClickHouse RowBinary Specification
//! - Integers: Little-endian primitive bytes (`to_le_bytes()`).
//! - Strings: Unsigned LEB128 varint byte length prefix followed by raw payload bytes (zero terminator).
//! - Zero heap allocation per record: Uses core-local pre-reserved buffers and direct pointer stamping.

use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_engine::request_id::format_hex32_bytes;
use aurora_observability::{TelemetryBatch, TelemetryRecord};

/// Upper bound of one RowBinary row excluding `route` bytes (fixed scalars, 32B hex, IPv6, enums, 184B URL).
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

            aurora_engine::catalog::with_route_bytes(rec.route_id, |route_bytes| {
                // Reserve per-row capacity including dynamic `route_bytes` and its LEB128 varint length before taking raw pointers.
                out.reserve(MAX_ROW_BYTES + route_bytes.len() + 5);

                unsafe {
                    let base_ptr = out.as_mut_ptr();
                    let mut ptr = base_ptr.add(out.len());

                    // 1. timestamp (DateTime64(9): Int64 LE ticks, 8B)
                    core::ptr::write_unaligned(
                        ptr as *mut i64,
                        (rec.ingress_time_nanos as i64).to_le(),
                    );
                    ptr = ptr.add(8);

                    // 2. request_id (FixedString(32): 32 lowercase hex ASCII bytes, no length prefix)
                    let req_hex = format_hex32_bytes(rec.ingress_time_nanos, rec.request_id);
                    core::ptr::copy_nonoverlapping(req_hex.as_ptr(), ptr, 32);
                    ptr = ptr.add(32);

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

                    // 7. route (LowCardinality(String): LEB128 varint len + UTF-8 bytes)
                    let r_vlen = write_leb128_varint_ptr(ptr, route_bytes.len());
                    ptr = ptr.add(r_vlen);
                    core::ptr::copy_nonoverlapping(route_bytes.as_ptr(), ptr, route_bytes.len());
                    ptr = ptr.add(route_bytes.len());

                    // 8. http_status (UInt16 LE, 2B)
                    core::ptr::write_unaligned(ptr as *mut u16, rec.http_status.to_le());
                    ptr = ptr.add(2);

                    // 9. source (ResponseSource)
                    ptr = ptr.add(write_fixed_str_ptr(
                        ptr,
                        rec.response_source.as_str().as_bytes(),
                    ));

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
            });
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
        rec.route_id = 0;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.bytes_rx = 128;
        rec.bytes_tx = 4096;
        rec.set_url("/api/v1/orders?id=123");
        rec
    }

    fn read_leb128(buf: &[u8], offset: &mut usize) -> usize {
        let mut val = 0usize;
        let mut shift = 0u32;
        loop {
            let b = buf[*offset];
            *offset += 1;
            val |= ((b & 0x7F) as usize) << shift;
            if b & 0x80 == 0 {
                return val;
            }
            shift += 7;
        }
    }

    #[test]
    fn test_row_binary_serialization() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat =
            aurora_engine::catalog::RouteCatalog::build(["route-orders", "route-health"]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let rec = make_test_record();
        let mut unmatched_rec = make_test_record();
        unmatched_rec.route_id = aurora_engine::UNMATCHED_ROUTE_ID;
        unmatched_rec.http_status = 404;

        let batch = TelemetryBatch::from_arc(Arc::new([rec, unmatched_rec]));
        let mut out = Vec::new();

        let count = format_row_binary(&[batch], &mut out);
        assert_eq!(count, 2);
        assert!(!out.is_empty());

        let mut offset = 0;
        let expected_routes = ["route-orders", "unmatched"];
        let expected_statuses = [200u16, 404u16];

        for i in 0..2 {
            // 1. timestamp: i64 LE
            let ts = i64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
            assert_eq!(ts, 1_732_011_000_123_456_789);
            offset += 8;

            // 2. request_id: FixedString(32) hex ASCII (no length prefix)
            let expected_req_id = format!(
                "{:032x}",
                ((1_732_011_000_123_456_789u128) << 64) | (987654321u128)
            );
            let req_id_str = std::str::from_utf8(&out[offset..offset + 32]).unwrap();
            assert_eq!(req_id_str, expected_req_id);
            offset += 32;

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
            let ip_len = read_leb128(&out, &mut offset);
            let peer_ip_str = std::str::from_utf8(&out[offset..offset + ip_len]).unwrap();
            assert_eq!(peer_ip_str, "192.168.1.100");
            offset += ip_len;

            // 7. route: varint len + string
            let route_len = read_leb128(&out, &mut offset);
            let route_str = std::str::from_utf8(&out[offset..offset + route_len]).unwrap();
            assert_eq!(route_str, expected_routes[i]);
            offset += route_len;

            // 8. http_status: u16 LE
            let http_status = u16::from_le_bytes(out[offset..offset + 2].try_into().unwrap());
            assert_eq!(http_status, expected_statuses[i]);
            offset += 2;

            // 9. source
            let src_len = read_leb128(&out, &mut offset);
            let src_str = std::str::from_utf8(&out[offset..offset + src_len]).unwrap();
            assert_eq!(src_str, "upstream");
            offset += src_len;

            // 10. method
            let meth_len = read_leb128(&out, &mut offset);
            let meth_str = std::str::from_utf8(&out[offset..offset + meth_len]).unwrap();
            assert_eq!(meth_str, HttpMethod::Get.as_str());
            offset += meth_len;

            // 11. url
            let url_len = read_leb128(&out, &mut offset);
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
        }
        assert_eq!(offset, out.len());
    }

    #[test]
    fn test_row_binary_full_serialization() {
        let _lock = crate::background::log_exporter::providers::otlp::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat =
            aurora_engine::catalog::RouteCatalog::build(["route-orders", "route-health"]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let mut ok_rec = make_test_record();
        ok_rec.request_id = 1;
        ok_rec.http_status = 200;

        let mut err_rec = make_test_record();
        err_rec.request_id = 2;
        err_rec.route_id = 1;
        err_rec.http_status = 502;
        err_rec.response_source = ResponseSource::Gateway;

        let batch = TelemetryBatch::from_arc(Arc::new([ok_rec, err_rec]));
        let mut out = Vec::new();

        let count = format_row_binary(std::slice::from_ref(&batch), &mut out);
        assert_eq!(count, 2);
        assert!(!out.is_empty());
    }
}
