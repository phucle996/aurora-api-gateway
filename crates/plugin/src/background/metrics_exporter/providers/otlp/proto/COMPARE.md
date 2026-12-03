# OTLP Protobuf Metrics Provider Benchmark Comparison (100% Linux Native, Peak Tuned)

Dataset measured verbatim from isolated 2-KVM OTLP Protobuf benchmarks. Every run executed cleanly from reverted `bench-clean` VM snapshots with **zero Docker containers on `velda-gw`** and **only `otelcol-real` active on `velda-obs`** (no Prometheus scrape targets or StatsD servers running).

Part A measures **OTLP/HTTP Protobuf (`:4318`)** across all five verified native exporters (`Aurora`, `Kong`, `Traefik`, `Envoy`, `KrakenD`); Part B measures **OTLP/gRPC Protobuf (`:4317`)** across the four native gRPC exporters (`Aurora`, `Traefik`, `Envoy`, `KrakenD`). Primary dataplane metrics (`:8080`) and OTLP push/collector metrics (`:4318` / `:4317`) are reported in separate tables.

**Delta notation:**
- `(±X.X%)`: relative change compared to each gateway's own Phase 1 raw proxy baseline (`(value - P1) / P1 × 100%`).
- `(±X.XX pp)`: absolute percentage-point delta relative to each gateway's own Phase 1 raw proxy baseline for percentage metrics.
- `(P1: ±X.X%, P3A: ±Y.Y%)` in Phase 3B: change relative to both the gateway's Phase 1 baseline (`P1`) and its matching `Phase 3A` stress run (`P3A`).

---

## 0. Native OTLP Protobuf Metrics Support Audit

| Gateway (Verified Version) | OTLP/HTTP Proto (`:4318`) | OTLP/gRPC Proto (`:4317`) | Compression / Notes |
|---|---|---|---|
| **Aurora (`aurora-gateway`, `986aaaf`)** | **Supported** | **Supported** | Uncompressed binary `ExportMetricsServiceRequest` over HTTP/1.1 (`application/x-protobuf`) and HTTP/2 gRPC (`application/grpc`); `delta` temporality |
| **Kong Enterprise `3.16.0.4` (Free Mode)** | **Supported** | **Not supported** | Uncompressed `application/x-protobuf` over HTTP (`metrics.endpoint`); runs in Free Mode (`READ ONLY` mode; timer logs `cannot read kong.license` in `error.log` when collecting EE license metric, while delivering request/latency/bandwidth OTLP metrics via `queue.lua`) |
| **Traefik `v3.8.0`** | **Supported** | **Supported** | Go `otlpmetrichttp` / `otlpmetricgrpc` with gzip compression enabled in `pkg/observability/metrics/otel.go` |
| **Envoy `v1.40.2`** | **Supported** | **Supported** | `envoy.stat_sinks.open_telemetry` (`SinkConfig`) with uncompressed `http_service` (`:4318`) and `grpc_service` (`:4317`), `delta` counters/histograms |
| **KrakenD CE `v3.0.6`** | **Supported** | **Supported** | `krakend-otel` using Go `otlpmetrichttp` / `otlpmetricgrpc` without gzip (`config.OTLPExporter` exposes `use_http` only) |
| **Apache APISIX `3.21.0`** | **Not supported** | **Not supported** | Excluded: `apisix/plugins/opentelemetry.lua` exports traces only (`opentelemetry.trace.exporter.otlp`); metrics are Prometheus-pull only |
| **HAProxy `3.4.9`** | **Not supported** | **Not supported** | Excluded: no native OTLP metrics exporter (`promex` Prometheus pull only) |
| **Caddy `v2.11.9`** | **Not supported** | **Not supported** | Excluded: `modules/metrics/metrics.go` exports Prometheus `promhttp` pull only |

---

## 1. Testbed Environment & Isolation

### 1.1 Physical Host & KVM Guest Topology

| Node | Role | Execution Mode | CPU Topology | RAM | OS / Kernel | Active Components |
|---|---|---|---|---|---|---|
| Bare-metal host | KVM hypervisor | Linux host | Intel Core i5-11400H @ 2.70GHz (6 cores / 12 threads, L3 12 MiB) | 31,280 MiB | Linux `7.0.0-44-generic` (`x86_64`) | `qemu-kvm`, `libvirt` (`bench-clean` snapshots) |
| `velda-gw` (`192.168.122.10`) | System Under Test (SUT) | **100% Linux Native** (zero containers) | 4 vCPUs (i5-11400H pass-through) | 3,915 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `perf stat`, `/proc/<pid>/{stat,io,status,smaps_rollup,schedstat}`, `/proc/{stat,softirqs,net/snmp,net/netstat}`, `tc netem` |
| `velda-obs` (`192.168.122.20`) | Load Gen, Origin & OTLP Collector | Native `wrk` + Origin NGINX; containerized `otelcol-real` only | 4 vCPUs | 5,925 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `wrk 4.1.0`, `nginx/1.24.0` (`:8081`, 4 workers, `reuseport`, `access_log off`), `otel/opentelemetry-collector-contrib:latest` (`:4317`, `:4318`, `batch 200ms`, `nop` exporter, `:8888`, `iptables OTEL_ACCT_IN/OUT`) |

- **Phase 1 baseline reuse**: `Aurora`, `Kong`, and `Envoy` Phase 1 baselines are carried verbatim from the shared Phase 1 raw-proxy suite (`bench-clean`, identical `tc netem` and `wrk -t4 -c512` protocol); `Traefik` and `KrakenD` were newly measured on the same testbed.

### 1.2 Network Emulation (`tc prio + netem` on `velda-gw:enp1s0`)

| Class / Handle | Port Filter | Queue Discipline & Parameters |
|---|---|---|
| `1:1` (`10:`) | `sport/dport 22` (SSH) | `pfifo limit 1000p` (unshaped) |
| `1:2` (`20:`) | `sport 8080` (WAN Client ↔ GW HTTP) | `netem limit 1000 delay 6ms 1.5ms distribution normal loss 0.02% 25%` |
| `1:3` (`30:`) | `dport 8081` (GW ↔ Origin Upstream) | `netem limit 1000 delay 1.5ms 0.3ms distribution normal` |
| `1:4` (`40:`) | `sport/dport` `4317, 4318` (+ auxiliary ports) | P2/P3A: `netem limit 1000 delay 3ms 0.5ms distribution normal`; P3B Stall: `delay 2000ms 500ms loss 30%` |

### 1.3 Gateway Versions & Peak Configuration Matrix

| Configuration Dimension | Aurora | Kong Gateway | Traefik | Envoy | KrakenD CE |
|---|---|---|---|---|---|
| **Binary / Package Version** | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a` @ `986aaaf`) + `aurora-control-worker` | `kong-enterprise-edition 3.16.0.4` (Free Mode / Read-Only, native `/usr/local/bin/kong`) | `traefik v3.8.0` (Go `1.27.4`, static Linux `amd64` binary) | `envoy v1.40.2` (`/opt/bench/envoy-1.40`, BoringSSL, Release) | `KrakenD 3.0.6` CE (Go `1.27.4`, generic Linux `amd64` binary) |
| **Event / Worker Model** | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `accept_mutex off`, `worker_rlimit_nofile 1048576` | `KONG_DATABASE=off`, `KONG_NGINX_WORKER_PROCESSES=4`, `KONG_NGINX_MAIN_WORKER_CPU_AFFINITY=auto`, `KONG_NGINX_EVENTS_MULTI_ACCEPT=on`, `KONG_MEM_CACHE_SIZE=256m` | `GOMAXPROCS=4`, `ulimit -n 1048576`, `log.level: ERROR`, `accessLog` disabled | `--concurrency 4 --log-level error --use-dynamic-base-id`, `per_connection_buffer_limit_bytes: 32768` | `GOMAXPROCS=4`, `GIN_MODE=release`, `ulimit -n 1048576`, `router.disable_access_log: true`, `telemetry/logging level=ERROR` |
| **Socket / Listen Tuning** | `listen 0.0.0.0:8080 reuseport backlog=65535`, `sendfile on`, `tcp_nopush on`, `tcp_nodelay on`, `reset_timedout_connection on` | `KONG_PROXY_LISTEN="0.0.0.0:8080 reuseport backlog=65535"`, `KONG_PROXY_ACCESS_LOG=off`, `KONG_STATUS_LISTEN=off`, route `protocols: ["http", "https"]` | `entryPoints.web.address: ":8080"` | `enable_reuse_port: true`, `tcp_backlog_size: 65535`, `generate_request_id: false`, `use_remote_address: false` | `version: 4`, `port: 8080`, `disable_rest: false`, `timeout: 10s`, `encoding: no-op`, `output_encoding: no-op` |
| **Upstream Keepalive Pool** | `keepalive 512`, `keepalive_requests 1000000`, `keepalive_timeout 65` | `KONG_UPSTREAM_KEEPALIVE_POOL_SIZE=512`, `KONG_UPSTREAM_KEEPALIVE_MAX_REQUESTS=1000000`, `keepalive_timeout 65s` | `serversTransport.maxIdleConnsPerHost: 512`, `passHostHeader: true` | `common_http_protocol_options` (`idle_timeout: 65s`, `max_requests_per_connection: 1000000`), `circuit_breakers.max_connections: 1024` | `max_idle_connections: 1024`, `max_idle_connections_per_host: 512`, `idle_connection_timeout: 65s` |
| **Routing Engine** | Aurora compiled radix/static route table (1 / 10 / 500 routes) | `KONG_ROUTER_FLAVOR=traditional_compatible` (1 / 10 / 500 services & routes) | File provider `PathPrefix` routers (1 / 10 / 500 routes -> single origin service) | Envoy prefix match (`virtual_hosts`); P2: 10 clusters, P3: 500 prefixes across 50 clusters (`c00..c49`) | P1 `/api/v1/orders`; P2/P3 `10`/`500` parametric endpoints `/r{NNN}/s/{code}` -> origin |
| **OTLP Protobuf Metrics Config** | `http` (`:4318`) or `grpc` (`:4317`), `interval_secs=1`, `request_timeout_ms=1500`, `temporality="delta"`, zero compression | HTTP only (`:4318`): `opentelemetry` plugin `metrics.endpoint`, `push_interval: 1`, `connect/send/read_timeout: 1500`, `request+latency+bandwidth`, P3 `otel_metrics 128m` shdict | `metrics.otlp`: `pushInterval: 1s`, entryPoints+routers+services labels; HTTP (`:4318` gzip) or gRPC (`:4317` insecure, gzip) | `envoy.stat_sinks.open_telemetry` (`stats_flush_interval: 1.000s`, `report_counters/histograms_as_deltas: true`); `http_service` (`:4318`) or `grpc_service` (`:4317`), `timeout: 1.5s`, zero `admin` Prometheus port | `telemetry/opentelemetry`: `metric_reporting_period: 1`, `trace_sample_rate: 0`, global+proxy+backend metrics; `use_http: true` (`:4318`) or `false` (`:4317`) |

### 1.4 Four-Pass + Collector-Stall Protocol

- **Warmup**: `wrk -t4 -c512 -d3s` (P1/P2) or `-d4s` (P3, covering all `5,000` `(route, status)` keys).
- **Pass 1 (Macro `:8080` + `/proc` + OTLP Collector Snapshot)**: `3 × 8s` `wrk -t4 -c512 -d8s --latency` + `1.1s` flush settle; captures `velda-gw` `/proc` counters and `velda-obs` `:8888/metrics` + `iptables` `:4318`/`:4317` counters.
- **Pass 2 (`8s` Hardware PMU `:u/:k`)**: isolated `perf stat` with `cycles,instructions,cycles:k,instructions:k,cycles:u,instructions:u,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses,dTLB-loads,dTLB-load-misses,context-switches,cpu-migrations,page-faults,task-clock`.
- **Pass 3 (`6s` Kernel Syscall & SoftIRQ Tracepoints)**: isolated `perf stat` over `raw_syscalls:sys_enter`, `epoll*`, socket `read`/`write`, `futex`, `mmap/munmap/brk`, `irq:softirq_entry`.
- **Phase 3B (`8s` Collector Stall / Backpressure, P3 only)**: `tc qdisc replace dev enp1s0 parent 1:4 handle 40: netem delay 2000ms 500ms loss 30%`, `1.5s` settle, then `wrk -t4 -c512 -d8s --latency` while Bands `1:2` (`:8080`) and `1:3` (`:8081`) remain untouched.

---

## 2. Phase 1: Baseline Raw Proxy (1 Route, OTLP Disabled)

Target: `GET http://192.168.122.10:8080/api/v1/orders` (`200 OK` JSON from `192.168.122.20:8081`). (`Aurora`, `Kong`, `Envoy` reused verbatim from the shared Phase 1 raw-proxy baselines; `Traefik`, `KrakenD` newly measured).

