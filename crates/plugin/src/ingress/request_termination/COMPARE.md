# Ingress Request Termination Comparison (`request_termination`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `request_termination` plugin (commit `d0659aa`, ABI v11) against Apache APISIX `3.21.0` (`fault-injection`), Kong `3.16.0.4` Free Mode (`request-termination`, paired with native `response-transformer` where custom headers are required), and HAProxy `3.4.9` (native `http-request return`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a 4-worker in-memory `nginx/1.24.0` origin (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`request_termination`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `d0659aa`, ABI v11, sha256 `9f568a3524b6`) and `aurora-control-worker` (sha256 `aa7ac78b4b47`).
  - **Peers**: Apache APISIX `3.21.0` (pre-installed on `bench-clean`), Kong Enterprise `3.16.0.4` Free Mode (`sha256 8d4ffa47d285`), and static HAProxy `3.4.9` (`USE_PCRE2_JIT=1`, `sha256 1686fd87858c`).
- **Origin Headroom (`127.0.0.1:8081`)**: Standalone `wrk -t4 -c256` against the fast-load `:8081` origin returned `244,509.7 RPS` on `GET /api/v1/pass` with `0` socket errors and `0` non-2xx responses. Origin request counting (`access_log` + `X-Origin-Hit`) was enabled strictly during Pass 0 and single-request pre-phase sanity checks, and disabled for all timed load passes.
- **VM Snapshot Isolation**: Every gateway suite started from a fresh `virsh snapshot-revert velda-gw bench-clean` with deterministic `tc prio + netem` re-applied on `enp1s0`; all `16` benchmark entries recorded `0` socket errors and `0` non-2xx/3xx responses.

---

## 0. Native Request-Termination Capability Audit

Each candidate's native short-circuit response mechanism was audited directly on `velda-gw` (inspecting `/usr/local/apisix/apisix/plugins/fault-injection.lua`, disassembling `/usr/local/share/lua/5.1/kong/plugins/request-termination/schema.ljbc` and `handler.ljbc` via `luajit -bl`, and validating HAProxy `3.4.9` `http-request return` rules with `haproxy -c`):

| Metric | Aurora Edge (`request_termination`) | Apache APISIX `3.21.0` (`fault-injection`) | Kong `3.16.0.4` Free (`request-termination`) | HAProxy `3.4.9` (`http-request return`) |
|---|---:|---:|---:|---:|
| Status Code Range & Short-Circuit | Native (`status_code`: `200..=599`; `Action::Respond` halts ingress chain and skips upstream) | Native (`abort.http_status >= 200`; `rewrite` phase returns immediately, skips upstream) | Native (`status_code`; `access` phase calls `kong.response.exit`, skips upstream) | Native (`http-request return status <N>`; terminates in frontend before backend selection) |
| Static Body & Content-Type | Native (`body <= 1 MiB` in `LocalBody::Shared(Arc<[u8]>)`, `content_type` required iff body non-empty) | Native (`abort.body` + `abort.headers["Content-Type"]`; evaluates `core.utils.resolve_var()` on body/headers per request) | Native (`body` with schema `len_min = 1` + `content_type`; omitting `body` falls back to `DEFAULT_RESPONSE` or NGINX error page) | Native (`string <BODY>` or startup-loaded `file <PATH>` + `content-type <CT>`) |
| Native Custom Response Headers Map | Native (`headers` map, up to `48` entries, pre-hashed FNV-1a `HeaderKey`s, forbids hop-by-hop/framing/`x-request-id`) | Native (`abort.headers` map in `fault-injection.lua`; resolves `$var` strings via `ngx.header[k] = v`) | N/S inside `request-termination` (`schema.ljbc` has no `headers` field); requires pairing native `response-transformer` (`add.headers` in `header_filter`) | Native (`hdr <K> <V>` repeatable per `http-request return` rule) |
| Framing (`Content-Length` vs `chunked`) | NGINX sets exact `Content-Length` from `respond_body_len` | OpenResty `return status, body` emits `Transfer-Encoding: chunked` (omits `Content-Length`) | `kong.response.exit` emits exact `Content-Length` | HAProxy sets exact `Content-Length` on `string`/`file` replies |
| Bodyless `204 No Content` RFC 9110 §8.6 | Compile-time rejects body/`content_type` on `204`/`205`/`304`; omits `Content-Length` and `Content-Type` on wire | Omitting `abort.body` emits `204`, `0 B`, no `Content-Length`, no `Content-Type` | Omitting `body` emits `204`, `0 B`, no `Content-Length`, no `Content-Type` | `http-request return status 204` sends `0 B` and no `Content-Type`, but emits `Content-Length: 0` |
| Empty-Body `301` / `401` Support | Native (`body: ""` emits `0 B`, `Content-Length: 0`, no `Content-Type`) | Partial (`body: ""` emits `0 B` decoded as `5 B` chunked `0\r\n\r\n` with `Content-Type: text/plain`; omitting `body` sends NGINX HTML page) | N/S empty body (`body` schema requires `len_min = 1`; omitting `body` sends `134 B` HTML on `301` and `26 B` JSON `{"message":"Unauthorized"}` on `401`) | Native (`http-request return status 301/401 hdr ...` emits `0 B`, `Content-Length: 0`, no `Content-Type`) |
| `HEAD` Method Handling | NGINX header filter preserves `Content-Length: 23` and sends `0 B` wire body | Sends `0 B` wire body with custom headers; omits `Content-Length` (chunked path) | Preserves `Content-Length: 23` and sends `0 B` wire body | Preserves `Content-Length: 23` and sends `0 B` wire body |
| Automatic Request-ID Header | Emits `X-Request-Id` on every `Action::Respond` via `aurora-ffi` | Not emitted by default (requires separate `request-id` plugin) | Emits `X-Kong-Request-Id` automatically | Not emitted by default (requires `unique-id-header`) |

