# Ingress Resource Limit Comparison (`resource_limit`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `resource_limit` plugin (commit `832833b`, ABI v11) against Apache APISIX `3.21.0` (`client-control`), Kong `3.16.0.4` Free Mode (`request-size-limiting`), and HAProxy `3.4.9` (native `http-request deny` ACLs) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a 4-worker in-memory `nginx/1.24.0` origin (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`resource_limit`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `832833b`, ABI v11, sha256 `14434a20f502`) and `aurora-control-worker` (sha256 `11cf2ea3010a`).
  - **Peers**: Apache APISIX `3.21.0` (pre-installed on `bench-clean`), Kong Enterprise `3.16.0.4` Free Mode (`sha256 8d4ffa47d285`), and static HAProxy `3.4.9` (`USE_PCRE2_JIT=1`, `sha256 1686fd87858c`).
- **Origin Headroom (`127.0.0.1:8081`)**: Standalone `wrk -t4 -c256` against the fast-load `:8081` origin returned `240,522.2 RPS` (P1 GET), `222,231.0 RPS` (P2B POST 512 B), and `180,331.6 RPS` (P3 32-header GET) with `0` socket errors and `0` non-2xx responses. Origin request counting (`access_log` + `X-Origin-Hit`) was enabled strictly during Pass 0 and disabled for all load passes.
- **VM Snapshot Isolation**: Every gateway suite started from a fresh `virsh snapshot-revert velda-gw bench-clean` with deterministic `tc prio + netem` re-applied on `enp1s0`; all `16` benchmark entries recorded `0` socket errors and `0` non-2xx/3xx responses.

---

## 0. Native Resource-Limit Capability Audit

Each candidate's native request-bounds primitives were audited directly on `velda-gw` (inspecting `/usr/local/apisix/apisix/plugins/client-control.lua`, disassembling `/usr/local/share/lua/5.1/kong/plugins/request-size-limiting/handler.ljbc` via `luajit -bl`, and validating HAProxy `3.4.9` ACLs with `haproxy -c`):

| Metric | Aurora Edge (`resource_limit`) | Apache APISIX `3.21.0` (`client-control`) | Kong `3.16.0.4` Free (`request-size-limiting`) | HAProxy `3.4.9` (Native `http-request`) |
|---|---:|---:|---:|---:|
| Per-Route URI Length Cap (`414`) | Native (`max_uri_length`, path + optional `?query`, excludes `Host`) | N/S natively (no per-route field in `client-control.lua`) | N/S natively (no per-route field in `request-size-limiting`) | Native (`http-request deny deny_status 414 if { pathq,length gt N }`) |
| Per-Route Query Param Count (`414`) | Native (`max_query_params`, pigeonhole `qlen >= limit` + cold `memchr`) | N/S natively | N/S natively | Native (`{ query,length ge N } { query,regsub('[^&]+','',g),length ge N }`) |
| Per-Route Header Count (`431`) | Native (`max_headers_count` on `HeaderView::raw_base()`, excludes synthetic `x-request-id`) | N/S natively | N/S natively | Native (`http-request deny deny_status 431 if { req.hdr_cnt() gt N }`) |
| Per-Route Total Header Bytes (`431`) | Native (`max_header_bytes`, wire `sum(name + value + 4)`) | N/S natively | N/S natively | Native (`http-request deny deny_status 431 if { req.hdrs,length gt N }`) |
| Single-Header & Interleaved Duplicate Cap (`431`) | Native (`max_single_header_bytes`; skips hashing when `total <= max_single`, cold 256-slot stack table otherwise) | N/S natively | N/S natively | N/S natively (no per-arbitrary-name interleaved duplicate header aggregator) |
| Per-Route Body Size Cap (`Content-Length` & `chunked`, `413`) | Native (`max_body_bytes` up to `1 GiB`; pre-read CL check + streaming `ngx_http_gateway_request_body_filter` byte counter; `module.c` forces NGINX `client_max_body_size = 0`) | Native (`client-control.max_body_size`: Lua `Content-Length` check + `apisix_ngx_client.set_client_max_body_size` via APISIX-Runtime) | Native (`allowed_payload_size` + `size_unit: "bytes"`: Lua `Content-Length` check; chunked falls back to full `kong.request.get_raw_body()` buffer check) | Native (`req.hdr_val(content-length) gt N` for CL; `wait-for-body` + `req.body_size gt N` for chunked, bounded by `tune.bufsize`) |
| Require `Content-Length` on Chunked (`411`) | Native (`require_content_length: true` rejects `r->headers_in.chunked == 1` pre-read with `411`) | N/S natively | Partial (`require_content_length: true` in `handler.ljbc` explicitly skips `411` when `Transfer-Encoding == "chunked"`, only rejecting missing CL without chunked TE) | Native (`http-request deny deny_status 411 if is_strict has_te_chunked !has_cl`) |
| Anti-CPDoS `Cache-Control: no-store` on Rejections | Automatic on all `411`/`413`/`414`/`431` responses (both Rust `reject()` and C body-filter `413`) | Not emitted by default `client-control` `413` response | Not emitted by default `request-size-limiting` `413`/`411` response | Configurable per rule via `hdr Cache-Control no-store` |

