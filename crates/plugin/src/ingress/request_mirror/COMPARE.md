# Ingress Request Mirroring Comparison (`request_mirror`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `request_mirror` plugin (commit `5dfe9ab`, ABI v11) against Vanilla NGINX `1.31.10` (`ngx_http_mirror_module` + `split_clients`), Apache APISIX `3.21.0` (`proxy-mirror`), and Envoy `1.40.2` (`request_mirror_policies`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by separate 4-worker `nginx/1.24.0` primary (`:8081`) and mirror (`:8083`) origins plus a static `epoll` stalled-mirror tarpit (`:8084`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`request_mirror`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `5dfe9ab`, ABI v11, sha256 `6b215ee56c70`) and `aurora-control-worker` (sha256 `5272ff80e51f`).
  - **Peers**: Vanilla NGINX `nginx/1.31.10` (`/usr/sbin/nginx`), Apache APISIX `3.21.0` (`openresty/1.31.9.1`), and Envoy `1.40.2` (`/opt/bench/envoy-1.40`, `b2d89e0ae539/1.40.2/Clean/RELEASE/BoringSSL`) — all pre-installed on `velda-gw` `bench-clean`.
- **Dual-Origin Headroom (`velda-obs` `127.0.0.1`)**: Standalone `wrk -t4 -c256` measured `246,055.2 RPS` (GET) and `202,619.5 RPS` (4 KiB POST) against Primary `:8081`, and `245,154.9 RPS` (GET) against Mirror `:8083` (`0` errors). Exact mirror delivery during P2A and P2B was measured via `:18083/stub_status` atomic counters with `access_log off`.
- **VM Snapshot Isolation**: Every gateway suite started from a fresh `virsh snapshot-revert velda-gw bench-clean` with deterministic 4-band `tc prio + netem` re-applied on `enp1s0`; all `16` benchmark entries recorded `0` socket errors and `0` non-2xx/3xx responses.

---

## 0. Native HTTP Request-Mirroring Capability Audit

