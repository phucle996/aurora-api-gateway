# Canary Traffic Splitting Comparison (`canary` vs APISIX `3.21.0` `traffic-split`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `canary` ingress plugin (commit `0842787`, prehashed header-rule overrides + deterministic SWAR/`splitmix64` sticky header ratio splitting via `$gateway_upstream`) against Apache APISIX `3.21.0` (`traffic-split`) and Vanilla NGINX `1.31.10` (P1 raw proxy baseline) across dual clean origins (`v1` `:8081` & `v2` `:8082`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`canary`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `285,847.9 RPS`, `v2` `:8082` `292,918.3 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Aurora's P1 baseline uses `proxy_pass http://$gateway_upstream;` (`52,882.7 RPS`, matching static `proxy_pass http://v1` at `52,659.4 RPS`) so P2/P3 deltas isolate pure `canary` plugin overhead. All `7` benchmark entries recorded `0` socket errors.

---

## 0. Native Canary Traffic Splitting Capability Audit

| Metric | Aurora Edge (`canary`) | Apache APISIX `3.21.0` (`traffic-split`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Deterministic Sticky Header Hashing | Native SWAR byte-mixer + `splitmix64` over `hash_headers` (`1..=16` headers) compared against precomputed `u64` `ratio_threshold` (`ratio / 1000`) | N/S (`traffic-split` uses stateless `resty.roundrobin` weighted round-robin per worker, not sticky header hashing) | Manual (`split_clients "$http_x_user_id" $upstream { 20% v2; * v1; }` + `map` for header overrides) |
| Header Rule Override Evaluation | Native case-insensitive exact match via prehashed `HeaderKey` + contiguous value arena before ratio fallback | Native `rules[].match[].vars` evaluated via `resty.expr.v1` before fallback weighted rule | Manual `map $http_x_beta $target` directive in `http {}` block |
| Upstream Target Dispatch | Direct `$gateway_upstream` index resolution (`v1` / `v2` shared `keepalive 512` pools) | Pre-registered `upstream_id` (`v2` `keepalive_pool: 512`) or route default `v1` | Static `proxy_pass http://$upstream_var` |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`canary`) | Apache APISIX `3.21.0` (`traffic-split`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`traffic-split`) | Native `nginx/1.31.10` (P1 raw proxy baseline only) |
| Worker & Upstream Pool Tuning | `worker_processes 4`, `reuseport`, `gateway_upstream v1`, `proxy_pass http://$gateway_upstream`, `v1` (`:8081`) & `v2` (`:8082`) each `keepalive 512` | `worker_processes 4`, `enable_reuseport: true`, route default `v1` (`:8081`) + top-level `upstream_id: "2"` `v2` (`:8082`), each `keepalive_pool: 512` | `worker_processes 4`, `reuseport`, `v1` (`:8081`) `keepalive 512` |
| Canary Split & Override Policy | `canary_upstream: "v2"`, `ratio: 200` (20%), `rules: [{name: "x-beta", value: "true"}]`, `hash_headers: ["x-user-id"]` | `traffic-split`: Rule 1 `http_x_beta == "true"` -> `v2` (weight 1); Rule 2 `v2` weight `20` / default `v1` weight `80` | N/S (raw proxy baseline only) |
| Clean Dual Origins (`velda-obs`) | `v1` `:8081` (`285,847.9 RPS`) & `v2` `:8082` (`292,918.3 RPS`), `nginx/1.24.0 (Ubuntu)`, both shaped identically in `netem 30:` | Identical clean `velda-obs` `:8081` & `:8082` origins | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, Split Distribution & Stickiness Probes

Executed from `velda-obs` against `velda-gw:8080` backed by dual echo upstreams (`v1` `:8081` and `v2` `:8082`).

