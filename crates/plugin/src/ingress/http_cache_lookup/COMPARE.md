# Paired HTTP Cache Comparison (`http_cache_lookup` + `http_cache_store` vs NGINX `proxy_cache` & APISIX `proxy-cache`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's paired in-memory HTTP cache (`http_cache_lookup` ingress + `http_cache_store` egress with Stage-HEAD `wants_response_body` gating and async shadow precompression, commit `34c254d`) against Vanilla NGINX `1.31.10` (`proxy_cache` on `/dev/shm` tmpfs) and Apache APISIX `3.21.0` (`proxy-cache` `memory` strategy) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`http_cache_lookup` + `http_cache_store`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `34c254d`, sha256 `62bc26874885a93888d0770067cdbd5c6e3d47537cdd6f79c91618d3267c9cba`) and `aurora-control-worker` (sha256 `bbd0880c1690a0b70a826e0a654a9818534c6da029270e9fa9dda4cb848f645f`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (`proxy_cache` backed by RAM tmpfs `/dev/shm/nginx-cache`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, `proxy-cache` `memory` strategy) on `velda-gw` `bench-clean`.
- **Origin Payload & Standalone Headroom (`velda-obs`, `redis-server` stopped, `0` errors)**:
  - `64` distinct `2,048 B` JSON catalog items (`/api/v1/item/00..63`, `Content-Type: application/json`, `Cache-Control: public, max-age=300`) served by 4-worker `nginx/1.24.0` on `:8081` (`open_file_cache` warm) with `stub_status` origin hit accounting on `:8089`.
  - Standalone `:8081` headroom (`wrk -t4 -c256 -d3s`): `173,827.3 RPS` (`387.8 MiB/s`, `0` errors).
- **VM Isolation & Zero Errors**: `redis-server` was stopped and verified absent on `velda-obs` prior to all probes and load phases. All `12` benchmark entries completed with `0` socket errors and `0` non-2xx/3xx responses.

---

## 0. Native HTTP Response Caching Capability Audit

Five candidate gateways installed on `velda-gw` were audited directly against binaries and source files (`/usr/local/apisix/apisix/plugins/proxy-cache/`, `/usr/sbin/nginx -V`, `/opt/bench/envoy-1.40`, `haproxy -vv`):

| Metric | Aurora Edge (`http_cache_lookup` + `store`) | Vanilla NGINX `1.31.10` (`proxy_cache`) | Apache APISIX `3.21.0` (`proxy-cache`) | Envoy `1.40.2` | HAProxy `3.3.19` (`cache`) |
|---|---:|---:|---:|---:|---:|
| In-Memory Zero-Copy Serving Architecture | Per-worker sharded `FxHashMap` (`Arc<[u8]>` zero-copy `LocalResponse::from_shared`, `0` VFS file I/O per hit) | File-backed cache (`openat`/`fstat`/`pread`/`close` per hit even on tmpfs `/dev/shm`) | Lua `ngx.shared.DICT` (`memory` strategy) or NGINX disk cache (`disk` strategy); deserializes headers/body per hit under shared-dict lock | Experimental `envoy.filters.http.cache` (`simple_http_cache` memory store) | Native `[CACHE]` RAM slab (`total-max-size`, `max-object-size`); no async multi-codec precompression |
| Async Multi-Codec Precompression (`zstd`/`br`/`gzip`) | Native (`async_precompression: true` encodes `gzip`, `br`, `zstd` once on shadow worker; negotiated zero-copy per `Accept-Encoding`) | N/S (on-the-fly `gzip` per request only; no native `brotli` or `zstd` modules in `/usr/sbin/nginx -V`) | N/S (relies on NGINX on-the-fly `gzip` per request; no precompressed `zstd`/`br` variants) | N/S (separate compressor filter runs per request) | N/S (on-the-fly compression filter only) |
| RFC 9111 Cacheability & Keying Controls | 128-bit salted SipHash-2-4 over `(route_id, method, host, path, query, key_headers)`; skips `Set-Cookie`, `Vary: *`, unkeyed `Vary`, `private`/`no-store`/`no-cache` (incl. parameterized forms); subtracts upstream `Age`; Stage-HEAD `wants_response_body` gating | `proxy_cache_key` customizable; skips `Set-Cookie`, `Vary: *`, `private`/`no-store`; omits `Age` header on HIT; requires explicit `proxy_cache_bypass`/`proxy_no_cache` for auth | `cache_key` customizable; `memory_handler.lua` supports `Vary` index, `Age`, `Cache-Control`, `Set-Cookie`; requires `cache_bypass`/`no_cache` vars for auth | RFC 9111 directives via `envoy.filters.http.cache` | Basic `Cache-Control` / `Age` support (`cache` section); limited `Vary` handling (`process-vary`) |

