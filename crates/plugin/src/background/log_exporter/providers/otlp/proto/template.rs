use aurora_observability::{TelemetryBatch, TelemetryRecord};

use crate::background::wire::{
    prefetch_telemetry_record, varint_len, write_varint, write_varint_ptr,
};

use super::super::OTLP_SCHEMA_URL;

#[inline(always)]
fn write_str_attribute(buf: &mut Vec<u8>, field_tag: u8, key_wire_bytes: &[u8], s: &[u8]) {
    let str_val_len = 1 + varint_len(s.len()) + s.len();
    let any_val_len = str_val_len;
    let kv_len = key_wire_bytes.len() + 1 + varint_len(any_val_len) + any_val_len;

    buf.push(field_tag);
    write_varint(buf, kv_len);
    buf.extend_from_slice(key_wire_bytes);
    buf.push(0x12);
    write_varint(buf, any_val_len);
    buf.push(0x0A);
    write_varint(buf, s.len());
    buf.extend_from_slice(s);
}

const SKELETON_INFO: &[u8] = b"\x10\x09\x1a\x04INFO\x2a\x11\x0a\x0fHTTP access log\x32\x30\x0a\x0arequest_id\x12\x22\x0a\x20";
const SKELETON_WARN: &[u8] = b"\x10\x0d\x1a\x04WARN\x2a\x11\x0a\x0fHTTP access log\x32\x30\x0a\x0arequest_id\x12\x22\x0a\x20";
const SKELETON_ERROR: &[u8] = b"\x10\x11\x1a\x05ERROR\x2a\x11\x0a\x0fHTTP access log\x32\x30\x0a\x0arequest_id\x12\x22\x0a\x20";

const PRE_HTTP_STATUS: &[u8] = b"\x32\x00\x0a\x19http.response.status_code\x12\x00\x18";
const PRE_DURATION_NS: &[u8] = b"\x32\x00\x0a\x0bduration_ns\x12\x00\x18";
const PRE_GW_DURATION_NS: &[u8] = b"\x32\x00\x0a\x13gateway_duration_ns\x12\x00\x18";
const PRE_UP_DURATION_NS: &[u8] = b"\x32\x00\x0a\x14upstream_duration_ns\x12\x00\x18";
const PRE_RESP_BODY_SIZE: &[u8] = b"\x32\x00\x0a\x17http.response.body.size\x12\x00\x18";
const PRE_REQ_BODY_SIZE: &[u8] = b"\x32\x00\x0a\x16http.request.body.size\x12\x00\x18";

const PRE_CLIENT_ADDR: &[u8] = b"\x32\x00\x0a\x0eclient.address\x12\x00\x0a\x00";

const MAX_LOG_RECORD_BYTES: usize = 1024;
const MAX_ROUTE_ATTR_BYTES: usize = 4096;

/// # Safety
///
/// `p` must point to writable buffer space of at least
/// `1 + varint_len(kv_len) + key_wire_bytes.len() + 1 + varint_len(any_val_len) + 1 + varint_len(s.len()) + s.len()` bytes.
#[inline(always)]
unsafe fn stamp_str_attribute(p: *mut u8, key_wire_bytes: &[u8], s: &[u8]) -> *mut u8 {
    let s_len = s.len();
    let any_val_len = 1 + varint_len(s_len) + s_len;
    let kv_len = key_wire_bytes.len() + 1 + varint_len(any_val_len) + any_val_len;

    // SAFETY: Caller guarantees sufficient trailing spare capacity in output buffer.
    unsafe {
        *p = 0x32;
        let mut cur = p.add(1);
        cur = cur.add(write_varint_ptr(cur, kv_len));
        core::ptr::copy_nonoverlapping(key_wire_bytes.as_ptr(), cur, key_wire_bytes.len());
        cur = cur.add(key_wire_bytes.len());
        *cur = 0x12;
        cur = cur.add(1);
        cur = cur.add(write_varint_ptr(cur, any_val_len));
        *cur = 0x0A;
        cur = cur.add(1);
        cur = cur.add(write_varint_ptr(cur, s_len));
        core::ptr::copy_nonoverlapping(s.as_ptr(), cur, s_len);
        cur.add(s_len)
    }
}

