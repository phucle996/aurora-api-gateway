use crate::abi::{
    AURORA_LOG_FLAG_GATEWAY_RESPONSE, AURORA_LOG_FLAG_TLS, AURORA_LOG_FLAGS_RETRY_SHIFT,
    AuroraLogInput,
};
use crate::marshal::{c_slice, fallback_unix_nanos, record_ffi_error};
use aurora_engine::lut::HttpMethod;
use aurora_observability::{
    RequestMetricsSample, ResponseSource, TelemetryRecord, TelemetryStore, global_metrics_ref,
    global_telemetry_store,
};

#[unsafe(no_mangle)]
pub extern "C" fn aurora_in_flight_enter() {
    global_metrics_ref().request_enter();
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_in_flight_leave() {
    global_metrics_ref().request_leave();
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_in_flight_count() -> u64 {
    global_metrics_ref().in_flight_count()
}

#[inline(never)]
unsafe fn emit_telemetry_record(
    telemetry: &TelemetryStore,
    input: &AuroraLogInput,
    source: ResponseSource,
    duration_ns: u64,
    gateway_duration_ns: u64,
    upstream_duration_ns: u64,
) {
    let ingress_ns = if input.ingress_time_nanos != 0 {
        input.ingress_time_nanos
    } else {
        fallback_unix_nanos()
    };
    let method_b = unsafe { c_slice(input.method, input.method_len) };
    let client_b = unsafe { c_slice(input.client_ip, input.client_ip_len) };
    let host_b = unsafe { c_slice(input.host, input.host_len) };
    let path_b = unsafe { c_slice(input.path, input.path_len) };

    let mut tr = TelemetryRecord::zeroed();
    tr.request_id = input.request_id;
    tr.ingress_time_nanos = ingress_ns;
    tr.duration_ns = duration_ns;
    tr.bytes_rx = input.bytes_in.min(u32::MAX as u64) as u32;
    tr.bytes_tx = input.bytes_out.min(u32::MAX as u64) as u32;
    tr.route_id = u16::try_from(input.plan_id).unwrap_or(u16::MAX);
    tr.http_status = input.status;
    tr.method = HttpMethod::from_bytes(method_b);
    tr.response_source = source;
    tr.gateway_duration_ns = gateway_duration_ns;
    tr.upstream_duration_ns = if source == ResponseSource::Upstream {
        upstream_duration_ns
    } else {
        0
    };
    tr.peer_ip = aurora_engine::lut::ip::parse_ip_u128(client_b).unwrap_or(0);
    let is_tls = (input.flags & AURORA_LOG_FLAG_TLS) != 0;
    let host_str = std::str::from_utf8(host_b).ok();
    let path_str = std::str::from_utf8(path_b).unwrap_or("/");
    let (ulen, ubytes) = TelemetryRecord::encode_url(is_tls, host_str, path_str);
    tr.url_len = ulen;
    tr.url_bytes = ubytes;
    let _ = telemetry.emit(&tr);
}

/// # Safety
/// `in_ptr` must be null or point to a valid aligned `AuroraLogInput` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_phase_log(in_ptr: *const AuroraLogInput) -> u32 {
    if in_ptr.is_null() {
        record_ffi_error();
        return 1;
    }

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let input = &*in_ptr;

        let source = if (input.flags & AURORA_LOG_FLAG_GATEWAY_RESPONSE) != 0 {
            ResponseSource::Gateway
        } else {
            ResponseSource::Upstream
        };
        let upstream_retries = (input.flags >> AURORA_LOG_FLAGS_RETRY_SHIFT) as u8;

        let sample = RequestMetricsSample {
            http_status: input.status,
            source,
            upstream_retries,
            bytes_in: input.bytes_in,
            bytes_out: input.bytes_out,
            request_duration_ns: input.duration_ns,
            gateway_duration_ns: input.gateway_duration_ns,
            upstream_duration_ns: input.upstream_duration_ns,
        };
        global_metrics_ref().record_request(&sample);

        let telemetry = global_telemetry_store();
        if telemetry.has_subscribers() {
            emit_telemetry_record(
                telemetry,
                input,
                source,
                input.duration_ns,
                input.gateway_duration_ns,
                input.upstream_duration_ns,
            );
        }
    }));

    if res.is_ok() {
        0
    } else {
        record_ffi_error();
        1
    }
}
