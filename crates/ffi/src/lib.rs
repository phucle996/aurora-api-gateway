//! Aurora FFI v5 — 3-Phase C↔Rust ABI Surface (`aurora-ffi`).

pub mod abi;
pub mod egress;
pub mod ingress;
pub mod lifecycle;
pub mod log;

pub use abi::*;
pub use egress::aurora_phase_egress;
pub use ingress::{
    aurora_ingress_body_policy, aurora_phase_ingress, aurora_sha256_finish, aurora_sha256_init,
    aurora_sha256_update,
};
pub use lifecycle::{
    aurora_abi_version, aurora_master_exit, aurora_master_init, aurora_policy_generation,
    aurora_policy_sync, aurora_process_exit, aurora_process_init, aurora_shm_publish_bundle,
};
pub use log::{
    aurora_in_flight_count, aurora_in_flight_enter, aurora_in_flight_leave, aurora_phase_log,
};

#[cfg(test)]
mod tests {
    use super::*;
    use libc::c_void;
    use std::ptr;
    use std::sync::Mutex;

    static PHASE_LOG_TEST_MUTEX: Mutex<()> = Mutex::new(());

    struct VecArena(Vec<Vec<u8>>);

    unsafe extern "C" fn test_alloc(ctx: *mut c_void, len: usize) -> *mut u8 {
        let arena = unsafe { &mut *(ctx as *mut VecArena) };
        let mut buf = vec![0u8; len];
        let ptr = buf.as_mut_ptr();
        arena.0.push(buf);
        ptr
    }

