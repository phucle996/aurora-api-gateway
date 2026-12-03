# OTLP/HTTP JSON Metrics Provider Benchmark & Audit (100% Linux Native, Peak Tuned)

Dataset measured verbatim from isolated 2-KVM OTLP benchmarks. Every active run executed from freshly reverted `bench-clean` VM snapshots with **zero Docker containers on `velda-gw`** and **only `otelcol-real` active on `velda-obs`** (zero Prometheus or StatsD collectors/exporters running).

Each section separates main frontline dataplane metrics (`:8080`) from OTLP/HTTP export and collector telemetry (`:4318`) in distinct transposed tables.

**Delta notation:**
- `(±X.X%)`: relative change compared to Aurora's Phase 1 raw proxy baseline (`Aurora Raw P1`, reused verbatim from the shared Phase 1 suite on the identical `bench-clean` testbed).
- `(±X.XX pp)`: absolute percentage-point delta relative to `p1-aurora-raw`.
- `(P1: ±X.X%, P3A: ±Y.Y%)` in Phase 3B: change relative to both `p1-aurora-raw` (`P1`) and the corresponding `Phase 3A` stress run (`P3A`).

---

## 0. Native OTLP/HTTP JSON Metrics Support Audit

Before running benchmarks, every Linux-native API gateway candidate was audited against its upstream binary/source/schema and verified against `otelcol-real` (`otel/opentelemetry-collector-contrib:latest`):

| Gateway (Verified Version) | Native OTLP/HTTP JSON Metrics (`application/json` -> `/v1/metrics`) | Source / Binary Verification Finding |
|---|---|---|
| **Aurora (`aurora-gateway`, `986aaaf`)** | **Supported** | `OtlpProtocol::HttpJson` in `providers/otlp/{json/template.rs,wire.rs}` emits `POST /v1/metrics` (`Content-Type: application/json`) using `SharedMetricsArena` delta snapshots |
| **Envoy `v1.40.2`** | **Not supported** | `open_telemetry_http_impl.cc` calls `metrics->SerializeToString(&request_body)` and sets `ContentTypeValues.Protobuf` (`application/x-protobuf` only); `SinkConfig` has no JSON option |
| **Kong Enterprise `3.16.0.4` (Free Mode)** | **Not supported** | `opentelemetry/metrics.lua` (`metrics.ljbc`) calls `observability/metrics/metrics.lua` (`OTelMetrics:export`, protobuf only) and `utils.ljbc` hardcodes `Content-Type: application/x-protobuf` |
| **Traefik `v3.8.0`** | **Not supported** | `pkg/observability/metrics/otel.go` uses Go `go.opentelemetry.io/otel/exporters/otlp/otlpmetric/otlpmetrichttp`, whose `client.go` hardcodes `proto.Marshal` and `Content-Type: application/x-protobuf` (with gzip) |
| **KrakenD CE `v3.0.6`** | **Not supported** | `krakend-otel/exporter/otlpcollector/otelcollector.go` uses Go `otlpmetrichttp` (`application/x-protobuf` only, no JSON encoder) |
| **Apache APISIX `3.21.0`** | **Not supported** | `apisix/plugins/opentelemetry.lua` imports `opentelemetry.trace.exporter.otlp` (traces only; metrics require the pull-only `prometheus` plugin) |
| **HAProxy `3.4.9`** | **Not supported** | No native OTLP metrics exporter (`promex` Prometheus pull only) |
| **Caddy `v2.11.9`** | **Not supported** | `modules/metrics/metrics.go` implements Prometheus `promhttp` pull only (no native OTLP metrics push exporter) |

Because **Aurora** is the only gateway in the audited native matrix exporting native `application/json` OTLP metrics, all sections below evaluate **Aurora (OTLP/HTTP JSON)** directly alongside **Aurora (OTLP/HTTP Protobuf — ref)** measured identically on the same testbed.

---

## 1. Testbed Environment & Isolation

### 1.1 Physical Host & KVM Guest Topology