/// # Safety
///
/// `p` must point to writable buffer space of at least `prefix.len() + 10` bytes,
/// and `prefix` must have at least 2 bytes before its end with single-byte `kv_len` < 128.
#[inline(always)]
unsafe fn stamp_int_attribute(p: *mut u8, prefix: &[u8], val: u64) -> *mut u8 {
    // SAFETY: Caller guarantees writable capacity for `prefix` plus worst-case 10B u64 varint.
    unsafe {
        core::ptr::copy_nonoverlapping(prefix.as_ptr(), p, prefix.len());
        let kv_len_ptr = p.add(1);
        let any_val_len_ptr = p.add(prefix.len() - 2);
        let val_ptr = p.add(prefix.len());

        let v_len = if val < 0x80 {
            *val_ptr = val as u8;
            1
        } else if val < 0x4000 {
            *val_ptr = (val as u8 & 0x7F) | 0x80;
            *val_ptr.add(1) = (val >> 7) as u8;
            2
        } else {
            let mut v = val;
            let mut count = 0;
            while v >= 0x80 {
                *val_ptr.add(count) = (v as u8 & 0x7F) | 0x80;
                v >>= 7;
                count += 1;
            }
            *val_ptr.add(count) = v as u8;
            count + 1
        };

        *kv_len_ptr = (prefix.len() - 2 + v_len) as u8;
        *any_val_len_ptr = (1 + v_len) as u8;
        val_ptr.add(v_len)
    }
}

/// # Safety
///
/// `p` must point to writable buffer space of at least `PRE_CLIENT_ADDR.len() + 39` bytes.
#[inline(always)]
unsafe fn stamp_ip_attribute(p: *mut u8, peer_ip: u128) -> *mut u8 {
    // SAFETY: `format_ip_bytes` returns at most 39 IPv6 bytes; caller guarantees trailing spare capacity.
    unsafe {
        core::ptr::copy_nonoverlapping(PRE_CLIENT_ADDR.as_ptr(), p, PRE_CLIENT_ADDR.len());
        let kv_len_ptr = p.add(1);
        let any_val_len_ptr = p.add(19);
        let str_len_ptr = p.add(21);
        let ip_dest = p.add(22);

        let (ip_buf, ip_len) = aurora_engine::lut::ip::format_ip_bytes(peer_ip);
        core::ptr::copy_nonoverlapping(ip_buf.as_ptr(), ip_dest, ip_len);

        *kv_len_ptr = (20 + ip_len) as u8;
        *any_val_len_ptr = (2 + ip_len) as u8;
        *str_len_ptr = ip_len as u8;
        ip_dest.add(ip_len)
    }
}

pub(in crate::background::log_exporter::providers::otlp) struct OtlpProtoWireEnvelope {
    resource_wire: Vec<u8>,
    scope_wire: Vec<u8>,
}

impl OtlpProtoWireEnvelope {
    pub(in crate::background::log_exporter::providers::otlp) fn new(service_name: &str) -> Self {
        let mut resource_payload = Vec::new();
        write_str_attribute(
            &mut resource_payload,
            0x0A,
            b"\x0a\x0cservice.name",
            service_name.as_bytes(),
        );
        write_str_attribute(
            &mut resource_payload,
            0x0A,
            b"\x0a\x12telemetry.sdk.name",
            b"aurora-edge",
        );
        write_str_attribute(
            &mut resource_payload,
            0x0A,
            b"\x0a\x16telemetry.sdk.language",
            b"rust",
        );

        let mut resource_wire = Vec::new();
        resource_wire.push(0x0A);
        write_varint(&mut resource_wire, resource_payload.len());
        resource_wire.extend_from_slice(&resource_payload);
        resource_wire.push(0x1A);
        write_varint(&mut resource_wire, OTLP_SCHEMA_URL.len());
        resource_wire.extend_from_slice(OTLP_SCHEMA_URL);

        let scope_name = b"aurora.access_log";
        let version = env!("CARGO_PKG_VERSION").as_bytes();
        let mut scope_payload = Vec::new();
        scope_payload.push(0x0A);
        write_varint(&mut scope_payload, scope_name.len());
        scope_payload.extend_from_slice(scope_name);
        scope_payload.push(0x12);
        write_varint(&mut scope_payload, version.len());
        scope_payload.extend_from_slice(version);

        let mut scope_wire = Vec::new();
        scope_wire.push(0x0A);
        write_varint(&mut scope_wire, scope_payload.len());
        scope_wire.extend_from_slice(&scope_payload);
        scope_wire.push(0x1A);
        write_varint(&mut scope_wire, OTLP_SCHEMA_URL.len());
        scope_wire.extend_from_slice(OTLP_SCHEMA_URL);

        Self {
            resource_wire,
            scope_wire,
        }
    }