| Metric | Aurora | Kong | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p1-aurora-raw` | `p1-kong-raw` | `p1-traefik-raw` | `p1-envoy-raw` | `p1-krakend-raw` |
| Routes Configured | 1 | 1 | 1 | 1 | 1 |
| Med RPS | 52,876.16 | 35,091.41 | 31,164.22 | 26,749.71 | 23,127.97 |
| Min..Max RPS (3 runs) | 52,796.29..52,948.83 | 34,777.26..36,647.99 | 30,016.53..31,167.87 | 26,314.45..27,300.59 | 22,533.48..23,295.37 |
| Med Requests (8s) | 424,573 | 281,824 | 250,336 | 214,895 | 185,688 |
| Transfer MB/s | 9.48 | 11.58 | 5.14 | 4.87 | 5.54 |
| Latency Avg ms | 9.61 | 14.51 | 16.35 | 19.02 | 22.07 |
| Latency Stdev ms | 2.15 | 3.16 | 4.80 | 2.64 | 7.52 |
| Latency P50 ms | 9.45 | 14.22 | 15.75 | 19.02 | 20.82 |
| Latency P75 ms | 10.88 | 16.10 | 18.92 | 20.78 | 25.76 |
| Latency P90 ms | 12.36 | 18.24 | 22.48 | 22.36 | 32.51 |
| Latency P99 ms | 15.66 | 24.52 | 31.29 | 25.17 | 44.22 |
| Latency Max ms | 24.91 | 37.91 | 52.32 | 37.31 | 85.40 |
| Non-2xx Responses (8s med) | 0 | 0 | 0 | 0 | 0 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 32,898.74 | 23,328.04 | 17,043.40 | 18,041.27 | 12,060.74 |
| Pass 2 Requests (8s) | 264,214 | 187,373 | 137,022 | 144,899 | 96,978 |
| Instructions / Request (Total) | 59,716.0 | 126,458.0 | 198,236.8 | 152,113.7 | 308,886.3 |
| User Instructions / Req (`:u`) | 17,607.8 | 78,354.3 | 143,610.5 | 100,275.5 | 250,767.6 |
| Kernel Instructions / Req (`:k`) | 41,488.6 | 45,397.6 | 55,069.2 | 47,906.3 | 57,720.2 |
| Kernel Instruction Share (`:k` / Total) | 69.48% | 35.90% | 27.78% | 31.49% | 18.69% |
| Kernel Cycle Share (`cycles:k` / Total) | 83.88% | 48.59% | 43.78% | 31.29% | 37.25% |
| IPC (Insns / Cycle) | 0.529 | 0.467 | 0.489 | 0.374 | 0.628 |
| Branch Miss % | 1.309% | 1.751% | 1.107% | 3.561% | 1.313% |
| L1d Cache Miss % | 10.163% | 12.612% | 8.244% | 9.733% | 7.423% |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.202% | 0.517% | 0.379% | 0.583% | 0.389% |
| Perf Context Switches | 38,937 | 6,002 | 23,534 | 3,163 | 30,353 |
| Perf CPU Migrations | 0 | 0 | 948 | 34 | 1,653 |
| Perf Page Faults | 1,167 | 28,695 | 15,815 | 258 | 9,438 |
| Perf Task-Clock ms | 23,505.36 | 28,770.07 | 30,016.79 | 29,314.00 | 27,612.67 |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 51,913.86 | 33,539.63 | 29,239.69 | 25,792.39 | 21,666.08 |
| Pass 3 Requests (6s) | 312,687 | 202,498 | 176,443 | 155,521 | 130,725 |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,577,069 | 888,640 | 1,163,337 | 892,993 | 916,667 |
| Syscalls / Request | 5.044 | 4.388 | 6.593 | 5.742 | 7.012 |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.327 | 0.034 | 0.029 | 0.071 | 0.091 |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.886 | 1.732 | 4.629 | 0.000 | 4.704 |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.886 | 1.730 | 1.902 | 1.887 | 1.924 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) | 2,035 (11.533/1k) | 36 (0.231/1k) | 16,032 (122.639/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 1 | 0 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 387,665 (1,239.8/1k) | 337,621 (1,667.3/1k) | 389,899 (2,209.8/1k) | 333,820 (2,146.5/1k) | 325,894 (2,493.0/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 12.07% | 37.20% | 43.13% | 56.92% | 50.46% |
| Guest CPU Sys % (`/proc/stat`) | 26.89% | 26.16% | 19.58% | 13.39% | 15.28% |
| Guest CPU SoftIRQ % (`/proc/stat`) | 18.26% | 15.39% | 15.62% | 13.32% | 11.20% |
| Guest CPU Idle % (`/proc/stat`) | 30.32% | 9.57% | 12.42% | 8.40% | 16.01% |
| Guest CPU Steal `%st` (`/proc/stat`) | 12.463% | 11.689% | 9.239% | 7.979% | 7.047% |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 15,980 / 53,130 (76.88%) | 45,320 / 50,450 (52.68%) | 52,590 / 42,720 (44.82%) | 65,420 / 30,520 (31.81%) | 60,680 / 30,970 (33.79%) |
| Worker CPU ms (`schedstat`) | 69,119.89 | 95,755.30 | 95,313.76 | 95,938.38 | 91,651.77 |
| Aurora Front / Shadow CPU ms | 69,043.87 / 76.01 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 627,299 | 10,583 | 30,814 | 9,063 | 127,274 |
| System Interrupts Δ (`/proc/stat intr`) | 3,419,080 | 2,800,826 | 2,616,413 | 2,104,010 | 2,142,308 |
| Worker Voluntary Csw Δ | 270,222 | 2,064 | 0 | 358 | 0 |
| Worker Non-Voluntary Csw Δ | 1,636 | 1,664 | 0 | 0 | 0 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 4.877 | 4.012 | 4.915 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.004 | 2.004 | 0.000 | 2.006 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,522,082 | 1,180,246 | 1,102,492 | 844,583 | 917,845 |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 598,429 | 520,825 | 582,774 | 656,649 | 545,987 |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,703 / 19,128 / 1,472 | 8,950 / 2,992 / 3,589 | 11,376 / 7,797 / 1,437 | 8,928 / 3,371 / 1,619 | 21,008 / 21,687 / 1,534 |
| TCP `InSegs` / `OutSegs` Δ | 2,559,098 / 2,598,104 | 1,722,770 / 1,742,403 | 1,495,445 / 1,508,539 | 1,301,813 / 1,325,102 | 1,121,403 / 1,158,813 |
| TCP `RetransSegs` Δ | 0 | 0 | 0 | 1 | 0 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 63.30 | 1,449.99 | 219.61 | 87.55 | 99.59 |
| Peak PSS MiB | 39.11 | 1,369.85 | 219.60 | 85.38 | 98.13 |
| Peak VmSize MiB | 493.31 | 14,018.93 | 1,634.16 | 3,285.91 | 2,156.79 |
| Open FDs | 632 | 632 | 344 | 518 | 338 |
| Minor / Major Page Faults Δ | 96 / 0 | 193,945 / 0 | 1,795 / 0 | 174 / 0 | 24,998 / 0 |

**Sources of Measurement Variance / Error (Phase 1):**
- **KVM host CPU oversubscription (`%st`)**: `velda-gw` steal spans `7.047%` (`KrakenD`) to `12.463%` (`Aurora`), scaling with guest + load-generator CPU demand on the 6-core/12-thread host.
- **Go runtime tracepoint signatures (`Traefik`, `KrakenD`)**: Both Go proxies show higher `read/recv*` (`4.629` and `4.704` /req) and non-zero `futex` contention (`2,035` on Traefik; `16,032` on KrakenD) in `P1` from Go scheduler M:N goroutine wakeups and `netpoller` epoll scheduling, whereas `Envoy` reads via `readv` (`4.012` VFS `syscr/req`, `0.000` tracepoint `sock_read`) and `Aurora`/`Kong` show `0` Pass 3 `futex` calls.
- **PMU counter multiplexing**: 12 hardware PMU events multiplex over 4 vPMCs inside KVM; `LLC-loads`/`LLC-load-misses` return `<not supported>` in KVM vPMU.

---

# Part A — OTLP/HTTP Protobuf (`:4318`, `application/x-protobuf`)

## 3. Part A — Phase 2: Normal Production OTLP/HTTP Protobuf (10 Routes, `1s` Push)

Target: `/tmp/wrk_p2_10r.lua` across 10 routes (`95% 200`, `2% 404`, `1% 401`, `1% 429`, `1% 502`) pushing to `http://192.168.122.20:4318/v1/metrics`.

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | Kong | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p2-aurora-otlp-http-proto` | `p2-kong-otlp-http-proto` | `p2-traefik-otlp-http-proto` | `p2-envoy-otlp-http-proto` | `p2-krakend-otlp-http-proto` |
| Routes Configured | 10 | 10 | 10 | 10 | 10 |
| Med RPS | 49,772.62 (-5.9%) | 15,215.03 (-56.6%) | 19,273.26 (-38.2%) | 24,319.26 (-9.1%) | 17,073.32 (-26.2%) |
| Min..Max RPS (3 runs) | 49,159.74..51,423.08 | 14,967.87..15,615.67 | 18,896.80..19,313.77 | 24,156.68..24,608.62 | 16,599.88..17,791.97 |
| Med Requests (8s) | 399,188 (-6.0%) | 122,184 (-56.6%) | 154,555 (-38.3%) | 195,144 (-9.2%) | 137,077 (-26.2%) |
| Transfer MB/s | 8.38 (-11.6%) | 4.87 (-57.9%) | 2.97 (-42.2%) | 4.17 (-14.4%) | 3.90 (-29.6%) |
| Latency Avg ms | 10.20 (+6.1%) | 33.82 (+133.1%) | 26.50 (+62.1%) | 20.93 (+10.0%) | 29.93 (+35.6%) |
| Latency Stdev ms | 2.38 (+10.7%) | 10.01 (+216.8%) | 8.74 (+82.1%) | 3.68 (+39.4%) | 11.30 (+50.3%) |
| Latency P50 ms | 9.98 (+5.6%) | 31.44 (+121.1%) | 25.34 (+60.9%) | 20.78 (+9.3%) | 27.95 (+34.2%) |
| Latency P75 ms | 11.53 (+6.0%) | 33.81 (+110.0%) | 31.05 (+64.1%) | 23.11 (+11.2%) | 35.70 (+38.6%) |
| Latency P90 ms | 13.17 (+6.6%) | 37.88 (+107.7%) | 38.32 (+70.5%) | 25.39 (+13.6%) | 45.33 (+39.4%) |
| Latency P99 ms | 17.02 (+8.7%) | 84.41 (+244.2%) | 53.01 (+69.4%) | 30.74 (+22.1%) | 65.15 (+47.3%) |
| Latency Max ms | 26.52 (+6.5%) | 104.31 (+175.2%) | 80.01 (+52.9%) | 46.11 (+23.6%) | 134.61 (+57.6%) |
| Non-2xx Responses (8s med) | 19,949 | 6,098 | 7,723 | 9,745 | 6,840 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 31,030.51 (-5.7%) | 9,173.16 (-60.7%) | 10,090.42 (-40.8%) | 16,356.83 (-9.3%) | 9,280.15 (-23.1%) |
| Pass 2 Requests (8s) | 248,990 (-5.8%) | 73,606 (-60.7%) | 80,967 (-40.9%) | 131,204 (-9.5%) | 74,419 (-23.3%) |
| Instructions / Request (Total) | 59,538.1 (-0.3%) | 377,000.0 (+198.1%) | 358,116.3 (+80.7%) | 156,633.6 (+3.0%) | 402,615.6 (+30.3%) |
| User Instructions / Req (`:u`) | 17,633.3 (+0.1%) | 312,173.3 (+298.4%) | 296,098.8 (+106.2%) | 101,753.5 (+1.5%) | 332,955.3 (+32.8%) |
| Kernel Instructions / Req (`:k`) | 41,645.2 (+0.4%) | 59,202.7 (+30.4%) | 61,431.3 (+11.6%) | 51,705.3 (+7.9%) | 63,707.4 (+10.4%) |
| Kernel Instruction Share (`:k` / Total) | 69.95% (+0.47 pp) | 15.70% (-20.20 pp) | 17.15% (-10.63 pp) | 33.01% (+1.52 pp) | 15.82% (-2.87 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 82.24% (-1.64 pp) | 27.78% (-20.81 pp) | 36.53% (-7.25 pp) | 32.80% (+1.51 pp) | 33.76% (-3.49 pp) |
| IPC (Insns / Cycle) | 0.518 (-2.1%) | 0.451 (-3.4%) | 0.592 (+21.1%) | 0.355 (-5.1%) | 0.632 (+0.6%) |
| Branch Miss % | 1.299% (-0.01 pp) | 2.726% (+0.98 pp) | 1.061% (-0.05 pp) | 3.503% (-0.06 pp) | 1.366% (+0.05 pp) |
| L1d Cache Miss % | 10.049% (-0.11 pp) | 10.913% (-1.70 pp) | 6.755% (-1.49 pp) | 10.142% (+0.41 pp) | 7.120% (-0.30 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.191% (-0.01 pp) | 0.875% (+0.36 pp) | 0.366% (-0.01 pp) | 0.663% (+0.08 pp) | 0.417% (+0.03 pp) |
| Perf Context Switches | 34,112 (-12.4%) | 1,357 (-77.4%) | 21,604 (-8.2%) | 3,373 (+6.6%) | 25,757 (-15.1%) |
| Perf CPU Migrations | 0 | 0 | 800 | 30 | 1,269 |
| Perf Page Faults | 217 (-81.4%) | 10,023 (-65.1%) | 8,330 (-47.3%) | 976 (+278.3%) | 8,507 (-9.9%) |
| Perf Task-Clock ms | 23,980.43 (+2.0%) | 30,016.57 (+4.3%) | 29,028.35 (-3.3%) | 29,144.86 (-0.6%) | 28,141.71 (+1.9%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 49,769.01 (-4.1%) | 14,464.95 (-56.9%) | 18,181.43 (-37.8%) | 23,015.26 (-10.8%) | 16,670.30 (-23.1%) |
| Pass 3 Requests (6s) | 300,364 (-3.9%) | 87,223 (-56.9%) | 109,749 (-37.8%) | 138,601 (-10.9%) | 100,421 (-23.2%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,497,727 (-5.0%) | 423,460 (-52.3%) | 727,597 (-37.5%) | 797,229 (-10.7%) | 706,067 (-23.0%) |
| Syscalls / Request | 4.986 (-1.1%) | 4.855 (+10.6%) | 6.630 (+0.6%) | 5.752 (+0.2%) | 7.031 (+0.3%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.302 (-7.6%) | 0.024 (-29.4%) | 0.023 (-20.7%) | 0.063 (-11.3%) | 0.083 (-8.8%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.873 (-0.7%) | 1.923 (+11.0%) | 4.616 (-0.3%) | 0.000 | 4.684 (-0.4%) |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.873 (-0.7%) | 1.918 (+10.9%) | 1.898 (-0.2%) | 1.892 (+0.3%) | 1.913 (-0.6%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 119 (1.364/1k) | 3,332 (30.360/1k) | 40 (0.289/1k) | 13,708 (136.505/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 23 | 0 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 367,809 (1,224.5/1k) | 273,817 (3,139.3/1k) | 299,311 (2,727.2/1k) | 355,905 (2,567.8/1k) | 278,935 (2,777.7/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 10.80% (-1.27 pp) | 60.80% (+23.60 pp) | 52.72% (+9.59 pp) | 46.51% (-10.40 pp) | 53.51% (+3.05 pp) |
| Guest CPU Sys % (`/proc/stat`) | 24.82% (-2.06 pp) | 9.10% (-17.06 pp) | 13.48% (-6.10 pp) | 12.04% (-1.35 pp) | 12.31% (-2.96 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.63% (-1.63 pp) | 7.75% (-7.64 pp) | 10.81% (-4.81 pp) | 15.34% (+2.02 pp) | 9.30% (-1.89 pp) |
| Guest CPU Idle % (`/proc/stat`) | 36.31% (+5.99 pp) | 16.92% (+7.35 pp) | 16.34% (+3.92 pp) | 18.35% (+9.95 pp) | 18.85% (+2.83 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.440% (-1.02 pp) | 5.437% (-6.25 pp) | 6.648% (-2.59 pp) | 7.762% (-0.22 pp) | 6.023% (-1.02 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 15,860 / 54,470 (77.45%) | 75,590 / 20,810 (21.59%) | 65,590 / 30,030 (31.41%) | 60,390 / 35,260 (36.86%) | 67,030 / 26,500 (28.33%) |
| Worker CPU ms (`schedstat`) | 70,326.14 (+1.7%) | 96,395.33 (+0.7%) | 95,616.17 (+0.3%) | 95,646.71 (-0.3%) | 93,525.28 (+2.0%) |
| Aurora Front / Shadow CPU ms | 70,212.37 / 113.77 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 536,926 (-14.4%) | 8,123 (-23.2%) | 30,988 (+0.6%) | 11,349 (+25.2%) | 98,626 (-22.5%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,203,867 (-6.3%) | 1,564,335 (-44.1%) | 1,871,610 (-28.5%) | 2,237,986 (+6.4%) | 1,814,398 (-15.3%) |
| Worker Voluntary Csw Δ | 229,393 (-15.1%) | 790 (-61.7%) | 0 | 457 (+27.7%) | 0 |
| Worker Non-Voluntary Csw Δ | 1,865 (+14.0%) | 1,726 (+3.7%) | 0 | 3 | 0 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 4.883 | 4.013 | 4.913 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.008 | 2.007 | 0.000 | 2.008 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,394,117 (-8.4%) | 653,378 (-44.6%) | 784,422 (-28.9%) | 845,739 (+0.1%) | 753,367 (-17.9%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 560,678 (-6.3%) | 527,041 (+1.2%) | 519,532 (-10.9%) | 625,051 (-4.8%) | 490,051 (-10.2%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,745 / 22,151 / 1,418 | 23,035 / 3,119 / 4,409 | 28,035 / 7,648 / 1,836 | 43,362 / 4,508 / 1,452 | 37,428 / 19,039 / 1,875 |
| TCP `InSegs` / `OutSegs` Δ | 2,424,092 / 2,462,340 | 747,060 / 791,129 | 936,744 / 977,072 | 1,184,315 / 1,624,606 | 842,919 / 933,873 |
| TCP `RetransSegs` Δ | 0 | 36 | 0 | 18 | 8 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 69.14 (+9.2%) | 1,501.18 (+3.5%) | 288.55 (+31.4%) | 136.57 (+56.0%) | 114.02 (+14.5%) |
| Peak PSS MiB | 41.73 (+6.7%) | 1,420.67 (+3.7%) | 288.54 (+31.4%) | 134.39 (+57.4%) | 112.56 (+14.7%) |
| Peak VmSize MiB | 493.27 (-0.0%) | 14,068.60 (+0.4%) | 1,699.24 (+4.0%) | 3,285.91 (+0.0%) | 2,084.98 (-3.3%) |
| Open FDs | 595 (-5.9%) | 463 (-26.7%) | 380 (+10.5%) | 3,561 (+587.5%) | 267 (-21.0%) |
| Minor / Major Page Faults Δ | 6 / 0 | 74,879 / 0 | 37,487 / 0 | 931 / 0 | 61,846 / 0 |

### 3.2 OTLP/HTTP Push & Collector Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora | Kong | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|---:|
| **OTLP/HTTP Push & Collector Telemetry (:4318, Pass 1 Export Window, Separated from `:8080`)** | | | | | |
| Run ID | `p2-aurora-otlp-http-proto` | `p2-kong-otlp-http-proto` | `p2-traefik-otlp-http-proto` | `p2-envoy-otlp-http-proto` | `p2-krakend-otlp-http-proto` |
| Wire Transport & Codec | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, gzip) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) |
| Export Window Seconds | 27.57 | 27.44 | 27.14 | 27.98 | 27.70 |
| Collector Accepted Metric Points (`otelcol_receiver_accepted`) | 511 (18.5/s) | 716 (26.1/s) | 7,676 (282.9/s) | 11,922 (426.1/s) | 3,984 (143.8/s) |
| Collector Refused / Failed Metric Points | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Export Requests / Successful (`200` / `OK`) | 27 / 27 (0.979/s) | 4 / 4 (0.146/s) | 27 / 27 (0.995/s) | 28 / 28 (1.001/s) | 28 / 28 (1.011/s) |
| Avg Metric Points / Export Request | 18.9 | 179.0 | 284.3 | 425.8 | 142.3 |
| Collector HTTP Request Body Size (`http_server_request_body_size`, Total / per Push) | 73,075 B (2,706.5 B/push) | 161,220 B (40,305.0 B/push) | 191,026 B (7,075.0 B/push) | 1,456,797 B (52,028.5 B/push) | 1,929,404 B (68,907.3 B/push) |
| Wire RX Bytes on `:4318` (`iptables OTEL_ACCT_IN`) | 81,067 B (2.87 KB/s) | 170,248 B (6.06 KB/s) | 203,419 B (7.32 KB/s) | 1,476,769 B (51.55 KB/s) | 1,960,680 B (69.13 KB/s) |
| Wire RX Bytes / Push (`iptables` / Requests) | 3,002.5 B | 42,562.0 B | 7,534.0 B | 52,741.8 B | 70,024.3 B |
| Wire RX Packets / TX Bytes (`:4318`) | 81 pkts / 6,745 B | 49 pkts / 3,084 B | 108 pkts / 8,557 B | 201 pkts / 13,772 B | 294 pkts / 18,844 B |
| Collector Request Processing Time (Total / per Push) | 18.44 ms (0.683 ms) | 44.10 ms (11.025 ms) | 42.22 ms (1.564 ms) | 198.70 ms (7.096 ms) | 256.72 ms (9.169 ms) |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 14` | `0 / 0` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part A — Phase 2):**
- **Export batch cadence & schema differences**:
  - `Aurora` (`511` pts across `27` pushes, `2,706.5 B/push` body, `2.87 KB/s` wire): shadow exporter threads used `113.77 ms` CPU over the `~24s` Pass 1 window; `insns/req` measured `59,538.1` (`-0.3%` vs `P1`).
  - `Kong` (`716` pts across `4` pushes, `40,305.0 B/push`, `6.06 KB/s` wire): despite `push_interval: 1`, Kong's `queue.lua` coalescing flushed only `4` HTTP batches over `27.44s`; per-request LuaJIT instrumentation raised `user_insns_per_req` from `78,354.3` to `312,173.3` (`+298.4%`), dropping RPS by `-56.6%`. Free Mode logged periodic `cannot read kong.license` errors from the enterprise license metric collector (`flagged = 13`), while zero OTLP points were refused or failed.
  - `Traefik` (`7,676` pts across `27` pushes): gzip compression reduced `191,026 B` uncompressed payload to `203,419 B` total wire TX/headers (`7.32 KB/s`); per-request Go OTel SDK histogram/attribute allocation raised `user_insns_per_req` by `+106.2%` (`RPS -38.2%`).
  - `Envoy` (`11,922` pts across `28` pushes, `52,028.5 B/push` body, `51.55 KB/s` wire): `RPS -9.1%`, Open FDs `3,561` (`+587.5%`).
  - `KrakenD` (`3,984` pts across `28` pushes, `68,907.3 B/push`, `69.13 KB/s` wire): uncompressed Go `otlpmetrichttp` payload over `28` pushes (`user_insns_per_req +32.8%`, `RPS -26.2%`).

