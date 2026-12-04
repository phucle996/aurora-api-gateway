# TLS JA4 Fingerprint Filter Comparison (`ja4_filter` vs TLS P1 Baselines)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `ja4_filter` ingress plugin (commit `0842787`, OpenSSL `ClientHello` JA4 capture cached on `c->ssl->aurora_ja4` + hybrid 8-slot inline / Fibonacci hash-table deny filter) over real TLS 1.3 (`:8443`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`). Vanilla NGINX `1.31.10` and Apache APISIX `3.21.0` are measured in Phase 1 as raw TLS pass-through baselines and marked `N/S` for native JA4 filtering.

- **Binary & Build Provenance**:
  - **Aurora Edge (`ja4_filter`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `285,847.9 RPS`, `v2` `:8082` `292,918.3 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 TLS (:8443) baselines were measured cleanly in the same VM session. All `6` benchmark entries recorded `0` socket errors.

---

## 0. Native TLS JA4 Filtering Capability Audit

| Metric | Aurora Edge (`ja4_filter`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| Native TLS ClientHello JA4 Capture | Native OpenSSL `SSL_CTX_set_client_hello_cb` (`fingerprint.c`) computes canonical 36-byte JA4 and caches FNV-1a `u64` on `c->ssl->aurora_ja4` once per TLS connection | N/S (no native JA4 fingerprinting module in `/usr/lib/nginx/modules`) | N/S (no built-in JA4 plugin in `/usr/local/apisix/apisix/plugins/`) | N/S (native TLS payload fetchers exist, but no built-in JA4 plugin/hash-table deny filter) |
| Deny-List Lookup Data Structure | Hybrid: `<= 8` entries use branchless single-cache-line `[u64; 8]` scan; `> 8` entries use power-of-two open-addressed Fibonacci hash table (`<= 50%` load factor, `O(1)` lookup) | N/S | N/S | N/S |
| Rejection Response & Cache Hygiene | `403 Forbidden` (`{"error":"ja4_blocked"}`) + `Cache-Control: no-store` | N/S | N/S | N/S |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All TLS phases run `wrk -t4 -c512 --timeout 5s` over `:8443` (ECDSA `prime256v1`, TLS 1.3 keep-alive) with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`ja4_filter`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` (P1 raw TLS baseline only) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (P1 raw TLS baseline only) |
| TLS & Worker Configuration | `worker_processes 4`, `reuseport`, `:8443 ssl` ECDSA `prime256v1` (`TLSv1.2 TLSv1.3`, `ssl_session_cache shared:SSL:20m`), `keepalive 512` | Identical 4 workers, `:8443 ssl` ECDSA `prime256v1` cert, `keepalive 512` | Identical 4 workers, `:8443 ssl` ECDSA `prime256v1` cert (`fallback_sni: bench.local`), `keepalive: 512` |
| JA4 Filter Policy | P2: 8-rule inline deny list (allow); P3: 64-rule Fibonacci hash table (allow); P4: real `wrk` OpenSSL JA4 `t13i311000_e8f1e7e78f70_1f22a2ca17c4` denied (`403`) | N/S (raw TLS baseline only) | N/S (raw TLS baseline only) |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `285,847.9 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Live TLS Handshake JA4 Verification (`<= 8` Inline & `32`-Rule Hash Table)

Executed from `velda-obs` against `velda-gw:8443` over real TLS 1.3 handshakes. The live OpenSSL client JA4 strings captured on `velda-obs` were `t13i311000_e8f1e7e78f70_d41ae481755e` (Python `ssl`) and `t13i311000_e8f1e7e78f70_1f22a2ca17c4` (`wrk`).

| Metric | Aurora Edge (`ja4_filter`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Live TLS Handshake JA4 Capture & Inline / Hash-Table Deny Probes (`:8443`)** | | | |
| **P0.1** Inline 8-rule mode — allowed Python TLS JA4 (`t13i311000_..._d41ae481755e`) | `200` (proxied to `:8081`) | N/S | N/S |
| **P0.2** Inline 8-rule mode — denied Python TLS JA4 (`36`-byte JA4 string) | `403`, `Cache-Control: no-store` | N/S | N/S |
| **P0.3** 32-rule Fibonacci hash-table mode — allowed Python TLS JA4 | `200` (proxied to `:8081`) | N/S | N/S |
| **P0.4** 32-rule Fibonacci hash-table mode — denied Python TLS JA4 | `403`, `Cache-Control: no-store` | N/S | N/S |
| **P0.5** Real `wrk` OpenSSL JA4 (`t13i311000_e8f1e7e78f70_1f22a2ca17c4`) denied while Python TLS allowed | Python `200`; `wrk` `629/629` `403` | N/S | N/S |

**Sources of Measurement Variance / Error (Pass 0):**
- **Distinct Client Fingerprints (`P0.1`–`P0.5`)**: Both the 8-rule branchless inline path (`P0.1`/`P0.2`) and the 32-rule Fibonacci hash-table path (`P0.3`/`P0.4`) passed non-matching clients with `200` and rejected matching clients with `403` + `Cache-Control: no-store`. Blocking `wrk`'s real OpenSSL JA4 (`t13i311000_e8f1e7e78f70_1f22a2ca17c4`) rejected `100%` of `wrk` requests (`629/629`) while still permitting Python's distinct TLS JA4 (`t13i311000_e8f1e7e78f70_d41ae481755e`) with `200`.

---

## 3. Phase 1 — Baseline Raw TLS Proxy (`:8443` -> `:8081`, Filter Disabled)

Workload: `GET https://192.168.122.10:8443/api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (TLS raw, filter off) | Vanilla NGINX `1.31.10` (TLS raw) | Apache APISIX `3.21.0` (TLS raw) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8443 TLS`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **46,068.3** | **45,917.8** | **32,403.7** |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.55 MiB/s (0.055 Gbps) | 6.57 MiB/s (0.055 Gbps) | 5.10 MiB/s (0.043 Gbps) |
| Latency P50 (`ms`) | 10.62 | 10.60 | 15.43 |
| Latency P90 (`ms`) | 13.93 | 14.08 | 18.49 |
| Latency P99 (`ms`) | 18.72 | 19.20 | 21.95 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 99.3 | 81.1 | 264.5 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 84,900 / 250 | 83,670 / 0 | 95,860 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 22.9% / 32.6% / 17.4% | 21.4% / 32.1% / 17.0% | 42.0% / 26.7% / 15.1% |
| KVM Host CPU Steal (`%st`) | 13.40% | 13.26% | 11.45% |
| VFS `/proc/io` `syscr / syscw` per req | 2.01 / 2.01 | 2.01 / 2.01 | 2.02 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 175,449.1 | 165,501.8 | 321,103.6 |
| `instructions / req` | 89,466.6 | 87,678.3 | 153,407.9 |
| `user / kernel` insns/req | 34,973 / 54,695 | 33,808 / 54,143 | 86,252 / 59,830 |
| `IPC` (`insn / cycle`) | 0.510 | 0.530 | 0.478 |
| Kernel Cycles Share (`cycles:k %`) | 66.18% | 67.78% | 47.49% |
| Branch Miss Rate (`%`) | 1.43% | 1.24% | 1.94% |
| L1-dcache Load Miss Rate (`%`) | 10.81% | 10.77% | 13.71% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.96 | 5.96 | 5.92 |
| `epoll_wait / req` | 0.15 | 0.18 | 0.04 |
| `read / recv* / req` | 2.89 | 2.88 | 2.91 |
| `write* / send* / req` | 1.93 | 1.92 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 25 |
| `irq:softirq_entry / req` | 1.34 | 1.28 | 2.09 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.40%` on Aurora (`46,068.3 RPS`), `13.26%` on Vanilla NGINX (`45,917.8 RPS`), and `11.45%` on APISIX (`32,403.7 RPS`). Note that Aurora's `ClientHello` JA4 capture runs once per TLS handshake regardless of whether `ja4_filter` is enabled on the route.

---

## 4. Phase 2 — Allowed TLS Pass-Through (8-Rule Inline Deny List)

Workload: `GET https://192.168.122.10:8443/api/v1/items` (`wrk -t4 -c512 --timeout 5s`) against an 8-entry inline deny list (`use_table = false`, branchless 64-byte cache-line scan; `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (8-rule inline allow) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8443 TLS`, 3 x `8s` Median, vs P1 TLS Raw)** | | | |
| Throughput (`req/s`) | **45,374.2** (-1.5%) | N/S | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.45 MiB/s (0.054 Gbps) | N/S | N/S |
| Latency P50 (`ms`) | 10.77 (+1.4%) | N/S | N/S |
| Latency P90 (`ms`) | 14.06 (+0.9%) | N/S | N/S |
| Latency P99 (`ms`) | 18.87 (+0.8%) | N/S | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | N/S | N/S |
| Socket Errors (`3 x 8s`) | 0 | N/S | N/S |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 102.0 (+2.7%) | N/S | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 86,130 / 260 | N/S | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 23.4% / 33.2% / 16.8% | N/S | N/S |
| KVM Host CPU Steal (`%st`) | 13.49% | N/S | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 2.01 / 2.01 | N/S | N/S |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | N/S | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 176,965.1 (+0.9%) | N/S | N/S |
| `instructions / req` | 90,672.7 (+1.3%) | N/S | N/S |
| `user / kernel` insns/req | 35,851 / 54,656 | N/S | N/S |
| `IPC` (`insn / cycle`) | 0.512 | N/S | N/S |
| Kernel Cycles Share (`cycles:k %`) | 65.80% (-0.38 pp) | N/S | N/S |
| Branch Miss Rate (`%`) | 1.43% (-0.01 pp) | N/S | N/S |
| L1-dcache Load Miss Rate (`%`) | 10.92% (+0.10 pp) | N/S | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.90 (-0.9%) | N/S | N/S |
| `epoll_wait / req` | 0.14 | N/S | N/S |
| `read / recv* / req` | 2.87 | N/S | N/S |
| `write* / send* / req` | 1.92 | N/S | N/S |
| `futex` syscalls (`6s`) | 0 | N/S | N/S |
| `mmap/munmap/brk` (`6s`) | 0 | N/S | N/S |
| `irq:softirq_entry / req` | 1.35 | N/S | N/S |

**Sources of Measurement Variance / Error (Phase 2):**
- **8-Rule Inline Lookup Overhead**: Aurora sustained `45,374.2 RPS` (`-1.5%` vs P1 TLS raw, `P99 = 18.87 ms`, `90,672.7 insns/req`, `futex = 0`, RSS `102.0 MiB`). Pass 1 guest `%st` measured `13.49%`.

---

## 5. Phase 3 — Allowed TLS Pass-Through (64-Rule Fibonacci Hash-Table Deny List)

Workload: `GET https://192.168.122.10:8443/api/v1/items` (`wrk -t4 -c512 --timeout 5s`) against a 64-entry deny list compiled into a 128-slot open-addressed Fibonacci hash table (`use_table = true`, `<= 50%` load factor; `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (64-rule hash-table allow) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8443 TLS`, 3 x `8s` Median, vs P1 TLS Raw)** | | | |
| Throughput (`req/s`) | **44,342.3** (-3.7%) | N/S | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.30 MiB/s (0.053 Gbps) | N/S | N/S |
| Latency P50 (`ms`) | 11.05 (+4.0%) | N/S | N/S |
| Latency P90 (`ms`) | 14.48 (+3.9%) | N/S | N/S |
| Latency P99 (`ms`) | 19.65 (+5.0%) | N/S | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | N/S | N/S |
| Socket Errors (`3 x 8s`) | 0 | N/S | N/S |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 101.2 (+1.9%) | N/S | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 86,930 / 260 | N/S | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 23.9% / 33.1% / 17.0% | N/S | N/S |
| KVM Host CPU Steal (`%st`) | 13.39% | N/S | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 2.01 / 2.01 | N/S | N/S |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | N/S | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 173,001.1 (-1.4%) | N/S | N/S |
| `instructions / req` | 89,864.2 (+0.4%) | N/S | N/S |
| `user / kernel` insns/req | 35,693 / 54,248 | N/S | N/S |
| `IPC` (`insn / cycle`) | 0.519 | N/S | N/S |
| Kernel Cycles Share (`cycles:k %`) | 65.56% (-0.62 pp) | N/S | N/S |
| Branch Miss Rate (`%`) | 1.45% (+0.02 pp) | N/S | N/S |
| L1-dcache Load Miss Rate (`%`) | 10.90% (+0.09 pp) | N/S | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.90 (-1.0%) | N/S | N/S |
| `epoll_wait / req` | 0.13 | N/S | N/S |
| `read / recv* / req` | 2.87 | N/S | N/S |
| `write* / send* / req` | 1.92 | N/S | N/S |
| `futex` syscalls (`6s`) | 0 | N/S | N/S |
| `mmap/munmap/brk` (`6s`) | 0 | N/S | N/S |
| `irq:softirq_entry / req` | 1.32 | N/S | N/S |

**Sources of Measurement Variance / Error (Phase 3):**
- **64-Rule Hash-Table Lookup Overhead**: Scaling from 8 inline entries to 64 hash-table entries sustained `44,342.3 RPS` (`-3.7%` vs P1 TLS raw, `P99 = 19.65 ms`, `89,864.2 insns/req`, `futex = 0`, RSS `101.2 MiB`). Pass 1 guest `%st` measured `13.39%`.

---

## 6. Phase 4 — Denied JA4 `403` Flood (Matching Real `wrk` OpenSSL JA4)

Workload: `GET https://192.168.122.10:8443/api/v1/items` (`wrk -t4 -c512 --timeout 5s`) with `wrk`'s real OpenSSL JA4 (`t13i311000_e8f1e7e78f70_1f22a2ca17c4`) in the deny list, returning `100%` `403 Forbidden` + `Cache-Control: no-store` at ingress over TLS with `0` upstream `:8081` requests and `0` socket errors.

| Metric | Aurora Edge (denied `wrk` JA4 -> `403`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8443 TLS`, 3 x `8s` Median, vs P1 TLS Raw)** | | | |
| Throughput (`req/s`) | **71,735.6** (+55.7%) | N/S | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 17.58 MiB/s (0.147 Gbps) | N/S | N/S |
| Latency P50 (`ms`) | 6.87 (-35.3%) | N/S | N/S |
| Latency P90 (`ms`) | 9.19 (-34.0%) | N/S | N/S |
| Latency P99 (`ms`) | 11.98 (-36.0%) | N/S | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,732,729 | N/S | N/S |
| Socket Errors (`3 x 8s`) | 0 | N/S | N/S |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 101.0 (+1.6%) | N/S | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 71,430 / 190 | N/S | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 21.9% / 23.9% / 17.3% | N/S | N/S |
| KVM Host CPU Steal (`%st`) | 11.81% | N/S | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 2.01 / 1.01 | N/S | N/S |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | N/S | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 86,925.4 (-50.5%) | N/S | N/S |
| `instructions / req` | 52,945.3 (-40.8%) | N/S | N/S |
| `user / kernel` insns/req | 24,609 / 27,542 | N/S | N/S |
| `IPC` (`insn / cycle`) | 0.609 | N/S | N/S |
| Kernel Cycles Share (`cycles:k %`) | 59.22% (-6.96 pp) | N/S | N/S |
| Branch Miss Rate (`%`) | 1.29% (-0.14 pp) | N/S | N/S |
| L1-dcache Load Miss Rate (`%`) | 10.71% (-0.11 pp) | N/S | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 3.02 (-49.4%) | N/S | N/S |
| `epoll_wait / req` | 0.22 | N/S | N/S |
| `read / recv* / req` | 1.85 | N/S | N/S |
| `write* / send* / req` | 0.93 | N/S | N/S |
| `futex` syscalls (`6s`) | 0 | N/S | N/S |
| `mmap/munmap/brk` (`6s`) | 0 | N/S | N/S |
| `irq:softirq_entry / req` | 0.75 | N/S | N/S |

**Sources of Measurement Variance / Error (Phase 4):**
- **TLS Ingress Short-Circuit `403` Throughput**: Terminating denied JA4 clients at ingress over TLS without forwarding to `:8081` sustained `71,735.6 RPS` (`+55.7%` vs P1 TLS raw, `1,732,729/1,732,729` `403` responses, `P99 = 11.98 ms`, `52,945.3 insns/req`, `futex = 0`, RSS `101.0 MiB`). Pass 1 guest `%st` measured `11.81%`.