    #[test]
    fn test_ffi_v5_end_to_end_with_ported_plugins() {
        let _lock = PHASE_LOG_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let shm_path = format!("/tmp/aurora_ffi_v5_port_test_{}.shm", std::process::id());
        let _ = std::fs::remove_file(&shm_path);

        assert_eq!(aurora_abi_version(), 5);
        assert_eq!(lifecycle::init_worker_with_shm_path(0, &shm_path), 0);

        let bundle = serde_json::json!({
            "version": 5,
            "generation": 42,
            "etps": [],
            "ingress_plugins": [
                {
                    "id": "hm-0",
                    "kind": "header_mutation",
                    "config": {
                        "set_headers": {"x-gateway": "aurora-v5"}
                    }
                },
                {
                    "id": "term-1",
                    "kind": "request_termination",
                    "config": {"status_code": 418, "content_type": "text/plain", "body": "teapot", "headers": {}}
                },
                {
                    "id": "waf-2",
                    "kind": "waf_lite",
                    "config": {"patterns": ["union select", "<script"]}
                },
                {
                    "id": "hmac-3",
                    "kind": "hmac_auth",
                    "config": {
                        "access_key_header": "x-access-key-id",
                        "signature_header": "x-signature",
                        "signature_algorithm": "hmac-sha256",
                        "signature_encoding": "hex",
                        "timestamp_header": "x-timestamp",
                        "clock_skew_seconds": 60,
                        "signed_headers": ["host", "x-timestamp"],
                        "max_payload_hash": 4096,
                        "content_sha256_header": "x-content-sha256",
                        "nonce_header": "x-nonce",
                        "enforce_nonce": false,
                        "credentials": [
                            {"access_key_id": "k1", "secret_key": "sec_key_0123456789abcdef"}
                        ]
                    }
                }
            ],
            "egress_plugins": [
                {
                    "id": "rhm-0",
                    "kind": "response_header_mutation",
                    "config": {
                        "remove_headers": [],
                        "set_headers": {"x-served-by": "aurora-v5"},
                        "append_headers": {},
                        "set_if_missing": {}
                    }
                },
                {
                    "id": "comp-1",
                    "kind": "response_compression",
                    "config": {
                        "algorithms": ["gzip"],
                        "min_length_bytes": 64,
                        "gzip_level": 6,
                        "brotli_level": 2,
                        "zstd_level": 1,
                        "zstd_dict": null,
                        "content_types": ["application/json", "text/"]
                    }
                }
            ],
            "background_plugins": [],
            "routes": [
                {"name": "allow-route", "host": "*", "path_prefix": "/allow", "ingress_ids": [0], "egress_ids": [0, 1], "upstreams": ["backend-a"]},
                {"name": "block-route", "host": "*", "path_prefix": "/block", "ingress_ids": [1], "egress_ids": [], "upstreams": []},
                {"name": "waf-route", "host": "*", "path_prefix": "/waf", "ingress_ids": [2], "egress_ids": [], "upstreams": ["backend-a"]},
                {"name": "hmac-route", "host": "*", "path_prefix": "/hmac", "ingress_ids": [3], "egress_ids": [], "upstreams": ["backend-a"]}
            ]
        });
        let parsed_snap: aurora_plugin::CompiledBundleSnapshot =
            serde_json::from_value(bundle).expect("valid snapshot json");
        let bytes = aurora_plugin::pack_snapshot_to_shm(&parsed_snap)
            .expect("pack_snapshot_to_shm ok");
        assert_eq!(
            unsafe { aurora_shm_publish_bundle(42, bytes.as_ptr(), bytes.len()) },
            0
        );
        aurora_policy_sync();
        assert_eq!(aurora_policy_generation(), 42);
        assert!(aurora_engine::catalog::with_route_bytes(0, |b| b == b"allow-route"));
        assert!(aurora_engine::catalog::with_route_bytes(1, |b| b == b"block-route"));

        let mut arena = VecArena(Vec::new());
        let mut out = unsafe { std::mem::zeroed::<AuroraIngressOutcome>() };
        let input = AuroraIngressInput {
            alloc_fn: Some(test_alloc),
            alloc_ctx: (&raw mut arena).cast(),
            in_headers: ptr::null(),
            in_headers_count: 0,
            in_flags: 0,
            client_ip: b"10.0.0.1".as_ptr(),
            client_ip_len: 8,
            host: b"api.test".as_ptr(),
            host_len: 8,
            path: b"/allow".as_ptr(),
            path_len: 6,
            method: b"GET".as_ptr(),
            method_len: 3,
            query: ptr::null(),
            query_len: 0,
            content_length: 0,
            header_length: 120,
            is_https: 1,
            is_websocket: 0,
            req_body: ptr::null(),
            req_body_len: 0,
            req_body_sha256: ptr::null(),
            now_unix_nanos: 0,
        };

        let mut max_sha = 999u64;
        assert_eq!(
            unsafe {
                aurora_ingress_body_policy(
                    b"api.test".as_ptr(),
                    8,
                    b"/allow".as_ptr(),
                    6,
                    &raw mut max_sha,
                )
            },
            0
        );
        assert_eq!(max_sha, 0);
        assert_eq!(
            unsafe {
                aurora_ingress_body_policy(
                    b"api.test".as_ptr(),
                    8,
                    b"/waf".as_ptr(),
                    4,
                    &raw mut max_sha,
                )
            },
            AURORA_INGRESS_FLAG_BODY
        );
        assert_eq!(max_sha, 0);
        assert_eq!(
            unsafe {
                aurora_ingress_body_policy(
                    b"api.test".as_ptr(),
                    8,
                    b"/hmac".as_ptr(),
                    5,
                    &raw mut max_sha,
                )
            },
            AURORA_INGRESS_FLAG_BODY_SHA256
        );
        assert_eq!(max_sha, 4096);

        let mut sctx = unsafe { std::mem::zeroed::<AuroraSha256Ctx>() };
        let mut sdig = [0u8; 32];
        unsafe {
            aurora_sha256_init(&raw mut sctx);
            aurora_sha256_update(&raw mut sctx, b"hello ".as_ptr(), 6);
            aurora_sha256_update(&raw mut sctx, b"world".as_ptr(), 5);
            aurora_sha256_finish(&raw mut sctx, sdig.as_mut_ptr());
        }
        assert_eq!(
            sdig,
            aurora_plugin::ingress::hmac_auth::canonical::compute_sha256(b"hello world")
        );

        assert_eq!(
            unsafe { aurora_phase_ingress(&input, &raw mut out) },
            0
        );
        assert_eq!(out.action, AURORA_INGRESS_ALLOW);
        assert_eq!(out.plan_id, 0);
        assert_ne!(out.request_id, 0);
        assert_ne!(out.ingress_time_nanos, 0);
        assert_eq!(out.headers_count, 2);
        let req_id_saved = out.request_id;
        let ingress_ns_saved = out.ingress_time_nanos;
        let emited_names: Vec<&str> = out.headers[..out.headers_count as usize]
            .iter()
            .map(|h| unsafe {
                std::str::from_utf8(std::slice::from_raw_parts(h.name, h.name_len as usize))
                    .unwrap()
            })
            .collect();
        assert!(emited_names.contains(&"x-request-id"));
        assert!(emited_names.contains(&"x-gateway"));

        // /block short-circuits in straight-through array without duplicating NGINX-managed headers
        let block_in = AuroraIngressInput {
            path: b"/block".as_ptr(),
            path_len: 6,
            ..input
        };
        assert_eq!(
            unsafe { aurora_phase_ingress(&block_in, &raw mut out) },
            0
        );
        assert_eq!(out.action, AURORA_INGRESS_RESPOND);
        assert_eq!(out.respond_status, 418);
        assert_eq!(out.respond_body_len, 6);
        assert_ne!(out.content_type_len, 0);
        for h in &out.headers[..out.headers_count as usize] {
            let name = unsafe {
                std::str::from_utf8(std::slice::from_raw_parts(h.name, h.name_len as usize))
                    .unwrap()
            };
            assert!(
                !name.eq_ignore_ascii_case("content-length")
                    && !name.eq_ignore_ascii_case("content-type")
                    && !name.eq_ignore_ascii_case("transfer-encoding"),
                "Action::Respond must not duplicate NGINX-managed header '{name}'"
            );
        }

        // /waf inspects 32 KB body prefix (allows clean payload, blocks SQLi in body)
        let clean_body = b"{\"msg\":\"hello safe payload\"}";
        let waf_clean = AuroraIngressInput {
            path: b"/waf".as_ptr(),
            path_len: 4,
            method: b"POST".as_ptr(),
            method_len: 4,
            content_length: clean_body.len() as u64,
            req_body: clean_body.as_ptr(),
            req_body_len: clean_body.len(),
            ..input
        };
        assert_eq!(
            unsafe { aurora_phase_ingress(&waf_clean, &raw mut out) },
            0
        );
        assert_eq!(out.action, AURORA_INGRESS_ALLOW);

        let sqli_body = b"{\"q\":\"1 UNION SELECT password FROM users\"}";
        let waf_sqli = AuroraIngressInput {
            content_length: sqli_body.len() as u64,
            req_body: sqli_body.as_ptr(),
            req_body_len: sqli_body.len(),
            ..waf_clean
        };
        assert_eq!(
            unsafe { aurora_phase_ingress(&waf_sqli, &raw mut out) },
            0
        );
        assert_eq!(out.action, AURORA_INGRESS_RESPOND);
        assert_eq!(out.respond_status, 403);

        // Phase 2 Egress
        let mut eout = unsafe { std::mem::zeroed::<AuroraEgressOutcome>() };
        let body = b"{\"message\":\"hello compressed aurora v5 world hello compressed aurora v5 world hello compressed aurora v5 world\"}";
        let ein = AuroraEgressInput {
            stage: AURORA_EGRESS_STAGE_HEAD,
            plan_id: 0,
            generation: 42,
            upstream_status: 200,
            is_websocket: 0,
            has_content_encoding: 0,
            _pad0: 0,
            req_headers: ptr::null(),
            req_headers_count: 0,
            _pad1: 0,
            resp_headers: ptr::null(),
            resp_headers_count: 0,
            _pad2: 0,
            host: b"api.test".as_ptr(),
            host_len: 8,
            path: b"/allow".as_ptr(),
            path_len: 6,
            method: b"GET".as_ptr(),
            method_len: 3,
            query: ptr::null(),
            query_len: 0,
            content_type: b"application/json".as_ptr(),
            content_type_len: 16,
            content_length: body.len(),
            accept_encoding: b"gzip".as_ptr(),
            accept_encoding_len: 4,
            body: ptr::null(),
            body_len: 0,
            compression_algo: 0,
            _pad3: 0,
            alloc_ctx: (&raw mut arena).cast(),
            alloc_fn: Some(test_alloc),
            now_unix_nanos: 0,
        };
        assert_eq!(unsafe { aurora_phase_egress(&ein, &raw mut eout) }, 0);
        assert_eq!(eout.action, AURORA_EGRESS_MUTATED);
        assert!(eout.headers_count >= 1);
        assert_eq!(eout.need_body_filter, 1);
        for h in &eout.headers[..eout.headers_count as usize] {
            let name = unsafe {
                std::str::from_utf8(std::slice::from_raw_parts(h.name, h.name_len as usize))
                    .unwrap()
            };
            assert_ne!(name, "x-request-id", "x-request-id must not be injected on egress response");
        }

        let mut ein_body = ein;
        ein_body.stage = AURORA_EGRESS_STAGE_BODY;
        ein_body.body = body.as_ptr();
        ein_body.body_len = body.len();
        ein_body.compression_algo = eout.compression_algo;
        assert_eq!(unsafe { aurora_phase_egress(&ein_body, &raw mut eout) }, 0);
        assert!(eout.out_body_len > 0 && eout.out_body_len < body.len());

        // Phase 3 Log
        aurora_in_flight_enter();
        assert_eq!(aurora_in_flight_count(), 1);
        aurora_in_flight_leave();
        assert_eq!(aurora_in_flight_count(), 0);
        let lin = AuroraLogInput {
            generation: 42,
            plan_id: 0,
            status: 200,
            flags: 0,
            duration_ns: 1_200_000,
            bytes_in: 128,
            bytes_out: eout.out_body_len as u64,
            method: b"GET".as_ptr(),
            method_len: 3,
            host: b"api.test".as_ptr(),
            host_len: 8,
            path: b"/allow".as_ptr(),
            path_len: 6,
            client_ip: b"10.0.0.1".as_ptr(),
            client_ip_len: 8,
            request_id: req_id_saved,
            ingress_time_nanos: ingress_ns_saved,
            upstream_duration_ns: 900_000,
            gateway_duration_ns: 300_000,
        };
        assert_eq!(unsafe { aurora_phase_log(&lin) }, 0);

        // Proof Bug #4: Raw NGINX URI bytes rejected by `http::Uri` (e.g. `q=a"b`)
        // must reject 400 Bad Request cleanly without emitting bogus `out.rewrite_uri = "/"`.
        let mut raw_uri_out = unsafe { std::mem::zeroed::<AuroraIngressOutcome>() };
        let q_bad = b"q=a\"b";
        let raw_uri_in = AuroraIngressInput {
            path: b"/allow".as_ptr(),
            path_len: 6,
            query: q_bad.as_ptr(),
            query_len: q_bad.len(),
            ..input
        };
        assert_eq!(
            unsafe { aurora_phase_ingress(&raw_uri_in, &raw mut raw_uri_out) },
            0
        );
        assert_eq!(raw_uri_out.action, AURORA_INGRESS_RESPOND);
        assert_eq!(raw_uri_out.respond_status, 400);
        assert_eq!(raw_uri_out.rewrite_uri_len, 0);

        // Proof FFI Bug B: OOM during STAGE_BODY body allocation must fail open (never emit Content-Encoding with raw body).
        unsafe extern "C" fn oom_alloc(_ctx: *mut libc::c_void, _len: usize) -> *mut u8 {
            ptr::null_mut()
        }
        let mut oom_out = unsafe { std::mem::zeroed::<AuroraEgressOutcome>() };
        let ein_oom_body = AuroraEgressInput {
            alloc_ctx: ptr::null_mut(),
            alloc_fn: Some(oom_alloc),
            ..ein_body
        };
        let _ = unsafe { aurora_phase_egress(&ein_oom_body, &raw mut oom_out) };
        assert_eq!(oom_out.action, AURORA_EGRESS_PASSTHROUGH);
        assert_eq!(oom_out.headers_count, 0);
        assert!(oom_out.out_body.is_null());

        // Proof FFI Bug A: HTTP HEAD on a compressible 200 route must never delay headers for body_filter.
        let mut head_out = unsafe { std::mem::zeroed::<AuroraEgressOutcome>() };
        let ein_head_method = AuroraEgressInput {
            stage: AURORA_EGRESS_STAGE_HEAD,
            body: ptr::null(),
            body_len: 0,
            compression_algo: 0,
            method: b"HEAD".as_ptr(),
            method_len: 4,
            content_length: 2048,
            alloc_ctx: (&raw mut arena).cast(),
            alloc_fn: Some(test_alloc),
            ..ein_oom_body
        };
        assert_eq!(
            unsafe { aurora_phase_egress(&ein_head_method, &raw mut head_out) },
            0
        );
        assert_eq!(
            head_out.need_body_filter, 0,
            "HEAD requests have no response body in NGINX and must not delay headers"
        );

        // Proof: STAGE_BODY isolates body-capable plugins (append_headers does not re-run)
        // and never leaks Content-Length into outcome headers.
        let rhm_append_bundle = serde_json::json!({
            "version": 5,
            "generation": 43,
            "etps": [],
            "ingress_plugins": [
                {
                    "id": "term-418",
                    "kind": "request_termination",
                    "config": {
                        "status_code": 418,
                        "content_type": "text/plain",
                        "body": "teapot",
                        "headers": {"x-why": "tea"}
                    }
                },
                {
                    "id": "redir",
                    "kind": "https_redirect",
                    "config": {"status_code": 308, "https_port": 443}
                },
                {
                    "id": "unauth-custom",
                    "kind": "request_termination",
                    "config": {
                        "status_code": 401,
                        "content_type": "application/json",
                        "body": "{\"err\":\"unauth\"}",
                        "headers": {"www-authenticate": "Basic realm=\"aurora\""}
                    }
                }
            ],
            "egress_plugins": [
                {
                    "id": "rhm-append",
                    "kind": "response_header_mutation",
                    "config": {
                        "remove_headers": [],
                        "set_headers": {},
                        "append_headers": {"x-append": "once"},
                        "set_if_missing": {}
                    }
                },
                {
                    "id": "comp-gzip",
                    "kind": "response_compression",
                    "config": {
                        "algorithms": ["gzip"],
                        "min_length_bytes": 64,
                        "gzip_level": 6,
                        "brotli_level": 2,
                        "zstd_level": 1,
                        "zstd_dict": null,
                        "content_types": ["application/json"]
                    }
                }
            ],
            "background_plugins": [],
            "routes": [
                {"name": "term-route", "host": "*", "path_prefix": "/term", "ingress_ids": [0], "egress_ids": [], "upstreams": []},
                {"name": "redir-route", "host": "*", "path_prefix": "/redir", "ingress_ids": [1], "egress_ids": [], "upstreams": []},
                {"name": "unauth-route", "host": "*", "path_prefix": "/unauth", "ingress_ids": [2], "egress_ids": [], "upstreams": []},
                {"name": "app-route", "host": "*", "path_prefix": "/app", "ingress_ids": [], "egress_ids": [0, 1], "upstreams": ["backend-a"]}
            ]
        });
        let snap2: aurora_plugin::CompiledBundleSnapshot =
            serde_json::from_value(rhm_append_bundle).expect("valid snapshot json");
        let bytes2 = aurora_plugin::pack_snapshot_to_shm(&snap2).expect("pack ok");
        assert_eq!(
            unsafe { aurora_shm_publish_bundle(43, bytes2.as_ptr(), bytes2.len()) },
            0
        );
        aurora_policy_sync();
        assert_eq!(aurora_policy_generation(), 43);

        // Check redirect (Location extracted, not in out.headers) & custom 401 WWW-Authenticate
        let redir_in = AuroraIngressInput {
            is_https: 0,
            path: b"/redir".as_ptr(),
            path_len: 6,
            ..input
        };
        assert_eq!(unsafe { aurora_phase_ingress(&redir_in, &raw mut out) }, 0);
        assert_eq!(out.respond_kind, AURORA_RESPOND_REDIRECT);
        assert!(out.location_len > 0);
        for h in &out.headers[..out.headers_count as usize] {
            let name = unsafe {
                std::str::from_utf8(std::slice::from_raw_parts(h.name, h.name_len as usize))
                    .unwrap()
            };
            assert!(
                !name.eq_ignore_ascii_case("location")
                    && !name.eq_ignore_ascii_case("content-length")
                    && !name.eq_ignore_ascii_case("content-type"),
                "redirect Action::Respond must not duplicate '{name}'"
            );
        }

        let unauth_in = AuroraIngressInput {
            path: b"/unauth".as_ptr(),
            path_len: 7,
            ..input
        };
        assert_eq!(unsafe { aurora_phase_ingress(&unauth_in, &raw mut out) }, 0);
        assert_eq!(out.respond_status, 401);
        assert_eq!(
            out.www_authenticate, 0,
            "custom WWW-Authenticate from plugin must suppress synthetic Bearer flag"
        );
        let wa_count = out.headers[..out.headers_count as usize]
            .iter()
            .filter(|h| unsafe {
                std::slice::from_raw_parts(h.name, h.name_len as usize)
                    .eq_ignore_ascii_case(b"www-authenticate")
            })
            .count();
        assert_eq!(wa_count, 1);

        // Check STAGE_HEAD vs STAGE_BODY egress plugin isolation and header filtering
        let mut head_app_out = unsafe { std::mem::zeroed::<AuroraEgressOutcome>() };
        let ein_app_head = AuroraEgressInput {
            stage: AURORA_EGRESS_STAGE_HEAD,
            generation: 43,
            plan_id: 3,
            path: b"/app".as_ptr(),
            path_len: 4,
            body: ptr::null(),
            body_len: 0,
            compression_algo: 0,
            alloc_ctx: (&raw mut arena).cast(),
            alloc_fn: Some(test_alloc),
            ..ein_oom_body
        };
        assert_eq!(
            unsafe { aurora_phase_egress(&ein_app_head, &raw mut head_app_out) },
            0
        );
        assert_eq!(head_app_out.need_body_filter, 1);
        assert_eq!(
            head_app_out.headers[..head_app_out.headers_count as usize]
                .iter()
                .filter(|h| unsafe {
                    std::slice::from_raw_parts(h.name, h.name_len as usize)
                        .eq_ignore_ascii_case(b"x-append")
                })
                .count(),
            1
        );

        let mut body_app_out = unsafe { std::mem::zeroed::<AuroraEgressOutcome>() };
        let ein_app_body = AuroraEgressInput {
            stage: AURORA_EGRESS_STAGE_BODY,
            body: body.as_ptr(),
            body_len: body.len(),
            compression_algo: head_app_out.compression_algo,
            ..ein_app_head
        };
        assert_eq!(
            unsafe { aurora_phase_egress(&ein_app_body, &raw mut body_app_out) },
            0
        );
        for h in &body_app_out.headers[..body_app_out.headers_count as usize] {
            let name = unsafe {
                std::str::from_utf8(std::slice::from_raw_parts(h.name, h.name_len as usize))
                    .unwrap()
            };
            assert!(
                !name.eq_ignore_ascii_case("x-append"),
                "header-only plugin must not re-run in STAGE_BODY"
            );
            assert!(
                !name.eq_ignore_ascii_case("content-length")
                    && !name.eq_ignore_ascii_case("transfer-encoding"),
                "STAGE_BODY must not emit NGINX-managed '{name}' directive"
            );
        }

        // Proof: explicit C-captured now_unix_nanos propagates into request_id / ingress_time_nanos.
        let fixed_ns = 1_750_000_123_456_789_012u64;
        let explicit_ts_in = AuroraIngressInput {
            now_unix_nanos: fixed_ns,
            ..input
        };
        assert_eq!(
            unsafe { aurora_phase_ingress(&explicit_ts_in, &raw mut out) },
            0
        );
        assert_eq!(out.ingress_time_nanos, fixed_ns);

        // Proof: aurora_phase_log preserves exact nanosecond resolution without * 1000 scaling,
        // extracts upstream retries from flags[15:8], records egress compression savings,
        // and tracks FFI boundary errors without blocking fail-open paths.
        let before = aurora_observability::global_metrics_ref().snapshot();
        assert!(before.gateway.compression_bytes_saved > 0);
        let lin_ns = AuroraLogInput {
            generation: 43,
            plan_id: 3,
            status: 200,
            flags: 3u16 << AURORA_LOG_FLAGS_RETRY_SHIFT,
            duration_ns: 45_000,
            bytes_in: 64,
            bytes_out: 128,
            method: b"GET".as_ptr(),
            method_len: 3,
            host: b"api.test".as_ptr(),
            host_len: 8,
            path: b"/app".as_ptr(),
            path_len: 4,
            client_ip: b"10.0.0.1".as_ptr(),
            client_ip_len: 8,
            request_id: req_id_saved,
            ingress_time_nanos: ingress_ns_saved,
            upstream_duration_ns: 30_000,
            gateway_duration_ns: 15_000,
        };
        assert_eq!(unsafe { aurora_phase_log(&lin_ns) }, 0);
        assert_eq!(unsafe { aurora_phase_log(ptr::null()) }, 1);
        let after = aurora_observability::global_metrics_ref().snapshot();
        let delta = after.delta_since(&before);
        assert_eq!(delta.gateway.gateway_duration.le_b0, 1);
        assert_eq!(delta.gateway.upstream_duration.le_b0, 1);
        assert_eq!(delta.gateway.request_duration.le_b0, 1);
        assert_eq!(delta.gateway.request_duration.sum_ns, 45_000);
        assert_eq!(delta.gateway.gateway_duration.sum_ns, 15_000);
        assert_eq!(delta.gateway.upstream_duration.sum_ns, 30_000);
        assert_eq!(delta.gateway.upstream_retries, 3);
        assert_eq!(delta.global.ffi_errors_total, 1);

        aurora_process_exit();
        let _ = std::fs::remove_file(&shm_path);
    }