All four candidates are evaluated across Pass 0 and Phases 1–3 using 100% native configuration (zero custom Lua or C scripts). Because Apache APISIX `client-control` and Kong `request-size-limiting` natively enforce request-body limits without per-route URI length, query parameter count, header count, header byte total, or interleaved duplicate header checks, and HAProxy `3.4.9` lacks a native per-arbitrary-name interleaved duplicate header aggregator, these scope differences are documented in Pass 0 and in each phase's variance section.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`), WAN Client `:8080` (`1:2`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin `:8081` (`1:3`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All four load phases run `wrk -t4 -c512` with isolated `Pass 1` (`3 x 8s` median + `/proc`), `Pass 2` (`8s` hardware PMU `:u/:k`), and `Pass 3` (`6s` syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`resource_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `832833b`, ABI v11, sha256 `14434a20f502`) + `aurora-control-worker` (`11cf2ea3010a`) | `openresty` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`, APISIX-Runtime) | `kong-enterprise-edition` `3.16.0.4` (Free Mode, `KONG_DATABASE=off`, sha256 `8d4ffa47d285`) | Static `HAProxy 3.4.9` (`USE_PCRE2_JIT=1`, sha256 `1686fd87858c`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `multi_accept on`, `access_log off`, `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, `keepalive: 512` | `KONG_NGINX_WORKER_PROCESSES=4`, `WORKER_CPU_AFFINITY=auto`, `reuseport`, `WORKER_CONNECTIONS=16384`, `PROXY_ACCESS_LOG=off`, `LOG_LEVEL=error`, `KEEPALIVE_POOL_SIZE=512` | `nbthread 4`, `cpu-map auto:1/1-4 0-3`, `bind :8080 shards by-thread`, `maxconn 65536`, `tune.bufsize 65536`, `no log`, `http-reuse always`, `server maxconn 512 pool-max-conn 512` |
| Phase 2A Config (Full Bounds GET) | `resource_limit`: `max_uri_length=4096`, `max_query_params=64`, `max_headers_count=64`, `max_header_bytes=16384`, `max_single_header_bytes=8192`, `max_body_bytes=1048576` | `client-control`: `max_body_size: 1048576` (body-only; URI/query/header checks N/S) | `request-size-limiting`: `allowed_payload_size: 1048576`, `size_unit: "bytes"`, `require_content_length: false` (body-only) | Native `http-request deny` ACLs: `pathq,length > 4096`, `query` params `> 64`, `req.hdr_cnt() > 64`, `req.hdrs,length > 16384`, `CL`/`req.body_size > 1048576` (single-header/dup N/S) |
| Phase 2B Config (POST 512 B Body) | `resource_limit`: same URI/query/header bounds + `max_body_bytes=65536` (activates `aurora_ingress_body_policy` + `ngx_http_gateway_request_body_filter` byte counting) | `client-control`: `max_body_size: 65536` | `request-size-limiting`: `allowed_payload_size: 65536`, `size_unit: "bytes"`, `require_content_length: false` | Same URI/query/header ACLs + `req.hdr_val(content-length) > 65536` + chunked `wait-for-body` (`req.body_size > 65536`) |
| Phase 3 Config (32-Header Stress) | `resource_limit`: `max_uri_length=4096`, `max_query_params=32`, `max_headers_count=64`, `max_header_bytes=16384`, `max_single_header_bytes=1024`, `max_body_bytes=1048576` (triggers cold stack hash table on every `1,596 B` request) | `client-control`: `max_body_size: 1048576` (body-only) | `request-size-limiting`: `allowed_payload_size: 1048576`, `size_unit: "bytes"`, `require_content_length: false` (body-only) | Same ACLs with `query` params `> 32`, `req.hdr_cnt() > 64`, `req.hdrs,length > 16384`, `CL`/`req.body_size > 1048576` (single-header/dup N/S) |
| Origin (`velda-obs:8081`) | `nginx/1.24.0 (Ubuntu)` (4 workers, `reuseport`, `return 200 "ok"`): `240,522.2 RPS` P1 GET, `222,231.0 RPS` P2B POST 512 B, `180,331.6 RPS` P3 32-header GET (`0` errs); access log enabled strictly during Pass 0 | Identical `:8081` origin on `192.168.122.20` | Identical `:8081` origin on `192.168.122.20` | Identical `:8081` origin on `192.168.122.20` |