---

## 4. Part A — Phase 3A: High-Cardinality OTLP/HTTP Protobuf Stress (500 Routes × 10 Statuses)

Target: `/tmp/wrk_p3_500r.lua` cycling all `5,000` `(route, status)` combinations pushing to `:4318/v1/metrics`.

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | Kong | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p3-aurora-otlp-http-proto` | `p3-kong-otlp-http-proto` | `p3-traefik-otlp-http-proto` | `p3-envoy-otlp-http-proto` | `p3-krakend-otlp-http-proto` |
| Routes Configured | 500 | 500 | 500 | 500 | 500 |
| Med RPS | 49,412.65 (-6.6%) | 13,451.53 (-61.7%) | 16,263.96 (-47.8%) | 20,951.88 (-21.7%) | 18,271.16 (-21.0%) |
| Min..Max RPS (3 runs) | 49,067.78..50,201.81 | 13,246.21..14,251.73 | 16,219.20..16,742.56 | 20,712.53..21,700.50 | 17,939.34..18,320.75 |
| Med Requests (8s) | 395,914 (-6.8%) | 107,807 (-61.7%) | 131,727 (-47.4%) | 169,697 (-21.0%) | 146,757 (-21.0%) |
| Transfer MB/s | 8.70 (-8.2%) | 4.41 (-61.9%) | 2.63 (-48.8%) | 3.76 (-22.8%) | 4.32 (-22.0%) |
| Latency Avg ms | 10.28 (+7.0%) | 38.30 (+164.0%) | 31.34 (+91.7%) | 24.16 (+27.0%) | 27.89 (+26.4%) |
| Latency Stdev ms | 2.35 (+9.3%) | 10.38 (+228.5%) | 11.60 (+141.7%) | 3.95 (+49.6%) | 10.03 (+33.4%) |
| Latency P50 ms | 10.06 (+6.5%) | 35.62 (+150.5%) | 29.01 (+84.2%) | 24.27 (+27.6%) | 27.04 (+29.9%) |
| Latency P75 ms | 11.63 (+6.9%) | 38.44 (+138.8%) | 37.29 (+97.1%) | 26.87 (+29.3%) | 34.47 (+33.8%) |
| Latency P90 ms | 13.32 (+7.8%) | 42.13 (+131.0%) | 47.00 (+109.1%) | 29.15 (+30.4%) | 40.98 (+26.1%) |
| Latency P99 ms | 16.97 (+8.4%) | 98.38 (+301.2%) | 67.32 (+115.1%) | 34.35 (+36.5%) | 55.00 (+24.4%) |
| Latency Max ms | 26.96 (+8.2%) | 115.23 (+204.0%) | 103.21 (+97.3%) | 50.82 (+36.2%) | 106.87 (+25.1%) |
| Non-2xx Responses (8s med) | 277,133 | 75,466 | 92,200 | 118,783 | 102,727 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 30,643.88 (-6.9%) | 7,718.52 (-66.9%) | 8,837.31 (-48.1%) | 14,050.44 (-22.1%) | 9,906.56 (-17.9%) |
| Pass 2 Requests (8s) | 245,621 (-7.0%) | 61,858 (-67.0%) | 70,799 (-48.3%) | 113,804 (-21.5%) | 79,443 (-18.1%) |
| Instructions / Request (Total) | 59,183.6 (-0.9%) | 411,772.1 (+225.6%) | 473,135.6 (+138.7%) | 205,090.5 (+34.8%) | 358,968.7 (+16.2%) |
| User Instructions / Req (`:u`) | 17,597.7 (-0.1%) | 343,342.7 (+338.2%) | 409,385.1 (+185.1%) | 145,576.4 (+45.2%) | 292,235.5 (+16.5%) |
| Kernel Instructions / Req (`:k`) | 41,359.7 (-0.3%) | 65,165.6 (+43.5%) | 64,691.5 (+17.5%) | 54,194.3 (+13.1%) | 63,330.1 (+9.7%) |
| Kernel Instruction Share (`:k` / Total) | 69.88% (+0.40 pp) | 15.83% (-20.07 pp) | 13.67% (-14.11 pp) | 26.42% (-5.07 pp) | 17.64% (-1.05 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 81.54% (-2.34 pp) | 25.81% (-22.78 pp) | 32.72% (-11.06 pp) | 31.40% (+0.11 pp) | 35.26% (-1.99 pp) |
| IPC (Insns / Cycle) | 0.513 (-3.0%) | 0.412 (-11.8%) | 0.645 (+31.9%) | 0.405 (+8.3%) | 0.572 (-8.9%) |
| Branch Miss % | 1.348% (+0.04 pp) | 2.815% (+1.06 pp) | 0.939% (-0.17 pp) | 2.761% (-0.80 pp) | 1.255% (-0.06 pp) |
| L1d Cache Miss % | 10.147% (-0.02 pp) | 10.670% (-1.94 pp) | 6.465% (-1.78 pp) | 10.219% (+0.49 pp) | 7.783% (+0.36 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.177% (-0.03 pp) | 0.975% (+0.46 pp) | 0.386% (+0.01 pp) | 0.557% (-0.03 pp) | 0.483% (+0.09 pp) |
| Perf Context Switches | 31,833 (-18.2%) | 1,881 (-68.7%) | 15,646 (-33.5%) | 2,940 (-7.1%) | 18,530 (-39.0%) |
| Perf CPU Migrations | 0 | 0 | 592 | 30 | 857 |
| Perf Page Faults | 2,918 (+150.0%) | 4,281 (-85.1%) | 15,581 (-1.5%) | 247 (-4.3%) | 22,248 (+135.7%) |
| Perf Task-Clock ms | 24,136.97 (+2.7%) | 30,271.83 (+5.2%) | 29,171.30 (-2.8%) | 29,583.11 (+0.9%) | 28,800.87 (+4.3%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 48,731.54 (-6.1%) | 12,752.00 (-62.0%) | 15,471.51 (-47.1%) | 20,385.77 (-21.0%) | 17,388.15 (-19.7%) |
| Pass 3 Requests (6s) | 293,193 (-6.2%) | 77,779 (-61.6%) | 93,067 (-47.3%) | 124,340 (-20.0%) | 106,038 (-18.9%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,457,463 (-7.6%) | 410,116 (-53.8%) | 625,889 (-46.2%) | 718,031 (-19.6%) | 730,997 (-20.3%) |
| Syscalls / Request | 4.971 (-1.4%) | 5.273 (+20.2%) | 6.725 (+2.0%) | 5.775 (+0.6%) | 6.894 (-1.7%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.280 (-14.4%) | 0.478 (+1305.9%) | 0.022 (-24.1%) | 0.079 (+11.3%) | 0.058 (-36.3%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.876 (-0.5%) | 1.900 (+9.7%) | 4.658 (+0.6%) | 0.000 | 4.659 (-1.0%) |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.876 (-0.5%) | 1.894 (+9.5%) | 1.910 (+0.4%) | 1.892 (+0.3%) | 1.917 (-0.4%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 2,335 (30.021/1k) | 2,673 (28.721/1k) | 54 (0.434/1k) | 8,526 (80.405/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 177 | 0 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 344,409 (1,174.7/1k) | 258,727 (3,326.4/1k) | 287,285 (3,086.9/1k) | 320,410 (2,576.9/1k) | 294,807 (2,780.2/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 11.25% (-0.82 pp) | 62.57% (+25.37 pp) | 54.73% (+11.60 pp) | 52.37% (-4.55 pp) | 53.48% (+3.02 pp) |
| Guest CPU Sys % (`/proc/stat`) | 25.11% (-1.77 pp) | 7.72% (-18.44 pp) | 11.46% (-8.12 pp) | 11.47% (-1.91 pp) | 13.23% (-2.04 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.34% (-1.92 pp) | 11.85% (-3.54 pp) | 10.48% (-5.14 pp) | 13.60% (+0.28 pp) | 13.49% (+2.30 pp) |
| Guest CPU Idle % (`/proc/stat`) | 35.57% (+5.25 pp) | 12.90% (+3.33 pp) | 17.18% (+4.76 pp) | 14.59% (+6.19 pp) | 13.30% (-2.72 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.721% (-0.74 pp) | 4.966% (-6.72 pp) | 6.133% (-3.11 pp) | 7.972% (-0.01 pp) | 6.495% (-0.55 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,730 / 55,470 (76.83%) | 74,560 / 23,200 (23.73%) | 68,880 / 27,420 (28.47%) | 65,390 / 31,140 (32.26%) | 64,170 / 31,630 (33.02%) |
| Worker CPU ms (`schedstat`) | 72,195.22 (+4.4%) | 97,766.95 (+2.1%) | 96,306.37 (+1.0%) | 96,530.90 (+0.6%) | 95,805.38 (+4.5%) |
| Aurora Front / Shadow CPU ms | 72,078.19 / 117.03 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 483,256 (-23.0%) | 10,190 (-3.7%) | 34,863 (+13.1%) | 12,145 (+34.0%) | 64,321 (-49.5%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,107,079 (-9.1%) | 1,418,605 (-49.4%) | 1,811,238 (-30.8%) | 2,127,193 (+1.1%) | 1,876,431 (-12.4%) |
| Worker Voluntary Csw Δ | 204,526 (-24.3%) | 1,874 (-9.2%) | 0 | 495 (+38.3%) | 0 |
| Worker Non-Voluntary Csw Δ | 2,123 (+29.8%) | 1,638 (-1.6%) | 0 | 67 | 0 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 4.894 | 4.015 | 4.884 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.009 | 2.008 | 0.000 | 2.012 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,343,908 (-11.7%) | 577,846 (-51.0%) | 713,832 (-35.3%) | 803,967 (-4.8%) | 757,211 (-17.5%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 542,270 (-9.4%) | 494,470 (-5.1%) | 520,633 (-10.7%) | 625,565 (-4.7%) | 491,815 (-9.9%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,712 / 23,193 / 1,360 | 38,885 / 4,184 / 4,160 | 35,710 / 6,446 / 1,943 | 47,748 / 3,917 / 1,333 | 33,997 / 13,694 / 1,453 |
| TCP `InSegs` / `OutSegs` Δ | 2,403,049 / 2,440,757 | 672,533 / 719,021 | 807,332 / 900,828 | 1,035,085 / 1,499,423 | 894,327 / 994,764 |
| TCP `RetransSegs` Δ | 0 | 46 | 8 | 8 | 12 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 69.41 (+9.7%) | 1,850.70 (+27.6%) | 322.79 (+47.0%) | 150.75 (+72.2%) | 168.45 (+69.1%) |
| Peak PSS MiB | 42.22 (+8.0%) | 1,725.81 (+26.0%) | 322.78 (+47.0%) | 148.52 (+74.0%) | 166.98 (+70.2%) |
| Peak VmSize MiB | 493.80 (+0.1%) | 14,974.43 (+6.8%) | 1,765.03 (+8.0%) | 3,285.91 (+0.0%) | 2,151.02 (-0.3%) |
| Open FDs | 604 (-4.4%) | 440 (-30.4%) | 447 (+29.9%) | 3,940 (+660.6%) | 382 (+13.0%) |
| Minor / Major Page Faults Δ | 0 / 0 | 80,699 / 0 | 138,319 / 0 | 1,017 / 0 | 149,853 / 0 |

### 4.2 OTLP/HTTP Push & Collector Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora | Kong | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|---:|
| **OTLP/HTTP Push & Collector Telemetry (:4318, Pass 1 Export Window, Separated from `:8080`)** | | | | | |
| Run ID | `p3-aurora-otlp-http-proto` | `p3-kong-otlp-http-proto` | `p3-traefik-otlp-http-proto` | `p3-envoy-otlp-http-proto` | `p3-krakend-otlp-http-proto` |
| Wire Transport & Codec | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, gzip) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) | HTTP/1.1 (`:4318`, `application/x-protobuf`, uncompressed) |
| Export Window Seconds | 28.12 | 27.25 | 27.94 | 27.35 | 26.93 |
| Collector Accepted Metric Points (`otelcol_receiver_accepted`) | 667 (23.7/s) | 24,502 (899.0/s) | 227,112 (8,128.4/s) | 62,383 (2,280.8/s) | 135,488 (5,031.6/s) |
| Collector Refused / Failed Metric Points | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Export Requests / Successful (`200` / `OK`) | 29 / 29 (1.031/s) | 4 / 4 (0.147/s) | 28 / 28 (1.002/s) | 27 / 27 (0.987/s) | 27 / 27 (1.003/s) |
| Avg Metric Points / Export Request | 23.0 | 6,125.5 | 8,111.1 | 2,310.5 | 5,018.1 |
| Collector HTTP Request Body Size (`http_server_request_body_size`, Total / per Push) | 88,763 B (3,060.8 B/push) | 6,791,812 B (1,697,953.0 B/push) | 3,125,000 B (111,607.1 B/push) | 7,695,534 B (285,019.8 B/push) | 65,212,497 B (2,415,277.7 B/push) |
| Wire RX Bytes on `:4318` (`iptables OTEL_ACCT_IN`) | 97,347 B (3.38 KB/s) | 6,849,247 B (245.42 KB/s) | 3,160,704 B (110.47 KB/s) | 7,759,017 B (277.03 KB/s) | 65,375,086 B (2,370.92 KB/s) |
| Wire RX Bytes / Push (`iptables` / Requests) | 3,356.8 B | 1,712,311.8 B | 112,882.3 B | 287,371.0 B | 2,421,299.5 B |
| Wire RX Packets / TX Bytes (`:4318`) | 87 pkts / 7,247 B | 757 pkts / 40,196 B | 356 pkts / 22,308 B | 821 pkts / 46,581 B | 2,683 pkts / 148,645 B |
| Collector Request Processing Time (Total / per Push) | 15.17 ms (0.523 ms) | 846.61 ms (211.653 ms) | 718.76 ms (25.670 ms) | 921.14 ms (34.116 ms) | 2,425.52 ms (89.834 ms) |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 11` | `0 / 0` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part A — Phase 3A):**
- **Cardinality & wire volume explosion**:
  - `Aurora` (`667` pts, `88,763 B` body, `3.38 KB/s` wire): status-slot aggregation kept RSS at `69.41 MiB` (`+9.7%` vs `P1`) and `insns/req` at `59,183.6` (`-0.9%` vs `P1`), with `0` futex and `0` memory-alloc syscalls.
  - `Kong` (`24,502` pts across `4` pushes, `6.79 MB` body = `1,697,953.0 B/push`, `245.42 KB/s` wire): `128m` `otel_metrics` shared dict prevented out-of-memory drops (`0` `no_memory`); `user_insns_per_req` rose to `343,342.7` (`+338.2%` vs `P1`), `futex` rose to `2,335`, RSS reached `1,850.70 MiB` (`+27.6%`), and `P99` reached `98.38 ms` (`+301.2%`).
  - `Traefik` (`227,112` pts across `28` pushes): Go OTel SDK emitted `8,111.1 pts/push` with `Content-Encoding: gzip`, producing `3,125,000 B` HTTP body (`111,607.1 B/push`) and `3,160,704 B` wire RX (`110.47 KB/s`), driving `user_insns_per_req` to `409,385.1` (`+185.1%` vs `P1`) and `RPS` to `16,263.96` (`-47.8%`).
  - `Envoy` (`62,383` pts across `27` pushes, `7.70 MB` body = `285,019.8 B/push`, `277.03 KB/s` wire): Open FDs rose to `3,940`, RSS to `150.75 MiB` (`+72.2%`), and RPS dropped `-21.7%`.
  - `KrakenD` (`135,488` pts across `27` pushes, `65.21 MB` body = `2,415,277.7 B/push`, `2,370.92 KB/s` wire): large uncompressed HTTP protobuf batches required `2,683` inbound packets and `2,425.52 ms` cumulative collector HTTP handler time (`89.834 ms/push`). Note `KrakenD` measured slightly higher Pass 1 RPS in `P3A` (`18,271.16`, `min..max 17,939..18,321`) than `P2` (`17,073.32`), accompanied by lower `futex` calls (`8,526` vs `13,708` in `P2`) and lower total `insns/req` (`358,968.7` vs `402,615.6`).

