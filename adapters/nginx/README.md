# NGINX Dataplane C Adapter (`adapters/nginx`)

```text
                     /dev/shm/aurora_bundle.shm (A/B seqlock)
                                     |
                                 (50ms timer)
                                     v
Client ---> [NGINX ACCESS] ---> aurora_phase_ingress() ---> RESPOND ---> client
                 |                                      `-> ALLOW -----> upstream
                 v                                                           |
            [LOG_PHASE] <------ aurora_phase_egress() <--- [Header/Body] <---'
                 |
                 '--> aurora_phase_log() ---> TelemetryStore ring
```

## 1. What This Component Does

`ngx_http_gateway_module` ([adapters/nginx](.)) is an NGINX C dynamic module (`HTTP_AUX_FILTER`) compiled against `libaurora_ffi.a` ([crates/ffi](../../crates/ffi/README.md)) over C ABI v5:

- **Lifecycle & Worker Sync Dispatch** ([src/module.c](./src/module.c)): Validates ABI version `5` at `init_process`, attaches the worker to the canonical A/B bundle shared memory (`/dev/shm/aurora_bundle.shm`), and drives `aurora_policy_sync()` on a 50 ms worker event timer.
- **Request-Scoped Memory & Header Bridge** ([src/bridge.c](./src/bridge.c)): Anchors per-request state (`ngx_http_gateway_ctx_t`, `152` bytes) on `r->pool`, registers `ngx_pool_cleanup_t` for guaranteed lease/pin release on early connection aborts, provides `ngx_pnalloc` bump callbacks to Rust, and applies anti-smuggling (`hash = 0` full invalidation) header mutations.
- **Branchless 3-Phase C↔Rust Dispatch** ([src/phase_ingress.c](./src/phase_ingress.c), [src/phase_egress.c](./src/phase_egress.c), [src/phase_log.c](./src/phase_log.c)): Calls all three FFI entrypoints unconditionally when `gateway on;`, delegating zero-plugin fast paths to Rust's single cacheline `CompiledRoutePlan`.

## 2. Where It Sits in NGINX

| NGINX Hook Stage | Source Owner | Handler Function | FFI Boundary Call |
|---|---|---|---|
| **Preconfiguration** | [module.c](./src/module.c) + [phase_ingress.c](./src/phase_ingress.c) | `ngx_http_gateway_variable_upstream` | Reads/resolves `$gateway_upstream` |
| **Worker Bootstrap / Shutdown** | [module.c](./src/module.c) | `ngx_http_gateway_init_process` / `exit_process` | `aurora_abi_version`, `aurora_process_init`, `aurora_process_exit` |
| **50 ms Event Timer** | [phase_log.c](./src/phase_log.c) | `ngx_http_gateway_policy_sync_timer_handler` | `aurora_policy_sync` |
| **NGX_HTTP_ACCESS_PHASE** | [phase_ingress.c](./src/phase_ingress.c) | `ngx_http_gateway_ingress_handler` | `aurora_in_flight_enter`, `aurora_phase_ingress` |
| **Header Output Filter** | [phase_egress.c](./src/phase_egress.c) | `ngx_http_gateway_header_filter` | `aurora_phase_egress(STAGE_HEAD)` |
| **Body Output Filter** | [phase_egress.c](./src/phase_egress.c) | `ngx_http_gateway_body_filter` | `aurora_phase_egress(STAGE_BODY)` |
| **NGX_HTTP_LOG_PHASE** | [phase_log.c](./src/phase_log.c) | `ngx_http_gateway_log_handler` | `aurora_phase_log` |
| **Pool Destruction (`r->pool`)** | [bridge.c](./src/bridge.c) | `ngx_http_gateway_pool_cleanup` | `aurora_in_flight_leave`, `aurora_release_conn_token`, `aurora_release_cache_pin` |

## 3. Prerequisites

- **Verified NGINX Version**: `1.30.4` (configured with `--with-compat`, SHA256 pinned in [scripts/nginx-versions.txt](../../scripts/nginx-versions.txt)).
- **Static FFI Library**: `target/release/libaurora_ffi.a` built before invoking NGINX `make modules`.
- **Canonical SHM Path**: `/dev/shm/aurora_bundle.shm` (`BUNDLE_SHM_PATH` materialized by `aurora-control-worker`). No NGINX directive overrides this path.
- **Toolchain**: `cc` (`gcc`/`clang`), PCRE2 headers, `-ldl -lpthread -lm`.

## 4. Quick Start

```bash
# Build libaurora_ffi.a (release) and build build/modules/ngx_http_gateway_module.so (NGINX 1.30.4)
bash scripts/build-nginx-module.sh 1.30.4

# Compile & run standalone C ABI struct-layout (_Static_assert) + smoke harness
cc -O2 -Wall -Wextra -Werror adapters/nginx/tests/ffi_smoke.c \
  target/release/libaurora_ffi.a -lpthread -ldl -lm -o /tmp/ffi_smoke_v5 && /tmp/ffi_smoke_v5

# Run live NGINX + aurora-control-worker end-to-end verification
bash scripts/test-nginx-live.sh
```

Minimal `nginx.conf` wiring:

```nginx
load_module modules/ngx_http_gateway_module.so;

http {
    server {
        listen 80;
        gateway on;
        gateway_upstream live_pool;

        location / {
            proxy_http_version 1.1;
            proxy_pass http://$gateway_upstream;
        }
    }
}
```

## 5. Documentation Directory

| Document | Focus |
|---|---|
| [RUNBOOK.md](./RUNBOOK.md) | Directives, NGINX config patterns, operational signals, and failure triage playbook |
| [ARCHITECTURE.md](./ARCHITECTURE.md) | ABI v5 memory geometry, NGINX phase/filter invariants, mathematical proofs, and verified hazard/bug proofs |
| [BENCHMARK.md](./BENCHMARK.md) | Performance model, compiler stack-frame analysis, and audited x86-64 assembly (`-O2 -S` & `-O` `.o` disassembly) |
| [TEST.md](./TEST.md) | Verified build, `_Static_assert`, live HTTP, and `audit_asm.py` check ledger |
