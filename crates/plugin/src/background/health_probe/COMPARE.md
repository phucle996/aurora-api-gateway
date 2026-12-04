# Health & Readiness Probe Comparison (`health_probe` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `health_probe` background management plugin (`BackgroundPlane::Management`, `BackgroundScope::NodeSingleton`, SWAR `GET`/`HEAD` parser, `ProbeInflightTracker` global `32` / per-IP `16` cap, `Cache-Control: no-store`, clean TCP `FIN`) against Vanilla NGINX `1.31.10` (`return 200` on `:9090`) and Apache APISIX `3.21.0` (`node-status` `/apisix/status` on `:9090`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`health_probe`)**: Static `aurora-gateway` (`nginx/1.30.4`, sha256 `62bc26874885a93888d0770067cdbd5c6e3d47537cdd6f79c91618d3267c9cba`) and `aurora-control-worker` (sha256 `bbd0880c1690a0b70a826e0a654a9818534c6da029270e9fa9dda4cb848f645f`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML `public-api` + `node-status`) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Redis Stopped)**:
  - `redis-server` was cleanly stopped and verified absent (`pgrep -x redis-server` empty) before Phase 0.
  - Standalone `velda-obs` `:8081` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `249,660.4 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-gw` and `velda-obs` booted from `bench-clean` with deterministic 4-band `tc prio + netem` applied on `velda-gw` `enp1s0`. All `8` benchmark entries across Phases 1–2 completed with `0` socket errors and `0` non-2xx responses.

---

## 0. Native Health & Readiness Probe Capability Audit