---

## 2. Pass 0 — Functional & Security Correctness Probes (Origin Counter & Header Audit)

Executed from `velda-obs` against `velda-gw:8080` using a raw TCP HTTP/1.1 client (`/tmp/rlim_probe.py`) preserving exact header casing, duplicate header lines, and chunked framing. Each gateway ran tight limits (`max_uri_length=256`, `max_query_params=8`, `max_headers_count=16`, `max_header_bytes=2048`, `max_single_header_bytes=512`, `max_body_bytes=1024`) on `/` plus a second `/api/v1/strict` route with `require_content_length=true`. Origin hits were verified by counting line increments in `/tmp/origin_nginx/probe_access.log` on `velda-obs:8081` before and after each probe.

| Metric | Aurora Edge (`resource_limit`) | Apache APISIX `3.21.0` (`client-control`) | Kong `3.16.0.4` (`request-size-limiting`) | HAProxy `3.4.9` (Native ACLs) |
|---|---:|---:|---:|---:|
| **1. Baseline Allow & Exact Boundary Isolation** | | | | |
| **P0.1** Clean allow: `GET /api/v1/items?page=1&limit=20` (`6` headers) | `200`, origin hits: `1` | `200`, origin hits: `1` | `200`, origin hits: `1` | `200`, origin hits: `1` |
| **P0.7** Exact boundary allow: `POST /api/v1/upload` (`CL=1024`, `16` headers incl. `Host`/`CL`) | `200`, origin hits: `1` | `200`, origin hits: `1` | `200`, origin hits: `1` | `200`, origin hits: `1` |
| **2. URI & Query Parameter Bounds (`max_uri_length=256`, `max_query_params=8`)** | | | | |
| **P0.2** Oversized URI: `GET /api/v1/items?pad=<300B>` (`318 B > 256 B`) | `414`, `Cache-Control: no-store`, origin hits: `0` | `200`, origin hits: `1` | `200`, origin hits: `1` | `414`, `Cache-Control: no-store`, origin hits: `0` |
| **P0.3** Query param flood: `10` params (`a=1..j=10`, URI `54 B <= 256 B`) | `414`, `Cache-Control: no-store`, origin hits: `0` | `200`, origin hits: `1` | `200`, origin hits: `1` | `414`, `Cache-Control: no-store`, origin hits: `0` |
| **3. Header Count & Interleaved Duplicate Aggregation (`max_headers_count=16`, `max_single=512`, `max_total=2048`)** | | | | |
| **P0.4** Header count flood: `20` client headers (`> 16`) | `431`, `Cache-Control: no-store`, origin hits: `0` | `200`, origin hits: `1` | `200`, origin hits: `1` | `431`, `Cache-Control: no-store`, origin hits: `0` |
| **P0.5** Interleaved duplicate fragmentation: `Cookie` (`292 B`) + `X-Pad` + `COOKIE` (`292 B`, agg `576 B > 512 B`) | `431`, `Cache-Control: no-store`, origin hits: `0` | `200`, origin hits: `1` | `200`, origin hits: `1` | `200`, origin hits: `1` |
| **4. Request Body & Chunked Enforcement (`max_body_bytes=1024`, `/api/v1/strict` `require_content_length=true`)** | | | | |
| **P0.6a** Oversized `Content-Length`: `POST /api/v1/upload` (`CL=2048 > 1024`) | `413`, `Cache-Control: no-store`, origin hits: `0` | `413`, no `Cache-Control`, origin hits: `0` | `413`, no `Cache-Control`, origin hits: `0` | `413`, `Cache-Control: no-store`, origin hits: `0` |
| **P0.6b** Oversized chunked body: `POST /api/v1/upload` (`TE: chunked`, `2048 B > 1024 B`, no `CL`) | `413`, `Cache-Control: no-store`, origin hits: `0` | `413`, no `Cache-Control`, origin hits: `0` | `413`, no `Cache-Control`, origin hits: `0` | `413`, `Cache-Control: no-store`, origin hits: `0` |
| **P0.6c** `require_content_length=true` on chunked: `POST /api/v1/strict` (`TE: chunked`, `16 B`) | `411`, `Cache-Control: no-store`, origin hits: `0` | `200`, origin hits: `1` | `200`, origin hits: `1` | `411`, `Cache-Control: no-store`, origin hits: `0` |

