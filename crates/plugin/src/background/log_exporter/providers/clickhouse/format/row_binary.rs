use aurora_engine::lut::ip::fast_write_ip_ptr;
use aurora_engine::request_id::format_hex32_bytes;
use aurora_observability::TelemetryBatch;

use crate::background::wire::{prefetch_telemetry_record, write_varint_ptr};

const MAX_ROW_BYTES: usize = 512;

/// # Safety
///
/// Caller must ensure `ptr` is valid for writes of at least `1 + s.len()` bytes.
#[inline(always)]
unsafe fn write_fixed_str_ptr(ptr: *mut u8, s: &[u8]) -> usize {
    // SAFETY: caller reserved `1 + s.len()` bytes at `ptr`.
    unsafe {
        *ptr = s.len() as u8;
        core::ptr::copy_nonoverlapping(s.as_ptr(), ptr.add(1), s.len());
        1 + s.len()
    }
}

#[inline(never)]
pub(in crate::background::log_exporter) fn format_row_binary(
    batches: &[TelemetryBatch],
    out: &mut Vec<u8>,
) -> usize {
    let total_recs: usize = batches.iter().map(|b| b.len()).sum();
    out.reserve(total_recs * 256);
    let mut serialized_count = 0;

    for batch in batches {
        let recs = batch.as_ref();
        for (idx, rec) in recs.iter().enumerate() {
            prefetch_telemetry_record(recs, idx);
            serialized_count += 1;

            aurora_engine::catalog::with_route_bytes(rec.route_id, |route_bytes| {
                out.reserve(MAX_ROW_BYTES + route_bytes.len() + 10);

                // SAFETY: `out` has reserved `MAX_ROW_BYTES + route_bytes.len() + 10` writable bytes beyond `out.len()`, covering all scalars, 10-byte max LEB128 varint, and payload bytes.
                unsafe {
                    let base_ptr = out.as_mut_ptr();
                    let mut ptr = base_ptr.add(out.len());

                    core::ptr::write_unaligned(
                        ptr as *mut i64,
                        (rec.ingress_time_nanos as i64).to_le(),
                    );
                    ptr = ptr.add(8);

                    let req_hex = format_hex32_bytes(rec.ingress_time_nanos, rec.request_id);
                    core::ptr::copy_nonoverlapping(req_hex.as_ptr(), ptr, 32);
                    ptr = ptr.add(32);

                    core::ptr::write_unaligned(ptr as *mut u64, rec.duration_ns.to_le());
                    ptr = ptr.add(8);

                    core::ptr::write_unaligned(ptr as *mut u64, rec.gateway_duration_ns.to_le());
                    ptr = ptr.add(8);

                    core::ptr::write_unaligned(ptr as *mut u64, rec.upstream_duration_ns.to_le());
                    ptr = ptr.add(8);

                    let ip_len = fast_write_ip_ptr(ptr.add(1), rec.peer_ip);
                    *ptr = ip_len as u8;
                    ptr = ptr.add(1 + ip_len);

                    let r_vlen = write_varint_ptr(ptr, route_bytes.len());
                    ptr = ptr.add(r_vlen);
                    core::ptr::copy_nonoverlapping(route_bytes.as_ptr(), ptr, route_bytes.len());
                    ptr = ptr.add(route_bytes.len());

                    core::ptr::write_unaligned(ptr as *mut u16, rec.http_status.to_le());
                    ptr = ptr.add(2);

                    ptr = ptr.add(write_fixed_str_ptr(
                        ptr,
                        rec.response_source.as_str().as_bytes(),
                    ));

                    ptr = ptr.add(write_fixed_str_ptr(ptr, rec.method.as_bytes()));

                    let url = rec.url().as_bytes();
                    let v_len = write_varint_ptr(ptr, url.len());
                    ptr = ptr.add(v_len);
                    core::ptr::copy_nonoverlapping(url.as_ptr(), ptr, url.len());
                    ptr = ptr.add(url.len());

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
    use aurora_engine::HttpMethod;
    use aurora_observability::{ResponseSource, TelemetryRecord};
    use std::sync::Arc;

    fn make_test_record() -> TelemetryRecord {
        let mut rec = TelemetryRecord::zeroed();
        rec.ingress_time_nanos = 1_732_011_000_123_456_789;
        rec.request_id = 987654321;
        rec.duration_ns = 250_000;
        rec.gateway_duration_ns = 50_000;
        rec.upstream_duration_ns = 200_000;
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
    fn format_row_binary_test() {
        let _lock = crate::background::TEST_ROUTE_CATALOG_MUTEX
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
            let ts = i64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
            assert_eq!(ts, 1_732_011_000_123_456_789);
            offset += 8;

            let expected_req_id = format!(
                "{:032x}",
                ((1_732_011_000_123_456_789u128) << 64) | (987654321u128)
            );
            let req_id_str = std::str::from_utf8(&out[offset..offset + 32]).unwrap();
            assert_eq!(req_id_str, expected_req_id);
            offset += 32;

            let dur = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
            assert_eq!(dur, 250_000);
            offset += 8;

            let gw_dur = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
            assert_eq!(gw_dur, 50_000);
            offset += 8;

            let up_dur = u64::from_le_bytes(out[offset..offset + 8].try_into().unwrap());
            assert_eq!(up_dur, 200_000);
            offset += 8;

            let ip_len = read_leb128(&out, &mut offset);
            let peer_ip_str = std::str::from_utf8(&out[offset..offset + ip_len]).unwrap();
            assert_eq!(peer_ip_str, "192.168.1.100");
            offset += ip_len;

            let route_len = read_leb128(&out, &mut offset);
            let route_str = std::str::from_utf8(&out[offset..offset + route_len]).unwrap();
            assert_eq!(route_str, expected_routes[i]);
            offset += route_len;

            let http_status = u16::from_le_bytes(out[offset..offset + 2].try_into().unwrap());
            assert_eq!(http_status, expected_statuses[i]);
            offset += 2;

            let src_len = read_leb128(&out, &mut offset);
            let src_str = std::str::from_utf8(&out[offset..offset + src_len]).unwrap();
            assert_eq!(src_str, "upstream");
            offset += src_len;

            let meth_len = read_leb128(&out, &mut offset);
            let meth_str = std::str::from_utf8(&out[offset..offset + meth_len]).unwrap();
            assert_eq!(meth_str, HttpMethod::Get.as_str());
            offset += meth_len;

            let url_len = read_leb128(&out, &mut offset);
            let url_str = std::str::from_utf8(&out[offset..offset + url_len]).unwrap();
            assert_eq!(url_str, "/api/v1/orders?id=123");
            offset += url_len;

            let bytes_rx = u32::from_le_bytes(out[offset..offset + 4].try_into().unwrap());
            assert_eq!(bytes_rx, 128);
            offset += 4;
            let bytes_tx = u32::from_le_bytes(out[offset..offset + 4].try_into().unwrap());
            assert_eq!(bytes_tx, 4096);
            offset += 4;
        }
        assert_eq!(offset, out.len());
    }
}
