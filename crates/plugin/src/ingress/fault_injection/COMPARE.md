# Fault Injection Comparison (`fault_injection` vs Apache APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `fault_injection` ingress plugin (commit `99cb4a8`, socket peer-IP CIDR scoping, pre-baked `LocalBody::Shared` `503` aborts, and ABI v12 non-blocking `eventfd` async ingress delays) against Apache APISIX `3.21.0` (`fault-injection` plugin) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`fault_injection`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `261,571.0 RPS`, `v2` `:8082` `260,957.1 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP baselines were measured cleanly in the same VM session. All `8` benchmark entries recorded `0` socket errors.

---

## 0. Native Fault Injection Capability Audit

| Metric | Aurora Edge (`fault_injection`) | Apache APISIX `3.21.0` (`fault-injection`) | Vanilla NGINX `1.31.10` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| Peer-IP Scoping & Anti-Spoofing | Merged IPv4/IPv6 binary-search ranges evaluated strictly against socket `req.state.client_ip` (ignores `X-Real-IP` / `X-Forwarded-For`) | `resty.expr.v1` `vars` expression evaluated against NGINX `$remote_addr` (exact/regex/in match; no native CIDR range merger inside `vars`) | N/S (no native percentage fault-injection plugin) | Manual `http-request silent-drop` / `http-request tarpit` ACLs only |
| Non-Blocking Delay Architecture | ABI v12 `IngressEval::Suspend` (`tokio::time::sleep` on shadow hub + `eventfd` wakeup into NGINX epoll loop; never blocks worker threads) | OpenResty `ngx.sleep(duration)` coroutine timer yield on NGINX worker event loop | N/S | Native non-blocking `timeout tarpit` |
| Abort Response & Header Hygiene | Pre-baked `LocalBody::Shared` JSON (`{"error":"fault_injected","status":503}`) + native `x-aurora-fault: abort` and `Cache-Control: no-store` | Configurable `http_status`, `body`, and `headers` map in Lua | N/S | Manual |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`fault_injection`) | Apache APISIX `3.21.0` (`fault-injection`) |
|---|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`radixtree_uri`, `fault-injection`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| Fault Policies (`/api/v1/items`) | P2: `scope.client_ips: [10.200.0.0/16]`; P3: `192.168.122.0/24` + `abort: {503, 100%}`; P4: `192.168.122.0/24` + `delay: {50ms, 100%}` | P2: `vars: [[["remote_addr", "==", "10.200.0.1"]]]`; P3: `abort: {503, 100%, headers}`; P4: `delay: {duration: 0.05, 100%}` |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `261,571.0 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, Anti-Spoofing & Wall-Clock Delay Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 echo upstream on `:8081`.

| Metric | Aurora Edge (`fault_injection`) | Apache APISIX `3.21.0` (`fault-injection`) |
|---|---:|---:|
| **1. Out-of-Scope Spoofing, 503 Abort & 50ms Async Delay Probes** | | |
| **P0.1** Out-of-Scope IP (`10.200.0.0/16`) + Spoofed `X-Real-IP: 10.200.0.1` | `200` (spoofed headers ignored; proxied to `:8081`) | `200` (`$remote_addr` unmatched; proxied to `:8081`) |
| **P0.2** In-Scope `100%` Abort (`503`) | `503`, `x-aurora-fault: abort`, `Cache-Control: no-store` | `503`, `x-aurora-fault: abort`, `Cache-Control: no-store` |
| **P0.3** In-Scope `100%` `50ms` Delay (5-Probe Wall-Clock Median) | `200`, median RTT `62.26 ms` (min `59.83 ms`, all `>= 50 ms`) | `200`, median RTT `61.43 ms` (min `60.52 ms`, all `>= 50 ms`) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Wall-Clock Delay Verification (`P0.3`)**: Five sequential single-connection probes confirmed real `>= 50 ms` suspension before upstream `:8081` forwarding on both gateways: Aurora median RTT `62.26 ms` (`min = 59.83 ms`, ABI v12 `IngressEval::Suspend` + `eventfd` wakeup) and APISIX median RTT `61.43 ms` (`min = 60.52 ms`, `ngx.sleep(0.05)`), including `tc netem` RTT (`~7.5 ms`).

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Fault Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (fault off) | Apache APISIX `3.21.0` (fault off) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **52,643.2** | **41,492.0** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.48 MiB/s (0.063 Gbps) | 6.53 MiB/s (0.055 Gbps) |
| Latency P50 (`ms`) | 9.49 | 12.09 |
| Latency P90 (`ms`) | 12.46 | 15.47 |
| Latency P99 (`ms`) | 15.89 | 19.41 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 67.2 | 234.2 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,390 / 210 | 94,510 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 27.9% / 19.1% | 33.0% / 32.2% / 15.7% |
| KVM Host CPU Steal (`%st`) | 13.47% | 13.43% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 130,479.5 | 231,559.2 |
| `instructions / req` | 70,194.5 | 122,951.1 |
| `user / kernel` insns/req | 19,140 / 52,916 | 62,963 / 55,951 |
| `IPC` (`insn / cycle`) | 0.538 | 0.531 |
| Kernel Cycles Share (`cycles:k %`) | 80.11% | 55.93% |
| Branch Miss Rate (`%`) | 1.37% | 1.42% |
| L1-dcache Load Miss Rate (`%`) | 10.76% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.19 | 4.91 |
| `epoll_wait / req` | 0.36 | 0.06 |
| `read / recv* / req` | 1.94 | 1.93 |
| `write* / send* / req` | 1.94 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 16 |
| `irq:softirq_entry / req` | 1.22 | 1.66 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.47%` on Aurora (`52,643.2 RPS`) and `13.43%` on APISIX (`41,492.0 RPS`).