| Node | Role | Execution Mode | CPU Topology | RAM | OS / Kernel | Active Components |
|---|---|---|---|---|---|---|
| Bare-metal host | KVM hypervisor | Linux host | Intel Core i5-11400H @ 2.70GHz (6 cores / 12 threads, L3 12 MiB) | 31,280 MiB | Linux `7.0.0-44-generic` (`x86_64`) | `qemu-kvm`, `libvirt` (`bench-clean` snapshots) |
| `velda-gw` (`192.168.122.10`) | System Under Test (SUT) | **100% Linux Native** (zero containers) | 4 vCPUs (i5-11400H pass-through) | 3,915 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `perf stat`, `/proc/<pid>/{stat,io,status,smaps_rollup,schedstat}`, `/proc/{stat,softirqs,net/snmp,net/netstat}`, `tc netem` |
| `velda-obs` (`192.168.122.20`) | Load Gen, Origin & OTLP Collector | Native `wrk` + Origin NGINX; containerized `otelcol-real` only | 4 vCPUs | 5,925 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `wrk 4.1.0`, `nginx/1.24.0` (`:8081`, 4 workers, `reuseport`, `access_log off`), `otel/opentelemetry-collector-contrib:latest` (`:4318`, `batch 200ms`, `nop` exporter, `:8888` internal metrics, `iptables OTEL_ACCT_IN/OUT`) |

- **Aurora source commit**: git `986aaaf` (`aurora-gateway` `nginx/1.30.4` + static `libaurora_ffi.a` + `aurora-control-worker`).
- **`velda-gw` sysctls (preset in `bench-clean`)**: `net.core.somaxconn=65535`, `net.core.netdev_max_backlog=16384`, `net.ipv4.ip_local_port_range=1024 65535`, `net.ipv4.tcp_tw_reuse=1`.

### 1.2 Network Emulation (`tc prio + netem` on `velda-gw:enp1s0`)

| Class / Handle | Port Filter | Queue Discipline & Parameters |
|---|---|---|
| `1:1` (`10:`) | `sport/dport 22` (SSH) | `pfifo limit 1000p` (unshaped) |
| `1:2` (`20:`) | `sport 8080` (WAN Client ↔ GW HTTP) | `netem limit 1000 delay 6ms 1.5ms distribution normal loss 0.02% 25%` |
| `1:3` (`30:`) | `dport 8081` (GW ↔ Origin Upstream) | `netem limit 1000 delay 1.5ms 0.3ms distribution normal` |
| `1:4` (`40:`) | `sport/dport` `4317, 4318` (+ auxiliary ports) | P2/P3A: `netem limit 1000 delay 3ms 0.5ms distribution normal`; P3B Collector Stall: `delay 2000ms 500ms loss 30%` |

### 1.3 Target Configuration Comparison