| Metric | Aurora Edge (`canary`) | Apache APISIX `3.21.0` (`traffic-split`) |
|---|---:|---:|
| **1. Header Override, 20% Ratio Split & Repeat-Pass Stickiness Probes (`:8081` v1 / `:8082` v2)** | | |
| **P0.1** Header rule override (`X-Beta: true`, 20 requests) | `20/20` routed to `v2` (`100.0%`) | `20/20` routed to `v2` (`100.0%`) |
| **P0.2a** Ratio split (`ratio: 200` / `20:80`, `1,024` distinct `x-user-id` values) | `v2`: `199/1,024` (`19.43%`), `v1`: `825/1,024` | `v2`: `205/1,024` (`20.02%`), `v1`: `819/1,024` |
| **P0.2b** Repeat-pass stickiness (`1,024` identical `x-user-id` values sent twice) | `1024/1,024` (`100.0%` deterministic hash stickiness) | `1015/1,024` (`99.12%`, stateless `resty.roundrobin` cycle — non-sticky per user) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Deterministic Stickiness vs Weighted Round-Robin (`P0.2a`, `P0.2b`)**: Both gateways routed `20/20` (`100%`) `X-Beta: true` requests to `v2` and split `1,024` requests near `20%` (`199/1,024` = `19.43%` on Aurora; `205/1,024` = `20.02%` on APISIX). On an identical repeat pass, Aurora matched `1024/1,024` (`100.0%`) per-user assignments deterministically via SWAR + `splitmix64`; APISIX `traffic-split` uses stateless `resty.roundrobin` (`20:80` 5-step cycle), producing `1015/1,024` (`99.12%`) only because the request sequence repeated identically before the worker keep-alive reset at request `1,000` drifted the cycle phase.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `v1` `:8081`, Canary Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `v1` `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`$gateway_upstream`, canary off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` (split off) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **52,882.7** | **52,548.3** | **40,089.6** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.51 MiB/s (0.063 Gbps) | 7.52 MiB/s (0.063 Gbps) | 6.31 MiB/s (0.053 Gbps) |
| Latency P50 (`ms`) | 9.45 | 9.50 | 12.57 |
| Latency P90 (`ms`) | 12.35 | 12.41 | 15.89 |
| Latency P99 (`ms`) | 15.65 | 15.75 | 19.77 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 68.6 | 55.1 | 234.6 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 69,020 / 200 | 67,000 / 0 | 94,870 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.6% / 28.2% / 19.3% | 10.2% / 28.1% / 19.2% | 33.6% / 31.9% / 16.4% |
| KVM Host CPU Steal (`%st`) | 13.36% | 13.22% | 13.44% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 128,844.7 | 118,280.1 | 236,967.4 |
| `instructions / req` | 69,492.3 | 65,028.4 | 123,615.1 |
| `user / kernel` insns/req | 19,341 / 51,743 | 15,345 / 51,405 | 63,388 / 56,397 |
| `IPC` (`insn / cycle`) | 0.539 | 0.550 | 0.522 |
| Kernel Cycles Share (`cycles:k %`) | 79.65% | 83.54% | 55.71% |
| Branch Miss Rate (`%`) | 1.36% | 1.24% | 1.48% |
| L1-dcache Load Miss Rate (`%`) | 10.72% | 10.82% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.16 | 5.17 | 4.75 |
| `epoll_wait / req` | 0.34 | 0.34 | 0.05 |
| `read / recv* / req` | 1.92 | 1.93 | 1.87 |
| `write* / send* / req` | 1.93 | 1.93 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 1 | 10 |
| `irq:softirq_entry / req` | 1.23 | 1.20 | 1.55 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Dynamic `$gateway_upstream` Baseline Parity & Guest Steal (`%st`)**: Aurora's dynamic `$gateway_upstream` baseline measured `52,882.7 RPS` (`%st = 13.36%`), matching static `proxy_pass http://v1` (`52,659.4 RPS`) and Vanilla NGINX (`52,548.3 RPS`, `%st = 13.22%`), while APISIX measured `40,089.6 RPS` (`%st = 13.44%`).

---

