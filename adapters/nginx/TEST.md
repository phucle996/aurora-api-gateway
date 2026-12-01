# Verification Report: NGINX Dataplane C Adapter (`adapters/nginx`)

All checks below ran cleanly after the durable fixes in [bridge.c](./src/bridge.c), [phase_ingress.c](./src/phase_ingress.c), [phase_egress.c](./src/phase_egress.c), [gateway.h](./include/gateway.h), and [test-nginx-live.sh](../../scripts/test-nginx-live.sh).

---

## 1. Summary Check Ledger

| Check Suite | Command | Outcome | Notes |
|---|---|---|---|
| **NGINX 1.30.4 Build (`-Wall -Werror`) + Live E2E (incl. Keep-Alive)** | `bash scripts/test-nginx-live.sh` | **PASS** (6/6 HTTP suites) | Compiles `module.o`, `bridge.o`, `phase_ingress.o`, `phase_egress.o`, `phase_log.o` into `ngx_http_gateway_module-1.30.4.so` (`27M`) |
| **C ABI v5 Struct Layout & Smoke Harness** | `cc -O2 -Wall -Wextra -Werror adapters/nginx/tests/ffi_smoke.c target/release/libaurora_ffi.a -lpthread -ldl -lm -o /tmp/ffi_smoke_v5 && /tmp/ffi_smoke_v5` | **PASS** (`ffi_smoke_v5 PASS`) | Verifies all 13 `_Static_assert`s (`sizeof`/`offsetof`), SHM bundle publish, Phase 1 `ALLOW`/`RESPOND`, Phase 2 `HEAD`/`BODY` gzip, Phase 3 `aurora_phase_log` |
| **Workspace Rust Clippy** | `rtk cargo clippy --workspace --all-targets -- -D warnings` | **PASS** (`No issues found`) | Zero warnings across all workspace targets |
| **Workspace Rust Unit Tests** | `rtk cargo test --workspace --lib` | **PASS** (**552 passed**, 6 suites, `0.60s`) | Includes Rust C ABI layout parity tests in `aurora-ffi` |
| **GCC x86-64 Assembly Audit** | `cc -S -fPIC -O2 -Wall -Wextra -Werror` + `scripts/audit_asm.py` | **PASS** (Audited) | Confirms `0 B` fast-path entry frames (`ingress_handler`, `header_filter`), `0` `random@PLT` calls, `0` glibc heap allocations |

---

## 2. Observed Live HTTP E2E Assertions (`scripts/test-nginx-live.sh`)

Bundle `generation=77` materialized by `aurora-control-worker --mode local --once` into `/dev/shm/aurora_bundle.shm`, loaded by NGINX `1.30.4` (`worker_processes 1`):

1. `[PASS] /allow/hello ingress x-request-id + header_mutation + egress response_header_mutation`
2. `[PASS] /allow/gzip egress gzip response_compression`
3. `[PASS] /block/secret ingress request_termination (418)`
4. `[PASS] /cors/check ingress cors_preflight (204)`
5. `[PASS] /pass/ping zero-plugin ingress/egress x-request-id injection`
6. `[PASS] single-socket HTTP/1.1 keep-alive (418 -> 204 -> 200)` — sends `GET /block/secret` (`418` `"teapot-blocked"`), `OPTIONS /cors/check` (`204`), and `GET /allow/hello` (`200` proxied JSON) sequentially over one persistent TCP socket (`fd` preserved), verifying `ngx_http_finalize_request` restores HTTP/1.1 keep-alive handling after Phase 1 short-circuits.

---

## 3. Scope Boundaries Not Exercised Live

- **File-Backed `in_file` Buffer Upstream of `body_filter`**: Static/aio disk response paths passing `cl->buf->in_file == 1` directly into `ngx_http_gateway_body_filter` are guarded defensively (`!ngx_buf_in_memory(cl->buf)` triggers inline streaming bypass), though `test-nginx-live.sh` exercises proxy upstream responses only.
- **HTTP/2 / HTTP/3 Transport `END_STREAM`**: `ngx_http_send_special(r, NGX_HTTP_LAST)` emission on empty-body `!r->header_only` replies is verified by NGINX core API contract ([ARCHITECTURE.md §3 Proof 5](./ARCHITECTURE.md#proof-5-ngx_http_access_phase-termination-completeness)) rather than an h2c client in `test-nginx-live.sh`.