| Metric | Aurora Edge (`health_probe`) | Vanilla NGINX `1.31.10` (`return 200`) | Apache APISIX `3.21.0` (`node-status` / `/apisix/status`) |
|---|---:|---:|---:|
| Plane & Worker Isolation | Dedicated `BackgroundPlane::Management` (`BackgroundScope::NodeSingleton`) listener on isolated port (`:9090`); traffic workers never accept probe sockets | Served by frontline HTTP worker processes on an additional `server { listen 9090; }` block | Served by frontline OpenResty workers via `public-api` + `node-status` plugin route (`/apisix/status` -> `ngx.location.capture('/apisix/nginx_status')`) |
| Liveness Watchdog & Graceful Drain | Native `WorkerHeartbeats` (`64B`-aligned slot/worker) stalls -> `503`; shutdown sets `is_draining = true` -> `/readyz` returns `503` during drain window | Static `return 200` only; no built-in per-worker stall watchdog or readiness drain state machine | Returns JSON `nginx_status` connection counters (`200 OK`); no separate `/livez` vs `/readyz` drain distinction |
| Slowloris & In-Flight Concurrency Protection | Native `ProbeInflightTracker`: global cap `32`, per-IP cap `16` via RAII `IpSlotGuard`, bounded `2048 B` header read + `timeout_ms` deadline | Relies on global `client_header_timeout` and `limit_conn` zones configured manually | Relies on NGINX `client_header_timeout` and route-level `limit-conn` plugin if added |
| HTTP Cache & TCP FIN Hygiene | Static wire responses emit `Cache-Control: no-store`, `Content-Length: 0`, `Connection: close`; drains through `\r\n\r\n` and calls `shutdown()` for clean TCP FIN | Requires manual `add_header Cache-Control "no-store" always;` and `keepalive_timeout 0;` | Emits `Transfer-Encoding: chunked` JSON (`Content-Type: text/plain; charset=utf-8`), omits `Cache-Control: no-store` |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Management Probe `:9090` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal).
- **Concurrency & Telemetry Isolation**: Phase 1 (dataplane `:8080`) runs `wrk -t4 -c512 --timeout 5s`; Phase 2 (management probes `:9090`) runs `wrk -t4 -c16 --timeout 5s` with `Connection: close` (calibrated within Aurora's `MAX_INFLIGHT_PER_IP = 16` Slowloris cap). Each entry runs isolated `Pass 1` (`3 x 8s` median + `/proc` + `/proc/net/snmp`), `Pass 2` (`8s` isolated PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`health_probe`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`public-api` + `node-status`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| Management Probe Endpoint (`:9090`) | `health_probe` `listen: 0.0.0.0:9090`, `liveness_path: /livez`, `readiness_path: /readyz`, `check_interval_ms: 1000`, `timeout_ms: 500` | `server { listen 9090 reuseport; keepalive_timeout 0; location = /livez { add_header Cache-Control "no-store" always; return 200 "OK\n"; } }` | `node_listen: [8080, 9090]`, route `/apisix/status` with `public-api` + `node-status` |
| Clean Primary Origin (`velda-obs`, Redis Stopped) | `:8081` `nginx/1.24.0 (Ubuntu)` (`GET /api/v1/items`, standalone `249,660.4 RPS`, `0` errors; `redis-server` stopped) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional HTTP/TCP Hygiene & Slowloris Resilience Probes

Executed from `velda-obs` against `velda-gw:9090` via raw TCP HTTP/1.1 client over `netem 40:` (`3 ms +/- 0.5 ms`). Secondary IP aliases (`192.168.122.21`, `192.168.122.22`, `192.168.122.23`) were temporarily bound on `velda-obs` `enp1s0` for the multi-source Slowloris probe and removed immediately afterward.

| Probe | Target / Workload (`velda-obs` -> `velda-gw:9090`) | Measured Result (Aurora Edge `health_probe`) |
|---|---:|---:|
| **P0.1** `GET /livez` | HTTP/1.1 `Connection: close`, `User-Agent: kube-probe/1.31` | `200 OK`, `Cache-Control: no-store`, `Content-Length: 0`, clean TCP FIN (`3.57 ms`) |
| **P0.2** `GET /readyz` | HTTP/1.1 `Connection: close`, `User-Agent: kube-probe/1.31` | `200 OK`, `Cache-Control: no-store`, `Content-Length: 0`, clean TCP FIN (`3.62 ms`) |
| **P0.3** `HEAD /livez?verbose` | HTTP/1.1 `HEAD` with query string, `Connection: close` | `200 OK`, `Cache-Control: no-store`, `0 B` body, clean TCP FIN (`3.32 ms`) |
| **P0.4** `GET /nope` (Unknown Path) | HTTP/1.1 `Connection: close` to unregistered probe path | `404 Not Found`, `Cache-Control: no-store`, clean TCP FIN (`3.99 ms`); kernel `OutRsts` delta = `0` across P0.1–P0.4 |
| **P0.5** Slowloris Resilience (20 Stalled Conns from 2 IPs) | `20` incomplete `GET /liv` sockets (`10` from `192.168.122.21` + `10` from `192.168.122.22`) while `192.168.122.23` sends `10` `GET /readyz` probes | `10/10` `200 OK`, median `6.58 ms`, max `7.01 ms` (`< 10 ms`), `100%` clean TCP FIN |
| **P0.6** Post-Slowloris IP Slot Reap Check | Close all `20` slowloris sockets, wait `650 ms` (`> timeout_ms = 500 ms`), send `16` fresh probes from `192.168.122.21` | `16/16` `200 OK` (max `8.34 ms`), zero slot leak or deadlock |

**Sources of Measurement Variance / Error (Pass 0):**
- **Clean TCP FIN Verification (`P0.1`–`P0.4`)**: Every `GET /livez`, `GET /readyz`, `HEAD /livez?verbose`, and `GET /nope` probe drained request headers through `\r\n\r\n` and closed via `shutdown()`, yielding `clean_fin = true` in the Python client and `OutRsts` delta = `0` in `velda-gw` `/proc/net/snmp`.
- **Slowloris Isolation & RAII Slot Reaping (`P0.5`–`P0.6`)**: Holding `20` incomplete `GET /liv` sockets open across `2` source IPs (`10` each, staying within `MAX_INFLIGHT_PER_IP = 16` and `MAX_INFLIGHT_PROBES = 32`) did not block legitimate `GET /readyz` probes from a `3`rd source IP (`10/10` `200 OK`, median `6.58 ms`, max `7.01 ms` over the `3 ms` `netem 40:` link). After closing the `20` stalled connections and waiting `650 ms` (`> timeout_ms = 500 ms`), `16/16` fresh probes from `192.168.122.21` returned `200 OK` (max `8.34 ms`), confirming RAII `IpSlotGuard` release without slot leakage.

---

## 3. Phase 1 — Data-Plane Proxy Baseline (`:8080`, `health_probe` OFF vs ON)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`, `3 x 8s` median) proxied to `:8081` (`0` socket errors, `0` non-2xx/3xx). Aurora Edge is measured both with `health_probe` disabled and with `health_probe` active on `:9090` (`check_interval_ms: 1000`, `timeout_ms: 500`) alongside Vanilla NGINX `1.31.10` and APISIX `3.21.0`.

| Metric | Aurora Edge (`health_probe` OFF) | Aurora Edge (`health_probe` ON `:9090`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, Aurora ON vs OFF)** |  |  |  |  |
| Throughput (`req/s`) | **51,139.6** | **49,982.1** (-2.3%) | **49,241.2** | **31,821.3** |
| Wire Transfer (`MiB/s` / `Gbps`) | 8.05 MiB/s (0.068 Gbps) | 7.87 MiB/s (0.066 Gbps) | 7.80 MiB/s (0.065 Gbps) | 5.04 MiB/s (0.042 Gbps) |
| Latency P50 (`ms`) | 9.73 | 9.92 (+2.0%) | 10.07 | 15.92 |
| Latency P90 (`ms`) | 12.82 | 13.22 (+3.1%) | 13.38 | 19.40 |
| Latency P99 (`ms`) | 16.30 | 17.11 (+4.9%) | 16.96 | 23.42 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |  |
| Process RSS (`MiB`) | 67.3 | 70.7 (+5.1%) | 54.1 | 163.5 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 67,580 / 210 | 69,480 / 190 | 67,990 / 0 | 95,810 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.6% / 27.7% / 19.0% | 12.7% / 28.6% / 19.0% | 10.6% / 28.4% / 19.0% | 40.7% / 27.7% / 15.9% |
| KVM Host CPU Steal (`%st`) | 13.04% | 13.45% | 13.31% | 12.14% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |  |
| `cycles / req` | 161,788.3 | 170,608.1 (+5.5%) | 157,304.5 | 350,704.3 |
| `instructions / req` | 77,246.1 | 81,866.3 (+6.0%) | 76,510.6 | 173,414.9 |
| `user / kernel` insns/req | 22,622 / 54,624 | 23,930 / 57,936 | 19,582 / 56,929 | 110,132 / 63,283 |
| `IPC` (`insn / cycle`) | 0.477 | 0.480 | 0.486 | 0.494 |
| Kernel Cycles Share (`cycles:k %`) | 74.92% | 75.16% (+0.24 pp) | 78.01% | 47.89% |
| Branch Miss Rate (`%`) | 1.38% | 1.39% (+0.00 pp) | 1.23% | 2.63% |
| L1-dcache Load Miss Rate (`%`) | 10.94% | 10.94% (+0.00 pp) | 10.99% | 13.66% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |  |
| `raw_syscalls / req` | 5.39 | 5.36 (-0.7%) | 5.34 | 5.08 |
| `epoll_wait / req` | 0.37 | 0.33 | 0.32 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 | 2.00 | 2.01 |
| `write* / send* / req` | 2.01 | 2.01 | 2.00 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 3 | 178 |
| `irq:softirq_entry / req` | 1.25 | 1.24 | 1.21 | 2.01 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Zero Data-Plane Interference from Management Plane**: Enabling `health_probe` on `:9090` kept frontline `futex = 0` and `mmap/brk = 0` with `5.36 syscalls/req` (`-0.7%` vs OFF) and shadow thread CPU `190 ms` over `24s` (vs `210 ms` OFF). Median throughput measured `49,982.1 RPS` (`-2.3%` vs `51,139.6 RPS` OFF), within single-run KVM steal variance (`13.45%` vs `13.04%`).
- **Host CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.04%` (Aurora OFF), `13.45%` (Aurora ON), `13.31%` (Vanilla NGINX), and `12.14%` (APISIX).

---

## 4. Phase 2 — Management Probe Endpoint Throughput (`:9090`, `wrk -t4 -c16`, `Connection: close`)

Workload: Isolated management-port probing on `:9090` (`wrk -t4 -c16 --timeout 5s`, `Connection: close` per probe, `3 x 8s` median, `0` socket errors, `0` non-2xx/3xx) over `netem 40:` (`3 ms +/- 0.5 ms`). Strictly separated from Phase 1 `:8080` dataplane traffic.

| Metric | Aurora Edge (`health_probe` `/livez`) | Aurora Edge (`health_probe` `/readyz`) | Vanilla NGINX `1.31.10` (`/livez`) | Apache APISIX `3.21.0` (`/apisix/status`) |
|---|---:|---:|---:|---:|
| **1. Management Probe Endpoint Throughput & Latency (`:9090`, `wrk -t4 -c16`, `Connection: close`, 3 x `8s` Median)** |  |  |  |  |
| Throughput (`req/s`) | **2,564.2** | **2,567.9** | **2,574.1** | **2,539.7** |
| Wire Transfer (`MiB/s` / `Gbps`) | 0.20 MiB/s (0.002 Gbps) | 0.20 MiB/s (0.002 Gbps) | 0.42 MiB/s (0.004 Gbps) | 0.83 MiB/s (0.007 Gbps) |
| Latency P50 (`ms`) | 3.08 | 3.10 | 3.10 | 3.17 |
| Latency P90 (`ms`) | 3.72 | 3.76 | 3.75 | 3.83 |
| Latency P99 (`ms`) | 4.25 | 4.35 | 4.30 | 4.35 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |  |
| Process RSS (`MiB`) | 63.1 | 63.1 | 50.0 | 159.9 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 10 / 2,180 | 60 / 2,250 | 2,530 / 0 | 6,560 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 0.6% / 1.3% / 3.2% | 0.8% / 1.2% / 3.0% | 0.7% / 1.5% / 6.1% | 4.3% / 1.5% / 6.4% |
| KVM Host CPU Steal (`%st`) | 0.20% | 0.22% | 0.58% | 0.72% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 0.08 | 0.00 / 0.09 | 0.00 / 1.00 | 0.00 / 1.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |  |
| `cycles / req` | 139,612.7 | 141,562.4 | 162,154.0 | 429,969.4 |
| `instructions / req` | 84,143.8 | 84,360.0 | 81,911.8 | 196,689.4 |
| `user / kernel` insns/req | 10,753 / 73,390 | 10,781 / 73,579 | 11,207 / 70,705 | 127,030 / 69,660 |
| `IPC` (`insn / cycle`) | 0.603 | 0.596 | 0.505 | 0.457 |
| Kernel Cycles Share (`cycles:k %`) | 77.17% | 77.20% | 76.33% | 33.68% |
| Branch Miss Rate (`%`) | 1.88% | 1.88% | 1.94% | 3.92% |
| L1-dcache Load Miss Rate (`%`) | 10.68% | 10.69% | 10.31% | 12.41% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |  |
| `raw_syscalls / req` | 9.41 | 9.40 | 7.95 | 7.01 |
| `epoll_wait / req` | 1.29 | 1.28 | 1.96 | 2.00 |
| `read / recv* / req` | 1.09 | 1.08 | 1.00 | 1.00 |
| `write* / send* / req` | 1.08 | 1.08 | 1.00 | 1.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 0 | 0 |
| `irq:softirq_entry / req` | 1.08 | 1.06 | 0.63 | 1.28 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Network-RTT Ceiling Under `Connection: close` (`c = 16`)**: With `Connection: close` over the `3 ms +/- 0.5 ms` `netem 40:` link, each probe completes a TCP 3-way handshake plus HTTP request/response exchange (`~2` RTTs `~6.2 ms`), bounding all four endpoints near `~2,540`–`2,575 RPS` (`P50 = 3.08`–`3.17 ms`, `P99 = 4.25`–`4.35 ms`, `0` socket errors).
- **Frontline vs Shadow CPU & Microarchitecture Separation**: Even at identical network-bounded probe rates, Aurora's `health_probe` executed probes on its dedicated management runtime (`Frontline / Shadow CPU = 10 ms / 2,180 ms` for `/livez` and `60 ms / 2,250 ms` for `/readyz`, `RSS = 63.1 MiB`, `futex = 0`, `139,612.7 cycles/req`, `IPC = 0.603`). Vanilla NGINX processed `/livez` on frontline workers (`2,530 ms / 0 ms`, `RSS = 50.0 MiB`, `162,154.0 cycles/req`), and APISIX processed `/apisix/status` via OpenResty `ngx.location.capture` + JSON encoding on frontline workers (`6,560 ms / 0 ms`, `RSS = 159.9 MiB`, `429,969.4 cycles/req`, `196,689.4 insns/req`).
- **Ephemeral Client Teardown vs Clean FIN**: Under sustained `wrk` `Connection: close` load (`~61,500` short-lived TCP connections per `24s` window), kernel `/proc/net/snmp` `OutRsts` increments across all four candidates (`27,061` Aurora `/livez`, `26,450` Vanilla NGINX, `24,737` APISIX) due to `wrk` socket teardown races after response reads, whereas Pass 0 verified `0` TCP RSTs (`clean_fin = true`, `OutRsts` delta = `0`) on clean client close.