## 4. Phase 2 — Sticky Hash Ratio Split (`ratio: 200`, `1,024` Distinct `x-user-id` Values)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w2_canary_ratio.lua`) rotating `1,024` distinct `X-User-Id: user-0000`..`user-1023` headers with no `X-Beta` header, routing ~20% to `v2` (`:8082`) and ~80% to `v1` (`:8081`) (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`canary`, sticky `ratio: 200`) | Apache APISIX `3.21.0` (`traffic-split`, `20:80`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **52,413.7** (-0.9%) | **34,072.4** (-15.0%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.45 MiB/s (0.062 Gbps) | 5.36 MiB/s (0.045 Gbps) |
| Latency P50 (`ms`) | 9.51 (+0.6%) | 14.78 (+17.6%) |
| Latency P90 (`ms`) | 12.54 (+1.5%) | 18.73 (+17.9%) |
| Latency P99 (`ms`) | 16.04 (+2.5%) | 23.33 (+18.0%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 72.2 (+5.2%) | 234.9 (+0.1%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 70,690 / 210 | 95,510 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.0% / 28.4% / 18.6% | 38.5% / 26.6% / 17.7% |
| KVM Host CPU Steal (`%st`) | 13.19% | 12.24% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 131,510.8 (+2.1%) | 276,315.4 (+16.6%) |
| `instructions / req` | 72,077.4 (+3.7%) | 139,138.4 (+12.6%) |
| `user / kernel` insns/req | 22,041 / 51,549 | 76,638 / 57,003 |
| `IPC` (`insn / cycle`) | 0.548 | 0.504 |
| Kernel Cycles Share (`cycles:k %`) | 78.22% (-1.43 pp) | 50.45% (-5.26 pp) |
| Branch Miss Rate (`%`) | 1.35% (-0.01 pp) | 1.66% (+0.18 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.62% (-0.11 pp) | 15.45% (+1.70 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.95 (-3.9%) | 4.87 (+2.5%) |
| `epoll_wait / req` | 0.32 | 0.04 |
| `read / recv* / req` | 1.85 | 1.92 |
| `write* / send* / req` | 1.85 | 1.92 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 8 |
| `irq:softirq_entry / req` | 1.11 | 1.86 |

**Sources of Measurement Variance / Error (Phase 2):**
- **SWAR Sticky Hashing vs Lua `resty.expr` + `resty.roundrobin`**: On `ratio: 200` splitting across 1,024 user IDs, Aurora evaluated the `x-beta` rule miss and SWAR/`splitmix64` hash at `52,413.7 RPS` (`-0.9%` vs P1, `P99 = 16.04 ms`, `72,077.4 insns/req`, `futex = 0`, RSS `72.2 MiB`). APISIX evaluated `resty.expr.v1` rule 1 miss plus `lrucache`/`resty.roundrobin` selection at `34,072.4 RPS` (`-15.0%` vs P1, `P99 = 23.33 ms`, `139,138.4 insns/req`, RSS `234.9 MiB`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.19%` (Aurora) and `12.24%` (APISIX).

---

## 5. Phase 3 — Header Rule Override (`X-Beta: true` -> `100%` `v2` `:8082`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w2_canary_rule.lua`) carrying `X-Beta: true`, routing `100%` of traffic to canary upstream `v2` (`:8082`) (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`canary`, `X-Beta: true` -> `v2`) | Apache APISIX `3.21.0` (`traffic-split`, `X-Beta: true` -> `v2`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **50,122.1** (-5.2%) | **33,198.6** (-17.2%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.12 MiB/s (0.060 Gbps) | 5.22 MiB/s (0.044 Gbps) |
| Latency P50 (`ms`) | 9.90 (+4.8%) | 15.21 (+21.0%) |
| Latency P90 (`ms`) | 13.13 (+6.3%) | 19.24 (+21.1%) |
| Latency P99 (`ms`) | 16.88 (+7.9%) | 23.54 (+19.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 72.3 (+5.4%) | 238.7 (+1.8%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 72,890 / 230 | 95,610 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.3% / 29.9% / 18.6% | 38.6% / 29.1% / 15.2% |
| KVM Host CPU Steal (`%st`) | 13.63% | 12.37% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 137,332.2 (+6.6%) | 267,784.0 (+13.0%) |
| `instructions / req` | 73,534.5 (+5.8%) | 135,981.0 (+10.0%) |
| `user / kernel` insns/req | 22,844 / 52,423 | 74,720 / 55,373 |
| `IPC` (`insn / cycle`) | 0.535 | 0.508 |
| Kernel Cycles Share (`cycles:k %`) | 77.02% (-2.62 pp) | 50.35% (-5.36 pp) |
| Branch Miss Rate (`%`) | 1.32% (-0.04 pp) | 1.68% (+0.20 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.68% (-0.04 pp) | 15.44% (+1.69 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.08 (-1.4%) | 4.87 (+2.6%) |
| `epoll_wait / req` | 0.27 | 0.04 |
| `read / recv* / req` | 1.92 | 1.92 |
| `write* / send* / req` | 1.92 | 1.92 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 11 |
| `irq:softirq_entry / req` | 1.25 | 1.88 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Rule-Match Short-Circuit Path**: Matching `X-Beta: true` directly without hashing sustained `50,122.1 RPS` on Aurora (`-5.2%` vs P1, `P99 = 16.88 ms`, `73,534.5 insns/req`, `futex = 0`, RSS `72.3 MiB`) and `33,198.6 RPS` on APISIX (`-17.2%` vs P1, `P99 = 23.54 ms`, `135,981.0 insns/req`, RSS `238.7 MiB`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.63%` (Aurora) and `12.37%` (APISIX).
