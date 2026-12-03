# NGINX Dataplane C Adapter (`adapters/nginx`)

`ngx_http_gateway_module` is an NGINX `HTTP_AUX_FILTER` dynamic module that bridges NGINX request/response phases to Rust `libaurora_ffi.a` ([crates/ffi](../../crates/ffi/README.md)) over C ABI v6.

```text
[Master]   aurora_master_init(workers) -> MAP_SHARED metrics + telemetry arenas
             '-- fork()
[Worker]   50 ms timer -> /dev/shm/aurora_bundle.shm (A/B seqlock) -> aurora_policy_sync()

Client --> [NGX_HTTP_ACCESS_PHASE]   --> aurora_phase_ingress() --RESPOND--> Client
             |-- optional body read  --> request_body_filter (32 KiB prefix / streaming SHA-256)
             '-- ALLOW ----------------> Upstream
                                           |
           [NGX_HTTP_LOG_PHASE] <------ [header_filter / body_filter] <----'
             '-- aurora_phase_log()        '-- aurora_phase_egress(HEAD / BODY)
```

## Public Surface

| Interface | Kind | Scope / Hook | Contract |
|---|---|---|---|
| `gateway on \| off;` | Directive | `http`, `server`, `location` | Default `off`. Gates all three phases and `$gateway_upstream`. |
| `gateway_upstream <name>;` | Directive | `server`, `location` | Default `""`. Fallback upstream pool when the matched route does not select one dynamically. |
| `$gateway_upstream` | Variable | `CHANGEABLE \| NOCACHEABLE` | Resolves route-selected upstream first, then `gateway_upstream`. Triggers Phase 1 if accessed before `ACCESS_PHASE`. |
| `/dev/shm/aurora_bundle.shm` | SHM Input | Hardcoded (`BUNDLE_SHM_PATH`) | Polled every `50 ms` per worker; no NGINX directive overrides path or interval. |

## Build & Verification

Prerequisites: NGINX `1.30.4` (`--with-compat`, SHA-256 pinned in [scripts/nginx-versions.txt](../../scripts/nginx-versions.txt)), `target/release/libaurora_ffi.a`, C11 compiler (`-std=gnu11`), `-lpthread -ldl -lm`.

```bash
# Build release libaurora_ffi.a + build/modules/ngx_http_gateway_module.so
bash scripts/build-nginx-module.sh 1.30.4

# Standalone C ABI v6 _Static_assert + binary SHM smoke harness
cc -std=gnu11 -O2 -Wall -Wextra -Werror -Iadapters/nginx/include \
  adapters/nginx/tests/ffi_smoke.c target/release/libaurora_ffi.a \
  -lpthread -ldl -lm -o /tmp/ffi_smoke_v6 && /tmp/ffi_smoke_v6

# End-to-end live NGINX + aurora-control-worker verification
bash scripts/test-nginx-live.sh
```

## Documentation

| File | Scope |
|---|---|
| [ARCHITECTURE.md](./ARCHITECTURE.md) | 6-unit ownership map, 80 B context cacheline layout, ABI v5 proofs, design trade-offs, and fail-open/security invariants |
| [BENCHMARK.md](./BENCHMARK.md) | Tier-1 C vs Rust FFI microbenchmarks, x86-64-v3 ASM audit, and pinned-core NGINX reference |
| [RUNBOOK.md](./RUNBOOK.md) | Configuration recipes, runtime log signals, and incident triage |