    #[inline(always)]
    fn encode_log_record_wire(&self, rec: &TelemetryRecord, out: &mut Vec<u8>) {
        let ts_nano = rec.ingress_time_nanos;
        let req_hi = rec.ingress_time_nanos;
        let req_lo = rec.request_id;

        aurora_engine::catalog::with_route_bytes(rec.route_id, |route_bytes| {
            let mut route_end = route_bytes.len().min(MAX_ROUTE_ATTR_BYTES);
            while route_end < route_bytes.len()
                && route_end > 0
                && (route_bytes[route_end] & 0xC0) == 0x80
            {
                route_end -= 1;
            }
            let route_slice = &route_bytes[..route_end];

            // QUIRK: Fixed 2-byte length varint placeholder after tag 0x12 requires rec_len < 16 KiB, enforced by capping route_slice at MAX_ROUTE_ATTR_BYTES (4096) alongside MAX_LOG_RECORD_BYTES (1024).
            out.reserve(MAX_LOG_RECORD_BYTES + route_slice.len());

            // SAFETY: Reserved MAX_LOG_RECORD_BYTES + route_slice.len() exceeds worst-case encoded record bytes.
            unsafe {
                let base_ptr = out.as_mut_ptr().add(out.len());
                let mut p = base_ptr;

                *p = 0x12;
                let len_ptr = p.add(1);
                p = p.add(3);
                let start_rec = p;

                #[cfg(target_arch = "x86_64")]
                {
                    use core::arch::x86_64::*;
                    *p = 0x09;
                    let ts_vec = _mm_set1_epi64x(ts_nano as i64);
                    _mm_storeu_si128(p.add(1) as *mut __m128i, ts_vec);
                    *p.add(9) = 0x59;
                    _mm_storeu_si64(p.add(10), ts_vec);
                    p = p.add(18);
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    *p = 0x09;
                    core::ptr::copy_nonoverlapping(ts_nano.to_le_bytes().as_ptr(), p.add(1), 8);
                    *p.add(9) = 0x59;
                    core::ptr::copy_nonoverlapping(ts_nano.to_le_bytes().as_ptr(), p.add(10), 8);
                    p = p.add(18);
                }

                let skeleton = if rec.http_status >= 500 {
                    SKELETON_ERROR
                } else if rec.http_status >= 400 {
                    SKELETON_WARN
                } else {
                    SKELETON_INFO
                };
                core::ptr::copy_nonoverlapping(skeleton.as_ptr(), p, skeleton.len());
                p = p.add(skeleton.len());

                let hex_bytes = aurora_engine::request_id::format_hex32_bytes(req_hi, req_lo);
                core::ptr::copy_nonoverlapping(hex_bytes.as_ptr(), p, 32);
                p = p.add(32);

                p = stamp_str_attribute(p, b"\x0a\x13http.request.method", rec.method.as_bytes());
                p = stamp_str_attribute(p, b"\x0a\x03url", rec.url().as_bytes());
                p = stamp_int_attribute(p, PRE_HTTP_STATUS, rec.http_status as u64);
                p = stamp_str_attribute(
                    p,
                    b"\x0a\x06source",
                    rec.response_source.as_str().as_bytes(),
                );
                p = stamp_int_attribute(p, PRE_DURATION_NS, rec.duration_ns);
                p = stamp_int_attribute(p, PRE_GW_DURATION_NS, rec.gateway_duration_ns);
                p = stamp_int_attribute(p, PRE_UP_DURATION_NS, rec.upstream_duration_ns);
                p = stamp_int_attribute(p, PRE_RESP_BODY_SIZE, rec.bytes_tx as u64);
                p = stamp_int_attribute(p, PRE_REQ_BODY_SIZE, rec.bytes_rx as u64);
                p = stamp_str_attribute(p, b"\x0a\x0ahttp.route", route_slice);
                p = stamp_ip_attribute(p, rec.peer_ip);

                let rec_len = p as usize - start_rec as usize;
                *len_ptr = (rec_len as u8 & 0x7F) | 0x80;
                *len_ptr.add(1) = (rec_len >> 7) as u8;

                let written = p as usize - base_ptr as usize;
                out.set_len(out.len() + written);
            }
        });
    }