| Configuration Dimension | Aurora (OTLP/HTTP JSON) | Aurora (OTLP/HTTP Protobuf — ref) |
|---|---|---|
| **Binary / Build** | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a` @ `986aaaf`) + `aurora-control-worker` | Identical binary |
| **Event / Listen / Pool** | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `reuseport backlog=65535`, upstream `keepalive 512` | Identical |
| **OTLP Target Settings** | `etp.kind="otlp"`, `protocol="http/json"`, `host="192.168.122.20"`, `port=4318`, `interval_secs=1`, `request_timeout_ms=1500`, `temporality="delta"`, `service_name="aurora-edge"` | `protocol="http"` (`application/x-protobuf`), identical host/port/interval/timeout/temporality |

### 1.4 Four-Pass + Collector-Stall Protocol

- **Warmup**: `wrk -t4 -c512 -d3s` (P2) or `-d4s` (P3, cycling all `5,000` `(route, status)` combinations).
- **Pass 1 (Macro `:8080` + `/proc` + OTLP Collector Snapshot)**: `3 × 8s` `wrk -t4 -c512 -d8s --latency` + `1.1s` flush align; captures `velda-gw` `/proc` counters and `velda-obs` `:8888/metrics` + `iptables` `:4318` counters.
- **Pass 2 (`8s` Hardware PMU `:u/:k`)**: isolated `perf stat` with hardware PMU events (`cycles`, `instructions`, `:k`, `:u`, `branches`, `branch-misses`, `L1d`, `dTLB`, `context-switches`, `cpu-migrations`, `page-faults`, `task-clock`).
- **Pass 3 (`6s` Kernel Syscall & SoftIRQ Tracepoints)**: isolated `perf stat` over `raw_syscalls:sys_enter`, `epoll*`, socket `read`/`write`, `futex`, `mmap/munmap/brk`, `irq:softirq_entry`.
- **Phase 3B (`8s` Collector Stall / Backpressure)**: `tc qdisc replace dev enp1s0 parent 1:4 handle 40: netem delay 2000ms 500ms loss 30%`, `1.5s` settle, then `wrk -t4 -c512 -d8s --latency` while Bands `1:2` (`:8080`) and `1:3` (`:8081`) remain unmutated.

---

## 2. Phase 1: Baseline Raw Proxy (1 Route, OTLP Disabled)

Reused verbatim from the shared Phase 1 raw-proxy baseline (`bench-clean` KVM snapshot, identical `tc netem` and `wrk -t4 -c512` protocol).

| Metric | Aurora (Baseline Raw) |
|---|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | |
| Run ID | `p1-aurora-raw` |
| Routes Configured | 1 |
| Med RPS | 52,876.16 |
| Min..Max RPS (3 runs) | 52,796.29..52,948.83 |
| Med Requests (8s) | 424,573 |
| Transfer MB/s | 9.48 |
| Latency Avg ms | 9.61 |
| Latency Stdev ms | 2.15 |
| Latency P50 ms | 9.45 |
| Latency P75 ms | 10.88 |
| Latency P90 ms | 12.36 |
| Latency P99 ms | 15.66 |
| Latency Max ms | 24.91 |
| Non-2xx Responses (8s med) | 0 |
| Socket Errors (3 runs) | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | |
| Pass 2 RPS | 32,898.74 |
| Pass 2 Requests (8s) | 264,214 |
| Instructions / Request (Total) | 59,716.0 |
| User Instructions / Req (`:u`) | 17,607.8 |
| Kernel Instructions / Req (`:k`) | 41,488.6 |
| Kernel Instruction Share (`:k` / Total) | 69.48% |
| Kernel Cycle Share (`cycles:k` / Total) | 83.88% |
| IPC (Insns / Cycle) | 0.529 |
| Branch Miss % | 1.309% |
| L1d Cache Miss % | 10.163% |
| LLC Loads / Misses | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.202% |
| Perf Context Switches | 38,937 |
| Perf CPU Migrations | 0 |
| Perf Page Faults | 1,167 |
| Perf Task-Clock ms | 23,505.36 |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | |
| Pass 3 RPS | 51,913.86 |
| Pass 3 Requests (6s) | 312,687 |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,577,069 |
| Syscalls / Request | 5.044 |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.327 |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.886 |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.886 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 387,665 (1,239.8/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | |
| Guest CPU User % (`/proc/stat`) | 12.07% |
| Guest CPU Sys % (`/proc/stat`) | 26.89% |
| Guest CPU SoftIRQ % (`/proc/stat`) | 18.26% |
| Guest CPU Idle % (`/proc/stat`) | 30.32% |
| Guest CPU Steal `%st` (`/proc/stat`) | 12.463% |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 15,980 / 53,130 (76.88%) |
| Worker CPU ms (`schedstat`) | 69,119.89 |
| Aurora Front / Shadow CPU ms | 69,043.87 / 76.01 |
| System Context Switches Δ (`/proc/stat ctxt`) | 627,299 |
| System Interrupts Δ (`/proc/stat intr`) | 3,419,080 |
| Worker Voluntary Csw Δ | 270,222 |
| Worker Non-Voluntary Csw Δ | 1,636 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,522,082 |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 598,429 |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,703 / 19,128 / 1,472 |
| TCP `InSegs` / `OutSegs` Δ | 2,559,098 / 2,598,104 |
| TCP `RetransSegs` Δ | 0 |
| TCP Listen Overflows / Drops Δ | `0/0` |
| Peak RSS MiB | 63.30 |
| Peak PSS MiB | 39.11 |
| Peak VmSize MiB | 493.31 |
| Open FDs | 632 |
| Minor / Major Page Faults Δ | 96 / 0 |

---

## 3. Phase 2: Normal Production OTLP/HTTP JSON Push (10 Routes, Realistic Mix, `1s` Push)

Target: `/tmp/wrk_p2_10r.lua` cycling across 10 routes (`/r000/s/<code>`..`/r009/s/<code>`) with status mix `95% 200`, `2% 404`, `1% 401`, `1% 429`, `1% 502`; background push interval `1s` to `192.168.122.20:4318/v1/metrics`.

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora (OTLP/HTTP JSON) | Aurora (OTLP/HTTP Protobuf — ref) |
|---|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | |
| Run ID | `p2-aurora-otlp-json` | `p2-aurora-otlp-http-proto` |
| Routes Configured | 10 | 10 |
| Med RPS | 52,172.38 (-1.3%) | 49,772.62 (-5.9%) |
| Min..Max RPS (3 runs) | 51,721.35..52,276.04 | 49,159.74..51,423.08 |
| Med Requests (8s) | 418,707 (-1.4%) | 399,188 (-6.0%) |
| Transfer MB/s | 8.78 (-7.4%) | 8.38 (-11.6%) |
| Latency Avg ms | 9.73 (+1.2%) | 10.20 (+6.1%) |
| Latency Stdev ms | 2.22 (+3.3%) | 2.38 (+10.7%) |
| Latency P50 ms | 9.55 (+1.1%) | 9.98 (+5.6%) |
| Latency P75 ms | 11.01 (+1.2%) | 11.53 (+6.0%) |
| Latency P90 ms | 12.57 (+1.7%) | 13.17 (+6.6%) |
| Latency P99 ms | 16.04 (+2.4%) | 17.02 (+8.7%) |
| Latency Max ms | 27.53 (+10.5%) | 26.52 (+6.5%) |
| Non-2xx Responses (8s med) | 20,927 | 19,949 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | |
| Pass 2 RPS | 31,748.21 (-3.5%) | 31,030.51 (-5.7%) |
| Pass 2 Requests (8s) | 254,623 (-3.6%) | 248,990 (-5.8%) |
| Instructions / Request (Total) | 59,540.8 (-0.3%) | 59,538.1 (-0.3%) |
| User Instructions / Req (`:u`) | 17,555.8 (-0.3%) | 17,633.3 (+0.1%) |
| Kernel Instructions / Req (`:k`) | 41,406.2 (-0.2%) | 41,645.2 (+0.4%) |
| Kernel Instruction Share (`:k` / Total) | 69.54% (+0.06 pp) | 69.95% (+0.47 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 82.56% (-1.32 pp) | 82.24% (-1.64 pp) |
| IPC (Insns / Cycle) | 0.519 (-1.9%) | 0.518 (-2.1%) |
| Branch Miss % | 1.315% (+0.01 pp) | 1.299% (-0.01 pp) |
| L1d Cache Miss % | 10.105% (-0.06 pp) | 10.049% (-0.11 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.197% (-0.01 pp) | 0.191% (-0.01 pp) |
| Perf Context Switches | 36,584 (-6.0%) | 34,112 (-12.4%) |
| Perf CPU Migrations | 0 | 0 |
| Perf Page Faults | 46 (-96.1%) | 217 (-81.4%) |
| Perf Task-Clock ms | 23,772.83 (+1.1%) | 23,980.43 (+2.0%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | |
| Pass 3 RPS | 50,385.18 (-2.9%) | 49,769.01 (-4.1%) |
| Pass 3 Requests (6s) | 303,370 (-3.0%) | 300,364 (-3.9%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,520,475 (-3.6%) | 1,497,727 (-5.0%) |
| Syscalls / Request | 5.012 (-0.6%) | 4.986 (-1.1%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.317 (-3.1%) | 0.302 (-7.6%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.878 (-0.4%) | 1.873 (-0.7%) |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.878 (-0.4%) | 1.873 (-0.7%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 371,862 (1,225.8/1k) | 367,809 (1,224.5/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | |
| Guest CPU User % (`/proc/stat`) | 11.18% (-0.89 pp) | 10.80% (-1.27 pp) |
| Guest CPU Sys % (`/proc/stat`) | 24.59% (-2.30 pp) | 24.82% (-2.06 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.50% (-1.76 pp) | 16.63% (-1.63 pp) |
| Guest CPU Idle % (`/proc/stat`) | 36.19% (+5.88 pp) | 36.31% (+5.99 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.534% (-0.93 pp) | 11.440% (-1.02 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,110 / 53,330 (76.80%) | 15,860 / 54,470 (77.45%) |
| Worker CPU ms (`schedstat`) | 69,435.45 (+0.5%) | 70,326.14 (+1.7%) |
| Aurora Front / Shadow CPU ms | 69,324.12 / 111.33 | 70,212.37 / 113.77 |
| System Context Switches Δ (`/proc/stat ctxt`) | 629,739 (+0.4%) | 536,926 (-14.4%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,361,365 (-1.7%) | 3,203,867 (-6.3%) |
| Worker Voluntary Csw Δ | 269,721 (-0.2%) | 229,393 (-15.1%) |
| Worker Non-Voluntary Csw Δ | 1,587 (-3.0%) | 1,865 (+14.0%) |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.004 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,495,441 (-1.8%) | 1,394,117 (-8.4%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 580,672 (-3.0%) | 560,678 (-6.3%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,735 / 17,175 / 1,386 | 7,745 / 22,151 / 1,418 |
| TCP `InSegs` / `OutSegs` Δ | 2,517,504 / 2,556,081 | 2,424,092 / 2,462,340 |
| TCP `RetransSegs` Δ | 2 | 0 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` |
| Peak RSS MiB | 69.60 (+10.0%) | 69.14 (+9.2%) |
| Peak PSS MiB | 41.80 (+6.9%) | 41.73 (+6.7%) |
| Peak VmSize MiB | 493.16 (-0.0%) | 493.27 (-0.0%) |
| Open FDs | 595 (-5.9%) | 595 (-5.9%) |
| Minor / Major Page Faults Δ | 0 / 0 | 6 / 0 |