Vanilla NGINX `1.31.10` (`proxy_cache` on tmpfs RAM) and Apache APISIX `3.21.0` (`proxy-cache` `memory` strategy) represent the direct NGINX/OpenResty peer baselines and are evaluated head-to-head with Aurora Edge across Pass 0 and Phases 1–4.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + `2,048 B` JSON Origin at `192.168.122.20`, `redis-server` stopped), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All four load phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc` + `velda-obs` `stub_status` origin hit delta), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`http_cache_lookup` + `store`) | Vanilla NGINX `1.31.10` (`proxy_cache`) | Apache APISIX `3.21.0` (`proxy-cache`) |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `34c254d`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` (`proxy_cache` backed by `/dev/shm/nginx-cache` tmpfs) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML data-plane (`proxy-cache` `memory` strategy) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, primary `keepalive: 512` |
| Cache & Compression Settings | Zone `edge_json_zone` (`max_memory_mb: 64`, `default_ttl_secs: 300`, `respect_cache_control: true`, `bypass_authenticated_requests: true`, `async_precompression: true`, `preferred_encodings: [zstd, br, gzip]`) | P2/P4: `proxy_cache_path /dev/shm/nginx-cache keys_zone=ramcache:64m max_size=256m use_temp_path=off`, `proxy_cache_bypass` + `proxy_no_cache` on auth/cookie/CC; P3 adds `gzip on; gzip_comp_level 4; gzip_types application/json` | P2/P4: `cache_strategy: memory`, `cache_zone: memory_cache` (`64m`), `cache_control: true`, `cache_bypass`/`no_cache` on `$http_authorization`/`$http_cookie`; P3 adds `gzip on; gzip_comp_level 4; gzip_types application/json` |
| Origin Service (`velda-obs:8081`, Redis Stopped) | 4-worker `nginx/1.24.0` serving `64` distinct `2,048 B` JSON items (`/api/v1/item/00..63`, `Cache-Control: public, max-age=300`, standalone `173,827.3 RPS` / `387.8 MiB/s`); `redis-server` stopped | Identical `velda-obs` host state (`2,048 B` JSON origin + `stub_status`, `redis-server` stopped) | Identical `velda-obs` host state (`2,048 B` JSON origin + `stub_status`, `redis-server` stopped) |

---

## 2. Pass 0 — End-to-End FFI Egress Store, RFC 9111 & Async Precompression Probes

Executed from `velda-obs` against `velda-gw:8080` over a keep-alive connection backed by an instrumented `2,048 B` JSON origin on `:8081` tracking exact per-URI origin hit counts (`/__stats`).