All six candidate gateways were audited directly against installed binaries, plugin source files (`/usr/local/apisix/apisix/plugins/proxy-mirror.lua`, `/usr/local/apisix/apisix/cli/ngx_tpl.lua`, `ngx_http_mirror_module.c`), and package contents (`dpkg-deb -c kong-enterprise-edition_3.16.0.4_amd64.deb`):

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` (`ngx_http_mirror`) | Apache APISIX `3.21.0` (`proxy-mirror`) | Envoy `1.40.2` (`request_mirror_policies`) | Kong `3.16.0.4` Free | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|---:|---:|
| Native L7 Async HTTP Mirroring | Native (`PreUpstreamPlugin`, bounded `mpsc` queue drained by `aurora-shadow-{i}` at `SCHED_IDLE`) | Native (`ngx_http_mirror_module`, background subrequest `NGX_HTTP_SUBREQUEST_BACKGROUND`) | Native (`proxy-mirror` plugin invoking NGINX `mirror /proxy_mirror;` via `apisix-runtime`) | Native (`request_mirror_policies` on HTTP router sending async shadow requests to target cluster) | N/S (audited `kong-enterprise-edition_3.16.0.4_amd64.deb`: zero built-in HTTP mirror plugin; requires custom Lua/enterprise) | N/S (no built-in L7 async HTTP mirror directive; requires external `SPOE` + `spoa-mirror` daemon) |
| Fractional Sampling | Native (`sample_percent` in `(0.0, 100.0]`, deterministic SplitMix64 on `request_id`) | Native (`split_clients` hash bucket on request variables inside internal mirror location) | Native (`sample_ratio` in `[0.00001, 1]` using Lua `math.random()`) | Native (`runtime_fraction` numerator / denominator per mirror policy) | N/S | N/S |
| Method Exclusion (`ignore_methods`) | Native (`ignore_methods` bitmask, O(1) check before sampling/serialization) | Native (`if ($request_method = DELETE) { return 204; }` inside internal mirror location) | N/S (`proxy-mirror.lua` schema supports only `host`, `path`, `path_concat_mode`, `sample_ratio`) | Route-split (`request_mirror_policies` has no inline `ignore_methods`; requires dedicated `:method` match route) | N/S | N/S |
| Body Mirroring Toggle & > 32 KiB Fidelity | Native (`mirror_body: false` skips body read; `true` sets `INGRESS_FLAG_BODY_FULL`, zero 32 KiB truncation) | Native (`mirror_request_body off/on`; buffers up to `client_max_body_size`) | Always on (`ngx_tpl.lua` inherits NGINX default `mirror_request_body on`; no plugin toggle) | Always on (shadows full body up to `per_connection_buffer_limit_bytes`; no header-only toggle) | N/S | N/S |
| Custom Mirror Headers / Host Control | Native (`add_headers` up to 32 entries, `host_override`; defaults `Host` to mirror authority) | Native (`proxy_set_header` inside internal mirror location) | N/S (no `add_headers` field; forwards `$upstream_host` via `ngx_tpl.lua`) | Partial (auto-appends `-shadow` suffix to `Host`/`:authority`; no per-mirror `add_headers` map) | N/S | N/S |
| Mirror Connection Reuse (Keep-Alive Pool) | Persistent HTTP/1.1 keep-alive pool (`concurrency` per worker); drains response body before pooling | No reuse on non-empty mirror responses (`ngx_http_mirror_module.c` sets `sr->header_only = 1`; upstream finalizes without draining body) | No reuse (inherits `sr->header_only = 1` and `ngx_tpl.lua` uses variable `proxy_pass $upstream_mirror_uri` without `Connection: ""`) | Persistent HTTP/1.1 keep-alive pool per cluster (`max_connections` / `max_requests` circuit breakers) | N/S | N/S |
| Primary Keep-Alive Isolation Under Mirror Stall | Fully decoupled (`SCHED_IDLE` shadow thread + bounded `queue_capacity` O(1) drop; primary never waits) | Coupled on keep-alive (`r->main->count` waits for mirror subrequest / `proxy_read_timeout` before next keep-alive request) | Coupled on keep-alive (inherits NGINX `ngx_http_mirror` `r->main->count` lifecycle) | Decoupled from keep-alive HOL, shares frontline worker threads & circuit-breaker connection/pending budgets | N/S | N/S |

Kong `3.16.0.4` Free and HAProxy `3.4.9` are excluded from Phases 0–3 because neither provides native built-in L7 async HTTP request mirroring without custom Lua/enterprise plugins or an external `SPOE` (`spoa-mirror`) daemon. The four native L7 mirroring gateways (Aurora Edge, Vanilla NGINX, Apache APISIX, and Envoy) are evaluated across all Pass 0 probes and Phases 1–3 using 100% native configuration.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Dual Origins + Tarpit at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Mirror Sink `:8083` & Stalled Tarpit `:8084` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal).
- **Concurrency & Telemetry Isolation**: All four load phases run `wrk -t4 -c512` (`--timeout 5s` in P3) with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc` + `:8083` `stub_status` / `:8084` tarpit delta), `Pass 2` (`8s` hardware PMU `:u/:k`), and `Pass 3` (`6s` syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `5dfe9ab`, ABI v11, sha256 `6b215ee56c70`) + `aurora-control-worker` (`5272ff80e51f`) | Native `nginx/1.31.10` (`/usr/sbin/nginx`, `ngx_http_mirror_module` + `ngx_http_split_clients_module`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`, `apisix-runtime`) | Native `/opt/bench/envoy-1.40` (`1.40.2/Clean/RELEASE/BoringSSL`, `--concurrency 4`, `--log-level error`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `client_body_buffer_size 128k`, `access_log off`, primary `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `client_body_buffer_size 128k`, `access_log off`, primary & mirror `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `client_body_buffer_size 128k`, `enable_access_log: false`, primary `keepalive: 512` | `--concurrency 4`, `enable_reuse_port: true`, `per_connection_buffer_limit_bytes: 1048576`, `generate_request_id: false`, `suppress_envoy_headers: true`, `max_connections: 4096` |
| Mirror Timeouts & Pool Bounds | `concurrency: 16` / worker (`64` total keep-alive), `queue_capacity: 2048` / worker, `connect_timeout_ms: 500`, `request_timeout_ms: 1000` | `upstream mirror_pool { keepalive 512; }`, `proxy_connect_timeout 500ms`, `proxy_send_timeout 1s`, `proxy_read_timeout 1s` | `plugin_attr.proxy-mirror.timeout`: `connect: 500ms`, `send: 1s`, `read: 1s` | `connect_timeout: 0.5s`, route `timeout: 1s`, `mirror_cluster` / `stall_cluster` `max_connections: 4096`, `max_requests: 4096`, `max_pending_requests: 4096` |
| Dual Origins & Tarpit (`velda-obs`) | Primary `:8081` `nginx/1.24.0 (Ubuntu)` (GET `246,055.2 RPS`, POST-4K `202,619.5 RPS`); Mirror `:8083` NGINX (GET `245,154.9 RPS`, `stub_status`); Tarpit `:8084` static C `epoll` (`sha256 16f0da76f72f`) | Identical `:8081` primary, `:8083` mirror sink, and `:8084` tarpit on `192.168.122.20` | Identical `:8081` primary, `:8083` mirror sink, and `:8084` tarpit on `192.168.122.20` | Identical `:8081` primary, `:8083` mirror sink, and `:8084` tarpit on `192.168.122.20` |

---

## 2. Pass 0 — Functional, Full-Body (> 32 KiB) & Fault-Isolation Probes

Executed from `velda-obs` against `velda-gw:8080` while `velda-obs` ran an exact HTTP/1.1 byte-counting & SHA-256 verification server on `:8081` (Primary) and `:8083` (Mirror) plus the static `epoll` tarpit on `:8084` (`1,500 ms` delay per request, exceeding every gateway's `1,000 ms` mirror request timeout).

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` (`ngx_http_mirror`) | Apache APISIX `3.21.0` (`proxy-mirror`) | Envoy `1.40.2` (`request_mirror_policies`) |
|---|---:|---:|---:|---:|
| **1. Path/Query Fidelity, Method Exclusion & Full-Body (> 32 KiB) Verification** | | | | |
| **P0.1** Clean `GET` 100% mirror (`GET /api/v1/items?page=1`) | Primary `1` (`200`), Mirror `1` (`GET /api/v1/items?page=1`, `Host: 192.168.122.20:8083`, `X-Aurora-Mirror: 1`) | Primary `1` (`200`), Mirror `1` (`GET /api/v1/items?page=1`, `Host: mirror_pool`, `X-Aurora-Mirror: 1`) | Primary `1` (`200`), Mirror `1` (`GET /api/v1/items?page=1`, `Host: 192.168.122.10:8080`, no custom mirror header) | Primary `1` (`200`), Mirror `1` (`GET /api/v1/items?page=1`, `Host: 192.168.122.10-shadow:8080`, no custom mirror header) |
| **P0.2** Method exclusion (`DELETE /api/v1/items/99`, `ignore_methods: ["DELETE"]`) | Primary `1` (`200`), Mirror `0` (excluded) | Primary `1` (`200`), Mirror `0` (excluded) | Primary `1` (`200`), Mirror `1` (mirrored (`proxy-mirror` has no native `ignore_methods`)) | Primary `1` (`200`), Mirror `0` (excluded) |
| **P0.3** Full-body `48 KiB` fidelity (`POST /api/v1/upload`, `49,152 B` payload) | Primary `49,152 B` (SHA-256 match), Mirror `49,152 B` (SHA-256 match) | Primary `49,152 B` (SHA-256 match), Mirror `49,152 B` (SHA-256 match) | Primary `49,152 B` (SHA-256 match), Mirror `49,152 B` (SHA-256 match) | Primary `49,152 B` (SHA-256 match), Mirror `49,152 B` (SHA-256 match) |
| **2. Fractional Sampling & Stalled-Mirror Fault Isolation (`:8084`, `1,500 ms` Delay)** | | | | |
| **P0.4** Fractional `10%` sampling (`1,000` GETs on `/api/v1/sample`) | Primary `1,000`, Mirror `121` (`12.1%`, in `[60..=140]`) | Primary `1,000`, Mirror `97` (`9.7%`, in `[60..=140]`) | Primary `1,000`, Mirror `96` (`9.6%`, in `[60..=140]`) | Primary `1,000`, Mirror `101` (`10.1%`, in `[60..=140]`) |
| **P0.5a** Stalled mirror (`10` fresh `Connection: close` GETs) | `10/10` `200 OK`, `P50 = 14.03 ms`, `P99 = 16.97 ms` | `10/10` `200 OK`, `P50 = 13.68 ms`, `P99 = 17.56 ms` | `10/10` `200 OK`, `P50 = 14.43 ms`, `P99 = 15.60 ms` | `10/10` `200 OK`, `P50 = 14.39 ms`, `P99 = 18.61 ms` |
| **P0.5b** Stalled mirror (`10` sequential HTTP/1.1 keep-alive GETs) | `10/10` `200 OK`, req #1 `9.41 ms`, reqs #2..#10 `P50 = 6.93 ms`, `P99 = 9.41 ms`, tarpit `20` recv / `20` timed out | `10/10` `200 OK`, req #1 `6.05 ms`, reqs #2..#10 `P50 = 1004.16 ms`, `P99 = 1007.14 ms`, tarpit `20` recv / `20` timed out | `10/10` `200 OK`, req #1 `8.66 ms`, reqs #2..#10 `P50 = 1001.45 ms`, `P99 = 1006.16 ms`, tarpit `20` recv / `20` timed out | `10/10` `200 OK`, req #1 `8.15 ms`, reqs #2..#10 `P50 = 9.32 ms`, `P99 = 13.89 ms`, tarpit `20` recv / `20` timed out |

**Sources of Measurement Variance / Error (Pass 0):**
- **Path/Query, Host & Custom Header Behavior (`P0.1`)**: All four gateways forwarded the exact request line `GET /api/v1/items?page=1` to `:8083`. Aurora (`add_headers`) and Vanilla NGINX (`proxy_set_header`) injected `X-Aurora-Mirror: 1`; APISIX (`proxy-mirror`) and Envoy (`request_mirror_policies`) expose no native per-mirror custom header map (Envoy automatically suffixed the mirrored `Host` header to `192.168.122.10-shadow:8080`, while Vanilla NGINX sent the upstream block name `mirror_pool` unless `proxy_set_header Host` is overridden).
- **Method Exclusion (`P0.2`)**: Aurora (`ignore_methods: ["DELETE"]`), Vanilla NGINX (`if ($request_method = DELETE)`), and Envoy (dedicated `:method = DELETE` match route) recorded `0` mirror hits on `DELETE /api/v1/items/99`. APISIX's native `proxy-mirror.lua` schema has no `ignore_methods` field, so `DELETE` was mirrored (`1` hit on `:8083`).
- **Full-Body > 32 KiB Fidelity (`P0.3`)**: All four gateways delivered the exact `49,152 B` (`48 KiB`) POST payload with matching SHA-256 digests to both `:8081` and `:8083`, confirming Aurora's `INGRESS_FLAG_BODY_FULL` path transfers bodies exceeding `32 KiB` without truncation.
- **Fractional Sampling Variance (`P0.4`)**: Over `1,000` GET requests at `10%` target sampling (binomial standard deviation `~9.5` requests), observed mirror hits were `121` (Aurora), `97` (Vanilla NGINX), `96` (APISIX), and `101` (Envoy) — all within `[60..=140]`.
- **Fresh-Connection vs Keep-Alive Fault Isolation (`P0.5`)**: On `10` fresh `Connection: close` requests (`P0.5a`), all four gateways returned `10/10` `200 OK` with `P99` in `15.60–18.61 ms` because the first response on a fresh socket flushes before the mirror finishes. On `10` sequential requests over a persistent HTTP/1.1 keep-alive connection (`P0.5b`), Aurora (`P99 = 9.41 ms`) and Envoy (`P99 = 13.89 ms`) stayed unaffected by the `1,500 ms` stall, whereas Vanilla NGINX (`req #1 = 6.05 ms`, `reqs #2..#10 P50 = 1004.16 ms`, `P99 = 1007.14 ms`) and APISIX (`req #1 = 8.66 ms`, `reqs #2..#10 P50 = 1001.45 ms`, `P99 = 1006.16 ms`) blocked each subsequent keep-alive request until the prior `ngx_http_mirror` background subrequest hit its `1,000 ms` `proxy_read_timeout`. Across all four gateways, `20/20` tarpit requests were closed by the gateway before the `1,500 ms` response (`tarpit_completed = 0`).

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items?page=1` -> `:8081`, 0 Mirroring)

Workload: `GET /api/v1/items?page=1` (`wrk -t4 -c512`) proxied to Primary `:8081` with mirroring disabled (`0` requests delivered to Mirror `:8083`, `0` socket errors, `0` non-2xx/3xx across all four gateways).

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | |
| Throughput (`req/s`) | **51,071.5** | **49,507.9** | **37,026.4** | **25,716.5** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.3 MiB/s (0.06 Gbps) | 7.1 MiB/s (0.06 Gbps) | 5.8 MiB/s (0.05 Gbps) | 2.9 MiB/s (0.02 Gbps) |
| Latency P50 (`ms`) | 9.76 | 10.01 | 13.59 | 19.81 |
| Latency P90 (`ms`) | 12.81 | 13.30 | 17.08 | 23.37 |
| Latency P99 (`ms`) | 16.36 | 17.51 | 21.31 | 27.00 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 66.1 | 56.0 | 235.6 | 87.0 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 70,600 / 170 | 70,310 / 0 | 94,920 / 0 | 95,970 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 28.1% / 18.1% | 10.8% / 28.8% / 18.4% | 32.5% / 30.6% / 15.6% | 57.8% / 13.5% / 13.2% |
| KVM Host CPU Steal (`%st`) | 13.26% | 13.70% | 12.96% | 8.16% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 4.01 / 0.00 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 127,428.2 | 123,662.2 | 238,723.4 | 455,494.7 |
| `instructions / req` | 66,947.7 | 62,635.6 | 120,475.6 | 176,449.9 |
| `user / kernel` insns/req | 18,143 / 50,578 | 14,946 / 49,972 | 61,899 / 54,785 | 106,533 / 60,237 |
| `IPC` (`insn / cycle`) | 0.525 | 0.507 | 0.505 | 0.387 |
| Kernel Cycles Share (`cycles:k %`) | 80.30% | 81.63% | 55.55% | 31.57% |
| Branch Miss Rate (`%`) | 1.39% | 1.24% | 1.52% | 3.79% |
| L1-dcache Load Miss Rate (`%`) | 10.77% | 10.79% | 13.65% | 10.76% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.97 | 4.94 | 4.54 | 5.70 |
| `epoll_wait / req` | 0.29 | 0.27 | 0.04 | 0.07 |
| `read / recv* / req` | 1.87 | 1.87 | 1.79 | 0.00 |
| `write* / send* / req` | 1.87 | 1.87 | 1.79 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 42 |
| `mmap/munmap/brk` (`6s`) | 0 | 3 | 109 | 0 |
| `irq:softirq_entry / req` | 1.21 | 1.13 | 1.60 | 2.13 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, guest `%st` in Pass 1 measured `13.26%` (Aurora, `51,071.5 RPS`), `13.70%` (Vanilla NGINX, `49,507.9 RPS`), `12.96%` (APISIX, `37,026.4 RPS`), and `8.16%` (Envoy, `25,716.5 RPS`).
- **Process Model, Syscall & RSS Accounting**: Summed multi-process `VmRSS` counts shared pages once per worker PID for Aurora (`66.1 MiB`), Vanilla NGINX (`56.0 MiB`), and APISIX (`235.6 MiB`), whereas Envoy runs as a single multi-threaded process (`87.0 MiB`). Under `/proc/<pid>/io`, Envoy reports `syscr / syscw` of `4.01 / 0.00` because it uses socket `readv`/`writev` alongside `recvmsg`/`sendmsg` (`Pass 3` tracepoints capture `0.00` read/recv and `1.87` write/send per req).

---

## 4. Phase 2 — Healthy Mirroring Workloads (`:8081` Primary + `:8083` Mirror Sink)

### 4.1 Phase 2A — `10%` GET Mirroring (`GET /api/v1/items?page=1`, `mirror_body = false` where supported)

Workload: `GET /api/v1/items?page=1` (`wrk -t4 -c512`) proxied to Primary `:8081` with `10%` sampling mirrored to healthy Mirror `:8083` over `netem 40:` (`3 ms +/- 0.5 ms` RTT).

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **48,665.9** (-4.7%) | **41,388.5** (-16.4%) | **27,316.0** (-26.2%) | **22,093.4** (-14.1%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.9 MiB/s (0.06 Gbps) | 5.9 MiB/s (0.05 Gbps) | 4.3 MiB/s (0.04 Gbps) | 2.5 MiB/s (0.02 Gbps) |
| Latency P50 (`ms`) | 10.18 (+4.3%) | 11.93 (+19.2%) | 18.50 (+36.1%) | 22.92 (+15.7%) |
| Latency P90 (`ms`) | 13.60 (+6.2%) | 16.13 (+21.3%) | 23.30 (+36.4%) | 26.92 (+15.2%) |
| Latency P99 (`ms`) | 17.65 (+7.9%) | 21.48 (+22.7%) | 29.92 (+40.4%) | 31.28 (+15.9%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 72.0 (+8.9%) | 57.7 (+3.1%) | 236.7 (+0.5%) | 88.9 (+2.1%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 72,910 / 3,980 | 80,790 / 0 | 95,050 / 0 | 96,060 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.9% / 30.9% / 18.3% | 12.8% / 32.5% / 21.4% | 32.9% / 29.4% / 17.4% | 57.5% / 12.6% / 15.1% |
| KVM Host CPU Steal (`%st`) | 13.63% | 14.75% | 13.14% | 8.11% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.04 | 0.00 / 2.10 | 0.00 / 2.10 | 4.21 / 0.00 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 135,859.7 (+6.6%) | 170,652.3 (+38.0%) | 322,117.6 (+34.9%) | 484,099.9 (+6.3%) |
| `instructions / req` | 70,090.9 (+4.7%) | 79,841.6 (+27.5%) | 147,783.6 (+22.7%) | 190,789.7 (+8.1%) |
| `user / kernel` insns/req | 19,321 / 52,644 | 19,110 / 63,045 | 72,952 / 70,273 | 114,451 / 66,038 |
| `IPC` (`insn / cycle`) | 0.516 | 0.468 | 0.459 | 0.394 |
| Kernel Cycles Share (`cycles:k %`) | 79.43% (-0.86 pp) | 81.82% (+0.20 pp) | 55.26% (-0.28 pp) | 32.78% (+1.21 pp) |
| Branch Miss Rate (`%`) | 1.43% (+0.04 pp) | 1.47% (+0.23 pp) | 1.96% (+0.44 pp) | 3.75% (-0.03 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.08% (+0.31 pp) | 10.99% (+0.20 pp) | 14.29% (+0.65 pp) | 10.79% (+0.03 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 5.15 (+3.6%) | 5.52 (+11.8%) | 5.54 (+21.9%) | 5.64 (-1.0%) |
| `epoll_wait / req` | 0.26 | 0.13 | 0.03 | 0.06 |
| `read / recv* / req` | 1.96 | 1.95 | 1.95 | 0.00 |
| `write* / send* / req` | 1.99 | 1.95 | 1.95 | 1.85 |
| `futex` syscalls (`6s`) | 129 | 0 | 0 | 57 |
| `mmap/munmap/brk` (`6s`) | 0 | 214 | 1 | 0 |
| `irq:softirq_entry / req` | 1.17 | 1.18 | 2.07 | 2.22 |

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| **Secondary Mirror Sink Delivery (`velda-obs:8083`, `stub_status` Exact Delta over `3 x 8s`)** | | | | |
| Primary Requests Completed (`3 x 8s`) | 1,162,138 | 996,112 | 659,563 | 534,029 |
| Mirror Requests Delivered (`:8083`) | 115,550 | 99,438 | 66,068 | 53,389 |
| Mirror Delivery Rate (`req/s`, `24s` avg) | 4,794.6 | 4,126.1 | 2,740.3 | 2,214.4 |
| Mirror Delivery Ratio (`mirror / primary`) | 9.94% | 9.98% | 10.02% | 10.00% |
| New TCP Connections Accepted (`:8083`) | 0 | 99,442 | 66,068 | 11 |
| Mirror Requests per New TCP Connection | keep-alive reused (`0` new accepts) | 1.0 | 1.0 | 4,853.5 |

**Sources of Measurement Variance / Error (Phase 2A):**
- **Keep-Alive Pooling vs Per-Request TCP Churn on `:8083`**: Despite `upstream mirror_pool { keepalive 512; }` and `proxy_set_header Connection "";`, Vanilla NGINX opened `99,442` new TCP connections for `99,438` mirrored requests (`1.0` req/conn) because `ngx_http_mirror_module.c` sets `sr->header_only = 1` on mirror subrequests and `ngx_http_upstream.c` finalizes the upstream without draining the `2 B` `"ok"` response body. APISIX exhibited the same `1.0` req/conn churn (`66,068` accepts for `66,068` requests), additionally omitting `Connection: ""` on variable `proxy_pass $upstream_mirror_uri`. Aurora (`0` new TCP accepts for `115,550` mirrored GETs = `9.94%`) and Envoy (`11` new accepts for `53,389` mirrored GETs = `10.00%`) drained the mirror response body and reused persistent HTTP/1.1 keep-alive connections established during warmup.
- **Frontline vs Shadow Thread Scheduling & Throughput Impact**: Aurora offloaded mirror socket I/O to its `4` `aurora-shadow-{i}` (`SCHED_IDLE`) threads (`3,980 ms` shadow CPU vs `72,910 ms` frontline CPU over `24s`), keeping primary throughput at `48,665.9 RPS` (`-4.7%` vs P1, `P99 = 17.65 ms`, `mm = 0`). Vanilla NGINX (`41,388.5 RPS`, `-16.4%`), APISIX (`27,316.0 RPS`, `-26.2%`), and Envoy (`22,093.4 RPS`, `-14.1%`) executed mirror work on their frontline worker loops (`shadow_cpu_ms = 0`).
- **Guest KVM CPU Steal (`%st`)**: Guest `%st` in Pass 1 measured `13.63%` (Aurora), `14.75%` (Vanilla NGINX), `13.14%` (APISIX), and `8.11%` (Envoy).

### 4.2 Phase 2B — `100%` POST `4 KiB` Full-Body Mirroring (`POST /api/v1/upload`, `mirror_body = true`)

Workload: `POST /api/v1/upload` with an exact `4,096 B` JSON payload (`wrk -t4 -c512 -s /tmp/post_4k.lua`) proxied to Primary `:8081` with `100%` full-body mirroring to healthy Mirror `:8083`.

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **35,323.9** (-30.8%) | **15,033.6** (-69.6%) | **10,518.1** (-71.6%) | **11,372.1** (-55.8%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 5.0 MiB/s (0.04 Gbps) | 2.1 MiB/s (0.02 Gbps) | 1.7 MiB/s (0.01 Gbps) | 1.3 MiB/s (0.01 Gbps) |
| Latency P50 (`ms`) | 14.01 (+43.5%) | 32.60 (+225.7%) | 46.61 (+243.0%) | 44.01 (+122.2%) |
| Latency P90 (`ms`) | 18.47 (+44.2%) | 43.61 (+227.9%) | 63.66 (+272.7%) | 55.65 (+138.1%) |
| Latency P99 (`ms`) | 24.54 (+50.0%) | 104.77 (+498.3%) | 290.82 (+1264.7%) | 67.76 (+151.0%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 109.4 (+65.4%) | 63.3 (+13.0%) | 245.0 (+4.0%) | 113.2 (+30.1%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 79,690 / 5,580 | 90,830 / 0 | 94,850 / 0 | 95,960 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.3% / 33.8% / 20.2% | 10.5% / 35.2% / 28.4% | 27.4% / 28.7% / 23.1% | 51.3% / 14.2% / 16.9% |
| KVM Host CPU Steal (`%st`) | 14.72% | 17.02% | 13.50% | 10.50% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 3.01 | 0.00 / 3.02 | 6.04 / 2.01 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 821 | 0 / 263 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 207,745.3 (+63.0%) | 520,314.9 (+320.8%) | 840,158.6 (+251.9%) | 929,471.1 (+104.1%) |
| `instructions / req` | 99,894.9 (+49.2%) | 225,649.5 (+260.3%) | 370,483.4 (+207.5%) | 368,311.2 (+108.7%) |
| `user / kernel` insns/req | 24,597 / 78,146 | 29,226 / 209,584 | 139,903 / 229,820 | 203,252 / 150,643 |
| `IPC` (`insn / cycle`) | 0.481 | 0.434 | 0.441 | 0.396 |
| Kernel Cycles Share (`cycles:k %`) | 78.64% (-1.65 pp) | 87.80% (+6.18 pp) | 63.76% (+8.22 pp) | 38.96% (+7.39 pp) |
| Branch Miss Rate (`%`) | 1.46% (+0.07 pp) | 1.67% (+0.43 pp) | 2.30% (+0.78 pp) | 3.32% (-0.47 pp) |
| L1-dcache Load Miss Rate (`%`) | 12.24% (+1.47 pp) | 10.79% (+0.00 pp) | 11.93% (-1.71 pp) | 11.19% (+0.43 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 6.90 (+38.8%) | 13.94 (+182.3%) | 14.96 (+229.4%) | 8.50 (+49.3%) |
| `epoll_wait / req` | 0.10 | 0.04 | 0.03 | 0.06 |
| `read / recv* / req` | 2.93 | 3.70 | 3.72 | 0.00 |
| `write* / send* / req` | 2.00 | 2.77 | 2.79 | 2.80 |
| `futex` syscalls (`6s`) | 129 | 0 | 0 | 57 |
| `mmap/munmap/brk` (`6s`) | 514 | 418 | 74 | 0 |
| `irq:softirq_entry / req` | 1.29 | 2.05 | 4.10 | 4.36 |

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| **Secondary Mirror Sink Delivery (`velda-obs:8083`, `stub_status` Exact Delta over `3 x 8s`)** | | | | |
| Primary Requests Completed (`3 x 8s`) | 830,383 | 363,601 | 253,052 | 273,968 |
| Mirror Requests Delivered (`:8083`) | 172,744 | 364,900 | 254,492 | 275,491 |
| Mirror Delivery Rate (`req/s`, `24s` avg) | 7,158.9 | 15,084.7 | 10,542.3 | 11,421.7 |
| Mirror Delivery Ratio (`mirror / primary`) | 20.80% | 100.36% | 100.57% | 100.56% |
| New TCP Connections Accepted (`:8083`) | 0 | 364,901 | 254,524 | 50 |
| Mirror Requests per New TCP Connection | keep-alive reused (`0` new accepts) | 1.0 | 1.0 | 5,509.8 |

**Sources of Measurement Variance / Error (Phase 2B):**
- **Bounded `SCHED_IDLE` Shedding vs Frontline-Coupled 100% Delivery**: On Aurora (`35,323.9 RPS`, `-30.8%` vs P1 GET, `P99 = 24.54 ms`), mirroring ran on `4` `SCHED_IDLE` shadow threads (`5,580 ms` shadow CPU vs `79,690 ms` frontline CPU) over `64` total keep-alive connections (`concurrency = 16` per worker, `0` new TCP accepts) across the `3 ms +/- 0.5 ms` `netem 40:` link. Once the `64`-connection shadow pool and `2,048`-slot bounded per-worker queues saturated at `7,158.9` mirrored `4 KiB` POSTs/sec (`172,744` delivered = `20.80%`), Aurora dropped excess mirror jobs in O(1) without backpressuring primary traffic. Vanilla NGINX (`15,033.6 RPS`, `-69.6%`, `P99 = 104.77 ms`), APISIX (`10,518.1 RPS`, `-71.6%`, `P99 = 290.82 ms`), and Envoy (`11,372.1 RPS`, `-55.8%`, `P99 = 67.76 ms`) ran mirroring at normal worker priority with higher concurrency (`512`–`4,096`), delivering `364,900`, `254,492`, and `275,491` mirrored POSTs (`~100%` of their lower primary throughput).
- **Why Reported Mirror Delivery Slightly Exceeds `100.00%` (`100.36%–100.57%`)**: Across `3` consecutive `8s` `wrk -c512` windows, `wrk` stops incrementing its completed-response counter when each `8.0s` timer expires even though up to `512` in-flight requests per run (`<= 1,536` across `3` runs) were already forwarded to `:8083` and counted by `:18083/stub_status` during the `0.3s` post-window drain (`~0.4%–0.6%` of `254k–364k` total requests).
- **`tc netem 40:` Packet Drops & TCP Handshake Overhead**: Because Vanilla NGINX (`364,901` new TCP accepts, `13.94` syscalls/req) and APISIX (`254,524` new TCP accepts, `14.96` syscalls/req) opened and closed a TCP connection for every mirrored `4 KiB` POST, bursty TCP handshake + payload segments triggered `821` (NGINX) and `263` (APISIX) queue-limit drops on `netem 40:` (`limit 1000` pkts), contributing to tail latency (`P99 = 104.77 ms` NGINX, `290.82 ms` APISIX). Both Aurora (`0` accepts, `0` `netem 40:` drops) and Envoy (`50` accepts, `0` `netem 40:` drops) avoided connection-setup storms via persistent HTTP/1.1 keep-alive pools.
- **Comparison Against P1 GET Baseline & Guest CPU Steal**: Deltas in Table 4.2 compare `4 KiB` POST + `100%` full-body mirroring against each gateway's P1 `GET` baseline (`0 B` request body). Guest `%st` in Pass 1 measured `14.72%` (Aurora), `17.02%` (Vanilla NGINX), `13.50%` (APISIX), and `10.50%` (Envoy).

---

## 5. Phase 3 — Fault-Isolation Stress (`100%` GET Mirror into Stalled `2,000 ms` Tarpit `:8084`)

Workload: `GET /api/v1/items?page=1` (`wrk -t4 -c512 --timeout 5s`) proxied to healthy Primary `:8081` while `100%` of requests target the stalled `:8084` mirror tarpit (`2,000 ms` response delay > `1,000 ms` mirror request timeout configured on every gateway).

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **47,432.0** (-7.1%) | **509.3** (-99.0%) | **509.1** (-98.6%) | **10,840.4** (-57.8%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.7 MiB/s (0.06 Gbps) | 0.1 MiB/s (0.00 Gbps) | 0.1 MiB/s (0.00 Gbps) | 1.2 MiB/s (0.01 Gbps) |
| Latency P50 (`ms`) | 10.42 (+6.8%) | 1,000.00 (+9890.0%) | 1,010.00 (+7331.9%) | 39.96 (+101.7%) |
| Latency P90 (`ms`) | 13.93 (+8.7%) | 1,010.00 (+7494.0%) | 1,020.00 (+5871.9%) | 85.40 (+265.4%) |
| Latency P99 (`ms`) | 18.08 (+10.5%) | 1,020.00 (+5725.2%) | 1,040.00 (+4780.3%) | 159.78 (+491.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 74.3 (+12.3%) | 61.4 (+9.6%) | 229.7 (-2.5%) | 235.1 (+170.2%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 75,780 / 380 | 2,100 / 0 | 3,520 / 0 | 97,240 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.8% / 30.6% / 18.2% | 0.3% / 0.8% / 1.2% | 1.2% / 1.1% / 1.4% | 49.3% / 17.9% / 17.1% |
| KVM Host CPU Steal (`%st`) | 14.01% | 0.36% | 0.51% | 10.10% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 3.08 | 0.00 / 3.07 | 4.03 / 0.00 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 131,253.2 (+3.0%) | 343,904.8 (+178.1%) | 685,878.0 (+187.3%) | 942,287.3 (+106.9%) |
| `instructions / req` | 66,990.5 (+0.1%) | 203,455.3 (+224.8%) | 375,416.2 (+211.6%) | 335,876.0 (+90.4%) |
| `user / kernel` insns/req | 18,502 / 50,429 | 24,654 / 186,124 | 155,126 / 216,215 | 171,501 / 153,894 |
| `IPC` (`insn / cycle`) | 0.510 | 0.592 | 0.547 | 0.356 |
| Kernel Cycles Share (`cycles:k %`) | 78.18% (-2.12 pp) | 90.36% (+8.73 pp) | 62.65% (+7.11 pp) | 40.52% (+8.95 pp) |
| Branch Miss Rate (`%`) | 1.42% (+0.03 pp) | 1.69% (+0.45 pp) | 2.30% (+0.78 pp) | 3.59% (-0.19 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.84% (+0.08 pp) | 9.81% (-0.98 pp) | 11.06% (-2.59 pp) | 11.63% (+0.87 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.88 (-1.8%) | 13.85 (+180.3%) | 14.98 (+229.8%) | 10.14 (+78.1%) |
| `epoll_wait / req` | 0.21 | 0.83 | 0.97 | 0.06 |
| `read / recv* / req` | 1.86 | 2.00 | 2.00 | 0.00 |
| `write* / send* / req` | 1.86 | 3.00 | 3.00 | 2.34 |
| `futex` syscalls (`6s`) | 3 | 0 | 0 | 74 |
| `mmap/munmap/brk` (`6s`) | 14 | 21 | 4 | 0 |
| `irq:softirq_entry / req` | 1.06 | 3.56 | 5.46 | 4.31 |

| Metric | Aurora Edge (`request_mirror`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | Envoy `1.40.2` |
|---|---:|---:|---:|---:|
| **Stalled Mirror Tarpit Telemetry (`velda-obs:8084`, `2,000 ms` Delay, `3 x 8s` Window)** | | | | |
| Primary Requests Completed (`3 x 8s`) | 1,146,971 | 12,288 | 12,288 | 262,052 |
| Tarpit TCP Connections Accepted (`:8084`) | 1,728 | 12,448 | 12,552 | 171,435 |
| Mirror Requests Received by Tarpit | 1,728 | 12,301 | 12,292 | 171,421 |
| Tarpit `200 OK` Completed (`>= 2s`) | 0 | 0 | 0 | 0 |
| Peer-Closed Before `2s` (`1s` Timeout Fired) | 1,728 | 12,301 | 12,292 | 171,421 |
| Active Stalled Sockets at Window End | 64 | 0 | 0 | 15 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Strict Bounded Shedding on Aurora (`-7.1%` vs P1)**: On Aurora (`47,432.0 RPS`, `P50 = 10.42 ms`, `P99 = 18.08 ms`, `RSS = 74.3 MiB`), all `64` shadow pool slots (`4 workers x concurrency 16`) held stalled `:8084` connections until the `1,000 ms` `request_timeout_ms` fired, yielding exactly `1,728` tarpit attempts over `24s` (`64 / 1.0s x 27s ≈ 1,728`), `64` active sockets at window end, `380 ms` shadow CPU, and `0` `completed` `200`s. Once the `2,048`-slot bounded per-worker channels filled, frontline workers dropped excess mirror jobs via non-blocking `try_reserve()` in O(1) without touching sockets or expanding RSS (`+12.3%` vs P1 `66.1 MiB`, `futex = 3`).
- **Keep-Alive Head-of-Line Blocking in `ngx_http_mirror` (Vanilla NGINX & APISIX)**: Both Vanilla NGINX (`509.3 RPS`, `-99.0%`, `P50 = 1000.00 ms`, `P99 = 1020.00 ms`) and APISIX (`509.1 RPS`, `-98.6%`, `P50 = 1010.00 ms`, `P99 = 1040.00 ms`) hit the exact Little's Law wall of `512 keep-alive connections / 1.0 s proxy_read_timeout ≈ 512 RPS` while leaving `> 96%` of guest CPU idle (`0.3%` user on NGINX, `1.2%` user on APISIX). Because `ngx_http_mirror` attaches each mirror subrequest to `r->main->count`, persistent HTTP/1.1 client connections could not advance to the next request until the `1,000 ms` mirror read timeout expired (`12,301` tarpit reqs on NGINX, `12,292` on APISIX, matching `~12.3k` primary requests).
- **Frontline Worker Contention & RSS Growth in Envoy (`-57.8%` vs P1)**: Envoy avoided keep-alive head-of-line blocking (`10,840.4 RPS`, `P50 = 39.96 ms`), but because its shadow requests execute on the same `4` frontline worker threads with `stall_cluster` limits of `max_connections = 4096` and `max_pending_requests = 4096`, Envoy opened and timed out `171,435` TCP connections against `:8084` over `24s` (`171,421` peer-closed before `2s`). That connection/timer churn raised Envoy's `P99` from `27.00 ms` to `159.78 ms` (`+491.8%`), increased `instructions/req` from `176,450` to `335,876`, and expanded process RSS from `87.0 MiB` to `235.1 MiB` (`+170.2%`).
- **Guest KVM CPU Steal (`%st`)**: Guest `%st` in Pass 1 measured `14.01%` (Aurora), `0.36%` (Vanilla NGINX), `0.51%` (APISIX), and `10.10%` (Envoy).