---

## 4. Phase 2 — Out-of-Scope Pass-Through (`scope.client_ips: [10.200.0.0/16]`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) from `192.168.122.20` (outside fault scope), proxied to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (Out-of-Scope) | Apache APISIX `3.21.0` (Out-of-Scope) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **50,194.6** (-4.7%) | **35,724.0** (-13.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.13 MiB/s (0.060 Gbps) | 5.62 MiB/s (0.047 Gbps) |
| Latency P50 (`ms`) | 9.92 (+4.5%) | 14.06 (+16.3%) |
| Latency P90 (`ms`) | 13.08 (+5.0%) | 18.05 (+16.7%) |
| Latency P99 (`ms`) | 16.58 (+4.3%) | 23.29 (+20.0%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 69.8 (+4.0%) | 235.8 (+0.7%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 71,470 / 250 | 95,260 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.4% / 29.3% / 19.2% | 35.4% / 30.3% / 16.3% |
| KVM Host CPU Steal (`%st`) | 13.36% | 13.06% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 125,216.2 (-4.0%) | 252,491.8 (+9.0%) |
| `instructions / req` | 67,091.8 (-4.4%) | 132,523.9 (+7.8%) |
| `user / kernel` insns/req | 18,641 / 50,004 | 70,249 / 56,896 |
| `IPC` (`insn / cycle`) | 0.536 | 0.525 |
| Kernel Cycles Share (`cycles:k %`) | 78.79% (-1.32 pp) | 53.25% (-2.69 pp) |
| Branch Miss Rate (`%`) | 1.39% (+0.02 pp) | 1.34% (-0.08 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.83% (+0.08 pp) | 14.77% (+1.02 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.10 (-1.8%) | 4.90 (-0.2%) |
| `epoll_wait / req` | 0.27 | 0.04 |
| `read / recv* / req` | 1.92 | 1.93 |
| `write* / send* / req` | 1.93 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 94 |
| `irq:softirq_entry / req` | 1.22 | 1.77 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Out-of-Scope Evaluation Cost vs P1**: Aurora evaluated its merged IPv4 peer-IP range table in Rust and sustained `50,194.6 RPS` (`-4.7%` vs P1, `P99 = 16.58 ms`, `67,091.8 insns/req`, `futex = 0`). APISIX instantiated and evaluated `resty.expr.v1` on `$remote_addr` per request in Lua, sustaining `35,724.0 RPS` (`-13.9%` vs P1, `P99 = 23.29 ms`, `132,523.9 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.36%` (Aurora) and `13.06%` (APISIX).

---

## 5. Phase 3 — `100%` Abort `503` Flood (Ingress Short-Circuit)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) with in-scope `100%` `503` abort, terminating `100%` of requests at ingress with `0` upstream `:8081` calls and `0` socket errors.

| Metric | Aurora Edge (Abort -> `503`) | Apache APISIX `3.21.0` (Abort -> `503`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **77,134.4** (+46.5%) | **67,992.6** (+63.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 23.39 MiB/s (0.196 Gbps) | 19.39 MiB/s (0.163 Gbps) |
| Latency P50 (`ms`) | 6.52 (-31.3%) | 7.42 (-38.6%) |
| Latency P90 (`ms`) | 8.68 (-30.3%) | 9.71 (-37.2%) |
| Latency P99 (`ms`) | 10.98 (-30.9%) | 12.01 (-38.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,861,193 | 1,637,504 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 67.2 (+0.0%) | 229.0 (-2.2%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 53,740 / 180 | 90,710 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 9.9% / 21.5% / 18.5% | 36.6% / 27.1% / 15.9% |
| KVM Host CPU Steal (`%st`) | 11.80% | 12.07% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 54,810.4 (-58.0%) | 122,357.0 (-47.2%) |
| `instructions / req` | 35,782.6 (-49.0%) | 80,121.2 (-34.8%) |
| `user / kernel` insns/req | 11,142 / 25,502 | 48,657 / 27,367 |
| `IPC` (`insn / cycle`) | 0.653 | 0.655 |
| Kernel Cycles Share (`cycles:k %`) | 78.93% (-1.18 pp) | 47.14% (-8.79 pp) |
| Branch Miss Rate (`%`) | 1.40% (+0.03 pp) | 1.23% (-0.20 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.58% (-0.17 pp) | 14.78% (+1.03 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 2.29 (-55.8%) | 1.93 (-60.7%) |
| `epoll_wait / req` | 0.36 | 0.08 |
| `read / recv* / req` | 0.97 | 0.92 |
| `write* / send* / req` | 0.97 | 0.92 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 8 |
| `irq:softirq_entry / req` | 0.61 | 0.84 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Abort Short-Circuit Throughput**: Aurora emitted its pre-baked `LocalBody::Shared` `503` + `x-aurora-fault: abort` + `Cache-Control: no-store` at `77,134.4 RPS` (`+46.5%` vs P1, `P99 = 10.98 ms`, `35,782.6 insns/req`, `futex = 0`). APISIX emitted `503` at `67,992.6 RPS` (`+63.9%` vs P1, `P99 = 12.01 ms`, `80,121.2 insns/req`).
- **Non-2xx Counter Accounting & Guest Steal**: Both gateways returned `100.00%` `503` responses (`1,861,193/1,861,193` Aurora, `1,637,504/1,637,504` APISIX) with `0` socket errors. Pass 1 guest `%st` measured `11.80%` (Aurora) and `12.07%` (APISIX).

---

## 6. Phase 4 — Non-Blocking `50ms` Async Delay (`wrk -t4 -c512`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) with in-scope `100%` `50ms` delay followed by upstream `:8081` proxying (`0` socket errors, `0` non-2xx/3xx). Under `512` concurrent connections and `50 ms + ~7.5 ms tc netem` RTT, Little's Law bounds throughput near `512 / 0.058 s`.

| Metric | Aurora Edge (`50ms` ABI v12 Async Delay) | Apache APISIX `3.21.0` (`50ms` `ngx.sleep` Delay) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **8,644.7** (-83.6%) | **8,797.6** (-78.8%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 1.23 MiB/s (0.010 Gbps) | 1.38 MiB/s (0.012 Gbps) |
| Latency P50 (`ms`) | 58.65 (+518.0%) | 57.59 (+376.3%) |
| Latency P90 (`ms`) | 60.78 (+387.8%) | 59.71 (+286.0%) |
| Latency P99 (`ms`) | 63.04 (+296.7%) | 62.52 (+222.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 72.1 (+7.3%) | 238.5 (+1.9%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 11,410 / 1,710 | 19,060 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 4.0% / 5.0% / 9.0% | 7.9% / 4.5% / 10.1% |
| KVM Host CPU Steal (`%st`) | 1.50% | 1.90% |
| VFS `/proc/io` `syscr / syscw` per req | 0.60 / 4.01 | 0.00 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 205,103.7 (+57.2%) | 269,039.0 (+16.2%) |
| `instructions / req` | 105,141.9 (+49.8%) | 143,094.1 (+16.4%) |
| `user / kernel` insns/req | 27,860 / 82,467 | 71,329 / 70,002 |
| `IPC` (`insn / cycle`) | 0.513 | 0.532 |
| Kernel Cycles Share (`cycles:k %`) | 84.22% (+4.11 pp) | 61.79% (+5.86 pp) |
| Branch Miss Rate (`%`) | 2.30% (+0.92 pp) | 2.05% (+0.63 pp) |
| L1-dcache Load Miss Rate (`%`) | 12.20% (+1.44 pp) | 15.69% (+1.95 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 10.11 (+94.7%) | 6.49 (+32.2%) |
| `epoll_wait / req` | 2.74 | 1.56 |
| `read / recv* / req` | 2.49 | 1.94 |
| `write* / send* / req` | 3.86 | 1.93 |
| `futex` syscalls (`6s`) | 12 | 0 |
| `mmap/munmap/brk` (`6s`) | 14 | 8 |
| `irq:softirq_entry / req` | 1.74 | 2.17 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Non-Blocking Concurrency Verification**: Both gateways sustained Little's Law concurrency with `0` socket errors and `0` non-2xx/3xx: Aurora sustained `8,644.7 RPS` (`P50 = 58.65 ms`, `P99 = 63.04 ms`, frontline/shadow CPU `11,410 / 1,710 ms` over `3 x 8s`, guest user+sys `9.0%`, `futex = 12`). APISIX sustained `8,797.6 RPS` (`P50 = 57.59 ms`, `P99 = 62.52 ms`, frontline CPU `19,060 ms`, guest user+sys `12.5%`).
- **Eventfd & Timer Wakeup Accounting**: Aurora dispatches `IngressEval::Suspend` timers onto its shadow Tokio runtime and resumes NGINX workers via `eventfd` (`shadow_cpu_ms = 1,710 ms`), whereas APISIX schedules timers directly inside NGINX worker `ngx.sleep` coroutines. Pass 1 guest `%st` measured `1.50%` (Aurora) and `1.90%` (APISIX).