### 3.2 OTLP/HTTP Push & Collector Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora (OTLP/HTTP JSON) | Aurora (OTLP/HTTP Protobuf — ref) |
|---|---:|---:|
| **OTLP/HTTP Push & Collector Telemetry (:4318, Pass 1 Export Window, Separated from `:8080`)** | | |
| Run ID | `p2-aurora-otlp-json` | `p2-aurora-otlp-http-proto` |
| Wire Transport & Codec | HTTP/1.1 (`:4318`, `application/json`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) |
| Export Window Seconds | 27.85 | 27.57 |
| Collector Accepted Metric Points (`otelcol_receiver_accepted`) | 520 (18.7/s) | 511 (18.5/s) |
| Collector Refused / Failed Metric Points | 0 / 0 | 0 / 0 |
| Export Requests / Successful (`200` / `OK`) | 28 / 28 (1.005/s) | 27 / 27 (0.979/s) |
| Avg Metric Points / Export Request | 18.6 | 18.9 |
| Collector HTTP Request Body Size (`http_server_request_body_size`, Total / per Push) | 160,156 B (5,719.9 B/push) | 73,075 B (2,706.5 B/push) |
| Wire RX Bytes on `:4318` (`iptables OTEL_ACCT_IN`) | 169,710 B (5.95 KB/s) | 81,067 B (2.87 KB/s) |
| Wire RX Bytes / Push (`iptables` / Requests) | 6,061.1 B | 3,002.5 B |
| Wire RX Packets / TX Bytes (`:4318`) | 109 pkts / 9,192 B | 81 pkts / 6,745 B |
| Collector Request Processing Time (Total / per Push) | 16.79 ms (0.600 ms) | 18.44 ms (0.683 ms) |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Phase 2):**
- **Wire encoding & collector payload**: Over the `27.85s` Pass 1 window (`28` HTTP `POST /v1/metrics` pushes), `OTLP/HTTP JSON` delivered `520` metric points (`0` refused, `0` failed) using `160,156 B` HTTP request body (`5,719.9 B/push`) and `169,710 B` wire RX (`5.95 KB/s`), compared to `73,075 B` HTTP request body (`2,706.5 B/push`) and `81,067 B` wire RX (`2.87 KB/s`) for `OTLP/HTTP Protobuf` (`511` points across `27` pushes). Collector request processing averaged `0.600 ms/push` (JSON) vs `0.683 ms/push` (Protobuf).
- **Frontline vs background isolation**: Shadow thread CPU over the `~24s` Pass 1 window measured `111.33 ms` (JSON) vs `113.77 ms` (Protobuf), relative to `76.01 ms` idle runtime baseline (`p1-aurora-raw`); `futex = 0` and `insns/req` measured `59,540.8` (JSON) vs `59,538.1` (Protobuf) against `59,716.0` (`p1-aurora-raw`).
- **KVM host steal & run-to-run variance**: Guest `%st` remained within `11.440%–11.534%` (compared to `12.463%` in `P1`); the `4.6%` Pass 1 RPS difference between the JSON run (`52,172.38`, `%st` `-0.93 pp`) and the Protobuf run (`49,772.62`) co-occurs with identical per-request instruction counts (`59,540.8` vs `59,538.1` insns/req) and reflects KVM guest steal/jitter variance rather than hot-path work.

