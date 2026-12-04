# CORS Response Enforcement Comparison (`cors` vs APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `cors` egress plugin (commit `c0c35da`, RFC 6454 structured origin/subdomain matching, upstream `Access-Control-*` anti-spoof stripping, and CDN-safe wildcard `*` emission) against Apache APISIX `3.21.0` (`cors`) and Vanilla NGINX `1.31.10` (Phase 1 pass-through floor) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`cors`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML `cors` plugin) on `velda-gw` `bench-clean`.
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (Phase 1 pass-through floor only; no native CORS module).
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `/api/v1/items` `:8081` `263,975.7 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0`, and gateway processes were cleanly stopped and restarted between every plugin and mode. Shared P1 small-JSON baselines were measured cleanly in the same VM session. All `9` benchmark entries recorded `0` socket errors and `0` non-2xx responses.

---

## 0. Native CORS Capability Audit

| Metric | Aurora Edge (`cors`) | Apache APISIX `3.21.0` (`cors`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| RFC 6454 Subdomain Pattern Matching | Native structured `http(s)://*.domain[:port]` DNS-label matching without regex engine; forbids wildcard TLDs (`https://*.com`) and `*` + `allow_credentials: true` at load time | Requires PCRE regex (`allow_origins_by_regex`) for subdomain matching alongside non-`*` `allow_origins`/`allow_methods`/`allow_headers` when `allow_credential: true` | N/S (no native CORS module in `/usr/lib/nginx/modules`; requires manual `map` + `add_header` blocks) |
| Disallowed Origin Anti-Spoof Stripping | Actively strips conflicting upstream `Access-Control-Allow-Origin`, `Access-Control-Allow-Credentials`, and `Access-Control-Expose-Headers` when `Origin` is disallowed or absent (presence-guarded) | Does not strip upstream `Access-Control-*` headers when `Origin` fails to match (upstream spoofed `ACAO: *` / `ACAC: true` / `ACEH` pass through to client) | N/S |
| Wildcard `*` CDN Cache Hygiene | Emits `Access-Control-Allow-Origin: *` unconditionally (even without `Origin` header) without `Vary: Origin`, stripping upstream `ACAC` and unconfigured `ACEH` | Emits `Access-Control-Allow-Origin: *` plus preflight headers (`Allow-Methods`, `Allow-Headers`, `Max-Age`) without `Vary: Origin` | N/S |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll]`, `OpenSSL 3.0.13 30 Jan 2024`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal). Cumulative session `tc -s qdisc` confirmed `0` drops on `netem 30:` (`54,833,367` pkts) and `0.0143%` emulated loss drops on `netem 20:` (`8,933 / 62,589,959` pkts).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU using split `cycles:k,cycles:u,instructions:k,instructions:u,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`cors`) | Apache APISIX `3.21.0` (`cors`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`cors`) | Native `nginx/1.31.10` (Phase 1 pass-through floor only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` |
| CORS Policy Configs (P2/P3 vs P4) | P2/P3: `allow_origins: ["https://*.example.com"]`, `allow_credentials: true`, `expose_headers: ["X-Request-Id", "X-RateLimit-Remaining"]`; P4: `allow_origins: ["*"]`, `allow_credentials: false` | P2/P3: `allow_origins_by_regex: ["^https://[a-zA-Z0-9-]+\\.example\\.com$"]`, `allow_credential: true`, `expose_headers: "X-Request-Id,X-RateLimit-Remaining"`; P4: `allow_origins: "*"`, `allow_credential: false` | N/S (raw proxy baseline only) |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0`: `/api/v1/items` (`263,975.7 RPS`) and `/api/v1/cors-spoof` (emits spoofed `ACAO: *`, `ACAC: true`, `ACEH: X-Secret`) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — CORS Correctness, Anti-Spoof Stripping & Wildcard Probes

Executed from `velda-obs` against `velda-gw:8080` via raw HTTP/1.1 TCP client testing allowed subdomain matching, disallowed origin stripping against a spoofed upstream (`/api/v1/cors-spoof`), and wildcard `*` emission without an `Origin` header.

| Metric | Aurora Edge (`cors`) | Apache APISIX `3.21.0` (`cors`) |
|---|---:|---:|
| **1. CORS Allow, Disallowed Spoof-Stripping & Wildcard Probes (`200 OK`)** |  |  |
| **P0.1** Allowed subdomain (`Origin: https://app.example.com` -> `/api/v1/items`) | `ACAO: https://app.example.com`, `ACAC: true`, `ACEH: X-Request-Id, X-RateLimit-Remaining`, `Vary: Origin` | `ACAO: https://app.example.com`, `ACAC: true`, `ACEH: X-Request-Id, X-RateLimit-Remaining`, `Vary: Origin` (+ `ACAM`/`ACAH`/`ACMA`) |
| **P0.2** Disallowed origin (`Origin: https://evil.attacker.test` -> `/api/v1/cors-spoof` with upstream spoofed `ACAO: *`, `ACAC: true`, `ACEH: X-Secret`) | All 3 spoofed upstream headers stripped (`ACAO`/`ACAC`/`ACEH` absent), `Vary: Origin` | Upstream spoofed headers leaked (`ACAO: *`, `ACAC: true`, `ACEH: X-Secret`), `Vary: Origin` |
| **P0.3** Wildcard `*` without credentials & without `Origin` header (`GET /api/v1/items`) | `ACAO: *`, `Vary` absent | `ACAO: *`, `Vary` absent (+ `ACAM: *`, `ACAH: *`, `ACMA: 5`) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Upstream Spoofed Header Stripping (`P0.2`)**: Against `/api/v1/cors-spoof` emitting `Access-Control-Allow-Origin: *`, `Access-Control-Allow-Credentials: true`, and `Access-Control-Expose-Headers: X-Secret`, Aurora physically stripped all three headers on the disallowed `Origin: https://evil.attacker.test` and emitted `Vary: Origin`. APISIX `cors.lua` skips `set_cors_headers` on non-match without clearing upstream headers, forwarding all three spoofed headers unchanged to the client.
- **Extra Preflight Headers on `GET` (`P0.1`, `P0.3`)**: On standard `GET` responses, APISIX `cors` additionally emits `Access-Control-Allow-Methods`, `Access-Control-Allow-Headers`, and `Access-Control-Max-Age` (~`70`–`100 B` additional response headers per request), whereas Aurora emits only response-applicable CORS headers (`ACAO`, `ACAC`, `ACEH`, and `Vary: Origin` when non-wildcard).

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, CORS Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`, `15 B` JSON body) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`cors` off) | Apache APISIX `3.21.0` (`cors` off) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **49,896.1** | **39,525.9** | **53,374.2** |
| Wire Transfer (`MiB/s` / `Gbps`) | 8.04 MiB/s (0.067 Gbps) | 6.41 MiB/s (0.054 Gbps) | 8.65 MiB/s (0.073 Gbps) |
| Latency P50 (`ms`) | 9.94 | 12.81 | 9.33 |
| Latency P90 (`ms`) | 13.17 | 16.11 | 12.20 |
| Latency P99 (`ms`) | 17.57 | 20.87 | 16.23 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |
| Process RSS (`MiB`) | 66.8 | 244.2 | 54.7 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 71,430 / 250 | 94,470 / 0 | 65,670 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.8% / 29.2% / 19.2% | 34.8% / 31.7% / 15.5% | 10.2% / 28.0% / 19.2% |
| KVM Host CPU Steal (`%st`) | 13.68% | 12.93% | 13.17% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 283,724,721 / 194,735,479 | 223,083,236 / 257,491,286 | 304,065,928 / 145,798,994 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 165,663.7 | 286,699.0 | 159,197.4 |
| `instructions / req` | 81,633.1 | 144,544.0 | 76,922.0 |
| `user / kernel` insns/req | 23,771 / 57,862 | 82,399 / 62,146 | 19,594 / 57,328 |
| `IPC` (`insn / cycle`) | 0.493 | 0.504 | 0.483 |
| Kernel Cycles Share (`cycles:k %`) | 75.68% | 54.65% | 78.54% |
| Branch Miss Rate (`%`) | 1.38% | 1.53% | 1.23% |
| L1-dcache Load Miss Rate (`%`) | 10.92% | 13.84% | 10.91% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.34 | 5.10 | 5.41 |
| `epoll_wait / req` | 0.32 | 0.06 | 0.39 |
| `read / recv* / req` | 2.00 | 2.01 | 2.00 |
| `write* / send* / req` | 2.01 | 2.00 | 2.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 2 | 2 | 3 |
| `irq:softirq_entry / req` | 1.18 | 1.77 | 1.26 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.68%` on Aurora (`49,896.1 RPS`), `12.93%` on APISIX (`39,525.9 RPS`), and `13.17%` on Vanilla NGINX (`53,374.2 RPS`).

---

## 4. Phase 2 — Allowed Subdomain Origin Match (`https://*.example.com` + Credentials + Expose Headers)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/s5_cors_p2_allow.lua`) sending `Origin: https://app.example.com` against `https://*.example.com` with `allow_credentials: true` and `expose_headers: ["X-Request-Id", "X-RateLimit-Remaining"]` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`cors`, subdomain match) | Apache APISIX `3.21.0` (`cors`, regex match) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **49,330.2** (-1.1%) | **32,325.8** (-18.2%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 16.23 MiB/s (0.136 Gbps) | 14.58 MiB/s (0.122 Gbps) |
| Latency P50 (`ms`) | 10.04 (+1.0%) | 15.60 (+21.8%) |
| Latency P90 (`ms`) | 13.33 (+1.2%) | 19.60 (+21.7%) |
| Latency P99 (`ms`) | 18.11 (+3.0%) | 26.61 (+27.5%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |
| Process RSS (`MiB`) | 69.8 (+4.6%) | 244.4 (+0.1%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 74,530 / 250 | 95,610 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.9% / 30.2% / 19.0% | 38.8% / 28.6% / 15.9% |
| KVM Host CPU Steal (`%st`) | 13.72% | 12.50% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 487,636,872 / 230,575,122 | 420,244,124 / 238,201,650 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 176,095.3 (+6.3%) | 334,930.9 (+16.8%) |
| `instructions / req` | 89,124.0 (+9.2%) | 176,020.6 (+21.8%) |
| `user / kernel` insns/req | 30,720 / 58,404 | 112,547 / 63,474 |
| `IPC` (`insn / cycle`) | 0.506 | 0.526 |
| Kernel Cycles Share (`cycles:k %`) | 73.03% (-2.64 pp) | 49.28% (-5.37 pp) |
| Branch Miss Rate (`%`) | 1.36% (-0.01 pp) | 1.68% (+0.14 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.94% (+0.02 pp) | 14.65% (+0.81 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.29 (-0.9%) | 5.08 (-0.2%) |
| `epoll_wait / req` | 0.27 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 90 |
| `irq:softirq_entry / req` | 1.27 | 1.93 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Structured Subdomain Matcher vs Lua PCRE Regex**: Aurora sustained `49,330.2 RPS` (`-1.1%`, `P99 = 18.11 ms`, `+7,491 insns/req`, `futex = 0`, `mmap/brk = 0`, RSS `69.8 MiB`). APISIX sustained `32,325.8 RPS` (`-18.2%`, `P99 = 26.61 ms`, `+31,477 insns/req`, `mmap/brk = 90`, RSS `244.4 MiB`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.72%` (Aurora) and `12.50%` (APISIX).

---

## 5. Phase 3 — Disallowed Origin Stripping (Upstream Spoofed `ACAO: *` / `ACAC: true` / `ACEH: X-Secret`)

Workload: `GET /api/v1/cors-spoof` (`wrk -t4 -c512 --timeout 5s -s /tmp/s5_cors_p3_disallow.lua`) sending disallowed `Origin: https://evil.attacker.test` against upstream responses carrying three spoofed `Access-Control-*` headers (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`cors`, strips spoofed upstream) | Apache APISIX `3.21.0` (`cors`, non-match passthrough) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **48,483.3** (-2.8%) | **31,653.3** (-19.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 8.46 MiB/s (0.071 Gbps) | 8.97 MiB/s (0.075 Gbps) |
| Latency P50 (`ms`) | 10.23 (+2.9%) | 15.74 (+22.9%) |
| Latency P90 (`ms`) | 13.56 (+2.9%) | 20.28 (+25.9%) |
| Latency P99 (`ms`) | 17.83 (+1.5%) | 27.50 (+31.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |
| Process RSS (`MiB`) | 69.9 (+4.7%) | 239.7 (-1.9%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 76,270 / 240 | 95,550 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.7% / 30.5% / 18.4% | 39.0% / 28.3% / 15.7% |
| KVM Host CPU Steal (`%st`) | 13.58% | 12.41% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 292,065,582 / 237,229,236 | 278,624,913 / 240,565,794 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 177,476.7 (+7.1%) | 331,841.1 (+15.7%) |
| `instructions / req` | 92,586.9 (+13.4%) | 168,522.1 (+16.6%) |
| `user / kernel` insns/req | 34,561 / 58,026 | 105,565 / 62,957 |
| `IPC` (`insn / cycle`) | 0.522 | 0.508 |
| Kernel Cycles Share (`cycles:k %`) | 71.96% (-3.71 pp) | 49.31% (-5.35 pp) |
| Branch Miss Rate (`%`) | 1.36% (-0.02 pp) | 1.80% (+0.27 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.67% (-0.25 pp) | 15.16% (+1.32 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.28 (-1.1%) | 5.08 (-0.2%) |
| `epoll_wait / req` | 0.26 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 92 |
| `irq:softirq_entry / req` | 1.27 | 1.94 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Active Header Stripping vs Non-Stripping Passthrough**: Aurora actively inspected and removed all three spoofed upstream `Access-Control-*` headers at `48,483.3 RPS` (`-2.8%`, `P99 = 17.83 ms`, `92,586.9 insns/req`, `futex = 0`, `mmap/brk = 0`). APISIX evaluated the regex mismatch and emitted `Vary: Origin` without removing the three spoofed headers at `31,653.3 RPS` (`-19.9%`, `P99 = 27.50 ms`, `168,522.1 insns/req`, `mmap/brk = 92`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.58%` (Aurora) and `12.41%` (APISIX).

---

## 6. Phase 4 — Wildcard `*` Pass-Through (`allow_origins: ["*"]`, `allow_credentials: false`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/s5_cors_p4_wildcard.lua`) sending `Origin: https://client.example.org` under wildcard `*` policy (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`cors`, wildcard `*`) | Apache APISIX `3.21.0` (`cors`, wildcard `*`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **48,925.1** (-1.9%) | **32,923.1** (-16.7%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 9.38 MiB/s (0.079 Gbps) | 9.26 MiB/s (0.078 Gbps) |
| Latency P50 (`ms`) | 10.13 (+2.0%) | 15.32 (+19.6%) |
| Latency P90 (`ms`) | 13.44 (+2.0%) | 19.07 (+18.4%) |
| Latency P99 (`ms`) | 17.97 (+2.3%) | 24.07 (+15.4%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |
| Process RSS (`MiB`) | 70.8 (+6.0%) | 246.1 (+0.8%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 74,280 / 250 | 95,480 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.2% / 30.7% / 18.9% | 37.7% / 28.8% / 15.9% |
| KVM Host CPU Steal (`%st`) | 13.89% | 12.64% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 315,393,135 / 233,091,735 | 286,872,751 / 245,134,818 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 169,607.9 (+2.4%) | 324,363.4 (+13.1%) |
| `instructions / req` | 84,821.5 (+3.9%) | 167,572.9 (+15.9%) |
| `user / kernel` insns/req | 27,194 / 57,627 | 104,318 / 63,255 |
| `IPC` (`insn / cycle`) | 0.500 | 0.517 |
| Kernel Cycles Share (`cycles:k %`) | 73.76% (-1.91 pp) | 50.18% (-4.47 pp) |
| Branch Miss Rate (`%`) | 1.37% (-0.01 pp) | 1.58% (+0.05 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.07% (+0.15 pp) | 14.86% (+1.02 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.29 (-1.0%) | 5.08 (-0.2%) |
| `epoll_wait / req` | 0.26 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 157 |
| `irq:softirq_entry / req` | 1.17 | 1.95 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Static Wildcard Branch vs Lua Header Emission**: Aurora's wildcard fast branch added `+3,188 insns/req` above P1 (`48,925.1 RPS`, `-1.9%`, `P99 = 17.97 ms`, `futex = 0`, `mmap/brk = 0`), whereas APISIX added `+23,029 insns/req` (`32,923.1 RPS`, `-16.7%`, `P99 = 24.07 ms`, `mmap/brk = 157`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.89%` (Aurora) and `12.64%` (APISIX).