---

## 5. Part A — Phase 3B: OTLP/HTTP Collector Stall (`2000ms ± 500ms` Delay, `30%` Loss on `:4318`)

During this `8s` window (`1.5s` after mutating Band `1:4`), only `:4318` OTLP traffic experiences severe packet delay/loss while `:8080` and `:8081` keep their normal shaping.

### 5.1 Main Dataplane Traffic (`:8080`) & Kernel Impact During Collector Stall

| Metric | Aurora | Kong | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Traffic (`:8080`, 8s, `wrk -t4 -c512`) During OTLP Collector Stall (Band `1:4` `2000ms ± 500ms, loss 30%`)** | | | | | |
| Run ID | `p3-aurora-otlp-http-proto` | `p3-kong-otlp-http-proto` | `p3-traefik-otlp-http-proto` | `p3-envoy-otlp-http-proto` | `p3-krakend-otlp-http-proto` |
| Front RPS | 49,756.46 (P1: -5.9%, P3A: +0.7%) | 13,224.34 (P1: -62.3%, P3A: -1.7%) | 16,648.19 (P1: -46.6%, P3A: +2.4%) | 21,164.41 (P1: -20.9%, P3A: +1.0%) | 19,353.17 (P1: -16.3%, P3A: +5.9%) |
| Front Requests (8s) | 398,920 | 105,921 | 133,395 | 171,408 | 156,767 |
| Front Transfer MB/s | 8.76 (P1: -7.6%, P3A: +0.7%) | 4.33 (P1: -62.6%, P3A: -1.8%) | 2.69 (P1: -47.7%, P3A: +2.3%) | 3.80 (P1: -22.0%, P3A: +1.1%) | 4.57 (P1: -17.5%, P3A: +5.8%) |
| Front Avg ms | 10.20 (P1: +6.1%, P3A: -0.8%) | 39.16 (P1: +169.9%, P3A: +2.2%) | 30.71 (P1: +87.8%, P3A: -2.0%) | 23.91 (P1: +25.7%, P3A: -1.0%) | 26.16 (P1: +18.5%, P3A: -6.2%) |
| Front Stdev ms | 2.30 (P1: +7.0%, P3A: -2.1%) | 13.02 (P1: +312.0%, P3A: +25.4%) | 11.19 (P1: +133.1%, P3A: -3.5%) | 3.93 (P1: +48.9%, P3A: -0.5%) | 9.43 (P1: +25.4%, P3A: -6.0%) |
| Front P50 ms | 10.00 (P1: +5.8%, P3A: -0.6%) | 36.30 (P1: +155.3%, P3A: +1.9%) | 28.39 (P1: +80.3%, P3A: -2.1%) | 23.92 (P1: +25.8%, P3A: -1.4%) | 24.92 (P1: +19.7%, P3A: -7.8%) |
| Front P75 ms | 11.54 (P1: +6.1%, P3A: -0.8%) | 40.70 (P1: +152.8%, P3A: +5.9%) | 36.21 (P1: +91.4%, P3A: -2.9%) | 26.33 (P1: +26.7%, P3A: -2.0%) | 32.40 (P1: +25.8%, P3A: -6.0%) |
| Front P90 ms | 13.17 (P1: +6.6%, P3A: -1.1%) | 47.36 (P1: +159.6%, P3A: +12.4%) | 46.24 (P1: +105.7%, P3A: -1.6%) | 28.62 (P1: +28.0%, P3A: -1.8%) | 39.19 (P1: +20.5%, P3A: -4.4%) |
| Front P99 ms | 16.74 (P1: +6.9%, P3A: -1.4%) | 103.30 (P1: +321.3%, P3A: +5.0%) | 65.45 (P1: +109.2%, P3A: -2.8%) | 33.54 (P1: +33.3%, P3A: -2.4%) | 50.87 (P1: +15.0%, P3A: -7.5%) |
| Front Max ms | 28.59 (P1: +14.8%, P3A: +6.0%) | 156.38 (P1: +312.5%, P3A: +35.7%) | 97.73 (P1: +86.8%, P3A: -5.3%) | 61.63 (P1: +65.2%, P3A: +21.3%) | 69.35 (P1: -18.8%, P3A: -35.1%) |
| Front Non-2xx (8s) | 279,239 | 74,136 | 93,364 | 119,983 | 109,734 |
| Front Socket Errors | `0` | `0` | `0` | `0` | `0` |
| **Kernel & OS Impact During OTLP Collector Stall (8s Window)** | | | | | |
| Stall Peak RSS MiB | 69.89 (P1: +10.4%, P3A: +0.7%) | 1,906.95 (P1: +31.5%, P3A: +3.0%) | 338.27 (P1: +54.0%, P3A: +4.8%) | 154.32 (P1: +76.3%, P3A: +2.4%) | 203.98 (P1: +104.8%, P3A: +21.1%) |
| Worker CPU ms (8s) | 24,133.31 | 32,577.01 | 31,979.76 | 32,230.24 | 31,792.37 |
| Aurora Front / Shadow CPU ms (8s) | 24,100.01 / 33.30 | N/A | N/A | N/A | N/A |
| Guest CPU User % / Sys % / SoftIRQ % | 11.1% / 25.7% / 16.2% | 61.4% / 7.0% / 7.5% | 49.9% / 10.5% / 9.4% | 47.2% / 9.7% / 11.5% | 46.3% / 12.1% / 9.8% |
| Stall Guest Steal (`%st`) | 11.435% (P1: -1.03 pp, P3A: -0.29 pp) | 4.525% (P1: -7.16 pp, P3A: -0.44 pp) | 5.639% (P1: -3.60 pp, P3A: -0.49 pp) | 7.057% (P1: -0.92 pp, P3A: -0.92 pp) | 5.892% (P1: -1.15 pp, P3A: -0.60 pp) |
| Stall `NET_RX` / `NET_TX` SoftIRQs Δ (8s) | 443,625 / 179,757 | 192,409 / 168,079 | 239,337 / 172,042 | 270,990 / 211,146 | 262,632 / 169,528 |
| Stall Voluntary / NonVol Csw Δ (8s) | 66,272 / 682 | 588 / 500 | 0 / 0 | 227 / 26 | 0 / 0 |
| Stall VFS `syscr` / `syscw` Δ (8s) | 0 / 799,610 | 0 / 212,779 | 652,202 / 267,828 | 688,213 / 62 | 764,739 / 314,640 |
| Stall TCP `RetransSegs` Δ (8s) | 3 | 22 | 13 | 4 | 9 |