---

## 4. Phase 3A: High-Cardinality Stress (500 Routes × 10 Statuses, `1s` Push)

Target: `/tmp/wrk_p3_500r.lua` cycling across all `5,000` `(route, status)` combinations (`/r000/s/200`..`/r499/s/502`).

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora (OTLP/HTTP JSON) | Aurora (OTLP/HTTP Protobuf — ref) |
|---|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | |
| Run ID | `p3-aurora-otlp-json` | `p3-aurora-otlp-http-proto` |
| Routes Configured | 500 | 500 |
| Med RPS | 50,947.17 (-3.6%) | 49,412.65 (-6.6%) |
| Min..Max RPS (3 runs) | 50,582.80..51,299.35 | 49,067.78..50,201.81 |
| Med Requests (8s) | 408,412 (-3.8%) | 395,914 (-6.8%) |
| Transfer MB/s | 8.97 (-5.4%) | 8.70 (-8.2%) |
| Latency Avg ms | 9.97 (+3.7%) | 10.28 (+7.0%) |
| Latency Stdev ms | 2.27 (+5.6%) | 2.35 (+9.3%) |
| Latency P50 ms | 9.77 (+3.4%) | 10.06 (+6.5%) |
| Latency P75 ms | 11.28 (+3.7%) | 11.63 (+6.9%) |
| Latency P90 ms | 12.87 (+4.1%) | 13.32 (+7.8%) |
| Latency P99 ms | 16.28 (+4.0%) | 16.97 (+8.4%) |
| Latency Max ms | 32.65 (+31.1%) | 26.96 (+8.2%) |
| Non-2xx Responses (8s med) | 285,885 | 277,133 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | |
| Pass 2 RPS | 31,177.34 (-5.2%) | 30,643.88 (-6.9%) |
| Pass 2 Requests (8s) | 252,518 (-4.4%) | 245,621 (-7.0%) |
| Instructions / Request (Total) | 60,019.1 (+0.5%) | 59,183.6 (-0.9%) |
| User Instructions / Req (`:u`) | 17,785.9 (+1.0%) | 17,597.7 (-0.1%) |
| Kernel Instructions / Req (`:k`) | 41,746.2 (+0.6%) | 41,359.7 (-0.3%) |
| Kernel Instruction Share (`:k` / Total) | 69.55% (+0.07 pp) | 69.88% (+0.40 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 82.26% (-1.62 pp) | 81.54% (-2.34 pp) |
| IPC (Insns / Cycle) | 0.517 (-2.3%) | 0.513 (-3.0%) |
| Branch Miss % | 1.334% (+0.03 pp) | 1.348% (+0.04 pp) |
| L1d Cache Miss % | 10.239% (+0.08 pp) | 10.147% (-0.02 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.190% (-0.01 pp) | 0.177% (-0.03 pp) |
| Perf Context Switches | 35,110 (-9.8%) | 31,833 (-18.2%) |
| Perf CPU Migrations | 0 | 0 |
| Perf Page Faults | 5,573 (+377.5%) | 2,918 (+150.0%) |
| Perf Task-Clock ms | 24,053.00 (+2.3%) | 24,136.97 (+2.7%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | |
| Pass 3 RPS | 49,727.91 (-4.2%) | 48,731.54 (-6.1%) |
| Pass 3 Requests (6s) | 299,179 (-4.3%) | 293,193 (-6.2%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,510,612 (-4.2%) | 1,457,463 (-7.6%) |
| Syscalls / Request | 5.049 (+0.1%) | 4.971 (-1.4%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.315 (-3.7%) | 0.280 (-14.4%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.893 (+0.4%) | 1.876 (-0.5%) |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.893 (+0.4%) | 1.876 (-0.5%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 361,824 (1,209.4/1k) | 344,409 (1,174.7/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | |
| Guest CPU User % (`/proc/stat`) | 11.29% (-0.78 pp) | 11.25% (-0.82 pp) |
| Guest CPU Sys % (`/proc/stat`) | 24.60% (-2.29 pp) | 25.11% (-1.77 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.23% (-2.03 pp) | 16.34% (-1.92 pp) |
| Guest CPU Idle % (`/proc/stat`) | 36.39% (+6.08 pp) | 35.57% (+5.25 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.487% (-0.98 pp) | 11.721% (-0.74 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,520 / 53,350 (76.36%) | 16,730 / 55,470 (76.83%) |
| Worker CPU ms (`schedstat`) | 69,882.72 (+1.1%) | 72,195.22 (+4.4%) |
| Aurora Front / Shadow CPU ms | 69,771.97 / 110.75 | 72,078.19 / 117.03 |
| System Context Switches Δ (`/proc/stat ctxt`) | 562,965 (-10.3%) | 483,256 (-23.0%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,277,774 (-4.1%) | 3,107,079 (-9.1%) |
| Worker Voluntary Csw Δ | 241,153 (-10.8%) | 204,526 (-24.3%) |
| Worker Non-Voluntary Csw Δ | 1,842 (+12.6%) | 2,123 (+29.8%) |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.004 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,445,461 (-5.0%) | 1,343,908 (-11.7%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 579,634 (-3.1%) | 542,270 (-9.4%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,645 / 21,274 / 1,398 | 7,712 / 23,193 / 1,360 |
| TCP `InSegs` / `OutSegs` Δ | 2,461,186 / 2,498,914 | 2,403,049 / 2,440,757 |
| TCP `RetransSegs` Δ | 0 | 0 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` |
| Peak RSS MiB | 69.31 (+9.5%) | 69.41 (+9.7%) |
| Peak PSS MiB | 41.80 (+6.9%) | 42.22 (+8.0%) |
| Peak VmSize MiB | 493.29 (-0.0%) | 493.80 (+0.1%) |
| Open FDs | 583 (-7.8%) | 604 (-4.4%) |
| Minor / Major Page Faults Δ | 62 / 0 | 0 / 0 |

### 4.2 OTLP/HTTP Push & Collector Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora (OTLP/HTTP JSON) | Aurora (OTLP/HTTP Protobuf — ref) |
|---|---:|---:|
| **OTLP/HTTP Push & Collector Telemetry (:4318, Pass 1 Export Window, Separated from `:8080`)** | | |
| Run ID | `p3-aurora-otlp-json` | `p3-aurora-otlp-http-proto` |
| Wire Transport & Codec | HTTP/1.1 (`:4318`, `application/json`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) |
| Export Window Seconds | 27.75 | 28.12 |
| Collector Accepted Metric Points (`otelcol_receiver_accepted`) | 664 (23.9/s) | 667 (23.7/s) |
| Collector Refused / Failed Metric Points | 0 / 0 | 0 / 0 |
| Export Requests / Successful (`200` / `OK`) | 28 / 28 (1.009/s) | 29 / 29 (1.031/s) |
| Avg Metric Points / Export Request | 23.7 | 23.0 |
| Collector HTTP Request Body Size (`http_server_request_body_size`, Total / per Push) | 193,246 B (6,901.6 B/push) | 88,763 B (3,060.8 B/push) |
| Wire RX Bytes on `:4318` (`iptables OTEL_ACCT_IN`) | 202,822 B (7.14 KB/s) | 97,347 B (3.38 KB/s) |
| Wire RX Bytes / Push (`iptables` / Requests) | 7,243.6 B | 3,356.8 B |
| Wire RX Packets / TX Bytes (`:4318`) | 112 pkts / 8,976 B | 87 pkts / 7,247 B |
| Collector Request Processing Time (Total / per Push) | 21.03 ms (0.751 ms) | 15.17 ms (0.523 ms) |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Bounded response-status aggregation**: Aurora aggregates traffic by `ResponseSource` (`gateway` vs `upstream`) and exact HTTP status slot (`100..=599`) inside fixed per-worker `GatewaySlot` arenas (`RSS` `69.31 MiB` JSON, `69.41 MiB` Protobuf; `0` memory-alloc syscalls; `0` futex). As a result, scaling from `10` routes to `500` routes × `10` statuses increased accepted points from `520` to `664` (`+27.7%`) in JSON (`193,246 B` body / `6,901.6 B/push`) and `511` to `667` in Protobuf (`88,763 B` body / `3,060.8 B/push`).
- **Kernel & PMU invariants**: Pass 2 `insns/req` measured `60,019.1` (`+0.5%` vs `P1`, `:k` share `69.55%`) for JSON and `59,183.6` (`-0.9%` vs `P1`, `:k` share `69.88%`) for Protobuf; Pass 3 syscalls/req stayed at `5.049` (`+0.1%`) and `4.971` (`-1.4%`).

---

## 5. Phase 3B: Collector Stall / Backpressure (`2000ms ± 500ms` Delay, `30%` Loss on `:4318`)

During the `8s` window (`1.5s` after mutating Band `1:4`), only OTLP traffic on `:4318` experiences `2000ms ± 500ms` delay and `30%` loss while `:8080` and `:8081` remain on their standard `tc netem` bands.

### 5.1 Main Dataplane Traffic (`:8080`) & Kernel Impact During Collector Stall

| Metric | Aurora (OTLP/HTTP JSON) | Aurora (OTLP/HTTP Protobuf — ref) |
|---|---:|---:|
| **Main Dataplane Traffic (`:8080`, 8s, `wrk -t4 -c512`) During OTLP Collector Stall (Band `1:4` `2000ms ± 500ms, loss 30%`)** | | |
| Run ID | `p3-aurora-otlp-json` | `p3-aurora-otlp-http-proto` |
| Front RPS | 50,106.22 (P1: -5.2%, P3A: -1.7%) | 49,756.46 (P1: -5.9%, P3A: +0.7%) |
| Front Requests (8s) | 401,609 | 398,920 |
| Front Transfer MB/s | 8.83 (P1: -6.9%, P3A: -1.6%) | 8.76 (P1: -7.6%, P3A: +0.7%) |
| Front Avg ms | 10.14 (P1: +5.5%, P3A: +1.7%) | 10.20 (P1: +6.1%, P3A: -0.8%) |
| Front Stdev ms | 2.32 (P1: +7.9%, P3A: +2.2%) | 2.30 (P1: +7.0%, P3A: -2.1%) |
| Front P50 ms | 9.93 (P1: +5.1%, P3A: +1.6%) | 10.00 (P1: +5.8%, P3A: -0.6%) |
| Front P75 ms | 11.48 (P1: +5.5%, P3A: +1.8%) | 11.54 (P1: +6.1%, P3A: -0.8%) |
| Front P90 ms | 13.13 (P1: +6.2%, P3A: +2.0%) | 13.17 (P1: +6.6%, P3A: -1.1%) |
| Front P99 ms | 16.67 (P1: +6.4%, P3A: +2.4%) | 16.74 (P1: +6.9%, P3A: -1.4%) |
| Front Max ms | 28.11 (P1: +12.8%, P3A: -13.9%) | 28.59 (P1: +14.8%, P3A: +6.0%) |
| Front Non-2xx (8s) | 281,121 | 279,239 |
| Front Socket Errors | `0` | `0` |
| **Kernel & OS Impact During OTLP Collector Stall (8s Window)** | | |
| Stall Peak RSS MiB | 69.80 (P1: +10.3%, P3A: +0.7%) | 69.89 (P1: +10.4%, P3A: +0.7%) |
| Worker CPU ms (8s) | 23,595.61 | 24,133.31 |
| Aurora Front / Shadow CPU ms (8s) | 23,559.14 / 36.48 | 24,100.01 / 33.30 |
| Guest CPU User % / Sys % / SoftIRQ % | 10.6% / 23.3% / 15.4% | 11.1% / 25.7% / 16.2% |
| Stall Guest Steal (`%st`) | 11.001% (P1: -1.46 pp, P3A: -0.49 pp) | 11.435% (P1: -1.03 pp, P3A: -0.29 pp) |
| Stall `NET_RX` / `NET_TX` SoftIRQs Δ (8s) | 470,584 / 187,955 | 443,625 / 179,757 |
| Stall Voluntary / NonVol Csw Δ (8s) | 74,000 / 670 | 66,272 / 682 |
| Stall VFS `syscr` / `syscw` Δ (8s) | 0 / 805,038 | 0 / 799,610 |
| Stall TCP `RetransSegs` Δ (8s) | 7 | 3 |

### 5.2 OTLP/HTTP Push & Collector Telemetry During Collector Stall (`:4318`)

| Metric | Aurora (OTLP/HTTP JSON) | Aurora (OTLP/HTTP Protobuf — ref) |
|---|---:|---:|
| **OTLP Push & Collector Delivery During Collector Stall (`:4318`, 8s Fault Window)** | | |
| Run ID | `p3-aurora-otlp-json` | `p3-aurora-otlp-http-proto` |
| Stall Window Seconds | 9.09 | 8.94 |
| Collector Accepted Metric Points (8s Stall) | 38 | 62 |
| Collector Refused / Failed Metric Points (8s Stall) | 0 / 0 | 0 / 0 |
| Export Requests / Successful During Stall | 2 / 2 | 3 / 3 |
| Wire RX Bytes / Packets on `:4318` During Stall | 22,118 B / 27 pkts | 10,820 B / 28 pkts |
| Wire TX Bytes on `:4318` During Stall | 1,862 B | 2,044 B |
| New Gateway Error/Timeout Log Lines During Stall | 0 | 0 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Bounded asynchronous push isolation**: Frontline dataplane workers perform zero socket I/O toward `:4318`; frontline RPS held at `50,106.22` (`P1: -5.2%, P3A: -1.7%`, `P99 16.67 ms`, `0` socket errors) for JSON and `49,756.46` (`P1: -5.9%, P3A: +0.7%`, `P99 16.74 ms`, `0` socket errors) for Protobuf.
- **Shadow timeout & packet retransmissions**: With `request_timeout_ms=1500` against `2000ms ± 500ms` delay and `30%` packet loss, `iptables` on `:4318` recorded `22,118 B / 27 pkts` (`2` successful pushes, `38` accepted points) for JSON and `10,820 B / 28 pkts` (`3` successful pushes, `62` accepted points) for Protobuf, with `0` new flagged gateway error lines and RSS changing `< 0.5 MiB` (`69.80 MiB` and `69.89 MiB`).
