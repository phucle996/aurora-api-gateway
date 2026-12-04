# HTTP Method Filter Comparison (`method_filter` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `method_filter` ingress plugin (commit `0842787`, `u16` bitmask method guard emitting RFC 9110 `405` + `Allow` + `Cache-Control: no-store`) against Vanilla NGINX `1.31.10` (`limit_except`) and Apache APISIX `3.21.0` (route `methods`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`method_filter`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `285,847.9 RPS`, `v2` `:8082` `292,918.3 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP baselines were measured cleanly in the same VM session. All `9` benchmark entries recorded `0` socket errors.

---

## 0. Native HTTP Method Filtering Capability Audit

| Metric | Aurora Edge (`method_filter`) | Vanilla NGINX `1.31.10` (`limit_except`) | Apache APISIX `3.21.0` (route `methods`) | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| Method Filtering Mechanism | Native pre-route `u16` bitmask indexed by `HttpMethod as u8` (64-byte cache-line struct, zero heap allocs) | Native `limit_except GET POST { deny all; }` directive inside `location` block | Native route predicate `methods: [GET, POST]` evaluated in `radixtree_uri` router | Native ACL (`http-request deny deny_status 405 unless METH_GET or METH_POST`) |
| Default Disallowed Method Status | `405 Method Not Allowed` (`{"error":"method_not_allowed"}`) | `403 Forbidden` by default; requires `error_page 403 =405 @m405` named location for `405` | `404 Route Not Found` when no fallback route matches the disallowed method | `403` by default; configurable `deny_status 405` |
| RFC 9110 `Allow` & `Cache-Control: no-store` Headers | Native (emits precomputed `Allow: GET, POST` and `Cache-Control: no-store` on every `405`) | Manual (`add_header Allow "GET, POST" always;` + `add_header Cache-Control "no-store" always;` inside `@m405`) | Not emitted on route-predicate `404` mismatch (requires separate fallback route with `response-rewrite`) | Manual (`hdr Allow "GET, POST"` + `hdr Cache-Control "no-store"`) |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`method_filter`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`radixtree_uri`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| Method Filter Policy | `method_filter`: `allowed_methods: ["GET", "POST"]` on `/api/v1/items` | `limit_except GET POST { deny all; }` + `error_page 403 =405 @m405` emitting `Allow: GET, POST` + `Cache-Control: no-store` | Route `r-items` (`/api/v1/items*`) with `methods: [GET, POST]` |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `285,847.9 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness & RFC 9110 Header Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 echo upstream on `:8081`.

| Metric | Aurora Edge (`method_filter`) | Vanilla NGINX `1.31.10` (`limit_except`) | Apache APISIX `3.21.0` (route `methods`) |
|---|---:|---:|---:|
| **1. Method Allowlist & Disallowed Rejection Probes (`/api/v1/items`)** | | | |
| **P0.1** Allowed `GET /api/v1/items` | `200` (forwarded to `:8081`) | `200` (forwarded to `:8081`) | `200` (forwarded to `:8081`) |
| **P0.2** Allowed `POST /api/v1/items` | `200` (forwarded to `:8081`) | `200` (forwarded to `:8081`) | `200` (forwarded to `:8081`) |
| **P0.3** Disallowed `DELETE /api/v1/items` | `405`, `Allow: GET, POST`, `Cache-Control: no-store` | `405`, `Allow: GET, POST`, `Cache-Control: no-store` | `404`, no `Allow`, no `Cache-Control` |

**Sources of Measurement Variance / Error (Pass 0):**
- **Disallowed Status & RFC 9110 Compliance (`P0.3`)**: All three gateways forwarded allowed `GET` and `POST` requests with `200`. On `DELETE /api/v1/items`, Aurora returned `405` with `Allow: GET, POST` and `Cache-Control: no-store` natively; Vanilla NGINX required `error_page 403 =405 @m405` with explicit `add_header` directives to transform `limit_except`'s default `403` into `405` + `Allow: GET, POST` + `Cache-Control: no-store`; APISIX route `methods` rejected unmatched methods with `404` and omitted `Allow` and `Cache-Control`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Filter Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` with method filtering disabled (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (filter off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **52,659.4** | **52,548.3** | **40,089.6** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.48 MiB/s (0.063 Gbps) | 7.52 MiB/s (0.063 Gbps) | 6.31 MiB/s (0.053 Gbps) |
| Latency P50 (`ms`) | 9.45 | 9.50 | 12.57 |
| Latency P90 (`ms`) | 12.44 | 12.41 | 15.89 |
| Latency P99 (`ms`) | 15.87 | 15.75 | 19.77 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 66.8 | 55.1 | 234.6 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,300 / 200 | 67,000 / 0 | 94,870 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 28.1% / 19.1% | 10.2% / 28.1% / 19.2% | 33.6% / 31.9% / 16.4% |
| KVM Host CPU Steal (`%st`) | 13.32% | 13.22% | 13.44% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 129,660.4 | 118,280.1 | 236,967.4 |
| `instructions / req` | 69,434.8 | 65,028.4 | 123,615.1 |
| `user / kernel` insns/req | 18,933 / 52,596 | 15,345 / 51,405 | 63,388 / 56,397 |
| `IPC` (`insn / cycle`) | 0.536 | 0.550 | 0.522 |
| Kernel Cycles Share (`cycles:k %`) | 80.14% | 83.54% | 55.71% |
| Branch Miss Rate (`%`) | 1.40% | 1.24% | 1.48% |
| L1-dcache Load Miss Rate (`%`) | 10.78% | 10.82% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.20 | 5.17 | 4.75 |
| `epoll_wait / req` | 0.37 | 0.34 | 0.05 |
| `read / recv* / req` | 1.93 | 1.93 | 1.87 |
| `write* / send* / req` | 1.93 | 1.93 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 1 | 10 |
| `irq:softirq_entry / req` | 1.24 | 1.20 | 1.55 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, Pass 1 guest `%st` measured `13.32%` on Aurora (`52,659.4 RPS`), `13.22%` on Vanilla NGINX (`52,548.3 RPS`), and `13.44%` on APISIX (`40,089.6 RPS`).
- **Clean VM State**: Zero auxiliary services ran on `velda-obs` during any phase.

---

## 4. Phase 2 — Allowed `GET` Pass-Through (`allowed_methods: [GET, POST]`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) passing method verification and proxying to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`method_filter`, GET) | Vanilla NGINX `1.31.10` (`limit_except`, GET) | Apache APISIX `3.21.0` (route `methods`, GET) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **51,577.3** (-2.1%) | **50,315.7** (-4.2%) | **37,091.8** (-7.5%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.33 MiB/s (0.061 Gbps) | 7.20 MiB/s (0.060 Gbps) | 5.84 MiB/s (0.049 Gbps) |
| Latency P50 (`ms`) | 9.65 (+2.1%) | 9.89 (+4.1%) | 13.54 (+7.7%) |
| Latency P90 (`ms`) | 12.70 (+2.1%) | 13.03 (+5.0%) | 17.24 (+8.5%) |
| Latency P99 (`ms`) | 16.35 (+3.0%) | 16.51 (+4.8%) | 21.27 (+7.6%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 70.6 (+5.7%) | 54.4 (-1.3%) | 234.4 (-0.1%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 70,660 / 220 | 69,760 / 0 | 95,040 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.8% / 29.2% / 18.9% | 10.6% / 29.7% / 19.5% | 34.4% / 31.6% / 16.1% |
| KVM Host CPU Steal (`%st`) | 13.37% | 13.86% | 13.36% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 123,788.9 (-4.5%) | 119,339.4 (+0.9%) | 237,801.9 (+0.4%) |
| `instructions / req` | 67,097.5 (-3.4%) | 64,549.6 (-0.7%) | 124,602.8 (+0.8%) |
| `user / kernel` insns/req | 18,624 / 50,009 | 15,442 / 51,087 | 64,312 / 56,038 |
| `IPC` (`insn / cycle`) | 0.542 | 0.541 | 0.524 |
| Kernel Cycles Share (`cycles:k %`) | 79.27% (-0.87 pp) | 82.44% (-1.10 pp) | 55.16% (-0.55 pp) |
| Branch Miss Rate (`%`) | 1.37% (-0.03 pp) | 1.24% (+0.00 pp) | 1.49% (+0.01 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.90% (+0.13 pp) | 10.92% (+0.10 pp) | 13.76% (+0.02 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.14 (-1.1%) | 5.11 (-1.2%) | 4.73 (-0.4%) |
| `epoll_wait / req` | 0.31 | 0.30 | 0.05 |
| `read / recv* / req` | 1.93 | 1.93 | 1.86 |
| `write* / send* / req` | 1.93 | 1.93 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 6 | 37 |
| `irq:softirq_entry / req` | 1.11 | 1.14 | 1.63 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Pass-Through Overhead vs P1**: Aurora sustained `51,577.3 RPS` (`-2.1%` vs P1, `P99 = 16.35 ms`, `67,097.5 insns/req`, `futex = 0`, RSS `70.6 MiB`). Vanilla NGINX `limit_except` sustained `50,315.7 RPS` (`-4.2%` vs P1, `P99 = 16.51 ms`, `64,549.6 insns/req`). APISIX route `methods` sustained `37,091.8 RPS` (`-7.5%` vs P1, `P99 = 21.27 ms`, `124,602.8 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.37%` (Aurora), `13.86%` (Vanilla NGINX), and `13.36%` (APISIX).

---

## 5. Phase 3 — Disallowed `DELETE` Rejection Flood (`405` / `404` at Ingress)

Workload: `DELETE /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w2_delete.lua`), terminating `100%` of requests at ingress with `0` upstream `:8081` calls and `0` socket errors.

| Metric | Aurora Edge (DELETE -> `405`) | Vanilla NGINX `1.31.10` (DELETE -> `405`) | Apache APISIX `3.21.0` (DELETE -> `404`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **77,401.7** (+47.0%) | **75,911.2** (+44.5%) | **69,838.7** (+74.2%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 20.96 MiB/s (0.176 Gbps) | 16.72 MiB/s (0.140 Gbps) | 15.05 MiB/s (0.126 Gbps) |
| Latency P50 (`ms`) | 6.52 (-31.0%) | 6.61 (-30.4%) | 7.20 (-42.7%) |
| Latency P90 (`ms`) | 8.66 (-30.4%) | 8.87 (-28.5%) | 9.55 (-39.9%) |
| Latency P99 (`ms`) | 10.76 (-32.2%) | 11.44 (-27.4%) | 12.13 (-38.6%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,865,706 | 1,831,120 | 1,668,560 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 70.9 (+6.2%) | 54.3 (-1.5%) | 235.8 (+0.5%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 53,390 / 190 | 58,340 / 0 | 87,510 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 10.0% / 21.2% / 18.6% | 9.1% / 25.2% / 18.2% | 33.4% / 26.7% / 16.5% |
| KVM Host CPU Steal (`%st`) | 11.68% | 12.02% | 12.05% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 2.00 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 54,881.4 (-57.7%) | 60,575.5 (-48.8%) | 112,490.1 (-52.5%) |
| `instructions / req` | 35,339.0 (-49.1%) | 37,600.1 (-42.2%) | 73,704.5 (-40.4%) |
| `user / kernel` insns/req | 10,663 / 25,373 | 9,417 / 29,212 | 43,386 / 27,061 |
| `IPC` (`insn / cycle`) | 0.644 | 0.621 | 0.655 |
| Kernel Cycles Share (`cycles:k %`) | 79.83% (-0.31 pp) | 83.90% (+0.35 pp) | 49.97% (-5.75 pp) |
| Branch Miss Rate (`%`) | 1.32% (-0.07 pp) | 1.07% (-0.17 pp) | 1.33% (-0.15 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.74% (-0.03 pp) | 10.69% (-0.13 pp) | 12.72% (-1.02 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 2.29 (-55.9%) | 4.16 (-19.6%) | 2.09 (-55.9%) |
| `epoll_wait / req` | 0.36 | 0.31 | 0.12 |
| `read / recv* / req` | 0.96 | 0.96 | 0.96 |
| `write* / send* / req` | 0.97 | 1.93 | 0.96 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 1 |
| `irq:softirq_entry / req` | 0.61 | 0.70 | 0.84 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Ingress Short-Circuit Rejection Path**: Because disallowed `DELETE` requests terminate at the gateway without traversing `netem 30:` (`:8081`), Aurora sustained `77,401.7 RPS` (`+47.0%` vs P1, `P99 = 10.76 ms`, `35,339.0 insns/req`, `2.29` syscalls/req, `futex = 0`). Vanilla NGINX (`limit_except` + `error_page 403 =405 @m405`) sustained `75,911.2 RPS` (`+44.5%` vs P1, `4.16` syscalls/req due to internal redirect to `@m405`). APISIX route `methods` mismatch returned `404` at `69,838.7 RPS` (`+74.2%` vs P1, `73,704.5 insns/req`).
- **Non-2xx Counter Accounting & Guest Steal**: All three gateways returned `100.00%` `4xx` rejections (`1,865,706/1,865,706` Aurora `405`, `1,831,120/1,831,120` NGINX `405`, `1,668,560/1,668,560` APISIX `404`) with `0` socket errors. Pass 1 guest `%st` measured `11.68%` (Aurora), `12.02%` (NGINX), and `12.05%` (APISIX).