### 5.2 OTLP/HTTP Push & Collector Telemetry During Collector Stall (`:4318`)

| Metric | Aurora | Kong | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|---:|
| **OTLP Push & Collector Delivery During Collector Stall (`:4318`, 8s Fault Window)** | | | | | |
| Run ID | `p3-aurora-otlp-http-proto` | `p3-kong-otlp-http-proto` | `p3-traefik-otlp-http-proto` | `p3-envoy-otlp-http-proto` | `p3-krakend-otlp-http-proto` |
| Stall Window Seconds | 8.94 | 8.92 | 8.94 | 9.20 | 9.41 |
| Collector Accepted Metric Points (8s Stall) | 62 | 0 | 0 | 713 | 0 |
| Collector Refused / Failed Metric Points (8s Stall) | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Export Requests / Successful During Stall | 3 / 3 | 0 / 0 | 0 / 0 | 1 / 1 | 0 / 0 |
| Wire RX Bytes / Packets on `:4318` During Stall | 10,820 B / 28 pkts | 38,970 B / 22 pkts | 47,064 B / 14 pkts | 57,344 B / 24 pkts | 26,688 B / 12 pkts |
| Wire TX Bytes on `:4318` During Stall | 2,044 B | 1,564 B | 868 B | 2,025 B | 856 B |
| New Gateway Error/Timeout Log Lines During Stall | 0 | 17 | 0 | 12 | 0 |

