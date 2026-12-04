# Bot Detection Comparison (`bot_detection` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `bot_detection` ingress plugin (commit `99cb4a8`, packed 48-byte cross-layer ruleset, lock-free SipHash-2-4-64 4-way set-associative strike arena, and ABI v12 non-blocking async tarpit) against shared raw-proxy baselines for Vanilla NGINX `1.31.10` and Apache APISIX `3.21.0` (`N/S` for native JA4 + behavioral bot scoring and async tarpit) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`bot_detection`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `261,571.0 RPS`, `v2` `:8082` `260,957.1 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP baselines were measured cleanly in the same VM session. All `6` benchmark entries recorded `0` socket errors.

---

## 0. Native Bot Detection & Async Tarpit Capability Audit

| Metric | Aurora Edge (`bot_detection`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| Cross-Layer JA4 + TLS/Wire + UA Scoring Engine | Native packed `Box<[CompiledRule]>` (`48 B`/rule) correlating TLS traits (GREASE, cert-compress, ALPS, ALPN, cipher/ext buckets), JA4, H2/H3 wire traits, single-pass UA family/major classifier, and header presence/absence | N/S (no native JA4 + behavioral bot-scoring module) | N/S (`ua-restriction` matches UA regexes only; no native JA4/TLS-trait behavioral scoring or tarpit) | N/S (manual stick-table + ACL rules only; no built-in cross-layer bot preset) |
| Lock-Free Strike Escalation Arena | Per-worker salted SipHash-2-4-64 4-way set-associative 64-byte-aligned `AtomicU64` table (packed `tag32`, `epoch16`, `strikes16`); read-only load on clean traffic | N/S | N/S | N/S |
| Progressive Non-Blocking Async Tarpit & `403` Block | ABI v12 `IngressEval::Suspend` (`tokio::time::sleep` + `eventfd` wakeup) for progressive delays; `403 Forbidden` (`{"error":"bot_blocked"}`) + `Cache-Control: no-store` at `block_score` | N/S | N/S | N/S |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`bot_detection`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` (P1 raw proxy baseline only) | `openresty/1.31.9.1` / APISIX `3.21.0` (P1 raw proxy baseline only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| Bot Detection Policy (`/api/v1/items`) | `mode: enforce`, `preset: balanced_browser`, `thresholds: {delay_score: 25, min_delay_ms: 50, max_delay_ms: 50, block_score: 50}`, `escalation: {window_secs: 60, decay_secs: 30, max_entries: 4096, strike_block_threshold: null}` | N/S | N/S |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `261,571.0 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, Cross-Layer TLS & Async Tarpit Probes

Executed from `velda-obs` against `velda-gw:8080` (HTTP) and `velda-gw:8443` (TLS, `P0.3`) backed by an HTTP/1.1 echo upstream on `:8081`.

| Metric | Aurora Edge (`bot_detection`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Browser Pass-Through, Script Block, TLS Cross-Layer Anomaly & Async Tarpit Probes** | | | |
| **P0.1** Legitimate Browser (`Chrome/126` + `Accept-Language` + `Sec-Fetch-*`) | `200`, RTT `9.87 ms` (score `0`, proxied to `:8081`) | N/S | N/S |
| **P0.2** Script Bot UAs (`curl/8.5.0` & `python-aiohttp/3.9.5`) | `403` / `403`, `Cache-Control: no-store` (score `50 >= block_score`) | N/S | N/S |
| **P0.3** TLS Cross-Layer Anomaly (`Chrome/126` over OpenSSL TLS `:8443`, missing GREASE & cert-compress) | `403`, `Cache-Control: no-store` (score `35 + 25 = 60 >= block_score`) | N/S | N/S |
| **P0.4** Progressive Tarpit `50ms` Delay (`Chrome/126` missing `Accept-Language`, 5-Probe Wall-Clock Median) | `200`, median RTT `63.26 ms` (min `60.99 ms`, all `>= 50 ms`) | N/S | N/S |

**Sources of Measurement Variance / Error (Pass 0):**
- **Cross-Layer TLS & Tarpit Verification (`P0.3`, `P0.4`)**: Over TLS (`:8443`), Python's OpenSSL client sending a `Chrome/126` UA lacked GREASE (`+35`) and TLS certificate compression (`+25`), reaching score `60 >= 50` and returning `403` + `Cache-Control: no-store`. On HTTP (`:8080`), a `Chrome/126` request omitting `Accept-Language` scored `25` (`delay_score`) and incurred a real `>= 50 ms` wall-clock delay across 5 sequential probes (median `63.26 ms`, min `60.99 ms`) before returning `200`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Bot Detection Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (bot off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **52,643.2** | **53,132.7** | **41,492.0** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.48 MiB/s (0.063 Gbps) | 7.60 MiB/s (0.064 Gbps) | 6.53 MiB/s (0.055 Gbps) |
| Latency P50 (`ms`) | 9.49 | 9.41 | 12.09 |
| Latency P90 (`ms`) | 12.46 | 12.27 | 15.47 |
| Latency P99 (`ms`) | 15.89 | 15.36 | 19.41 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 67.2 | 54.4 | 234.2 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,390 / 210 | 65,600 / 0 | 94,510 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 27.9% / 19.1% | 10.2% / 27.5% / 19.2% | 33.0% / 32.2% / 15.7% |
| KVM Host CPU Steal (`%st`) | 13.47% | 13.24% | 13.43% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 130,479.5 | 119,831.8 | 231,559.2 |
| `instructions / req` | 70,194.5 | 65,411.5 | 122,951.1 |
| `user / kernel` insns/req | 19,140 / 52,916 | 15,343 / 51,519 | 62,963 / 55,951 |
| `IPC` (`insn / cycle`) | 0.538 | 0.546 | 0.531 |
| Kernel Cycles Share (`cycles:k %`) | 80.11% | 84.29% | 55.93% |
| Branch Miss Rate (`%`) | 1.37% | 1.25% | 1.42% |
| L1-dcache Load Miss Rate (`%`) | 10.76% | 10.73% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.19 | 5.21 | 4.91 |
| `epoll_wait / req` | 0.36 | 0.37 | 0.06 |
| `read / recv* / req` | 1.94 | 1.93 | 1.93 |
| `write* / send* / req` | 1.94 | 1.93 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 40 | 16 |
| `irq:softirq_entry / req` | 1.22 | 1.15 | 1.66 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.47%` on Aurora (`52,643.2 RPS`), `13.24%` on Vanilla NGINX (`53,132.7 RPS`), and `13.43%` on APISIX (`41,492.0 RPS`).

---

## 4. Phase 2 — Legitimate Browser Pass-Through (`balanced_browser` Preset)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w3_bot_browser.lua`) carrying `Chrome/126` UA + `Accept-Language` + `Sec-Fetch-Site` + `Sec-Fetch-Mode` (score `0`, read-only arena check, proxied to `:8081`, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`balanced_browser`, Legit Browser) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **48,982.0** (-7.0%) | N/S | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.96 MiB/s (0.058 Gbps) | N/S | N/S |
| Latency P50 (`ms`) | 10.12 (+6.6%) | N/S | N/S |
| Latency P90 (`ms`) | 13.51 (+8.4%) | N/S | N/S |
| Latency P99 (`ms`) | 17.36 (+9.3%) | N/S | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | N/S | N/S |
| Socket Errors (`3 x 8s`) | 0 | N/S | N/S |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 74.2 (+10.4%) | N/S | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 76,840 / 270 | N/S | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 16.0% / 30.7% / 18.3% | N/S | N/S |
| KVM Host CPU Steal (`%st`) | 13.74% | N/S | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | N/S | N/S |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | N/S | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 142,677.2 (+9.3%) | N/S | N/S |
| `instructions / req` | 79,666.0 (+13.5%) | N/S | N/S |
| `user / kernel` insns/req | 28,362 / 52,240 | N/S | N/S |
| `IPC` (`insn / cycle`) | 0.558 | N/S | N/S |
| Kernel Cycles Share (`cycles:k %`) | 74.38% (-5.73 pp) | N/S | N/S |
| Branch Miss Rate (`%`) | 1.25% (-0.12 pp) | N/S | N/S |
| L1-dcache Load Miss Rate (`%`) | 10.50% (-0.26 pp) | N/S | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.05 (-2.7%) | N/S | N/S |
| `epoll_wait / req` | 0.22 | N/S | N/S |
| `read / recv* / req` | 1.93 | N/S | N/S |
| `write* / send* / req` | 1.93 | N/S | N/S |
| `futex` syscalls (`6s`) | 0 | N/S | N/S |
| `mmap/munmap/brk` (`6s`) | 0 | N/S | N/S |
| `irq:softirq_entry / req` | 1.15 | N/S | N/S |

**Sources of Measurement Variance / Error (Phase 2):**
- **Clean-Traffic Scoring Overhead vs P1**: Evaluating the full `balanced_browser` ruleset plus UA classification and read-only strike-arena lookup sustained `48,982.0 RPS` (`-7.0%` vs P1, `P99 = 17.36 ms`, `79,666.0 insns/req`, `futex = 0`, RSS `74.2 MiB`). Vanilla NGINX and APISIX are `N/S`.
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.74%` on Aurora.

---

## 5. Phase 3 — Bot `403` Block Flood (Script UA Hitting `block_score: 50`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w3_bot_block.lua`) carrying `User-Agent: python-aiohttp/3.9.5` (score `50 >= block_score`), terminating `100%` of requests at ingress with `403 Forbidden` + `Cache-Control: no-store` (`0` upstream `:8081` calls, `0` socket errors).