| Metric | Aurora Edge (`http_cache_lookup` + `http_cache_store`) | Vanilla NGINX `1.31.10` (`proxy_cache` tmpfs) | Apache APISIX `3.21.0` (`proxy-cache` memory) |
|---|---:|---:|---:|
| **1. End-to-End Store, HIT Metadata & `(host, path, query)` Key Isolation** |  |  |  |
| **P0.1** Req #1 `GET /api/v1/item/1?a=1` (cold store via `wants_response_body`) | `200`, `X-Cache: MISS` (stored on NGINX FFI egress) | `200`, `X-Cache: MISS` | `200`, `Apisix-Cache-Status: MISS` |
| **P0.2** Req #2 `GET /api/v1/item/1?a=1` (warm HIT, `0` origin hit) | `200`, `X-Cache: HIT`, `Age: 0`, `Vary: Accept-Encoding` | `200`, `X-Cache: HIT`, omits `Age`, `Vary: Accept-Encoding` | `200`, `Apisix-Cache-Status: HIT`, `Age: 0`, `Vary: Accept-Encoding` |
| **P0.3** Path `/api/v1/item/2?a=1` & Query `/api/v1/item/1?a=2` isolation | `MISS` (`1` hit) / `MISS` (`1` hit) | `MISS` (`1` hit) / `MISS` (`1` hit) | `MISS` (`1` hit) / `MISS` (`1` hit) |
| **2. RFC 9111 Uncacheable Enforcement & Authenticated Bypass** |  |  |  |
| **P0.4** `Set-Cookie` / `Vary: *` / `Cache-Control: private="Set-Cookie"` (`2` reqs each) | Origin hits: `2/2`, `2/2`, `2/2` (never cached) | Origin hits: `2/2`, `2/2`, `2/2` (never cached) | Origin hits: `2/2`, `2/2`, `2/2` (never cached) |
| **P0.5** `Authorization: Bearer x` & `Cookie: sid=1` bypass on cached URL | Both bypassed (`3` total hits on `/item/1?a=1` = 1 cold + 0 HIT + 2 bypasses) | Both `X-Cache: BYPASS` (`3` total hits) | Both `Apisix-Cache-Status: BYPASS` (`3` total hits) |
| **3. Content Negotiation & Async Precompression (`2,048 B` JSON -> `180 ms` wait)** |  |  |  |
| **P0.6a** `Accept-Encoding: gzip` (`0` extra origin hits) | `X-Cache: HIT`, `Content-Encoding: gzip`, `330 B` (precompressed, verified valid gzip) | `X-Cache: HIT`, `Content-Encoding: gzip`, `335 B` (on-the-fly gzip) | `Apisix-Cache-Status: HIT`, `Content-Encoding: gzip`, `335 B` (on-the-fly gzip) |
| **P0.6b** `Accept-Encoding: zstd` / `br` (`0` extra origin hits) | `HIT` `zstd` (`316 B`) / `HIT` `br` (`274 B`), total origin hits `1` | `HIT` uncompressed `2048 B` / `2048 B` (no native zstd/br module) | `HIT` uncompressed `2048 B` / `2048 B` (no native zstd/br module) |

**Sources of Measurement Variance / Error (Pass 0):**
- **End-to-End NGINX FFI Egress Store (`P0.1`–`P0.3`)**: On Req #1 (`/api/v1/item/1?a=1`), Aurora's `http_cache_store` Stage-HEAD `wants_response_body` signaled NGINX to buffer the cacheable `200 OK` JSON response, stored it in `edge_json_zone`, and returned `X-Cache: MISS`. Req #2 hit `http_cache_lookup` directly (`X-Cache: HIT`, `Age: 0`, `Vary: Accept-Encoding`, `0` origin hits). Requests to `/api/v1/item/2?a=1` and `/api/v1/item/1?a=2` both returned `X-Cache: MISS` (`1` origin hit each), verifying `(host, path, query)` keying without prefix collision.
- **RFC 9111 & Authenticated Bypass (`P0.4`–`P0.5`)**: All three gateways refused to cache `Set-Cookie`, `Vary: *`, and `Cache-Control: private="Set-Cookie"` (`2/2` origin hits each) and bypassed the cache when `Authorization: Bearer x` or `Cookie: sid=1` was sent on the cached URL (`3` total hits on `/api/v1/item/1?a=1`: `1` initial MISS + `0` HIT + `2` bypasses).
- **Async Precompression vs On-the-Fly `gzip` (`P0.6`)**: After populating `/api/v1/item/99?precomp=1` (`2,048 B` raw, `1` origin hit) and waiting `180 ms`, Aurora served precompressed `X-Cache: HIT` responses for `gzip` (`330 B`, decompressed byte-identical to raw), `zstd` (`316 B`), and `br` (`274 B`) with `0` additional origin hits. Vanilla NGINX `1.31.10` and APISIX `3.21.0` served `gzip` (`335 B`) by compressing on-the-fly per request and fell back to uncompressed `2,048 B` bodies for `zstd` and `br`.

---

## 3. Phase 1 — Baseline Raw Proxy (`64` Rotating `2,048 B` JSON URLs, Cache Disabled)