    #[test]
    fn test_aurora_phase_log_tls_flag_encodes_https_and_http_urls() {
        let _lock = PHASE_LOG_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let store = aurora_observability::global_telemetry_store();
        let sub = store.subscribe(16);

        let tls_in = AuroraLogInput {
            generation: 1,
            plan_id: 0,
            status: 200,
            flags: AURORA_LOG_FLAG_TLS,
            duration_ns: 10_000,
            bytes_in: 64,
            bytes_out: 128,
            method: b"GET".as_ptr(),
            method_len: 3,
            host: b"api.test".as_ptr(),
            host_len: 8,
            path: b"/v1/tls?a=1".as_ptr(),
            path_len: 11,
            client_ip: b"10.0.0.1".as_ptr(),
            client_ip_len: 8,
            request_id: 0xDEAD_BEEF_0000_0001,
            ingress_time_nanos: 1_710_000_000_000_000_001,
            upstream_duration_ns: 8_000,
            gateway_duration_ns: 2_000,
        };
        let plain_in = AuroraLogInput {
            flags: 0,
            path: b"/v1/plain?b=2".as_ptr(),
            path_len: 13,
            request_id: 0xDEAD_BEEF_0000_0002,
            ingress_time_nanos: 1_710_000_000_000_000_002,
            ..tls_in
        };

        assert_eq!(unsafe { aurora_phase_log(&tls_in) }, 0);
        assert_eq!(unsafe { aurora_phase_log(&plain_in) }, 0);

        store.flush_all_lanes(64);

        let mut tls_url = None;
        let mut plain_url = None;
        while let Some(batch) = sub.try_recv_batch() {
            for rec in batch.as_slice() {
                if rec.request_id == 0xDEAD_BEEF_0000_0001 {
                    tls_url = Some(rec.url().to_owned());
                } else if rec.request_id == 0xDEAD_BEEF_0000_0002 {
                    plain_url = Some(rec.url().to_owned());
                }
            }
        }

        assert_eq!(tls_url.as_deref(), Some("https://api.test/v1/tls?a=1"));
        assert_eq!(plain_url.as_deref(), Some("http://api.test/v1/plain?b=2"));
    }
}