**Sources of Measurement Variance / Error (Pass 0):**
- **Kong `request-size-limiting` Chunked Exemption (`P0.6c`)**: Bytecode disassembly of `/usr/local/share/lua/5.1/kong/plugins/request-size-limiting/handler.ljbc` (lines 49–74) confirmed that when `require_content_length: true` is configured without a `Content-Length` header, Kong checks `if headers["Transfer-Encoding"] ~= "chunked"` before returning `411`; requests carrying `Transfer-Encoding: chunked` bypass `411`, fall through to `kong.request.get_raw_body()`, and were forwarded to the origin (`200`, `origin_hits = 1`). Aurora (`r->headers_in.chunked == 1`) and HAProxy (`is_strict has_te_chunked !has_cl`) both rejected `P0.6c` with `411`, `Cache-Control: no-store`, and `origin_hits = 0`.
- **Native Scope Boundaries (`P0.2–P0.5`, `P0.6c`)**: APISIX `client-control` (`client-control.lua` schema exposes only `max_body_size`) and Kong `request-size-limiting` do not natively enforce per-route URI length (`P0.2`), query param count (`P0.3`), header count (`P0.4`), or interleaved duplicate header aggregation (`P0.5`), so those probes forwarded to `:8081` (`200`, `origin_hits = 1`). HAProxy `3.4.9` natively enforced `P0.2`, `P0.3`, `P0.4`, `P0.6a`, `P0.6b`, and `P0.6c` with `origin_hits = 0`, while forwarding `P0.5` (`200`, `origin_hits = 1`) because it has no single native primitive for aggregating interleaved duplicate headers across arbitrary names.
- **Anti-CPDoS `Cache-Control` Header & Streaming Chunked Rejection (`P0.6a–P0.6b`)**: Aurora emitted `Cache-Control: no-store` on all seven rejection probes (including `P0.6b` rejected mid-stream inside `ngx_http_gateway_request_body_filter` with NGINX's default `413` HTML body), and HAProxy emitted `Cache-Control: no-store` via explicit `hdr Cache-Control no-store` on `http-request deny`. APISIX and Kong rejected both `P0.6a` and `P0.6b` with `413` and `origin_hits = 0` without emitting `Cache-Control`.
- **Client-Header Isolation (`P0.7`)**: Sending exactly `16` client headers (`Host`, `Content-Type`, `Content-Length`, `Connection`, and `X-B01..X-B12`) with `Content-Length: 1024` returned `200` and `origin_hits = 1` on all four gateways, confirming Aurora's internal `x-request-id` directive does not increment `HeaderView::raw_base().len()` or trigger a false `431`.

---

## 3. Phase 1 — Baseline Raw Proxy (`resource_limit` Disabled, Clean GET)

Workload: `GET /api/v1/items?page=1&limit=20` (`wrk -t4 -c512`), request-limit plugins/ACLs disabled (`0` non-2xx/3xx responses and `0` socket errors across all four gateways).

| Metric | Aurora Edge (`resource_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | |
| Throughput (`req/s`) | **49,851.1** | **36,016.1** | **29,964.0** | **44,875.5** |
| Latency P50 (`ms`) | 9.92 | 14.05 | 16.35 | 10.94 |
| Latency P90 (`ms`) | 13.17 | 17.41 | 22.22 | 14.93 |
| Latency P99 (`ms`) | 16.61 | 21.83 | 30.62 | 20.80 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 65.7 | 233.4 | 1,454.0 | 42.2 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 28.8% / 18.5% | 32.9% / 30.0% / 16.8% | 39.1% / 26.7% / 15.1% | 19.6% / 30.2% / 18.1% |
| KVM Host CPU Steal (`%st`) | 13.31% | 13.12% | 11.57% | 13.84% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 132,985.2 | 238,068.4 | 286,508.3 | 160,939.0 |
| `instructions / req` | 66,740.9 | 120,541.9 | 143,779.0 | 89,457.2 |
| `user / kernel` insns/req | 18,154 / 50,605 | 61,756 / 54,891 | 81,302 / 57,052 | 37,455 / 51,138 |
| `IPC` (`insn / cycle`) | 0.502 | 0.506 | 0.502 | 0.556 |
| Kernel Cycles Share (`cycles:k %`) | 79.41% | 55.29% | 49.68% | 66.11% |
| Branch Miss Rate (`%`) | 1.41% | 1.47% | 1.83% | 1.05% |
| L1-dcache Load Miss Rate (`%`) | 10.76% | 13.59% | 13.59% | 8.85% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.95 | 4.58 | 4.61 | 4.22 |
| `epoll_wait / req` | 0.26 | 0.05 | 0.03 | 0.16 |
| `read / recv* / req` | 1.87 | 1.80 | 1.81 | 1.86 |
| `write* / send* / req` | 1.88 | 1.80 | 1.81 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 98 | 7 | 0 |
| `irq:softirq_entry / req` | 1.16 | 1.58 | 1.91 | 1.17 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, guest `%st` during Pass 1 measured `13.31%` (Aurora, `49,851.1 RPS`), `13.12%` (APISIX, `36,016.1 RPS`), `11.57%` (Kong, `29,964.0 RPS`), and `13.84%` (HAProxy, `44,875.5 RPS`).
- **Syscall Accounting & Process RSS**: Under `/proc/<pid>/io`, HAProxy reports `0.00 / 0.00` `syscr/syscw` per request because its event loop uses socket `recvfrom`/`sendto` (captured in Pass 3 tracepoints at `1.86` read/recv and `1.86` write/send per req), whereas NGINX-based gateways combine `recvfrom` with `writev` (incrementing `syscw` by `~2.00/req`). Summed multi-process `VmRSS` counts shared pages once per worker PID (Aurora `65.7 MiB`, APISIX `233.4 MiB`, Kong `1454.0 MiB`), while HAProxy runs a single multi-threaded process (`42.2 MiB`).

---

## 4. Phase 2 — Production Request-Bounds Workloads (`-t4 -c512`)

### 4.1 Phase 2A — Production Full Bounds Allow (GET, 8 Realistic Headers ~349 B)

Workload: `GET /api/v1/items?page=1&limit=20` with `8` realistic HTTP headers (`Host`, `User-Agent`, `Accept`, `Accept-Encoding`, `Accept-Language`, `X-Client-Id`, `X-Trace-Id`, `Authorization`; `349 B` wire total) via pre-formatted `/tmp/wrk_rlim_p2a.lua` (`wrk -t4 -c512`). Because `349 B <= 8,192 B` (`max_single_header_bytes`) and `qlen = 15 < 64` (`max_query_params`), Aurora evaluates all six configured bounds on its zero-hashing fast path.

| Metric | Aurora Edge (`resource_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **48,004.0** (-3.7%) | **31,113.1** (-13.6%) | **26,547.8** (-11.4%) | **42,448.6** (-5.4%) |
| Latency P50 (`ms`) | 10.34 (+4.2%) | 16.15 (+14.9%) | 18.64 (+14.0%) | 11.58 (+5.9%) |
| Latency P90 (`ms`) | 13.70 (+4.0%) | 20.52 (+17.9%) | 23.45 (+5.5%) | 15.84 (+6.1%) |
| Latency P99 (`ms`) | 17.62 (+6.1%) | 27.02 (+23.8%) | 38.98 (+27.3%) | 22.08 (+6.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 67.2 (+2.2%) | 234.8 (+0.6%) | 1,477.8 (+1.6%) | 43.6 (+3.3%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.2% / 30.7% / 18.2% | 37.7% / 27.1% / 15.0% | 43.5% / 24.1% / 14.6% | 23.0% / 29.8% / 17.3% |
| KVM Host CPU Steal (`%st`) | 13.69% | 12.60% | 11.07% | 13.56% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 141,001.2 (+6.0%) | 268,788.1 (+12.9%) | 329,526.6 (+15.0%) | 172,211.9 (+7.0%) |
| `instructions / req` | 76,403.8 (+14.5%) | 140,599.3 (+16.6%) | 162,111.9 (+12.8%) | 101,285.1 (+13.2%) |
| `user / kernel` insns/req | 26,676 / 50,300 | 78,750 / 55,625 | 95,390 / 58,424 | 48,263 / 51,110 |
| `IPC` (`insn / cycle`) | 0.542 | 0.523 | 0.492 | 0.588 |
| Kernel Cycles Share (`cycles:k %`) | 75.82% (-3.59 pp) | 50.26% (-5.03 pp) | 46.59% (-3.10 pp) | 62.76% (-3.35 pp) |
| Branch Miss Rate (`%`) | 1.29% (-0.13 pp) | 1.54% (+0.06 pp) | 1.93% (+0.10 pp) | 0.96% (-0.09 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.11% (-0.64 pp) | 14.28% (+0.69 pp) | 13.91% (+0.33 pp) | 8.64% (-0.21 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.70 (-4.9%) | 4.77 (+4.1%) | 4.71 (+2.2%) | 4.14 (-1.8%) |
| `epoll_wait / req` | 0.21 | 0.04 | 0.03 | 0.13 |
| `read / recv* / req` | 1.79 | 1.88 | 1.85 | 1.87 |
| `write* / send* / req` | 1.80 | 1.88 | 1.85 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 4 | 0 | 0 |
| `irq:softirq_entry / req` | 1.11 | 1.87 | 2.11 | 1.22 |

**Sources of Measurement Variance / Error (Phase 2A):**
- **Header-Parsing Overhead vs Plugin Scope**: Relative to P1 (`1` header: `Host`), P2A adds `7` realistic headers (`+~322 B` per request) parsed and forwarded by every gateway alongside active limit checks. Aurora (`48,004.0 RPS`, `-3.7%` vs P1, `+8,522` user insns/req, `futex = 0`, `mm = 0`) enforced all six bounds; HAProxy (`42,448.6 RPS`, `-5.4%`, `+10,807` user insns/req) enforced URI, query-count, header-count, header-bytes, and body bounds; APISIX (`31,113.1 RPS`, `-13.6%`, `+16,994` user insns/req) and Kong (`26,547.8 RPS`, `-11.4%`, `+14,088` user insns/req) executed body-size checks only.
- **Guest KVM CPU Steal (`%st`)**: Guest `%st` in Pass 1 measured `13.69%` (Aurora), `12.60%` (APISIX), `11.07%` (Kong), and `13.56%` (HAProxy).

### 4.2 Phase 2B — POST Body Limit Allow (`POST /api/v1/upload`, 512 B JSON Body)

Workload: `POST /api/v1/upload` carrying an exact `512 B` JSON body (`Content-Length: 512`, `Content-Type: application/json`, `Host`, `User-Agent`, `Accept`) via `/tmp/wrk_rlim_p2b.lua` (`wrk -t4 -c512`) with `max_body_bytes=65536` (`64 KiB`) plus all other bounds active. On Aurora, this exercises `aurora_ingress_body_policy` -> `ngx_http_read_client_request_body` -> `ngx_http_gateway_request_body_filter` real-byte counting -> `aurora_phase_ingress` -> `proxy_pass` (`r->preserve_body = 1`).

| Metric | Aurora Edge (`resource_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **46,828.7** (-6.1%) | **31,989.0** (-11.2%) | **24,752.5** (-17.4%) | **41,095.1** (-8.4%) |
| Latency P50 (`ms`) | 10.56 (+6.5%) | 15.69 (+11.7%) | 19.58 (+19.8%) | 12.02 (+9.9%) |
| Latency P90 (`ms`) | 14.15 (+7.4%) | 19.76 (+13.5%) | 27.45 (+23.5%) | 16.23 (+8.7%) |
| Latency P99 (`ms`) | 18.96 (+14.1%) | 24.89 (+14.0%) | 46.51 (+51.9%) | 21.33 (+2.5%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 68.0 (+3.5%) | 235.2 (+0.8%) | 1,476.7 (+1.6%) | 44.4 (+5.3%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.9% / 30.3% / 17.9% | 35.5% / 28.8% / 15.5% | 41.1% / 24.4% / 14.3% | 23.2% / 30.2% / 17.0% |
| KVM Host CPU Steal (`%st`) | 14.26% | 13.13% | 11.93% | 13.50% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 137,220.4 (+3.2%) | 264,344.9 (+11.0%) | 312,561.9 (+9.1%) | 177,097.1 (+10.0%) |
| `instructions / req` | 73,361.7 (+9.9%) | 134,948.0 (+12.0%) | 152,484.5 (+6.1%) | 101,922.4 (+13.9%) |
| `user / kernel` insns/req | 23,883 / 50,591 | 73,329 / 56,337 | 88,326 / 56,964 | 47,666 / 52,602 |
| `IPC` (`insn / cycle`) | 0.535 | 0.510 | 0.488 | 0.576 |
| Kernel Cycles Share (`cycles:k %`) | 76.45% (-2.96 pp) | 52.03% (-3.26 pp) | 47.31% (-2.37 pp) | 62.91% (-3.20 pp) |
| Branch Miss Rate (`%`) | 1.35% (-0.06 pp) | 1.36% (-0.12 pp) | 1.88% (+0.04 pp) | 1.00% (-0.06 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.58% (-0.17 pp) | 14.37% (+0.79 pp) | 14.12% (+0.53 pp) | 8.94% (+0.09 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.87 (-1.5%) | 4.68 (+2.3%) | 4.75 (+3.0%) | 4.12 (-2.5%) |
| `epoll_wait / req` | 0.22 | 0.04 | 0.03 | 0.13 |
| `read / recv* / req` | 1.86 | 1.85 | 1.86 | 1.86 |
| `write* / send* / req` | 1.86 | 1.85 | 1.86 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 29 | 0 | 0 |
| `irq:softirq_entry / req` | 1.13 | 1.71 | 2.13 | 1.20 |

**Sources of Measurement Variance / Error (Phase 2B):**
- **Different Body-Inspection Mechanics Across Gateways**: On `POST` with `Content-Length: 512`, Aurora arms `ngx_http_gateway_request_body_filter` to count actual received body bytes before forwarding (`46,828.7 RPS`, `-6.1%` vs P1, `+5,729` user insns/req, `futex = 0`, `mm = 0`). APISIX `client-control` validates `Content-Length` in Lua and invokes `apisix_ngx_client.set_client_max_body_size(65536)` (`31,989.0 RPS`, `-11.2%`, `+11,573` user insns/req). Kong `request-size-limiting` checks `tonumber(headers["content-length"])` without invoking `get_raw_body()` when `Content-Length` is present (`24,752.5 RPS`, `-17.4%`, `+7,024` user insns/req). HAProxy checks `req.hdr_val(content-length) gt 65536` alongside its URI/query/header ACLs and skips `wait-for-body` when `Transfer-Encoding: chunked` is absent (`41,095.1 RPS`, `-8.4%`, `+10,211` user insns/req).
- **POST Payload Wire Volume & KVM Steal**: Adding `512 B` of request payload increases network copy volume across `velda-obs` -> `velda-gw` -> `velda-obs:8081` compared to P1 GET; guest `%st` measured `14.26%` (Aurora), `13.13%` (APISIX), `11.93%` (Kong), and `13.50%` (HAProxy).

---

## 5. Phase 3 — 32-Header Stress + Cold Aggregation Trigger (`~1.6 KiB` Headers)

Workload: `GET /api/v1/items?page=1&limit=20&a=1&b=2&c=3&d=4` carrying `32` client headers (`Host`, `29` distinct `X-Header-01..29`, and `2` interleaved `X-Dup` headers; `1,596 B` total wire header bytes) via `/tmp/wrk_rlim_p3.lua` (`wrk -t4 -c512`). Configured limits: `max_uri_length=4096`, `max_query_params=32`, `max_headers_count=64`, `max_header_bytes=16384`, `max_single_header_bytes=1024`, `max_body_bytes=1048576`. Because `total (1,596 B) > max_single_header_bytes (1,024 B)`, every request on Aurora enters `has_aggregated_header_overflow()` (256-slot stack hash table, hashing all `32` headers and merging the interleaved `X-Dup` pair with zero heap allocations).

| Metric | Aurora Edge (`resource_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **36,341.7** (-27.1%) | **23,648.3** (-34.3%) | **19,990.5** (-33.3%) | **32,517.5** (-27.5%) |
| Latency P50 (`ms`) | 13.59 (+37.0%) | 21.02 (+49.6%) | 24.97 (+52.7%) | 15.33 (+40.1%) |
| Latency P90 (`ms`) | 17.95 (+36.3%) | 27.54 (+58.2%) | 32.24 (+45.1%) | 20.33 (+36.2%) |
| Latency P99 (`ms`) | 24.40 (+46.9%) | 38.21 (+75.0%) | 45.51 (+48.6%) | 28.66 (+37.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 102.2 (+55.4%) | 253.2 (+8.5%) | 1,499.2 (+3.1%) | 46.5 (+10.2%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 18.9% / 35.9% / 17.4% | 35.8% / 27.8% / 15.2% | 39.4% / 25.9% / 15.1% | 24.2% / 33.3% / 16.7% |
| KVM Host CPU Steal (`%st`) | 14.89% | 12.23% | 11.61% | 14.09% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.01 | 0.00 / 2.01 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 197,645.2 (+48.6%) | 370,386.6 (+55.6%) | 442,945.9 (+54.6%) | 214,705.7 (+33.4%) |
| `instructions / req` | 123,105.1 (+84.5%) | 192,936.0 (+60.1%) | 217,260.1 (+51.1%) | 145,216.6 (+62.3%) |
| `user / kernel` insns/req | 52,908 / 69,792 | 106,952 / 78,688 | 125,944 / 80,776 | 74,009 / 67,467 |
| `IPC` (`insn / cycle`) | 0.623 | 0.521 | 0.490 | 0.676 |
| Kernel Cycles Share (`cycles:k %`) | 71.68% (-7.74 pp) | 50.49% (-4.80 pp) | 45.58% (-4.11 pp) | 64.53% (-1.58 pp) |
| Branch Miss Rate (`%`) | 1.14% (-0.28 pp) | 1.60% (+0.12 pp) | 1.91% (+0.08 pp) | 0.85% (-0.21 pp) |
| L1-dcache Load Miss Rate (`%`) | 9.12% (-1.63 pp) | 13.37% (-0.22 pp) | 13.52% (-0.07 pp) | 7.90% (-0.95 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 6.68 (+35.1%) | 6.62 (+44.4%) | 6.60 (+43.1%) | 3.90 (-7.6%) |
| `epoll_wait / req` | 0.08 | 0.03 | 0.03 | 0.09 |
| `read / recv* / req` | 2.82 | 2.81 | 2.79 | 1.80 |
| `write* / send* / req` | 1.89 | 1.87 | 1.86 | 1.80 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 3 | 4 | 56 | 0 |
| `irq:softirq_entry / req` | 1.44 | 2.53 | 2.91 | 1.50 |

**Sources of Measurement Variance / Error (Phase 3):**
- **NGINX `1 KiB` Default Header Buffer Split (`read/recv*` +1.0/req)**: Because the `~1.6 KiB` request header block exceeds both a single `1500 B` Ethernet MTU frame and NGINX's default `client_header_buffer_size` (`1k`), all three NGINX-based gateways (Aurora, APISIX, Kong) issued an extra `recvfrom` per request (`read / recv* / req` rose from `1.80–1.87` in P1 to `2.82` on Aurora, `2.81` on APISIX, and `2.79` on Kong) and allocated `8 KiB` `large_client_header_buffers` slots across active connections (increasing RSS by `+36.4 MiB` on Aurora, `+19.9 MiB` on APISIX, and `+45.3 MiB` on Kong). HAProxy's `tune.bufsize 65536` held the header block in its pre-allocated connection buffer (`read / recv* / req = 1.80`, RSS `+4.3 MiB`).
- **Cold Stack Hash-Table Aggregation Scope**: Aurora executed its cold stack hash-table duplicate aggregator on 100% of Phase 3 requests (`36,341.7 RPS`, `-27.1%` vs P1, `+34,754` user insns/req, `futex = 0`, `mm = 3` from `large_client_header_buffers` growth). HAProxy (`32,517.5 RPS`, `-27.5%`, `+36,554` user insns/req) enforced URI, query-count, header-count, total-header-bytes, and body bounds without duplicate-header aggregation; APISIX (`23,648.3 RPS`, `-34.3%`, `+45,196` user insns/req) and Kong (`19,990.5 RPS`, `-33.3%`, `+44,642` user insns/req) enforced body size only.
- **Guest KVM CPU Steal (`%st`)**: Guest `%st` during Phase 3 Pass 1 measured `14.89%` (Aurora), `12.23%` (APISIX), `11.61%` (Kong), and `14.09%` (HAProxy).
