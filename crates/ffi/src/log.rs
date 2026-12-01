//! Phase 3 Hook: `aurora_phase_log` & In-Flight Counter (`ffi::log`).

use crate::abi::{AuroraLogInput, c_slice};
use aurora_engine::current_unix_nano;
use aurora_engine::lut::{HttpMethod, InternalStatus, PipeKind};
use aurora_observability::{
    StreamCompletion, TelemetryRecord, global_metrics_ref, global_telemetry_store,
};

#[unsafe(no_mangle)]
pub extern "C" fn aurora_in_flight_enter() {
    global_metrics_ref().global().request_enter();
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_in_flight_leave() {
    global_metrics_ref().global().request_leave();
}

#[unsafe(no_mangle)]
pub extern "C" fn aurora_in_flight_count() -> u64 {
    global_metrics_ref()
        .global()
        .requests_in_flight
        .load(std::sync::atomic::Ordering::Relaxed)
}

/// Phase 3 Log FFI entry point (`NGX_HTTP_LOG_PHASE`).
///
/// # Safety
/// `in_ptr` must be null or point to a valid aligned `AuroraLogInput` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aurora_phase_log(in_ptr: *const AuroraLogInput) -> u32 {
    if in_ptr.is_null() {
        return 1;
    }

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let input = &*in_ptr;
        let ingress_ns = if input.ingress_time_nanos != 0 {
            input.ingress_time_nanos
        } else {
            current_unix_nano()
        };
        let method_b = c_slice(input.method, input.method_len);
        let client_b = c_slice(input.client_ip, input.client_ip_len);
        let host_b = c_slice(input.host, input.host_len);
        let path_b = c_slice(input.path, input.path_len);

        let internal_st = if input.status < 400 {
            InternalStatus::Completed
        } else if input.status == 429 {
            InternalStatus::RateLimited
        } else if input.status == 401 {
            InternalStatus::Unauthorized
        } else if input.status == 403 {
            InternalStatus::IpBlocked
        } else {
            InternalStatus::UpstreamError
        };

        let duration_ns = input.duration_us.saturating_mul(1000);
        global_metrics_ref().record_early_completion(
            PipeKind::BufferedH1H1,
            StreamCompletion::new(
                internal_st,
                input.bytes_in,
                input.bytes_out,
                duration_ns,
                duration_ns,
            ),
        );

        let mut tr = TelemetryRecord::zeroed();
        tr.request_id = input.request_id;
        tr.ingress_time_nanos = ingress_ns;
        tr.duration_ns = duration_ns;
        tr.bytes_rx = input.bytes_in.min(u32::MAX as u64) as u32;
        tr.bytes_tx = input.bytes_out.min(u32::MAX as u64) as u32;
        tr.route_id = input.plan_id as u16;
        tr.method = HttpMethod::from_bytes(method_b);
        tr.internal_status = internal_st;
        tr.peer_ip = aurora_engine::lut::ip::parse_ip_u128(client_b).unwrap_or(0);
        let host_str = std::str::from_utf8(host_b).ok();
        let path_str = std::str::from_utf8(path_b).unwrap_or("/");
        let (ulen, ubytes) = TelemetryRecord::encode_url(false, host_str, path_str);
        tr.url_len = ulen;
        tr.url_bytes = ubytes;
        let _ = global_telemetry_store().emit(&tr);
    }));

    if res.is_ok() { 0 } else { 1 }
}