**Sources of Measurement Variance / Error (Part A — Phase 3B):**
- **Dataplane isolation under collector stall**: All five gateways decoupled OTLP HTTP flushing from request-serving workers cleanly enough that frontline `:8080` RPS stayed within `-1.7%` (`Kong`, `13,224.34`) to `+5.9%` (`KrakenD`, `19,353.17`) of their `P3A` rates (with `%st` dropping `0.29`–`0.60 pp` on `Envoy`/`Traefik`/`KrakenD` during stalled background serialization).
- **Collector delivery & log errors under `2s` delay + `30%` loss**: `Aurora` delivered `3` HTTP pushes (`62` points, `0` new errors, shadow CPU `33.30 ms`); `Envoy` delivered `1` push (`713` points) and logged `12` `503`/upstream timeout errors (`otlp_http_impl`); `Kong` delivered `0` pushes (`17` new `queue.lua` timeout / license log lines) while RSS grew to `1,906.95 MiB`; `Traefik` and `KrakenD` timed out background HTTP exports with `0` accepted points (`338.27 MiB` and `203.98 MiB` RSS) and suppressed error logging at `level=ERROR`.

---

# Part B — OTLP/gRPC Protobuf (`:4317`, HTTP/2 `MetricsService/Export`)

## 6. Part B — Phase 2: Normal Production OTLP/gRPC Protobuf (10 Routes, `1s` Push)

Target: `/tmp/wrk_p2_10r.lua` across 10 routes (`95% 200`, `2% 404`, `1% 401`, `1% 429`, `1% 502`) pushing via HTTP/2 gRPC to `192.168.122.20:4317`.

