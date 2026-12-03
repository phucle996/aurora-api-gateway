use aurora_observability::TelemetryRecord;

const BINARY_HEADER_LEN: usize = core::mem::offset_of!(TelemetryRecord, url_bytes);

#[inline]
pub(in crate::background::log_exporter::providers::kafka) fn format_single_record_binary(rec: &TelemetryRecord, out: &mut Vec<u8>) {
    let url_len = (rec.url_len as usize).min(rec.url_bytes.len());
    let total_len = BINARY_HEADER_LEN + url_len;
    out.reserve(total_len);

    // SAFETY: `out.reserve(total_len)` guarantees `total_len` writable bytes at `out.as_mut_ptr().add(out.len())`;
    // `BINARY_HEADER_LEN == offset_of!(TelemetryRecord, url_bytes) <= size_of::<TelemetryRecord>()`;
    // `url_len <= rec.url_bytes.len()`; and shared `rec` cannot alias owned heap storage of `out`.
    unsafe {
        let base_ptr = (rec as *const TelemetryRecord).cast::<u8>();
        let out_ptr = out.as_mut_ptr().add(out.len());
        core::ptr::copy_nonoverlapping(base_ptr, out_ptr, BINARY_HEADER_LEN);
        if url_len > 0 {
            core::ptr::copy_nonoverlapping(
                rec.url_bytes.as_ptr(),
                out_ptr.add(BINARY_HEADER_LEN),
                url_len,
            );
        }
        out.set_len(out.len() + total_len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    #[test]
    fn format_binary() {
        let mut rec = TelemetryRecord::zeroed();
        rec.request_id = 0x0102_0304_0506_0708;
        rec.duration_ns = 50_000;
        rec.gateway_duration_ns = 10_000;
        rec.upstream_duration_ns = 40_000;
        rec.peer_ip = 0xC0A8_0101;
        rec.ingress_time_nanos = 1_732_000_000_000_000_000;
        rec.http_status = 200;
        rec.response_source = ResponseSource::Upstream;
        rec.method = HttpMethod::Get;
        rec.set_url("/healthz");

        let mut out = Vec::new();
        format_single_record_binary(&rec, &mut out);

        assert_eq!(BINARY_HEADER_LEN, 74);
        assert_eq!(out.len(), BINARY_HEADER_LEN + 8);
        assert_eq!(&out[0..8], &rec.request_id.to_ne_bytes());
        assert_eq!(&out[74..82], b"/healthz");
    }
}