| Metric | Aurora Edge (Script UA -> `403`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **76,599.5** (+45.5%) | N/S | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 18.77 MiB/s (0.157 Gbps) | N/S | N/S |
| Latency P50 (`ms`) | 6.57 (-30.8%) | N/S | N/S |
| Latency P90 (`ms`) | 8.75 (-29.8%) | N/S | N/S |
| Latency P99 (`ms`) | 11.01 (-30.7%) | N/S | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,846,920 | N/S | N/S |
| Socket Errors (`3 x 8s`) | 0 | N/S | N/S |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 70.1 (+4.4%) | N/S | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 55,950 / 210 | N/S | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 10.9% / 22.1% / 18.2% | N/S | N/S |
| KVM Host CPU Steal (`%st`) | 12.23% | N/S | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | N/S | N/S |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | N/S | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 56,257.4 (-56.9%) | N/S | N/S |
| `instructions / req` | 36,515.5 (-48.0%) | N/S | N/S |
| `user / kernel` insns/req | 12,628 / 24,560 | N/S | N/S |
| `IPC` (`insn / cycle`) | 0.649 | N/S | N/S |
| Kernel Cycles Share (`cycles:k %`) | 77.51% (-2.60 pp) | N/S | N/S |
| Branch Miss Rate (`%`) | 1.24% (-0.13 pp) | N/S | N/S |
| L1-dcache Load Miss Rate (`%`) | 10.22% (-0.53 pp) | N/S | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 2.27 (-56.2%) | N/S | N/S |
| `epoll_wait / req` | 0.33 | N/S | N/S |
| `read / recv* / req` | 0.97 | N/S | N/S |
| `write* / send* / req` | 0.97 | N/S | N/S |
| `futex` syscalls (`6s`) | 0 | N/S | N/S |
| `mmap/munmap/brk` (`6s`) | 0 | N/S | N/S |
| `irq:softirq_entry / req` | 0.64 | N/S | N/S |

**Sources of Measurement Variance / Error (Phase 3):**
- **Early-Exit `403` Block Throughput**: Scoring `python-aiohttp/3.9.5` triggered early-exit at `block_score = 50` and terminated `100.00%` of requests (`1,846,920/1,846,920`) at `76,599.5 RPS` (`+45.5%` vs P1, `P99 = 11.01 ms`, `36,515.5 insns/req`, `2.27` syscalls/req, `futex = 0`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `12.23%` on Aurora.

---

## 6. Phase 4 — Progressive Tarpit Non-Blocking Async Delay (`50ms`, `wrk -t4 -c512`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w3_bot_tarpit.lua`) carrying `Chrome/126` UA missing `Accept-Language` (score `25 >= delay_score`), exercising both the lock-free `EscalationArena` (`AtomicU64` strike recording) and ABI v12 non-blocking `IngressEval::Suspend` (`50 ms` `tokio::time::sleep` + `eventfd` wakeup) before proxying `200 OK` to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`50ms` Async Tarpit + Strike Arena) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **8,648.0** (-83.6%) | N/S | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 1.23 MiB/s (0.010 Gbps) | N/S | N/S |
| Latency P50 (`ms`) | 58.65 (+518.0%) | N/S | N/S |
| Latency P90 (`ms`) | 60.75 (+387.6%) | N/S | N/S |
| Latency P99 (`ms`) | 63.30 (+298.4%) | N/S | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | N/S | N/S |
| Socket Errors (`3 x 8s`) | 0 | N/S | N/S |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 75.2 (+12.0%) | N/S | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 12,250 / 1,780 | N/S | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 5.0% / 6.0% / 9.0% | N/S | N/S |
| KVM Host CPU Steal (`%st`) | 1.43% | N/S | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 0.61 / 4.01 | N/S | N/S |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | N/S | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 218,329.3 (+67.3%) | N/S | N/S |
| `instructions / req` | 113,890.9 (+62.3%) | N/S | N/S |
| `user / kernel` insns/req | 36,643 / 83,146 | N/S | N/S |
| `IPC` (`insn / cycle`) | 0.522 | N/S | N/S |
| Kernel Cycles Share (`cycles:k %`) | 82.11% (+2.00 pp) | N/S | N/S |
| Branch Miss Rate (`%`) | 2.19% (+0.81 pp) | N/S | N/S |
| L1-dcache Load Miss Rate (`%`) | 12.27% (+1.51 pp) | N/S | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 10.12 (+94.8%) | N/S | N/S |
| `epoll_wait / req` | 2.74 | N/S | N/S |
| `read / recv* / req` | 2.52 | N/S | N/S |
| `write* / send* / req` | 3.86 | N/S | N/S |
| `futex` syscalls (`6s`) | 3 | N/S | N/S |
| `mmap/munmap/brk` (`6s`) | 3 | N/S | N/S |
| `irq:softirq_entry / req` | 1.76 | N/S | N/S |

**Sources of Measurement Variance / Error (Phase 4):**
- **Non-Blocking Async Tarpit & Strike Arena Telemetry**: Under `512` concurrent connections, Aurora sustained `8,648.0 RPS` (`P50 = 58.65 ms`, `P99 = 63.30 ms`, `0` socket errors, `0` non-2xx/3xx), frontline/shadow thread CPU `12,250 / 1,780 ms` over `3 x 8s`, guest user+sys `11.0%`, RSS `75.2 MiB`, and `futex = 3` in Pass 3 (`6s`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `1.43%` on Aurora.