    #[inline(always)]
    pub(in crate::background::log_exporter::providers::otlp) fn format_records_wire(
        &self,
        batches: &[TelemetryBatch],
        records_buf: &mut Vec<u8>,
        out: &mut Vec<u8>,
    ) -> usize {
        records_buf.clear();
        out.clear();

        let total_recs: usize = batches.iter().map(|b| b.len()).sum();
        if total_recs == 0 {
            return 0;
        }

        records_buf.reserve(total_recs * 480);

        for batch in batches {
            let recs = batch.as_ref();
            for (idx, rec) in recs.iter().enumerate() {
                prefetch_telemetry_record(recs, idx + 4);
                self.encode_log_record_wire(rec, records_buf);
            }
        }

        let scope_payload_len = self.scope_wire.len() + records_buf.len();
        let scope_msg_header_len = 1 + varint_len(scope_payload_len);
        let res_payload_len = self.resource_wire.len() + scope_msg_header_len + scope_payload_len;
        let total_root_len = 1 + varint_len(res_payload_len) + res_payload_len;
        out.reserve(total_root_len);

        out.push(0x0A);
        write_varint(out, res_payload_len);
        out.extend_from_slice(&self.resource_wire);
        out.push(0x12);
        write_varint(out, scope_payload_len);
        out.extend_from_slice(&self.scope_wire);
        out.extend_from_slice(records_buf);

        total_recs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;
    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use prost_otlp::Message;

    #[test]
    fn encode_proto() {
        let _lock = crate::background::TEST_ROUTE_CATALOG_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let route_cat =
            aurora_engine::catalog::RouteCatalog::build(["health-check", "orders-api"]);
        aurora_engine::catalog::set_global_route_catalog(route_cat);

        let envelope = OtlpProtoWireEnvelope::new("edge-prod");
        let mut rec = TelemetryRecord::zeroed();
        rec.request_id = 0x4bf9_2f35_77b3_4da6;
        rec.ingress_time_nanos = 1_710_000_000_000_000_000;
        rec.duration_ns = 2500;
        rec.gateway_duration_ns = 500;
        rec.upstream_duration_ns = 2000;
        rec.peer_ip = aurora_engine::lut::ip::encode_ip_u128("192.168.1.50".parse().unwrap());
        rec.bytes_rx = 100;
        rec.bytes_tx = 200;
        rec.route_id = 1;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;

        let batches = vec![TelemetryBatch::from_arc(Arc::from(vec![rec]))];
        let mut records_buf = Vec::new();
        let mut out = Vec::new();

        let count = envelope.format_records_wire(&batches, &mut records_buf, &mut out);
        assert_eq!(count, 1);
        assert!(!out.is_empty());
        assert_eq!(out[0], 0x0A);
        assert!(!out.windows(5).any(|w| w == b"velda"));

        let official = ExportLogsServiceRequest::decode(&out[..])
            .expect("Must decode cleanly against official OpenTelemetry proto schema");
        assert_eq!(official.resource_logs.len(), 1);
        let res_logs = &official.resource_logs[0];
        assert_eq!(res_logs.schema_url, "https://opentelemetry.io/schemas/1.26.0");
        let off_res = res_logs.resource.as_ref().unwrap();
        assert_eq!(off_res.attributes.len(), 3);
        assert_eq!(off_res.attributes[0].key, "service.name");
        assert_eq!(
            off_res.attributes[0].value.as_ref().unwrap().value,
            Some(Value::StringValue("edge-prod".into()))
        );
        assert_eq!(off_res.attributes[1].key, "telemetry.sdk.name");
        assert_eq!(
            off_res.attributes[1].value.as_ref().unwrap().value,
            Some(Value::StringValue("aurora-edge".into()))
        );
        assert_eq!(off_res.attributes[2].key, "telemetry.sdk.language");
        let scope_logs = &res_logs.scope_logs[0];
        let off_scope = scope_logs.scope.as_ref().unwrap();
        assert_eq!(off_scope.name, "aurora.access_log");
        assert_eq!(off_scope.version, env!("CARGO_PKG_VERSION"));

        let off_rec = &scope_logs.log_records[0];
        assert_eq!(off_rec.time_unix_nano, 1_710_000_000_000_000_000);
        assert_eq!(off_rec.observed_time_unix_nano, 1_710_000_000_000_000_000);
        assert_eq!(off_rec.severity_number, 9);
        assert_eq!(off_rec.severity_text, "INFO");
        assert_eq!(
            off_rec.body.as_ref().and_then(|b| b.value.as_ref()),
            Some(&Value::StringValue("HTTP access log".into()))
        );
        assert_eq!(off_rec.attributes.len(), 12);
        assert_eq!(off_rec.attributes[0].key, "request_id");
        assert_eq!(
            off_rec.attributes[0].value.as_ref().and_then(|v| v.value.as_ref()),
            Some(&Value::StringValue("17bb23f0a5eb00004bf92f3577b34da6".into()))
        );
        assert_eq!(off_rec.attributes[1].key, "http.request.method");
        assert_eq!(off_rec.attributes[2].key, "url");
        assert_eq!(off_rec.attributes[3].key, "http.response.status_code");
        assert_eq!(off_rec.attributes[4].key, "source");
        assert_eq!(off_rec.attributes[10].key, "http.route");
        assert_eq!(
            off_rec.attributes[10].value.as_ref().unwrap().value,
            Some(Value::StringValue("orders-api".into()))
        );
    }
}