### 6.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | |
| Run ID | `p2-aurora-otlp-grpc-proto` | `p2-traefik-otlp-grpc-proto` | `p2-envoy-otlp-grpc-proto` | `p2-krakend-otlp-grpc-proto` |
| Routes Configured | 10 | 10 | 10 | 10 |
| Med RPS | 50,055.25 (-5.3%) | 18,674.75 (-40.1%) | 23,501.48 (-12.1%) | 17,009.74 (-26.5%) |
| Min..Max RPS (3 runs) | 49,719.92..51,140.26 | 18,498.58..19,276.78 | 23,117.71..23,791.71 | 16,700.60..17,230.51 |
| Med Requests (8s) | 401,512 (-5.4%) | 149,961 (-40.1%) | 188,550 (-12.3%) | 136,460 (-26.5%) |
| Transfer MB/s | 8.42 (-11.2%) | 2.88 (-44.0%) | 4.03 (-17.2%) | 3.88 (-30.0%) |
| Latency Avg ms | 10.13 (+5.4%) | 27.29 (+66.9%) | 21.68 (+14.0%) | 30.00 (+35.9%) |
| Latency Stdev ms | 2.29 (+6.5%) | 8.97 (+86.9%) | 3.83 (+45.1%) | 10.82 (+43.9%) |
| Latency P50 ms | 9.93 (+5.1%) | 26.05 (+65.4%) | 21.44 (+12.7%) | 28.07 (+34.8%) |
| Latency P75 ms | 11.47 (+5.4%) | 32.03 (+69.3%) | 23.82 (+14.6%) | 35.99 (+39.7%) |
| Latency P90 ms | 13.11 (+6.1%) | 39.39 (+75.2%) | 26.14 (+16.9%) | 44.58 (+37.1%) |
| Latency P99 ms | 16.64 (+6.3%) | 53.94 (+72.4%) | 32.58 (+29.4%) | 64.14 (+45.0%) |
| Latency Max ms | 25.46 (+2.2%) | 81.56 (+55.9%) | 54.83 (+47.0%) | 116.94 (+36.9%) |
| Non-2xx Responses (8s med) | 20,064 | 7,490 | 9,418 | 6,814 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | |
| Pass 2 RPS | 30,981.88 (-5.8%) | 9,804.97 (-42.5%) | 15,812.90 (-12.4%) | 9,150.24 (-24.1%) |
| Pass 2 Requests (8s) | 248,560 (-5.9%) | 78,716 (-42.6%) | 126,726 (-12.5%) | 73,404 (-24.3%) |
| Instructions / Request (Total) | 58,105.5 (-2.7%) | 354,713.6 (+78.9%) | 158,925.7 (+4.5%) | 399,623.1 (+29.4%) |
| User Instructions / Req (`:u`) | 17,084.2 (-3.0%) | 292,186.6 (+103.5%) | 102,255.2 (+2.0%) | 333,387.1 (+32.9%) |
| Kernel Instructions / Req (`:k`) | 40,574.2 (-2.2%) | 62,122.6 (+12.8%) | 52,493.0 (+9.6%) | 63,218.9 (+9.5%) |
| Kernel Instruction Share (`:k` / Total) | 69.83% (+0.35 pp) | 17.51% (-10.27 pp) | 33.03% (+1.54 pp) | 15.82% (-2.87 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 81.30% (-2.58 pp) | 36.55% (-7.23 pp) | 32.77% (+1.48 pp) | 33.95% (-3.30 pp) |
| IPC (Insns / Cycle) | 0.514 (-2.8%) | 0.593 (+21.3%) | 0.358 (-4.3%) | 0.629 (+0.2%) |
| Branch Miss % | 1.309% (+0.00 pp) | 1.070% (-0.04 pp) | 3.480% (-0.08 pp) | 1.374% (+0.06 pp) |
| L1d Cache Miss % | 10.078% (-0.09 pp) | 6.873% (-1.37 pp) | 10.061% (+0.33 pp) | 7.150% (-0.27 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.209% (+0.01 pp) | 0.377% (-0.00 pp) | 0.657% (+0.07 pp) | 0.398% (+0.01 pp) |
| Perf Context Switches | 31,354 (-19.5%) | 22,515 (-4.3%) | 3,319 (+4.9%) | 25,883 (-14.7%) |
| Perf CPU Migrations | 0 | 828 | 31 | 1,409 |
| Perf Page Faults | 107 (-90.8%) | 15,727 (-0.6%) | 1,726 (+569.0%) | 8,433 (-10.6%) |
| Perf Task-Clock ms | 23,938.59 (+1.8%) | 28,817.98 (-4.0%) | 29,188.09 (-0.4%) | 28,015.79 (+1.5%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | |
| Pass 3 RPS | 48,680.27 (-6.2%) | 18,131.93 (-38.0%) | 22,520.32 (-12.7%) | 16,562.78 (-23.6%) |
| Pass 3 Requests (6s) | 293,158 (-6.2%) | 109,302 (-38.1%) | 135,643 (-12.8%) | 99,742 (-23.7%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,550,617 (-1.7%) | 768,307 (-34.0%) | 824,845 (-7.6%) | 698,274 (-23.8%) |
| Syscalls / Request | 5.289 (+4.9%) | 7.029 (+6.6%) | 6.081 (+5.9%) | 7.001 (-0.2%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.292 (-10.7%) | 0.026 (-10.3%) | 0.068 (-4.2%) | 0.071 (-22.0%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.995 (+5.8%) | 4.872 (+5.2%) | 0.000 | 4.670 (-0.7%) |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.997 (+5.9%) | 2.004 (+5.4%) | 1.999 (+5.9%) | 1.912 (-0.6%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 3,324 (30.411/1k) | 90 (0.664/1k) | 13,703 (137.384/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 0 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 366,720 (1,250.9/1k) | 319,126 (2,919.7/1k) | 354,966 (2,616.9/1k) | 286,148 (2,868.9/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | |
| Guest CPU User % (`/proc/stat`) | 11.14% (-0.93 pp) | 52.86% (+9.73 pp) | 46.94% (-9.98 pp) | 52.39% (+1.93 pp) |
| Guest CPU Sys % (`/proc/stat`) | 26.03% (-0.86 pp) | 13.07% (-6.51 pp) | 11.83% (-1.56 pp) | 12.14% (-3.14 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.43% (-1.83 pp) | 11.72% (-3.91 pp) | 15.37% (+2.05 pp) | 10.50% (-0.70 pp) |
| Guest CPU Idle % (`/proc/stat`) | 34.82% (+4.50 pp) | 15.56% (+3.14 pp) | 18.09% (+9.69 pp) | 18.98% (+2.96 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.585% (-0.88 pp) | 6.787% (-2.45 pp) | 7.775% (-0.20 pp) | 5.988% (-1.06 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,230 / 55,980 (77.52%) | 65,230 / 30,360 (31.76%) | 60,740 / 34,870 (36.47%) | 65,350 / 27,560 (29.66%) |
| Worker CPU ms (`schedstat`) | 72,228.18 (+4.5%) | 95,593.04 (+0.3%) | 95,615.97 (-0.3%) | 92,919.24 (+1.4%) |
| Aurora Front / Shadow CPU ms | 72,109.27 / 118.91 | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 478,052 (-23.8%) | 31,819 (+3.3%) | 14,809 (+63.4%) | 94,625 (-25.7%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,110,376 (-9.0%) | 1,871,781 (-28.5%) | 2,113,633 (+0.5%) | 1,794,957 (-16.2%) |
| Worker Voluntary Csw Δ | 200,787 (-25.7%) | 0 | 515 (+43.9%) | 0 |
| Worker Non-Voluntary Csw Δ | 2,085 (+27.4%) | 0 | 4 | 0 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 4.882 | 4.014 | 4.912 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.007 | 0.000 | 2.008 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,337,802 (-12.1%) | 770,387 (-30.1%) | 799,833 (-5.3%) | 741,220 (-19.2%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 539,455 (-9.9%) | 521,426 (-10.5%) | 597,276 (-9.0%) | 487,134 (-10.8%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,710 / 21,421 / 1,490 | 28,455 / 7,651 / 1,768 | 40,018 / 4,311 / 1,955 | 37,907 / 19,148 / 1,688 |
| TCP `InSegs` / `OutSegs` Δ | 2,433,724 / 2,472,478 | 920,453 / 959,587 | 1,141,030 / 1,517,912 | 833,930 / 923,952 |
| TCP `RetransSegs` Δ | 0 | 1 | 0 | 4 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 68.87 (+8.8%) | 248.30 (+13.1%) | 137.57 (+57.1%) | 111.82 (+12.3%) |
| Peak PSS MiB | 42.22 (+8.0%) | 248.29 (+13.1%) | 135.39 (+58.6%) | 110.36 (+12.5%) |
| Peak VmSize MiB | 493.29 (-0.0%) | 1,634.42 (+0.0%) | 3,285.91 (+0.0%) | 2,085.23 (-3.3%) |
| Open FDs | 601 (-4.9%) | 280 (-18.6%) | 3,605 (+595.9%) | 189 (-44.1%) |
| Minor / Major Page Faults Δ | 0 / 0 | 41,579 / 0 | 1,391 / 0 | 66,830 / 0 |

### 6.2 OTLP/gRPC Push & Collector Telemetry (`:4317`, Separated from `:8080`)

| Metric | Aurora | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|
| **OTLP/gRPC Push & Collector Telemetry (:4317, Pass 1 Export Window, Separated from `:8080`)** | | | | |
| Run ID | `p2-aurora-otlp-grpc-proto` | `p2-traefik-otlp-grpc-proto` | `p2-envoy-otlp-grpc-proto` | `p2-krakend-otlp-grpc-proto` |
| Wire Transport & Codec | HTTP/2 gRPC (`:4317`, `application/grpc`, uncompressed) | HTTP/2 gRPC (`:4317`, `application/grpc`, gzip) | HTTP/2 gRPC (`:4317`, `application/grpc`, uncompressed) | HTTP/2 gRPC (`:4317`, `application/grpc`, uncompressed) |
| Export Window Seconds | 27.87 | 27.07 | 27.44 | 27.85 |
| Collector Accepted Metric Points (`otelcol_receiver_accepted`) | 529 (19.0/s) | 7,752 (286.3/s) | 11,660 (424.9/s) | 4,016 (144.2/s) |
| Collector Refused / Failed Metric Points | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Export Requests / Successful (`200` / `OK`) | 28 / 28 (1.005/s) | 27 / 27 (0.997/s) | 27 / 27 (0.984/s) | 28 / 28 (1.005/s) |
| Avg Metric Points / Export Request | 18.9 | 287.1 | 431.9 | 143.4 |
| Wire RX Bytes on `:4317` (`iptables OTEL_ACCT_IN`) | 83,893 B (2.94 KB/s) | 201,823 B (7.28 KB/s) | 1,440,422 B (51.26 KB/s) | 1,967,862 B (69.00 KB/s) |
| Wire RX Bytes / Push (`iptables` / Requests) | 2,996.2 B | 7,474.9 B | 53,349.0 B | 70,280.8 B |
| Wire RX Packets / TX Bytes (`:4317`) | 108 pkts / 8,804 B | 149 pkts / 9,013 B | 273 pkts / 18,659 B | 367 pkts / 23,302 B |
| Collector Request Processing Time (Total / per Push) | 10.13 ms (0.362 ms) | 41.31 ms (1.530 ms) | 193.65 ms (7.172 ms) | 242.57 ms (8.663 ms) |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 0` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part B — Phase 2):**
- **HTTP/2 gRPC vs HTTP/1.1 framing overhead**: Every gateway matched its OTLP/HTTP Protobuf point rate over gRPC (`Aurora` `529` pts / `2.94 KB/s`, `Traefik` `7,752` pts / `7.28 KB/s`, `Envoy` `11,660` pts / `51.26 KB/s`, `KrakenD` `4,016` pts / `69.00 KB/s`), with small HTTP/2 header/SETTINGS/WINDOW_UPDATE packet overhead (`108` vs `81` RX packets for Aurora; `149` vs `108` for Traefik). `Envoy` Pass 1 RPS shifted from `24,319.26` (`HTTP`) to `23,501.48` (`gRPC`, `-12.1%` vs `P1`).
- **Telemetry scope note**: `otelcol_receiver` `:8888` internal metrics do not expose decompressed gRPC body byte counters (`rpc_server_call_duration_count/sum` and exact `iptables` `:4317` wire byte/packet counters are reported instead).

---

## 7. Part B — Phase 3A: High-Cardinality OTLP/gRPC Protobuf Stress (500 Routes × 10 Statuses)

Target: `/tmp/wrk_p3_500r.lua` cycling all `5,000` `(route, status)` combinations pushing via HTTP/2 gRPC to `:4317`.

### 7.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | |
| Run ID | `p3-aurora-otlp-grpc-proto` | `p3-traefik-otlp-grpc-proto` | `p3-envoy-otlp-grpc-proto` | `p3-krakend-otlp-grpc-proto` |
| Routes Configured | 500 | 500 | 500 | 500 |
| Med RPS | 48,885.44 (-7.5%) | 15,808.56 (-49.3%) | 20,937.00 (-21.7%) | 18,284.27 (-20.9%) |
| Min..Max RPS (3 runs) | 48,759.91..49,411.40 | 15,806.74..16,280.77 | 20,817.98..21,898.32 | 18,084.90..18,805.99 |
| Med Requests (8s) | 392,673 (-7.5%) | 126,709 (-49.4%) | 168,073 (-21.8%) | 146,449 (-21.1%) |
| Transfer MB/s | 8.61 (-9.2%) | 2.56 (-50.2%) | 3.76 (-22.8%) | 4.32 (-22.0%) |
| Latency Avg ms | 10.36 (+7.8%) | 32.31 (+97.6%) | 24.31 (+27.8%) | 27.92 (+26.5%) |
| Latency Stdev ms | 2.37 (+10.2%) | 11.81 (+146.0%) | 3.98 (+50.8%) | 9.64 (+28.2%) |
| Latency P50 ms | 10.15 (+7.4%) | 29.93 (+90.0%) | 24.19 (+27.2%) | 27.23 (+30.8%) |
| Latency P75 ms | 11.72 (+7.7%) | 38.45 (+103.2%) | 26.64 (+28.2%) | 34.41 (+33.6%) |
| Latency P90 ms | 13.38 (+8.3%) | 48.16 (+114.2%) | 28.85 (+29.0%) | 40.65 (+25.0%) |
| Latency P99 ms | 17.18 (+9.7%) | 68.20 (+118.0%) | 34.42 (+36.8%) | 52.81 (+19.4%) |
| Latency Max ms | 30.84 (+23.8%) | 112.20 (+114.4%) | 54.30 (+45.5%) | 102.92 (+20.5%) |
| Non-2xx Responses (8s med) | 274,873 | 88,693 | 117,652 | 102,504 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | |
| Pass 2 RPS | 30,428.11 (-7.5%) | 7,989.85 (-53.1%) | 14,369.47 (-20.4%) | 9,328.63 (-22.7%) |
| Pass 2 Requests (8s) | 246,476 (-6.7%) | 64,029 (-53.3%) | 115,144 (-20.5%) | 74,772 (-22.9%) |
| Instructions / Request (Total) | 59,903.1 (+0.3%) | 484,948.4 (+144.6%) | 205,927.8 (+35.4%) | 360,484.3 (+16.7%) |
| User Instructions / Req (`:u`) | 17,722.2 (+0.6%) | 414,738.2 (+188.8%) | 146,952.9 (+46.5%) | 298,578.0 (+19.1%) |
| Kernel Instructions / Req (`:k`) | 41,548.7 (+0.1%) | 67,756.0 (+23.0%) | 54,051.7 (+12.8%) | 64,038.8 (+10.9%) |
| Kernel Instruction Share (`:k` / Total) | 69.36% (-0.12 pp) | 13.97% (-13.81 pp) | 26.25% (-5.24 pp) | 17.76% (-0.93 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 81.64% (-2.24 pp) | 33.45% (-10.33 pp) | 31.32% (+0.03 pp) | 35.29% (-1.96 pp) |
| IPC (Insns / Cycle) | 0.512 (-3.2%) | 0.648 (+32.5%) | 0.413 (+10.4%) | 0.576 (-8.3%) |
| Branch Miss % | 1.351% (+0.04 pp) | 0.982% (-0.12 pp) | 2.738% (-0.82 pp) | 1.270% (-0.04 pp) |
| L1d Cache Miss % | 10.198% (+0.04 pp) | 6.512% (-1.73 pp) | 10.208% (+0.47 pp) | 7.715% (+0.29 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.196% (-0.01 pp) | 0.403% (+0.02 pp) | 0.536% (-0.05 pp) | 0.470% (+0.08 pp) |
| Perf Context Switches | 31,706 (-18.6%) | 26,319 (+11.8%) | 3,048 (-3.6%) | 24,668 (-18.7%) |
| Perf CPU Migrations | 0 | 886 | 24 | 964 |
| Perf Page Faults | 7,584 (+549.9%) | 20,638 (+30.5%) | 306 (+18.6%) | 28,222 (+199.0%) |
| Perf Task-Clock ms | 24,382.93 (+3.7%) | 28,911.14 (-3.7%) | 29,286.69 (-0.1%) | 28,379.60 (+2.8%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | |
| Pass 3 RPS | 47,920.92 (-7.7%) | 14,951.53 (-48.9%) | 20,523.70 (-20.4%) | 17,582.12 (-18.8%) |
| Pass 3 Requests (6s) | 292,081 (-6.6%) | 89,924 (-49.0%) | 123,459 (-20.6%) | 107,237 (-18.0%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,451,733 (-7.9%) | 615,780 (-47.1%) | 706,052 (-20.9%) | 728,617 (-20.5%) |
| Syscalls / Request | 4.970 (-1.5%) | 6.848 (+3.9%) | 5.719 (-0.4%) | 6.794 (-3.1%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.287 (-12.2%) | 0.024 (-17.2%) | 0.064 (-9.9%) | 0.044 (-51.6%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.872 (-0.7%) | 4.723 (+2.0%) | 0.000 | 4.611 (-2.0%) |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.872 (-0.7%) | 1.937 (+1.8%) | 1.881 (-0.3%) | 1.897 (-1.4%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 2,613 (29.058/1k) | 60 (0.486/1k) | 8,931 (83.283/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 6 | 0 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 343,322 (1,175.4/1k) | 289,507 (3,219.5/1k) | 320,768 (2,598.2/1k) | 296,053 (2,760.7/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | |
| Guest CPU User % (`/proc/stat`) | 11.58% (-0.49 pp) | 53.77% (+10.64 pp) | 50.75% (-6.17 pp) | 52.12% (+1.66 pp) |
| Guest CPU Sys % (`/proc/stat`) | 25.52% (-1.37 pp) | 11.33% (-8.25 pp) | 10.80% (-2.59 pp) | 12.88% (-2.39 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.55% (-1.72 pp) | 11.95% (-3.67 pp) | 13.31% (-0.01 pp) | 12.15% (+0.95 pp) |
| Guest CPU Idle % (`/proc/stat`) | 34.63% (+4.31 pp) | 16.96% (+4.54 pp) | 17.44% (+9.04 pp) | 16.57% (+0.56 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.727% (-0.74 pp) | 5.981% (-3.26 pp) | 7.707% (-0.27 pp) | 6.269% (-0.78 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,900 / 55,270 (76.58%) | 67,060 / 28,830 (30.07%) | 65,240 / 30,830 (32.09%) | 64,830 / 30,710 (32.14%) |
| Worker CPU ms (`schedstat`) | 72,176.22 (+4.4%) | 95,890.81 (+0.6%) | 96,060.84 (+0.1%) | 95,536.87 (+4.2%) |
| Aurora Front / Shadow CPU ms | 72,054.32 / 121.90 | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 464,905 (-25.9%) | 32,440 (+5.3%) | 10,579 (+16.7%) | 63,564 (-50.1%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,062,941 (-10.4%) | 1,767,153 (-32.5%) | 2,112,413 (+0.4%) | 1,879,240 (-12.3%) |
| Worker Voluntary Csw Δ | 196,876 (-27.1%) | 0 | 612 (+70.9%) | 0 |
| Worker Non-Voluntary Csw Δ | 2,186 (+33.6%) | 0 | 66 | 0 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 4.895 | 4.015 | 4.882 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.009 | 0.000 | 2.012 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,325,309 (-12.9%) | 685,157 (-37.9%) | 787,688 (-6.7%) | 743,902 (-19.0%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 536,876 (-10.3%) | 505,059 (-13.3%) | 611,561 (-6.9%) | 497,351 (-8.9%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,790 / 18,220 / 1,875 | 37,722 / 6,597 / 1,798 | 45,529 / 3,819 / 1,535 | 32,890 / 13,211 / 1,898 |
| TCP `InSegs` / `OutSegs` Δ | 2,378,158 / 2,416,161 | 785,101 / 891,168 | 1,032,817 / 1,514,518 | 900,649 / 998,848 |
| TCP `RetransSegs` Δ | 0 | 27 | 22 | 2 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 70.14 (+10.8%) | 302.97 (+38.0%) | 164.67 (+88.1%) | 177.52 (+78.3%) |
| Peak PSS MiB | 42.47 (+8.6%) | 302.96 (+38.0%) | 162.49 (+90.3%) | 176.05 (+79.4%) |
| Peak VmSize MiB | 493.28 (-0.0%) | 1,700.71 (+4.1%) | 3,285.91 (+0.0%) | 2,287.26 (+6.0%) |
| Open FDs | 593 (-6.2%) | 360 (+4.7%) | 4,826 (+831.7%) | 310 (-8.3%) |
| Minor / Major Page Faults Δ | 191 / 0 | 201,890 / 0 | 499 / 0 | 172,911 / 0 |

### 7.2 OTLP/gRPC Push & Collector Telemetry (`:4317`, Separated from `:8080`)

| Metric | Aurora | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|
| **OTLP/gRPC Push & Collector Telemetry (:4317, Pass 1 Export Window, Separated from `:8080`)** | | | | |
| Run ID | `p3-aurora-otlp-grpc-proto` | `p3-traefik-otlp-grpc-proto` | `p3-envoy-otlp-grpc-proto` | `p3-krakend-otlp-grpc-proto` |
| Wire Transport & Codec | HTTP/2 gRPC (`:4317`, `application/grpc`, uncompressed) | HTTP/2 gRPC (`:4317`, `application/grpc`, gzip) | HTTP/2 gRPC (`:4317`, `application/grpc`, uncompressed) | HTTP/2 gRPC (`:4317`, `application/grpc`, uncompressed) |
| Export Window Seconds | 27.37 | 27.68 | 27.49 | 27.57 |
| Collector Accepted Metric Points (`otelcol_receiver_accepted`) | 649 (23.7/s) | 227,102 (8,205.4/s) | 63,670 (2,316.2/s) | 142,294 (5,160.4/s) |
| Collector Refused / Failed Metric Points | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Export Requests / Successful (`200` / `OK`) | 27 / 27 (0.986/s) | 28 / 28 (1.012/s) | 28 / 28 (1.019/s) | 28 / 28 (1.015/s) |
| Avg Metric Points / Export Request | 24.0 | 8,110.8 | 2,273.9 | 5,081.9 |
| Wire RX Bytes on `:4317` (`iptables OTEL_ACCT_IN`) | 92,715 B (3.31 KB/s) | 3,202,726 B (113.01 KB/s) | 7,869,390 B (279.56 KB/s) | 68,734,122 B (2,434.28 KB/s) |
| Wire RX Bytes / Push (`iptables` / Requests) | 3,433.9 B | 114,383.1 B | 281,049.6 B | 2,454,790.1 B |
| Wire RX Packets / TX Bytes (`:4317`) | 99 pkts / 8,260 B | 561 pkts / 34,100 B | 608 pkts / 39,596 B | 2,083 pkts / 122,916 B |
| Collector Request Processing Time (Total / per Push) | 25.25 ms (0.935 ms) | 1,831.08 ms (65.396 ms) | 578.88 ms (20.674 ms) | 1,933.42 ms (69.051 ms) |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 0` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part B — Phase 3A):**
- **gRPC high-cardinality scaling**:
  - `Aurora` (`649` pts across `27` gRPC RPCs, `3,433.9 B/RPC`, `3.31 KB/s` wire, `0.935 ms/RPC` collector proc): RSS `70.14 MiB` (`+10.8%` vs `P1`), `insns/req` `59,903.1` (`+0.3%`), `0` futex, RPS `48,885.44` (`-7.5%`).
  - `Traefik` (`227,102` pts across `28` gRPC RPCs, `114,383.1 B/RPC` gzip, `113.01 KB/s` wire, `65.396 ms/RPC` collector proc): `insns/req` rose `+144.6%` to `484,948.4` and RPS dropped `-49.3%` to `15,808.56`.
  - `Envoy` (`63,670` pts across `28` gRPC RPCs, `281,049.6 B/RPC`, `279.56 KB/s` wire, `20.674 ms/RPC` collector proc): Open FDs rose to `4,826` (`+831.7%`), RSS `164.67 MiB` (`+88.1%`), RPS `20,937.00` (`-21.7%`).
  - `KrakenD` (`142,294` pts across `28` gRPC RPCs, `2,454,790.1 B/RPC` uncompressed, `2,434.28 KB/s` wire, `69.051 ms/RPC` collector proc): `68.73 MB` wire payload delivered across `2,083` packets with RSS rising to `177.52 MiB` (`+78.3%`).

---

## 8. Part B — Phase 3B: OTLP/gRPC Collector Stall (`2000ms ± 500ms` Delay, `30%` Loss on `:4317`)

During this `8s` window (`1.5s` after mutating Band `1:4`), only `:4317` OTLP/gRPC traffic experiences severe delay/loss while `:8080` and `:8081` remain on standard `tc netem` shaping.

### 8.1 Main Dataplane Traffic (`:8080`) & Kernel Impact During Collector Stall

| Metric | Aurora | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|
| **Main Dataplane Traffic (`:8080`, 8s, `wrk -t4 -c512`) During OTLP Collector Stall (Band `1:4` `2000ms ± 500ms, loss 30%`)** | | | | |
| Run ID | `p3-aurora-otlp-grpc-proto` | `p3-traefik-otlp-grpc-proto` | `p3-envoy-otlp-grpc-proto` | `p3-krakend-otlp-grpc-proto` |
| Front RPS | 49,387.61 (P1: -6.6%, P3A: +1.0%) | 16,359.34 (P1: -47.5%, P3A: +3.5%) | 21,724.74 (P1: -18.8%, P3A: +3.8%) | 19,567.32 (P1: -15.4%, P3A: +7.0%) |
| Front Requests (8s) | 395,899 | 131,076 | 175,947 | 158,479 |
| Front Transfer MB/s | 8.70 (P1: -8.2%, P3A: +1.0%) | 2.65 (P1: -48.4%, P3A: +3.5%) | 3.90 (P1: -19.9%, P3A: +3.7%) | 4.62 (P1: -16.6%, P3A: +6.9%) |
| Front Avg ms | 10.28 (P1: +7.0%, P3A: -0.8%) | 31.27 (P1: +91.3%, P3A: -3.2%) | 23.29 (P1: +22.5%, P3A: -4.2%) | 25.89 (P1: +17.3%, P3A: -7.3%) |
| Front Stdev ms | 2.34 (P1: +8.8%, P3A: -1.3%) | 11.77 (P1: +145.2%, P3A: -0.3%) | 3.92 (P1: +48.5%, P3A: -1.5%) | 9.63 (P1: +28.1%, P3A: -0.1%) |
| Front P50 ms | 10.07 (P1: +6.6%, P3A: -0.8%) | 28.64 (P1: +81.8%, P3A: -4.3%) | 23.16 (P1: +21.8%, P3A: -4.3%) | 24.51 (P1: +17.7%, P3A: -10.0%) |
| Front P75 ms | 11.64 (P1: +7.0%, P3A: -0.7%) | 36.93 (P1: +95.2%, P3A: -4.0%) | 25.54 (P1: +22.9%, P3A: -4.1%) | 32.07 (P1: +24.5%, P3A: -6.8%) |
| Front P90 ms | 13.29 (P1: +7.5%, P3A: -0.7%) | 48.00 (P1: +113.5%, P3A: -0.3%) | 27.87 (P1: +24.6%, P3A: -3.4%) | 39.24 (P1: +20.7%, P3A: -3.5%) |
| Front P99 ms | 16.94 (P1: +8.2%, P3A: -1.4%) | 67.19 (P1: +114.7%, P3A: -1.5%) | 34.69 (P1: +37.8%, P3A: +0.8%) | 51.81 (P1: +17.2%, P3A: -1.9%) |
| Front Max ms | 25.56 (P1: +2.6%, P3A: -17.1%) | 121.22 (P1: +131.7%, P3A: +8.0%) | 53.77 (P1: +44.1%, P3A: -1.0%) | 81.45 (P1: -4.6%, P3A: -20.9%) |
| Front Non-2xx (8s) | 277,129 | 91,752 | 123,160 | 110,928 |
| Front Socket Errors | `0` | `0` | `0` | `0` |
| **Kernel & OS Impact During OTLP Collector Stall (8s Window)** | | | | |
| Stall Peak RSS MiB | 70.59 (P1: +11.5%, P3A: +0.6%) | 340.82 (P1: +55.2%, P3A: +12.5%) | 168.17 (P1: +92.1%, P3A: +2.1%) | 214.91 (P1: +115.8%, P3A: +21.1%) |
| Worker CPU ms (8s) | 24,050.85 | 31,984.11 | 32,259.10 | 31,876.67 |
| Aurora Front / Shadow CPU ms (8s) | 24,013.92 / 36.93 | N/A | N/A | N/A |
| Guest CPU User % / Sys % / SoftIRQ % | 11.5% / 25.4% / 16.3% | 50.2% / 10.8% / 8.5% | 44.9% / 9.7% / 11.4% | 46.7% / 12.3% / 9.0% |
| Stall Guest Steal (`%st`) | 11.356% (P1: -1.11 pp, P3A: -0.37 pp) | 5.553% (P1: -3.69 pp, P3A: -0.43 pp) | 6.606% (P1: -1.37 pp, P3A: -1.10 pp) | 5.848% (P1: -1.20 pp, P3A: -0.42 pp) |
| Stall `NET_RX` / `NET_TX` SoftIRQs Δ (8s) | 442,727 / 174,332 | 239,639 / 172,214 | 256,038 / 213,296 | 269,727 / 172,181 |
| Stall Voluntary / NonVol Csw Δ (8s) | 66,838 / 716 | 0 / 0 | 175 / 23 | 0 / 0 |
| Stall VFS `syscr` / `syscw` Δ (8s) | 0 / 793,565 | 640,615 / 263,180 | 706,412 / 60 | 772,643 / 318,034 |
| Stall TCP `RetransSegs` Δ (8s) | 5 | 12 | 18 | 12 |

### 8.2 OTLP/gRPC Push & Collector Telemetry During Collector Stall (`:4317`)

| Metric | Aurora | Traefik | Envoy | KrakenD |
|---|---:|---:|---:|---:|
| **OTLP Push & Collector Delivery During Collector Stall (`:4317`, 8s Fault Window)** | | | | |
| Run ID | `p3-aurora-otlp-grpc-proto` | `p3-traefik-otlp-grpc-proto` | `p3-envoy-otlp-grpc-proto` | `p3-krakend-otlp-grpc-proto` |
| Stall Window Seconds | 8.93 | 9.66 | 9.40 | 9.46 |
| Collector Accepted Metric Points (8s Stall) | 24 | 0 | 0 | 0 |
| Collector Refused / Failed Metric Points (8s Stall) | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Export Requests / Successful During Stall | 2 / 1 | 0 / 0 | 0 / 0 | 1 / 0 |
| Wire RX Bytes / Packets on `:4317` During Stall | 10,905 B / 41 pkts | 11,948 B / 7 pkts | 26,996 B / 17 pkts | 19,240 B / 8 pkts |
| Wire TX Bytes on `:4317` During Stall | 3,273 B | 538 B | 1,374 B | 722 B |
| New Gateway Error/Timeout Log Lines During Stall | 0 | 0 | 0 | 0 |

**Sources of Measurement Variance / Error (Part B — Phase 3B):**
- **HTTP/2 head-of-line & timeout behavior during stall**: Because OTLP/gRPC multiplexes RPCs over a single persistent HTTP/2 connection (`:4317`), `2000ms ± 500ms` delay + `30%` loss caused TCP retransmissions (`5`–`18`) and stalled active gRPC exports (`0` OK RPCs on `Envoy`, `Traefik`, and `KrakenD`; `1` OK RPC / `24` pts on `Aurora`, whose shadow thread used `36.93 ms` CPU). Frontline `:8080` throughput remained unaffected or slightly higher than `P3A` (`+1.0%` to `+7.0%`, `%st` `-0.37` to `-1.10 pp`) because background exporters blocked on `1.5s` timeouts rather than contending with request workers.