Workload: `GET /api/v1/item/00..63` (`wrk -t4 -c512 --timeout 5s`, `2,048 B` JSON payload) proxied directly to `:8081` with caching disabled (`0%` cache offload, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (cache off) | Vanilla NGINX `1.31.10` (cache off) | Apache APISIX `3.21.0` (cache off) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **41,645.6** | **40,747.1** | **28,418.0** |
| Wire Transfer (`MiB/s` / `Gbps`) | 92.54 MiB/s (0.776 Gbps) | 90.58 MiB/s (0.760 Gbps) | 63.17 MiB/s (0.530 Gbps) |
| Latency P50 (`ms`) | 11.91 | 12.17 | 17.80 |
| Latency P90 (`ms`) | 15.81 | 16.17 | 22.01 |
| Latency P99 (`ms`) | 19.93 | 20.19 | 26.65 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 67.2 | 54.9 | 228.7 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 75,420 / 260 | 74,850 / 0 | 95,210 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.4% / 30.7% / 20.8% | 10.5% / 31.8% / 20.8% | 30.7% / 32.8% / 17.0% |
| KVM Host CPU Steal (`%st`) | 14.34% | 14.71% | 14.27% |
| VFS `/proc/io` `syscr / syscw` per req | 0.01 / 2.01 | 0.01 / 2.00 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 170,081.7 | 158,611.9 | 307,332.7 |
| `instructions / req` | 92,539.4 | 87,162.9 | 151,142.7 |
| `user / kernel` insns/req | 23,450 / 71,389 | 19,440 / 70,217 | 69,222 / 77,796 |
| `IPC` (`insn / cycle`) | 0.544 | 0.550 | 0.492 |
| Kernel Cycles Share (`cycles:k %`) | 82.39% | 85.05% | 58.13% |
| Branch Miss Rate (`%`) | 1.32% | 1.26% | 1.51% |
| L1-dcache Load Miss Rate (`%`) | 10.71% | 10.91% | 13.59% |
| `dTLB-load-misses / req` | 53.09 | 50.25 | 183.24 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.02 | 5.01 | 4.90 |
| `epoll_wait / req` | 0.17 | 0.18 | 0.04 |
| `read / recv* / req` | 1.93 | 1.93 | 1.93 |
| `write* / send* / req` | 1.94 | 1.93 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 43 |
| `irq:softirq_entry / req` | 1.47 | 1.41 | 2.25 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Payload Size Impact on Baseline Throughput**: Proxying `2,048 B` JSON responses (`~90.6`–`92.5 MiB/s` on Aurora and Vanilla NGINX) raises per-request TCP copy and checksum work relative to tiny `2 B` health payloads, establishing Phase 1 baselines of `41,645.6 RPS` (Aurora), `40,747.1 RPS` (Vanilla NGINX), and `28,418.0 RPS` (APISIX).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `14.34%` (Aurora), `14.71%` (Vanilla NGINX), and `14.27%` (APISIX).

---

## 4. Phase 2 — Warm Cache HIT (`64` Cached `2,048 B` JSON URLs, Raw Identity)

Workload: `GET /api/v1/item/00..63` (`wrk -t4 -c512 --timeout 5s`, no `Accept-Encoding`) after a `3s` warmup populates all `64` entries across all `4` workers. Every candidate achieved `0` origin `:8081` hits (`100.00%` origin offload) with `0` socket errors and `0` non-2xx/3xx.

| Metric | Aurora Edge (`http_cache_lookup` + `store`) | Vanilla NGINX `1.31.10` (`proxy_cache` tmpfs) | Apache APISIX `3.21.0` (`proxy-cache` memory) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **71,560.0** (+71.8%) | **54,228.5** (+33.1%) | **27,286.5** (-4.0%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 163.92 MiB/s (1.375 Gbps) | 121.28 MiB/s (1.017 Gbps) | 62.04 MiB/s (0.520 Gbps) |
| Latency P50 (`ms`) | 6.99 (-41.3%) | 9.11 (-25.1%) | 18.27 (+2.6%) |
| Latency P90 (`ms`) | 9.37 (-40.7%) | 12.02 (-25.7%) | 23.46 (+6.6%) |
| Latency P99 (`ms`) | 11.90 (-40.3%) | 15.46 (-23.4%) | 30.77 (+15.5%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 82.1 (+22.2%) | 72.9 (+32.9%) | 228.9 (+0.1%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 63,500 / 230 | 84,430 / 0 | 96,120 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.6% / 23.2% / 19.9% | 13.4% / 38.8% / 19.3% | 47.7% / 20.8% / 16.5% |
| KVM Host CPU Steal (`%st`) | 13.68% | 14.55% | 11.43% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 2.00 / 2.00 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 74,926.4 (-55.9%) | 131,899.7 (-16.8%) | 361,870.4 (+17.7%) |
| `instructions / req` | 48,223.7 (-47.9%) | 83,350.7 (-4.4%) | 256,941.4 (+70.0%) |
| `user / kernel` insns/req | 16,428 / 32,182 | 20,462 / 64,497 | 177,699 / 61,296 |
| `IPC` (`insn / cycle`) | 0.644 | 0.632 | 0.710 |
| Kernel Cycles Share (`cycles:k %`) | 75.64% (-6.75 pp) | 80.06% (-4.99 pp) | 38.85% (-19.28 pp) |
| Branch Miss Rate (`%`) | 1.19% (-0.13 pp) | 0.99% (-0.27 pp) | 1.61% (+0.10 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.83% (+0.12 pp) | 9.25% (-1.67 pp) | 9.42% (-4.17 pp) |
| `dTLB-load-misses / req` | 21.21 | 37.16 | 350.15 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 2.09 (-58.4%) | 8.85 (+76.5%) | 2.94 (-40.1%) |
| `epoll_wait / req` | 0.22 | 0.08 | 0.02 |
| `read / recv* / req` | 0.93 | 0.97 | 0.96 |
| `write* / send* / req` | 0.93 | 0.97 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 50 | 36 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 0 |
| `irq:softirq_entry / req` | 0.77 | 1.09 | 2.23 |

| Metric | Aurora Edge (`http_cache_lookup` + `store`) | Vanilla NGINX `1.31.10` (`proxy_cache` tmpfs) | Apache APISIX `3.21.0` (`proxy-cache` memory) |
|---|---:|---:|---:|
| **Origin Offload & `tc netem` Traffic Verification (`velda-obs:8081` `stub_status` & `enp1s0` Delta over `3 x 8s`)** |  |  |  |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,725,097 | 1,307,667 | 652,757 |
| Origin `:8081` Hits (`stub_status` Delta) | 0 | 0 | 0 |
| Effective Origin Cache Offload (`%`) | 100.00% | 100.00% | 100.00% |
| Origin Band `netem 30:` (`:8081`) Egress Pkts | 0 | 0 | 0 |
| WAN Band `netem 20:` (`:8080`) Egress Bytes (`MiB`) | 4,172.9 | 3,107.9 | 1,616.7 |

**Sources of Measurement Variance / Error (Phase 2):**
- **In-Memory Zero-Copy vs tmpfs File I/O vs Shared-Dict Deserialization**: Serving `2,048 B` hits directly from per-worker `Arc<[u8]>` buffers without VFS file syscalls or locks enabled Aurora to run `48,223.7 insns/req` (`-47.9%` vs P1), `2.09 syscalls/req`, and `futex = 0` at `71,560.0 RPS` (`+71.8%` vs P1, `P99 = 11.90 ms`, `163.92 MiB/s`). Vanilla NGINX `proxy_cache` on `/dev/shm` tmpfs still issues file descriptor syscalls (`openat`, `fstat`, `pread`, `close`) and zone lock operations per hit (`8.85 syscalls/req`, `83,350.7 insns/req`, `futex = 50`), reaching `54,228.5 RPS` (`+33.1%` vs P1, `P99 = 15.46 ms`). APISIX `proxy-cache` (`memory`) serialized/deserialized cached entries in Lua `ngx.shared.DICT` (`256,941.4 insns/req`, `futex = 36`), reaching `27,286.5 RPS` (`-4.0%` vs P1, `P99 = 30.77 ms`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.68%` (Aurora), `14.55%` (Vanilla NGINX), and `11.43%` (APISIX).

---

## 5. Phase 3 — Warm Precompressed Cache HIT (`Accept-Encoding: zstd, br, gzip`)

Workload: `GET /api/v1/item/00..63` (`wrk -t4 -c512 --timeout 5s`, `Accept-Encoding: zstd, br, gzip`). Aurora serves its shadow-precompressed `zstd` variant (`316 B`) zero-copy; Vanilla NGINX and APISIX serve cached entries through `gzip` (`gzip_comp_level 4`, `335 B`). All three achieved `0` origin `:8081` hits (`100.00%` offload) and `0` socket errors.

| Metric | Aurora Edge (precompressed `zstd` zero-copy) | Vanilla NGINX `1.31.10` (`proxy_cache` + `gzip`) | Apache APISIX `3.21.0` (`proxy-cache` + `gzip`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **75,507.0** (+81.3%) | **53,417.6** (+31.1%) | **28,304.5** (-0.4%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 55.47 MiB/s (0.465 Gbps) | 38.57 MiB/s (0.324 Gbps) | 21.01 MiB/s (0.176 Gbps) |
| Latency P50 (`ms`) | 6.66 (-44.1%) | 9.51 (-21.9%) | 17.83 (+0.2%) |
| Latency P90 (`ms`) | 8.89 (-43.8%) | 11.77 (-27.2%) | 21.13 (-4.0%) |
| Latency P99 (`ms`) | 11.26 (-43.5%) | 13.73 (-32.0%) | 28.56 (+7.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 85.5 (+27.1%) | 73.3 (+33.7%) | 228.7 (+0.0%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 60,380 / 220 | 95,920 / 0 | 96,130 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.1% / 22.3% / 17.6% | 45.2% / 26.8% / 14.2% | 70.1% / 10.3% / 9.9% |
| KVM Host CPU Steal (`%st`) | 11.91% | 9.90% | 6.07% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 2.00 / 1.00 | 0.00 / 1.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 65,862.2 (-61.3%) | 193,916.4 (+22.3%) | 427,582.8 (+39.1%) |
| `instructions / req` | 44,483.8 (-51.9%) | 210,343.3 (+141.3%) | 374,427.3 (+147.7%) |
| `user / kernel` insns/req | 18,987 / 25,255 | 152,473 / 41,599 | 303,231 / 32,395 |
| `IPC` (`insn / cycle`) | 0.675 | 1.085 | 0.876 |
| Kernel Cycles Share (`cycles:k %`) | 71.33% (-11.06 pp) | 44.19% (-40.85 pp) | 23.50% (-34.63 pp) |
| Branch Miss Rate (`%`) | 1.19% (-0.13 pp) | 1.39% (+0.14 pp) | 2.20% (+0.69 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.21% (-0.49 pp) | 4.08% (-6.83 pp) | 7.48% (-6.11 pp) |
| `dTLB-load-misses / req` | 19.50 | 29.23 | 439.89 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 2.24 (-55.4%) | 6.78 (+35.3%) | 1.99 (-59.4%) |
| `epoll_wait / req` | 0.31 | 0.02 | 0.01 |
| `read / recv* / req` | 0.96 | 0.96 | 0.96 |
| `write* / send* / req` | 0.97 | 0.96 | 0.96 |
| `futex` syscalls (`6s`) | 0 | 28 | 6 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 328 |
| `irq:softirq_entry / req` | 0.69 | 1.10 | 1.48 |

| Metric | Aurora Edge (precompressed `zstd` zero-copy) | Vanilla NGINX `1.31.10` (`proxy_cache` + `gzip`) | Apache APISIX `3.21.0` (`proxy-cache` + `gzip`) |
|---|---:|---:|---:|
| **Origin Offload & Compressed Wire Verification (`velda-obs:8081` `stub_status` & `enp1s0` Delta over `3 x 8s`)** |  |  |  |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,820,066 | 1,287,180 | 674,692 |
| Origin `:8081` Hits (`stub_status` Delta) | 0 | 0 | 0 |
| Served Encoding & Body Size (`2,048 B` Raw) | `zstd` (`316 B`, precompressed once) | `gzip` (`335 B`, compressed per request) | `gzip` (`335 B`, compressed per request) |
| WAN Band `netem 20:` (`:8080`) Egress Bytes (`MiB`) | 1,452.9 | 1,011.9 | 544.5 |
| Origin Band `netem 30:` (`:8081`) Egress Pkts | 0 | 0 | 0 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Precompressed Zero-Copy vs Per-Request Compression CPU**: Because Aurora compressed each of the `64` JSON bodies once asynchronously on the shadow thread during warmup, steady-state `zstd` serving reduced both wire egress (`1,452.9 MiB` vs `4,172.9 MiB` in P2) and per-request instructions (`44,483.8 insns/req`, `-51.9%` vs P1, `futex = 0`), reaching `75,507.0 RPS` (`+81.3%` vs P1, `P99 = 11.26 ms`). Vanilla NGINX (`proxy_cache` + on-the-fly `gzip`) increased instruction count to `210,343.3 insns/req` (`+141.3%` vs P1, user insns `152,473/req`) at `53,417.6 RPS` (`P99 = 13.73 ms`). APISIX (`proxy-cache` memory + on-the-fly `gzip`) executed `374,427.3 insns/req` (`+147.7%` vs P1) at `28,304.5 RPS` (`P99 = 28.56 ms`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `11.91%` (Aurora), `9.90%` (Vanilla NGINX), and `6.07%` (APISIX).

---

## 6. Phase 4 — Cache MISS / Bypass Pass-Through (`Authorization` + `Cache-Control: no-cache`)

Workload: `GET /api/v1/item/00..63` (`wrk -t4 -c512 --timeout 5s`) with `Authorization: Bearer bench-token` and `Cache-Control: no-cache`, forcing every request to bypass cache lookup, proxy to `:8081`, and skip cache storage (`0.00%` offload, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`http_cache` bypass) | Vanilla NGINX `1.31.10` (`proxy_cache` bypass) | Apache APISIX `3.21.0` (`proxy-cache` bypass) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **39,736.7** (-4.6%) | **40,132.3** (-1.5%) | **23,268.1** (-18.1%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 88.30 MiB/s (0.741 Gbps) | 89.87 MiB/s (0.754 Gbps) | 52.37 MiB/s (0.439 Gbps) |
| Latency P50 (`ms`) | 12.46 (+4.6%) | 12.34 (+1.4%) | 21.67 (+21.7%) |
| Latency P90 (`ms`) | 16.48 (+4.2%) | 16.40 (+1.4%) | 27.24 (+23.8%) |
| Latency P99 (`ms`) | 21.18 (+6.3%) | 20.89 (+3.5%) | 34.02 (+27.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 72.8 (+8.3%) | 74.5 (+35.8%) | 230.6 (+0.8%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 79,230 / 270 | 76,800 / 0 | 95,860 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.3% / 32.5% / 20.0% | 12.1% / 31.9% / 20.1% | 38.2% / 28.6% / 16.2% |
| KVM Host CPU Steal (`%st`) | 14.47% | 14.54% | 12.95% |
| VFS `/proc/io` `syscr / syscw` per req | 0.01 / 2.01 | 0.01 / 2.00 | 0.00 / 2.01 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 176,397.9 (+3.7%) | 169,446.0 (+6.8%) | 391,788.4 (+27.5%) |
| `instructions / req` | 97,556.0 (+5.4%) | 94,124.6 (+8.0%) | 188,440.4 (+24.7%) |
| `user / kernel` insns/req | 27,351 / 71,819 | 24,853 / 71,417 | 100,085 / 80,909 |
| `IPC` (`insn / cycle`) | 0.553 | 0.555 | 0.481 |
| Kernel Cycles Share (`cycles:k %`) | 80.12% (-2.27 pp) | 81.82% (-3.23 pp) | 50.58% (-7.55 pp) |
| Branch Miss Rate (`%`) | 1.30% (-0.02 pp) | 1.20% (-0.05 pp) | 1.90% (+0.39 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.97% (+0.26 pp) | 10.82% (-0.09 pp) | 14.58% (+0.99 pp) |
| `dTLB-load-misses / req` | 52.38 | 48.05 | 349.12 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.01 (-0.4%) | 5.00 (-0.2%) | 4.80 (-2.0%) |
| `epoll_wait / req` | 0.15 | 0.17 | 0.03 |
| `read / recv* / req` | 1.93 | 1.93 | 1.90 |
| `write* / send* / req` | 1.94 | 1.93 | 1.90 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 4 |
| `irq:softirq_entry / req` | 1.47 | 1.46 | 2.69 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Stage-HEAD `wants_response_body` Zero-Buffering Bypass**: On bypassed requests, Aurora's `http_cache_lookup` returns `Action::Continue` immediately on `Authorization`/`Cache-Control: no-cache` and `http_cache_store::wants_response_body` returns `false` at Stage-HEAD so NGINX streams the `2,048 B` upstream response directly without body buffering. Aurora sustained `39,736.7 RPS` (`-4.6%` vs P1, `97,556.0 insns/req`, `futex = 0`), Vanilla NGINX sustained `40,132.3 RPS` (`-1.5%` vs P1, `94,124.6 insns/req`), and APISIX sustained `23,268.1 RPS` (`-18.1%` vs P1, `188,440.4 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `14.47%` (Aurora), `14.54%` (Vanilla NGINX), and `12.95%` (APISIX).