All four candidates are evaluated across Pass 0 and Phases 1–3 using 100% native configuration (zero custom Lua or C scripts). Because Kong's `request-termination` schema exposes no `headers` field, Kong pairs native `response-transformer` (`config.add.headers`) on routes requiring custom headers (`P0.1`, `P0.3`, `P0.5`, `P2A`, and `P3`), while running `request-termination` alone on `P0.2` and `P2B` (`204 No Content`).

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss, default `limit 1000` pkts), Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All four load phases run `wrk -t4 -c512` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc` delta), `Pass 2` (`8s` hardware PMU `:u/:k`), and `Pass 3` (`6s` syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`request_termination`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `d0659aa`, ABI v11, sha256 `9f568a3524b6`) + `aurora-control-worker` (`aa7ac78b4b47`) | `openresty` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`, APISIX-Runtime) | `kong-enterprise-edition` `3.16.0.4` (Free Mode, `KONG_DATABASE=off`, sha256 `8d4ffa47d285`) | Static `HAProxy 3.4.9` (`USE_PCRE2_JIT=1`, sha256 `1686fd87858c`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `multi_accept on`, `access_log off`, `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, `keepalive: 512` | `KONG_NGINX_WORKER_PROCESSES=4`, `WORKER_CPU_AFFINITY=auto`, `reuseport`, `WORKER_CONNECTIONS=16384`, `PROXY_ACCESS_LOG=off`, `LOG_LEVEL=error`, `KEEPALIVE_POOL_SIZE=512` | `nbthread 4`, `cpu-map auto:1/1-4 0-3`, `bind :8080 shards by-thread`, `maxconn 65536`, `tune.bufsize 65536`, `no log`, `http-reuse always`, `server maxconn 512 pool-max-conn 512` |
| Phase 2A Config (`200`, 32 B JSON) | `request_termination`: `status_code=200`, 32 B body, `content_type=application/json`, `headers={Cache-Control: no-store}` | `fault-injection`: `abort.http_status=200`, 32 B body, `headers={Content-Type: application/json, Cache-Control: no-store}` | `request-termination` (`status_code=200`, 32 B body, `content_type=application/json`) + `response-transformer` (`add.headers: [Cache-Control:no-store]`) | `http-request return status 200 content-type application/json hdr Cache-Control no-store string '...'` |
| Phase 2B Config (`204 No Content`) | `request_termination`: `status_code=204` (`LocalBody::Static(&[])`, 0 custom headers) | `fault-injection`: `abort.http_status=204` (body omitted) | `request-termination`: `status_code=204` alone (`response-transformer` not attached) | `http-request return status 204 if { path /api/v1/term-204 }` |
| Phase 3 Config (`16 KiB` + 16 Headers) | `request_termination`: `status_code=200`, `16,384 B` JSON in `LocalBody::Shared(Arc<[u8]>)`, `content_type=application/json`, 16 headers (`X-Edge-H01..H16`) | `fault-injection`: `abort.http_status=200`, `16,384 B` JSON body, `Content-Type` + 16 headers (`X-Edge-H01..H16`) | `request-termination` (`status_code=200`, `16,384 B` JSON, `content_type=application/json`) + `response-transformer` (`add.headers`: 16 `X-Edge-H01..H16`) | `http-request return status 200 content-type application/json` + 16 `hdr X-Edge-H01..H16` + startup-loaded `file /tmp/p3_16k.json` |
| Origin (`velda-obs:8081`) | `nginx/1.24.0 (Ubuntu)` (4 workers, `reuseport`, `return 200 "ok"`): `244,509.7 RPS` standalone P1 GET (`0` errs); `0` origin hits in P2A/P2B/P3 | Identical `:8081` origin on `192.168.122.20` (`0` hits in P2A/P2B/P3) | Identical `:8081` origin on `192.168.122.20` (`0` hits in P2A/P2B/P3) | Identical `:8081` origin on `192.168.122.20` (`0` hits in P2A/P2B/P3) |

---

## 2. Pass 0 — Functional & Protocol Correctness Probes (Origin Counter & Wire Audit)

Executed from `velda-obs` against `velda-gw:8080` using a raw TCP HTTP/1.1 client (`/tmp/rterm_probe.py`) that records raw wire bytes, decodes `Transfer-Encoding: chunked`, inspects response headers verbatim, and counts line increments in `/tmp/origin_nginx/probe_access.log` on `velda-obs:8081` before and after each request.

| Metric | Aurora Edge (`request_termination`) | Apache APISIX `3.21.0` (`fault-injection`) | Kong `3.16.0.4` (`request-termination` + `response-transformer`) | HAProxy `3.4.9` (`http-request return`) |
|---|---:|---:|---:|---:|
| **1. Static Short-Circuit Status, Framing & Custom Headers** | | | | |
| **P0.1** Maintenance `503` (`23 B` JSON, `Retry-After: 300`, `Cache-Control: no-store`) | `503`, `23 B`, `application/json`, `CL: 23`, `Retry-After: 300`, `Cache-Control: no-store`, `X-Request-Id`, origin hits: `0` | `503`, `23 B`, `application/json`, `TE: chunked`, `Retry-After: 300`, `Cache-Control: no-store`, no req-id, origin hits: `0` | `503`, `23 B`, `application/json`, `CL: 23`, `Retry-After: 300`, `Cache-Control: no-store`, `X-Kong-Request-Id`, origin hits: `0` | `503`, `23 B`, `application/json`, `CL: 23`, `Retry-After: 300`, `Cache-Control: no-store`, no req-id, origin hits: `0` |
| **P0.2** Bodyless `204 No Content` (`0 B`, no `CL`, no `CT`) | `204`, `0 B`, no `CL`, no `CT`, origin hits: `0` | `204`, `0 B`, no `CL`, no `CT`, origin hits: `0` | `204`, `0 B`, no `CL`, no `CT`, origin hits: `0` | `204`, `0 B`, `CL: 0`, no `CT`, origin hits: `0` |
| **P0.3** Static `301` redirect (`Location: https://example.com/v2`, empty body) | `301`, `Location: https://example.com/v2`, `0 B` decoded (`0 B` wire), `CL: 0`, origin hits: `0` | `301`, `Location: https://example.com/v2`, `0 B` decoded (`5 B` wire), `TE: chunked`, origin hits: `0` | `301`, `Location: https://example.com/v2`, `134 B` decoded (`134 B` wire), `CL: 134`, origin hits: `0` | `301`, `Location: https://example.com/v2`, `0 B` decoded (`0 B` wire), `CL: 0`, origin hits: `0` |
| **2. HTTP Method Semantics, Auth Header & Origin Counter Control** | | | | |
| **P0.4** `HEAD` on `503` maintenance route (`0 B` wire body, `CL: 23`) | `503`, `0 B` wire body, `CL: 23`, `Retry-After: 300`, origin hits: `0` | `503`, `0 B` wire body, no `CL`, `Retry-After: 300`, origin hits: `0` | `503`, `0 B` wire body, `CL: 23`, `Retry-After: 300`, origin hits: `0` | `503`, `0 B` wire body, `CL: 23`, `Retry-After: 300`, origin hits: `0` |
| **P0.5** `401 Unauthorized` (`WWW-Authenticate: Basic realm="aurora"`) | `401`, `WWW-Authenticate: Basic realm="aurora"`, `0 B` decoded, origin hits: `0` | `401`, `WWW-Authenticate: Basic realm="aurora"`, `0 B` decoded, origin hits: `0` | `401`, `WWW-Authenticate: Basic realm="aurora"`, `26 B` decoded, origin hits: `0` | `401`, `WWW-Authenticate: Basic realm="aurora"`, `0 B` decoded, origin hits: `0` |
| **P0.6** Pass-through control (`GET /api/v1/pass` -> `:8081`) | `200`, `2 B` (`ok`), origin hits: `1` | `200`, `2 B` (`ok`), origin hits: `1` | `200`, `2 B` (`ok`), origin hits: `1` | `200`, `2 B` (`ok`), origin hits: `1` |

**Sources of Measurement Variance / Error (Pass 0):**
- **Origin Isolation (`P0.1–P0.6`)**: All five short-circuit probes (`P0.1–P0.5`) recorded `0` origin hits across all four gateways, while the `P0.6` pass-through control (`GET /api/v1/pass`) returned `200` with `1` origin hit on every gateway, confirming the origin access-log counter was active.
- **Chunked vs `Content-Length` Framing (`P0.1`, `P0.3`, `P0.4`, `P0.5`)**: APISIX `fault-injection.lua` returns `conf.abort.http_status, core.utils.resolve_var(conf.abort.body, ctx.var)` from the `rewrite` phase, which causes OpenResty to frame non-204 responses with `Transfer-Encoding: chunked` instead of `Content-Length` (`34 B` wire / `23 B` decoded on `P0.1`; `5 B` wire `0\r\n\r\n` / `0 B` decoded with `Content-Type: text/plain` on `P0.3` and `P0.5`; omitted `Content-Length` on `P0.4` `HEAD`). Aurora, Kong, and HAProxy emitted `Content-Length: 23` on both `GET` (`P0.1`) and `HEAD` (`P0.4`) with `0 B` wire body on `HEAD`.
- **Bodyless `204` & Empty-Body `301`/`401` Divergences (`P0.2`, `P0.3`, `P0.5`)**: On `P0.2` (`204`), Aurora, APISIX, and Kong omitted both `Content-Length` and `Content-Type`, whereas HAProxy `3.4.9`'s `http-request return status 204` emitted `Content-Length: 0` (diverging from RFC 9110 §8.6). On `P0.3` (`301`) and `P0.5` (`401`), Kong's `request-termination` schema enforces `body` `len_min = 1` (rejecting `body: ""`), so omitting `body` fell back to NGINX's `134 B` HTML `301` page and Kong's `26 B` JSON `{"message":"Unauthorized"}` `401` body; Aurora and HAProxy emitted `0 B` bodies with `Content-Length: 0` and no `Content-Type`.
- **Request-ID & Auth Header Fidelity (`P0.1`, `P0.5`)**: Aurora emitted `X-Request-Id` on all five terminated responses (`P0.1–P0.5`), Kong emitted `X-Kong-Request-Id`, and APISIX and HAProxy emitted no request-ID header by default. All four gateways preserved `WWW-Authenticate: Basic realm="aurora"` on `P0.5` without injecting a spurious `Bearer` challenge.

---

## 3. Phase 1 — Baseline Raw Proxy Pass-Through (`GET /api/v1/pass` -> `:8081`)

Workload: `GET /api/v1/pass` (`wrk -t4 -c512`) proxied to `velda-obs:8081` with termination plugins disabled (`0` non-2xx/3xx responses and `0` socket errors across all four gateways).

| Metric | Aurora Edge (`request_termination`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | |
| Throughput (`req/s`) | **50,739.5** | **35,188.4** | **25,740.1** | **44,106.1** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.2 MiB/s (0.06 Gbps) | 5.5 MiB/s (0.05 Gbps) | 7.9 MiB/s (0.07 Gbps) | 5.6 MiB/s (0.05 Gbps) |
| Latency P50 (`ms`) | 9.84 | 14.31 | 19.13 | 11.23 |
| Latency P90 (`ms`) | 12.89 | 18.08 | 25.87 | 15.03 |
| Latency P99 (`ms`) | 16.61 | 23.01 | 34.78 | 19.66 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 65.8 | 235.5 | 1,435.4 | 42.9 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 28.0% / 18.6% | 32.2% / 31.0% / 15.5% | 36.2% / 26.6% / 15.3% | 20.3% / 30.4% / 17.6% |
| KVM Host CPU Steal (`%st`) | 13.78% | 13.64% | 13.34% | 13.70% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| `tc netem 20:` Dropped / Sent Pkts (`3 x 8s`) | 0 / 1,217,702 | 0 / 852,888 | 0 / 640,836 | 0 / 1,054,359 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 129,935.7 | 242,474.8 | 342,298.1 | 157,089.4 |
| `instructions / req` | 67,926.5 | 120,038.6 | 147,132.9 | 89,350.7 |
| `user / kernel` insns/req | 18,152 / 51,250 | 60,745 / 55,628 | 81,870 / 58,841 | 37,429 / 51,170 |
| `IPC` (`insn / cycle`) | 0.523 | 0.495 | 0.430 | 0.569 |
| Kernel Cycles Share (`cycles:k %`) | 79.71% | 55.95% | 47.54% | 65.93% |
| Branch Miss Rate (`%`) | 1.40% | 1.47% | 1.98% | 1.05% |
| L1-dcache Load Miss Rate (`%`) | 10.77% | 13.72% | 14.28% | 8.89% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.99 | 4.74 | 4.75 | 4.20 |
| `epoll_wait / req` | 0.28 | 0.04 | 0.03 | 0.16 |
| `read / recv* / req` | 1.88 | 1.87 | 1.86 | 1.86 |
| `write* / send* / req` | 1.88 | 1.87 | 1.86 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 67 | 1 | 0 |
| `irq:softirq_entry / req` | 1.20 | 1.65 | 1.87 | 1.08 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, guest `%st` during Pass 1 measured `13.78%` (Aurora, `50,739.5 RPS`), `13.64%` (APISIX, `35,188.4 RPS`), `13.34%` (Kong, `25,740.1 RPS`), and `13.70%` (HAProxy, `44,106.1 RPS`).
- **Syscall Accounting & Process RSS**: Under `/proc/<pid>/io`, HAProxy reports `0.00 / 0.00` `syscr/syscw` per request because its event loop uses socket `recvfrom`/`sendto` (captured in Pass 3 tracepoints at `1.86` read/recv and `1.86` write/send per req), whereas NGINX-based gateways combine `recvfrom` with `writev` (incrementing `syscw`). Summed multi-process `VmRSS` counts shared pages once per worker PID (Aurora `65.8 MiB`, APISIX `235.5 MiB`, Kong `1,435.4 MiB`), while HAProxy runs a single multi-threaded process (`42.9 MiB`).

---

## 4. Phase 2 — Static Edge Short-Circuit Workloads (`-t4 -c512`, `0` Origin Hits)

### 4.1 Phase 2A — Static `200` JSON Termination (`GET /api/v1/term-json`, 32 B JSON + `Cache-Control`)

Workload: `GET /api/v1/term-json` (`wrk -t4 -c512`) returning `200 OK`, `32 B` JSON body (`{"status":"ok","service":"edge"}`), `Content-Type: application/json`, and `Cache-Control: no-store` with `0` upstream origin hits.

| Metric | Aurora Edge (`request_termination`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **77,364.5** (+52.5%) | **59,964.7** (+70.4%) | **36,541.9** (+42.0%) | **72,653.5** (+64.7%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 19.1 MiB/s (0.16 Gbps) | 13.2 MiB/s (0.11 Gbps) | 10.9 MiB/s (0.09 Gbps) | 8.9 MiB/s (0.07 Gbps) |
| Latency P50 (`ms`) | 6.52 (-33.7%) | 8.30 (-42.0%) | 13.20 (-31.0%) | 6.89 (-38.6%) |
| Latency P90 (`ms`) | 8.65 (-32.9%) | 11.36 (-37.2%) | 17.48 (-32.4%) | 9.28 (-38.3%) |
| Latency P99 (`ms`) | 10.82 (-34.9%) | 14.61 (-36.5%) | 31.96 (-8.1%) | 11.91 (-39.4%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 64.0 (-2.8%) | 229.4 (-2.6%) | 1,494.8 (+4.1%) | 37.1 (-13.5%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 9.2% / 20.6% / 18.2% | 34.3% / 27.0% / 15.6% | 55.4% / 16.1% / 12.6% | 15.3% / 23.5% / 17.6% |
| KVM Host CPU Steal (`%st`) | 11.69% | 12.35% | 8.67% | 12.27% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 | 0.00 / 1.00 | 0.00 / 0.00 |
| `tc netem 20:` Dropped / Sent Pkts (`3 x 8s`) | 0 / 1,871,762 | 0 / 1,489,549 | 0 / 889,506 | 0 / 1,750,951 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 53,391.4 (-58.9%) | 117,844.8 (-51.4%) | 261,759.3 (-23.5%) | 66,264.3 (-57.8%) |
| `instructions / req` | 33,356.1 (-50.9%) | 75,552.0 (-37.1%) | 134,424.7 (-8.6%) | 43,687.2 (-51.1%) |
| `user / kernel` insns/req | 9,781 / 24,255 | 45,343 / 26,107 | 95,217 / 29,737 | 18,948 / 24,108 |
| `IPC` (`insn / cycle`) | 0.625 | 0.641 | 0.514 | 0.659 |
| Kernel Cycles Share (`cycles:k %`) | 81.77% (+2.06 pp) | 48.50% (-7.45 pp) | 33.13% (-14.41 pp) | 66.55% (+0.62 pp) |
| Branch Miss Rate (`%`) | 1.35% (-0.04 pp) | 1.20% (-0.27 pp) | 3.20% (+1.22 pp) | 0.96% (-0.09 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.55% (-0.21 pp) | 14.63% (+0.91 pp) | 15.45% (+1.17 pp) | 8.70% (-0.20 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 2.19 (-56.1%) | 1.96 (-58.6%) | 1.90 (-59.9%) | 2.53 (-39.7%) |
| `epoll_wait / req` | 0.32 | 0.07 | 0.02 | 0.22 |
| `read / recv* / req` | 0.93 | 0.94 | 0.93 | 0.93 |
| `write* / send* / req` | 0.93 | 0.94 | 0.93 | 0.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 7 | 1 | 0 |
| `irq:softirq_entry / req` | 0.58 | 0.85 | 1.22 | 0.66 |

**Sources of Measurement Variance / Error (Phase 2A):**
- **`tc netem` WAN RTT Concurrency Ceiling (`512` Connections / `6 ms` RTT)**: Removing the upstream hop cuts per-request syscalls roughly in half (`4.99` -> `2.19` on Aurora, `4.20` -> `2.53` on HAProxy) and eliminates the `1.5 ms` origin RTT (`netem 30:`), raising throughput toward the Little's Law ceiling imposed by `512` connections over the `6 ms +/- 1.5 ms` client link (`512 / 0.0065 s ≈ 78.8k RPS`). At `77,364.5 RPS` (`+52.5%` vs P1, `P50 = 6.52 ms`), Aurora had `~40%` idle guest CPU (`9.2%` user, `9,781` user insns/req, `futex = 0`, `mm = 0`); HAProxy (`72,653.5 RPS`, `+64.7%`, `15.3%` user, `18,948` user insns/req) was likewise RTT-bounded with `0` `tc netem` drops.
- **Per-Gateway Wire Overhead & Two-Plugin Pairing**: APISIX (`59,964.7 RPS`, `+70.4%`, `45,343` user insns/req) ran `core.utils.resolve_var()` per request and framed the `32 B` body as `43 B` chunked output. Kong (`36,541.9 RPS`, `+42.0%`, `55.4%` user, `95,217` user insns/req) executed two plugins (`request-termination` + `response-transformer`) to emit `Cache-Control: no-store`. Wire transfer varied with default response headers (`19.1 MiB/s` Aurora incl. `X-Request-Id`/`Server`/`Date`/`Connection`, `13.2 MiB/s` APISIX, `10.9 MiB/s` Kong incl. `X-Kong-Request-Id`/`X-Kong-Response-Latency`, `8.9 MiB/s` HAProxy minimal header block).
- **Guest KVM CPU Steal (`%st`)**: Guest `%st` in Pass 1 measured `11.69%` (Aurora), `12.35%` (APISIX), `8.67%` (Kong), and `12.27%` (HAProxy).

### 4.2 Phase 2B — Bodyless `204 No Content` Termination (`GET /api/v1/term-204`)

Workload: `GET /api/v1/term-204` (`wrk -t4 -c512`) returning `204 No Content` with `0` body bytes, no `Content-Type`, and `0` upstream origin hits.

| Metric | Aurora Edge (`request_termination`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **76,280.6** (+50.3%) | **70,560.4** (+100.5%) | **48,219.2** (+87.3%) | **74,814.7** (+69.6%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 11.5 MiB/s (0.10 Gbps) | 7.5 MiB/s (0.06 Gbps) | 9.7 MiB/s (0.08 Gbps) | 3.3 MiB/s (0.03 Gbps) |
| Latency P50 (`ms`) | 6.60 (-32.9%) | 7.10 (-50.4%) | 10.03 (-47.6%) | 6.70 (-40.3%) |
| Latency P90 (`ms`) | 8.79 (-31.8%) | 9.48 (-47.6%) | 14.07 (-45.6%) | 8.99 (-40.2%) |
| Latency P99 (`ms`) | 11.06 (-33.4%) | 12.15 (-47.2%) | 24.85 (-28.6%) | 11.60 (-41.0%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 63.8 (-3.1%) | 227.2 (-3.5%) | 1,481.1 (+3.2%) | 36.4 (-15.2%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 8.1% / 21.0% / 17.9% | 26.8% / 25.6% / 16.2% | 44.9% / 21.8% / 14.4% | 13.0% / 22.1% / 17.5% |
| KVM Host CPU Steal (`%st`) | 12.44% | 12.29% | 10.74% | 12.08% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 | 0.00 / 1.00 | 0.00 / 0.00 |
| `tc netem 20:` Dropped / Sent Pkts (`3 x 8s`) | 0 / 1,845,996 | 0 / 1,700,162 | 0 / 1,172,663 | 0 / 1,800,740 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 52,448.5 (-59.6%) | 99,577.7 (-58.9%) | 179,024.7 (-47.7%) | 63,509.2 (-59.6%) |
| `instructions / req` | 31,314.8 (-53.9%) | 63,866.7 (-46.8%) | 92,883.8 (-36.9%) | 42,697.8 (-52.2%) |
| `user / kernel` insns/req | 7,876 / 24,443 | 36,245 / 25,025 | 59,977 / 27,454 | 17,724 / 24,966 |
| `IPC` (`insn / cycle`) | 0.597 | 0.641 | 0.519 | 0.672 |
| Kernel Cycles Share (`cycles:k %`) | 84.58% (+4.87 pp) | 54.13% (-1.82 pp) | 40.50% (-7.04 pp) | 68.52% (+2.59 pp) |
| Branch Miss Rate (`%`) | 1.49% (+0.10 pp) | 1.03% (-0.44 pp) | 2.54% (+0.56 pp) | 0.97% (-0.08 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.89% (+0.12 pp) | 15.64% (+1.92 pp) | 15.38% (+1.11 pp) | 8.88% (-0.01 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 2.08 (-58.3%) | 2.00 (-57.7%) | 1.88 (-60.4%) | 2.52 (-40.1%) |
| `epoll_wait / req` | 0.29 | 0.13 | 0.02 | 0.27 |
| `read / recv* / req` | 0.89 | 0.93 | 0.92 | 0.85 |
| `write* / send* / req` | 0.90 | 0.93 | 0.92 | 0.85 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 12 | 2 | 0 |
| `irq:softirq_entry / req` | 0.53 | 0.78 | 1.02 | 0.59 |

**Sources of Measurement Variance / Error (Phase 2B):**
- **Single-Plugin Isolation on Kong (`request-termination` Alone)**: Removing `Cache-Control: no-store` allowed Kong to drop `response-transformer` and execute `request-termination` alone, raising Kong throughput from `36,541.9 RPS` (P2A) to `48,219.2 RPS` (`+87.3%` vs P1) and cutting user instructions from `95,217` to `59,977` insns/req. APISIX skipped `abort.headers` and `abort.body` variable resolution on `204`, reaching `70,560.4 RPS` (`+100.5%` vs P1, `36,245` user insns/req).
- **RTT Ceiling & `204` Header Footprint**: Aurora (`76,280.6 RPS`, `+50.3%` vs P1, `8.1%` user, `7,876` user insns/req, `futex = 0`, `mm = 0`) and HAProxy (`74,814.7 RPS`, `+69.6%` vs P1, `13.0%` user, `17,724` user insns/req) remained bounded by the `512`-connection / `6 ms` client RTT ceiling (`0` `tc netem` drops). Wire transfer differed across gateways (`11.5 MiB/s` Aurora, `7.5 MiB/s` APISIX, `9.7 MiB/s` Kong, `3.3 MiB/s` HAProxy) due to default server/request-ID headers; HAProxy also emitted `Content-Length: 0` on `204`.
- **Guest KVM CPU Steal (`%st`)**: Guest `%st` in Pass 1 measured `12.44%` (Aurora), `12.29%` (APISIX), `10.74%` (Kong), and `12.08%` (HAProxy).

---

## 5. Phase 3 — `16 KiB` Payload + `16` Custom Headers Stress (`GET /api/v1/term-large`)

Workload: `GET /api/v1/term-large` (`wrk -t4 -c512`) returning `200 OK`, a deterministic `16,384 B` JSON payload, `Content-Type: application/json`, and `16` custom headers (`X-Edge-H01` through `X-Edge-H16`, each `value-NN-edge-static`) with `0` upstream origin hits. On Aurora, this exercises `LocalBody::Shared(Arc<[u8]>)` refcount cloning (`0` body heap allocs) and pre-hashed FNV-1a `HeaderKey` emission across `17` bypass-lane entries.

| Metric | Aurora Edge (`request_termination`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **42,129.6** (-17.0%) | **27,613.4** (-21.5%) | **17,360.4** (-32.6%) | **43,700.6** (-0.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 688.4 MiB/s (5.77 Gbps) | 450.5 MiB/s (3.78 Gbps) | 284.6 MiB/s (2.39 Gbps) | 708.6 MiB/s (5.94 Gbps) |
| Latency P50 (`ms`) | 10.74 (+9.1%) | 17.48 (+22.2%) | 28.19 (+47.4%) | 10.49 (-6.6%) |
| Latency P90 (`ms`) | 17.19 (+33.4%) | 23.91 (+32.2%) | 37.09 (+43.4%) | 16.52 (+9.9%) |
| Latency P99 (`ms`) | 199.70 (+1102.3%) | 157.70 (+585.4%) | 49.20 (+41.5%) | 195.71 (+895.5%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 64.9 (-1.5%) | 227.1 (-3.6%) | 1,491.1 (+3.9%) | 44.0 (+2.7%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.4% / 24.4% / 22.5% | 24.5% / 30.6% / 18.6% | 46.0% / 17.1% / 17.0% | 12.8% / 24.1% / 22.2% |
| KVM Host CPU Steal (`%st`) | 15.54% | 16.33% | 12.79% | 14.23% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.01 | 0.00 / 2.00 | 0.00 / 1.00 | 0.00 / 0.00 |
| `tc netem 20:` Dropped / Sent Pkts (`3 x 8s`) | 7,417 / 12,435,094 | 6,593 / 8,830,739 | 51 / 4,970,534 | 6,011 / 12,731,708 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 177,392.0 (+36.5%) | 331,049.8 (+36.5%) | 523,358.7 (+52.9%) | 169,821.6 (+8.1%) |
| `instructions / req` | 116,140.8 (+71.0%) | 194,975.4 (+62.4%) | 343,551.5 (+133.5%) | 103,467.8 (+15.8%) |
| `user / kernel` insns/req | 35,544 / 83,320 | 78,082 / 113,889 | 218,385 / 103,153 | 28,495 / 76,931 |
| `IPC` (`insn / cycle`) | 0.655 | 0.589 | 0.656 | 0.609 |
| Kernel Cycles Share (`cycles:k %`) | 85.81% (+6.10 pp) | 66.93% (+10.98 pp) | 42.31% (-5.23 pp) | 81.95% (+16.01 pp) |
| Branch Miss Rate (`%`) | 1.17% (-0.23 pp) | 1.33% (-0.14 pp) | 1.76% (-0.22 pp) | 1.03% (-0.02 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.66% (+0.89 pp) | 12.62% (-1.10 pp) | 10.29% (-3.98 pp) | 13.20% (+4.31 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 1.94 (-61.2%) | 2.76 (-41.7%) | 1.88 (-60.3%) | 2.03 (-51.6%) |
| `epoll_wait / req` | 0.09 | 0.02 | 0.01 | 0.08 |
| `read / recv* / req` | 0.92 | 0.91 | 0.92 | 0.89 |
| `write* / send* / req` | 0.92 | 1.82 | 0.92 | 0.88 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 5 | 0 | 0 |
| `irq:softirq_entry / req` | 1.00 | 1.40 | 2.76 | 1.01 |

**Sources of Measurement Variance / Error (Phase 3):**
- **`tc netem 20:` Packet-Rate Saturation & `~200 ms` TCP RTO Tail Latency**: Each `16,384 B` response plus `~550–700 B` of HTTP headers transmits `~12` TCP segments on the `enp1s0` virtio-net interface (`TSO/GSO/GRO: on`). At high throughput, both Aurora (`42,129.6 RPS`, `688.4 MiB/s` / `5.77 Gbps`, `12,435,094` pkts over `24s` ≈ `518k pkt/s`, `7,417` drops = `0.060%`) and HAProxy (`43,700.6 RPS`, `708.6 MiB/s` / `5.94 Gbps`, `12,731,708` pkts ≈ `530k pkt/s`, `6,011` drops = `0.047%`) exceeded the `0.02%` configured `netem` random loss due to bursts hitting `netem`'s default `1,000`-packet queue limit (`~520k pkt/s x 6 ms` > `1,000` pkts). Resulting TCP retransmissions produced `P99 = 199.70 ms` (Aurora) and `P99 = 195.71 ms` (HAProxy), matching Linux's `200 ms` minimum TCP RTO, while leaving `~26%` idle guest CPU on both gateways (`11.4%` user on Aurora, `12.8%` user on HAProxy).
- **Runtime CPU & Framing Differences Below the Transport Ceiling**: APISIX (`27,613.4 RPS`, `450.5 MiB/s` / `3.78 Gbps`, `78,082` user insns/req, `RSS = 227.1 MiB`) scanned all `16` headers plus the `16 KiB` body via `core.utils.resolve_var()` and issued `1.82` write syscalls/req (chunked header + body writes vs `0.92` on Aurora, `0.92` on Kong, and `0.88` on HAProxy), also encountering `6,593` `netem` drops (`0.075%`, `P99 = 157.70 ms`). Kong (`17,360.4 RPS`, `284.6 MiB/s` / `2.39 Gbps`, `46.0%` user, `218,385` user insns/req, `RSS = 1,491.1 MiB`) remained Lua CPU-bound across `request-termination` + `response-transformer` (`16` header additions), staying below the `netem` queue wall (`51` drops, `P99 = 49.20 ms`).
- **Zero-Allocation Memory Stability & Guest KVM Steal**: Both Aurora (`RSS = 64.9 MiB`, `futex = 0`, `mm = 0`) and HAProxy (`RSS = 44.0 MiB`, `futex = 0`, `mm = 0`) completed the `16 KiB` stress run with `0` `mmap/munmap/brk` and `0` `futex` syscalls. Guest `%st` during Phase 3 Pass 1 measured `15.54%` (Aurora), `16.33%` (APISIX), `12.79%` (Kong), and `14.23%` (HAProxy).
