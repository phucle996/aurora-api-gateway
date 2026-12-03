# StatsD & DogStatsD Metrics Provider Benchmark Comparison (100% Linux Native, Peak Tuned)

Dataset measured verbatim from isolated 2-KVM UDP StatsD/DogStatsD benchmarks. Every run executed cleanly from reverted `bench-clean` VM snapshots with **zero Docker containers on `velda-gw`** and **only `statsd-only` (`prom/statsd-exporter:v0.31.0`) active on `velda-obs`** (no Prometheus server scrape targets or OTLP collector running).

Part A measures **Standard StatsD (`:8126`, tagless UDP)** across four verified native exporters (`Aurora`, `Kong`, `Traefik`, `Envoy`); Part B measures **DogStatsD (`:8125`, `|#key:val` tagged UDP)** across all five native exporters (`Aurora`, `APISIX`, `Kong`, `Traefik`, `Envoy`). Primary dataplane metrics (`:8080`) and StatsD/DogStatsD UDP collector telemetry (`:8126` / `:8125`) are reported in separate tables.

**Delta notation:**
- `(±X.X%)`: relative change compared to each gateway's own Phase 1 raw proxy baseline (`(value - P1) / P1 × 100%`).
- `(±X.XX pp)`: absolute percentage-point delta relative to each gateway's own Phase 1 raw proxy baseline for percentage metrics.
- `(P1: ±X.X%, P3A: ±Y.Y%)` in Phase 3B: change relative to both the gateway's Phase 1 baseline (`P1`) and its matching `Phase 3A` stress run (`P3A`).

---

## 0. Native Standard StatsD & DogStatsD Support Audit

| Gateway (Verified Version) | Standard StatsD (`:8126`) | DogStatsD (`:8125`, tagged) | Native Mechanism & Verification Finding |
|---|---|---|---|
| **Aurora (`aurora-gateway`, `986aaaf`)** | **Supported** | **Supported** | Background `NodeSingleton` UDP flusher (`1s`), `1,432 B` MTU packing, Linux `sendmmsg` batching (`dialect="standard"` or `"dogstatsd"`) |
| **Apache APISIX `3.21.0`** | **Not supported** | **Supported** | Excluded from Part A: `apisix/plugins/datadog.lua` formats DogStatsD tags (`MAX_DATAGRAM_SIZE = 8192`) via `batch-processor-manager` + `ngx.socket.udp`; no separate Standard StatsD plugin exists |
| **Kong Enterprise `3.16.0.4` (Free Mode)** | **Supported** | **Supported** | Separate Lua plugins: `statsd` (`udp_packet_size=1432`, queue batching) and `datadog` (`route_name_tag` / `status_tag`, single-metric datagrams via `statsd_logger.lua`) |
| **Traefik `v3.8.0`** | **Supported** | **Supported** | `metrics.statsD` (`go-kit/kit/metrics/statsd`) and `metrics.datadog` (`go-kit/kit/metrics/dogstatsd`); emits unbatched single-metric UDP datagrams |
| **Envoy `v1.40.2`** | **Supported** | **Supported** | `envoy.stat_sinks.statsd` (1 metric/datagram) and `envoy.stat_sinks.dog_statsd` (`max_bytes_per_datagram=1432` supported) |
| **KrakenD CE `v3.0.6`** | **Not supported** | **Not supported** | Excluded: binary/docs support Prometheus and OTLP (`krakend-otel`) only; zero StatsD/DogStatsD exporter |
| **HAProxy `3.4.9`** | **Not supported** | **Not supported** | Excluded: native metrics export uses Prometheus `promex` pull only |
| **Caddy `v2.11.9`** | **Not supported** | **Not supported** | Excluded: native metrics module uses Prometheus `promhttp` pull only |

---

## 1. Testbed Environment & Isolation

### 1.1 Physical Host & KVM Guest Topology

| Node | Role | Execution Mode | CPU Topology | RAM | OS / Kernel | Active Components |
|---|---|---|---|---|---|---|
| Bare-metal host | KVM hypervisor | Linux host | Intel Core i5-11400H @ 2.70GHz (6 cores / 12 threads, L3 12 MiB) | 31,280 MiB | Linux `7.0.0-44-generic` (`x86_64`) | `qemu-kvm`, `libvirt` (`bench-clean` snapshots) |
| `velda-gw` (`192.168.122.10`) | System Under Test (SUT) | **100% Linux Native** (zero containers) | 4 vCPUs (i5-11400H pass-through) | 3,915 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `perf stat`, `/proc/<pid>/{stat,io,status,smaps_rollup,schedstat}`, `/proc/{stat,softirqs,net/snmp,net/netstat}`, `tc netem` |
| `velda-obs` (`192.168.122.20`) | Load Gen, Origin & UDP Collector | Native `wrk` + Origin NGINX; containerized `statsd-only` only | 4 vCPUs | 5,925 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `wrk 4.1.0`, `nginx/1.24.0` (`:8081`, 4 workers, `reuseport`, `access_log off`), `prom/statsd-exporter:v0.31.0` (`--statsd.listen-udp` on `:8126` or `:8125`, `:9102/metrics`, `iptables STATSD_ACCT_IN/OUT`, `/proc/net/snmp`) |

- **Phase 1 baseline reuse**: `Aurora`, `APISIX`, `Kong`, `Envoy`, and `Traefik` Phase 1 raw-proxy baselines are carried verbatim from the shared Phase 1 raw-proxy suite (`bench-clean` KVM snapshot, identical `tc netem` and `wrk -t4 -c512` protocol).

### 1.2 Network Emulation (`tc prio + netem` on `velda-gw:enp1s0`)

| Class / Handle | Port Filter | Queue Discipline & Parameters |
|---|---|---|
| `1:1` (`10:`) | `sport/dport 22` (SSH) | `pfifo limit 1000p` (unshaped) |
| `1:2` (`20:`) | `sport 8080` (WAN Client ↔ GW HTTP) | `netem limit 1000 delay 6ms 1.5ms distribution normal loss 0.02% 25%` |
| `1:3` (`30:`) | `dport 8081` (GW ↔ Origin Upstream) | `netem limit 1000 delay 1.5ms 0.3ms distribution normal` |
| `1:4` (`40:`) | `sport/dport` `8125, 8126` (+ auxiliary ports) | `netem limit 1000 delay 3ms 0.5ms distribution normal` |

### 1.3 Gateway Versions & Peak Configuration Matrix

| Configuration Dimension | Aurora | Apache APISIX | Kong Gateway | Traefik | Envoy |
|---|---|---|---|---|---|
| **Binary / Package Version** | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a` @ `986aaaf`) + `aurora-control-worker` | `apisix 3.21.0` (`openresty/1.31.9.1`, native `/usr/bin/apisix`) | `kong-enterprise-edition 3.16.0.4` (Free Mode / Read-Only, native `/usr/local/bin/kong`) | `traefik v3.8.0` (Go `1.27.4`, static Linux `amd64` binary) | `envoy v1.40.2` (`/opt/bench/envoy-1.40`, BoringSSL, Release) |
| **Event / Worker Model** | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `accept_mutex off`, `worker_rlimit_nofile 1048576` | `role: data_plane` (`yaml`), `worker_processes: 4`, `enable_cpu_affinity: true`, `worker_connections: 16384`, `worker_rlimit_nofile: 1048576` | `KONG_DATABASE=off`, `KONG_NGINX_WORKER_PROCESSES=4`, `KONG_NGINX_MAIN_WORKER_CPU_AFFINITY=auto`, `KONG_NGINX_EVENTS_MULTI_ACCEPT=on`, `KONG_MEM_CACHE_SIZE=256m` | `GOMAXPROCS=4`, `ulimit -n 1048576`, `log.level: ERROR`, `accessLog` disabled | `--concurrency 4 --log-level error --use-dynamic-base-id`, `per_connection_buffer_limit_bytes: 32768` |
| **Socket / Listen Tuning** | `listen 0.0.0.0:8080 reuseport backlog=65535`, `sendfile on`, `tcp_nopush on`, `tcp_nodelay on`, `reset_timedout_connection on` | `node_listen: 8080`, `enable_reuseport: true`, `enable_ipv6: false`, `enable_access_log: false` | `KONG_PROXY_LISTEN="0.0.0.0:8080 reuseport backlog=65535"`, `KONG_PROXY_ACCESS_LOG=off`, `KONG_STATUS_LISTEN=off`, route `protocols: ["http", "https"]` | `entryPoints.web.address: ":8080"` | `enable_reuse_port: true`, `tcp_backlog_size: 65535`, `generate_request_id: false`, `use_remote_address: false` |
| **Upstream Keepalive Pool** | `keepalive 512`, `keepalive_requests 1000000`, `keepalive_timeout 65` | `http.upstream.keepalive: 512`, `keepalive_requests: 1000000`, route `keepalive_pool.size: 512` | `KONG_UPSTREAM_KEEPALIVE_POOL_SIZE=512`, `KONG_UPSTREAM_KEEPALIVE_MAX_REQUESTS=1000000`, `keepalive_timeout 65s` | `serversTransport.maxIdleConnsPerHost: 512`, `passHostHeader: true` | `common_http_protocol_options` (`idle_timeout: 65s`, `max_requests_per_connection: 1000000`), `circuit_breakers.max_connections: 1024` |
| **Routing Engine** | Aurora compiled radix/static route table (10 / 500 routes) | `router.http: radixtree_uri` (1 / 10 / 500 routes) | `KONG_ROUTER_FLAVOR=traditional_compatible` (1 / 10 / 500 services & routes) | File provider `PathPrefix` routers (1 / 10 / 500 routes -> origin) | Envoy prefix match (`virtual_hosts`); P2: 10 clusters, P3: 500 prefixes across 50 clusters (`c00..c49`) |
| **Standard StatsD (`:8126`) Config** | `dialect="standard"`, `prefix="aurora"`, `interval_secs=1`, `max_packet_size=1432`, batched `sendmmsg` | Not supported natively (excluded from Part A) | `statsd` plugin: `host=192.168.122.20`, `port=8126`, `prefix="kong"`, `udp_packet_size=1432`, `queue: { max_coalescing_delay: 1, max_batch_size: 1000 }` | `metrics.statsD`: `address="192.168.122.20:8126"`, `pushInterval=1s`, `prefix="traefik"`, entryPoints+routers+services labels | `envoy.stat_sinks.statsd`: UDP `192.168.122.20:8126`, `prefix="envoy"`, `stats_flush_interval=1.000s` (no `max_bytes_per_datagram` option) |
| **DogStatsD (`:8125`) Config** | `dialect="dogstatsd"`, `prefix="aurora"`, `interval_secs=1`, `max_packet_size=1432`, batched `sendmmsg` | `datadog` plugin (`plugin_metadata` `host=192.168.122.20`, `port=8125`, `namespace="apisix"`, `constant_tags: ["source:apisix"]`; route `batch_max_size=1000`, `inactive_timeout=1`) | `datadog` plugin: `host=192.168.122.20`, `port=8125`, `prefix="kong"`, `queue: { max_coalescing_delay: 1, max_batch_size: 1000 }` | `metrics.datadog`: `address="192.168.122.20:8125"`, `pushInterval=1s`, `prefix="traefik"`, entryPoints+routers+services labels | `envoy.stat_sinks.dog_statsd`: UDP `192.168.122.20:8125`, `prefix="envoy"`, `max_bytes_per_datagram=1432`, `stats_flush_interval=1.000s` |

### 1.4 Four-Pass + Collector-Blackhole Protocol

- **Warmup**: `wrk -t4 -c512 -d3s` (P2) or `-d4s` (P3, covering all `5,000` `(route, status)` keys).
- **Pass 1 (Macro `:8080` + `/proc` + UDP Collector Telemetry)**: `3 × 8s` `wrk -t4 -c512 -d8s --latency` + `1.1s` flush settle; captures `velda-gw` `/proc` counters + `Udp.OutDatagrams` and `velda-obs` `:9102/metrics` + `iptables` `STATSD_ACCT_IN` + `velda-obs` kernel `Udp.RcvbufErrors`.
- **Pass 2 (`8s` Hardware PMU `:u/:k`)**: isolated `perf stat` with 16 PMU/perf events (`cycles`, `instructions`, `:k`, `:u`, `branches`, `L1d`, `dTLB`, `context-switches`, `cpu-migrations`, `page-faults`, `task-clock`).
- **Pass 3 (`6s` Kernel Syscall & SoftIRQ Tracepoints)**: isolated `perf stat` over `raw_syscalls:sys_enter`, `epoll*`, socket `read`/`write` (including `syscalls:sys_enter_sendmmsg`), `futex`, `mmap/munmap/brk`, `irq:softirq_entry`.
- **Phase 3B (`8s` UDP Collector Blackhole / ICMP Unreachable, P3 only)**: stops `statsd-only` container on `velda-obs` so `:8126`/`:8125` replies with Linux kernel `ICMP Port Unreachable` while `:8080` and `:8081` remain completely unaffected.

---

## 2. Phase 1: Baseline Raw Proxy (1 Route, Metrics Disabled)

Target: `GET http://192.168.122.10:8080/api/v1/orders` (`200 OK` JSON from `192.168.122.20:8081`).

| Metric | Aurora | APISIX | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p1-aurora-raw` | `p1-apisix-raw` | `p1-kong-raw` | `p1-traefik-raw` | `p1-envoy-raw` |
| Routes Configured | 1 | 1 | 1 | 1 | 1 |
| Med RPS | 52,876.16 | 41,869.27 | 35,091.41 | 31,164.22 | 26,749.71 |
| Min..Max RPS (3 runs) | 52,796.29..52,948.83 | 41,411.60..42,498.78 | 34,777.26..36,647.99 | 30,016.53..31,167.87 | 26,314.45..27,300.59 |
| Med Requests (8s) | 424,573 | 336,498 | 281,824 | 250,336 | 214,895 |
| Transfer MB/s | 9.48 | 7.55 | 11.58 | 5.14 | 4.87 |
| Latency Avg ms | 9.61 | 12.15 | 14.51 | 16.35 | 19.02 |
| Latency Stdev ms | 2.15 | 2.41 | 3.16 | 4.80 | 2.64 |
| Latency P50 ms | 9.45 | 12.04 | 14.22 | 15.75 | 19.02 |
| Latency P75 ms | 10.88 | 13.58 | 16.10 | 18.92 | 20.78 |
| Latency P90 ms | 12.36 | 15.07 | 18.24 | 22.48 | 22.36 |
| Latency P99 ms | 15.66 | 18.45 | 24.52 | 31.29 | 25.17 |
| Latency Max ms | 24.91 | 57.57 | 37.91 | 52.32 | 37.31 |
| Non-2xx Responses (8s med) | 0 | 0 | 0 | 0 | 0 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 32,898.74 | 26,479.58 | 23,328.04 | 17,043.40 | 18,041.27 |
| Pass 2 Requests (8s) | 264,214 | 212,519 | 187,373 | 137,022 | 144,899 |
| Instructions / Request (Total) | 59,716.0 | 101,617.9 | 126,458.0 | 198,236.8 | 152,113.7 |
| User Instructions / Req (`:u`) | 17,607.8 | 56,129.3 | 78,354.3 | 143,610.5 | 100,275.5 |
| Kernel Instructions / Req (`:k`) | 41,488.6 | 43,729.2 | 45,397.6 | 55,069.2 | 47,906.3 |
| Kernel Instruction Share (`:k` / Total) | 69.48% | 43.03% | 35.90% | 27.78% | 31.49% |
| Kernel Cycle Share (`cycles:k` / Total) | 83.88% | 57.55% | 48.59% | 43.78% | 31.29% |
| IPC (Insns / Cycle) | 0.529 | 0.486 | 0.467 | 0.489 | 0.374 |
| Branch Miss % | 1.309% | 1.276% | 1.751% | 1.107% | 3.561% |
| L1d Cache Miss % | 10.163% | 12.407% | 12.612% | 8.244% | 9.733% |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.202% | 0.355% | 0.517% | 0.379% | 0.583% |
| Perf Context Switches | 38,937 | 12,067 | 6,002 | 23,534 | 3,163 |
| Perf CPU Migrations | 0 | 0 | 0 | 948 | 34 |
| Perf Page Faults | 1,167 | 33,185 | 28,695 | 15,815 | 258 |
| Perf Task-Clock ms | 23,505.36 | 27,399.89 | 28,770.07 | 30,016.79 | 29,314.00 |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 51,913.86 | 38,855.30 | 33,539.63 | 29,239.69 | 25,792.39 |
| Pass 3 Requests (6s) | 312,687 | 234,258 | 202,498 | 176,443 | 155,521 |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,577,069 | 1,116,862 | 888,640 | 1,163,337 | 892,993 |
| Syscalls / Request | 5.044 | 4.768 | 4.388 | 6.593 | 5.742 |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.327 | 0.048 | 0.034 | 0.029 | 0.071 |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.886 | 1.884 | 1.732 | 4.629 | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg+sendmmsg`) / Req | 1.886 | 1.881 | 1.730 | 1.902 | 1.887 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) | 0 (0.000/1k) | 2,035 (11.533/1k) | 36 (0.231/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 201 | 1 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 387,665 (1,239.8/1k) | 378,717 (1,616.7/1k) | 337,621 (1,667.3/1k) | 389,899 (2,209.8/1k) | 333,820 (2,146.5/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 12.07% | 31.05% | 37.20% | 43.13% | 56.92% |
| Guest CPU Sys % (`/proc/stat`) | 26.89% | 30.87% | 26.16% | 19.58% | 13.39% |
| Guest CPU SoftIRQ % (`/proc/stat`) | 18.26% | 15.02% | 15.39% | 15.62% | 13.32% |
| Guest CPU Idle % (`/proc/stat`) | 30.32% | 10.11% | 9.57% | 12.42% | 8.40% |
| Guest CPU Steal `%st` (`/proc/stat`) | 12.463% | 12.951% | 11.689% | 9.239% | 7.979% |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 15,980 / 53,130 (76.88%) | 38,420 / 56,450 (59.50%) | 45,320 / 50,450 (52.68%) | 52,590 / 42,720 (44.82%) | 65,420 / 30,520 (31.81%) |
| Worker CPU ms (`schedstat`) | 69,119.89 | 94,868.05 | 95,755.30 | 95,313.76 | 95,938.38 |
| Aurora Front / Shadow CPU ms | 69,043.87 / 76.01 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 627,299 | 26,695 | 10,583 | 30,814 | 9,063 |
| System Interrupts Δ (`/proc/stat intr`) | 3,419,080 | 3,020,155 | 2,800,826 | 2,616,413 | 2,104,010 |
| Worker Voluntary Csw Δ | 270,222 | 7,295 | 2,064 | 0 | 358 |
| Worker Non-Voluntary Csw Δ | 1,636 | 3,337 | 1,664 | 0 | 0 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 0.000 | 4.877 | 4.012 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.003 | 2.004 | 2.004 | 0.000 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,522,082 | 1,243,998 | 1,180,246 | 1,102,492 | 844,583 |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 598,429 | 468,750 | 520,825 | 582,774 | 656,649 |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,703 / 19,128 / 1,472 | 9,000 / 5,506 / 10,587 | 8,950 / 2,992 / 3,589 | 11,376 / 7,797 / 1,437 | 8,928 / 3,371 / 1,619 |
| TCP `InSegs` / `OutSegs` Δ | 2,559,098 / 2,598,104 | 2,031,273 / 2,049,684 | 1,722,770 / 1,742,403 | 1,495,445 / 1,508,539 | 1,301,813 / 1,325,102 |
| TCP `RetransSegs` Δ | 0 | 0 | 0 | 0 | 1 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 63.30 | 241.55 | 1,449.99 | 219.61 | 87.55 |
| Peak PSS MiB | 39.11 | 162.98 | 1,369.85 | 219.60 | 85.38 |
| Peak VmSize MiB | 493.31 | 5,109.98 | 14,018.93 | 1,634.16 | 3,285.91 |
| Open FDs | 632 | 555 | 632 | 344 | 518 |
| Minor / Major Page Faults Δ | 96 / 0 | 61,326 / 0 | 193,945 / 0 | 1,795 / 0 | 174 / 0 |

---

# Part A — Standard StatsD (`:8126`, Tagless UDP)

## 3. Part A — Phase 2: Normal Production Standard StatsD (10 Routes, `1s` Flush)

Target: `/tmp/wrk_p2_10r.lua` across 10 routes (`95% 200`, `2% 404`, `1% 401`, `1% 429`, `1% 502`) pushing Standard StatsD UDP to `192.168.122.20:8126`.

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | |
| Run ID | `p2-aurora-statsd-std` | `p2-kong-statsd-std` | `p2-traefik-statsd-std` | `p2-envoy-statsd-std` |
| Routes Configured | 10 | 10 | 10 | 10 |
| Med RPS | 52,448.75 (-0.8%) | 21,736.43 (-38.1%) | 21,141.41 (-32.2%) | 17,727.66 (-33.7%) |
| Min..Max RPS (3 runs) | 52,274.60..52,900.92 | 21,703.29..22,232.90 | 20,652.47..21,963.50 | 17,554.24..18,251.04 |
| Med Requests (8s) | 420,930 (-0.9%) | 174,494 (-38.1%) | 169,568 (-32.3%) | 142,287 (-33.8%) |
| Transfer MB/s | 8.83 (-6.9%) | 6.94 (-40.1%) | 3.26 (-36.6%) | 3.04 (-37.6%) |
| Latency Avg ms | 9.68 (+0.7%) | 24.12 (+66.2%) | 24.13 (+47.6%) | 28.70 (+50.9%) |
| Latency Stdev ms | 2.19 (+1.9%) | 10.84 (+243.0%) | 7.27 (+51.5%) | 6.71 (+154.2%) |
| Latency P50 ms | 9.50 (+0.5%) | 20.30 (+42.8%) | 23.33 (+48.1%) | 27.99 (+47.2%) |
| Latency P75 ms | 10.95 (+0.6%) | 23.84 (+48.1%) | 28.03 (+48.2%) | 32.49 (+56.4%) |
| Latency P90 ms | 12.48 (+1.0%) | 36.60 (+100.7%) | 33.22 (+47.8%) | 37.15 (+66.1%) |
| Latency P99 ms | 15.95 (+1.9%) | 69.50 (+183.4%) | 46.94 (+50.0%) | 48.68 (+93.4%) |
| Latency Max ms | 27.67 (+11.1%) | 120.27 (+217.3%) | 77.79 (+48.7%) | 83.68 (+124.3%) |
| Non-2xx Responses (8s med) | 21,036 | 8,719 | 8,467 | 7,104 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | |
| Pass 2 RPS | 33,110.14 (+0.6%) | 14,479.36 (-37.9%) | 12,051.19 (-29.3%) | 12,051.31 (-33.2%) |
| Pass 2 Requests (8s) | 265,587 (+0.5%) | 116,019 (-38.1%) | 96,647 (-29.5%) | 96,647 (-33.3%) |
| Instructions / Request (Total) | 60,354.6 (+1.1%) | 247,120.6 (+95.4%) | 250,319.9 (+26.3%) | 207,229.9 (+36.2%) |
| User Instructions / Req (`:u`) | 17,777.2 (+1.0%) | 187,982.6 (+139.9%) | 175,345.9 (+22.1%) | 119,470.1 (+19.1%) |
| Kernel Instructions / Req (`:k`) | 41,910.1 (+1.0%) | 54,881.8 (+20.9%) | 75,569.0 (+37.2%) | 86,119.7 (+79.8%) |
| Kernel Instruction Share (`:k` / Total) | 69.44% (-0.04 pp) | 22.21% (-13.69 pp) | 30.19% (+2.41 pp) | 41.56% (+10.07 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 84.09% (+0.21 pp) | 36.22% (-12.37 pp) | 45.99% (+2.21 pp) | 41.94% (+10.65 pp) |
| IPC (Insns / Cycle) | 0.532 (+0.6%) | 0.467 (+0.0%) | 0.534 (+9.2%) | 0.358 (-4.3%) |
| Branch Miss % | 1.315% (+0.01 pp) | 2.108% (+0.36 pp) | 1.171% (+0.06 pp) | 3.098% (-0.46 pp) |
| L1d Cache Miss % | 10.184% (+0.02 pp) | 11.441% (-1.17 pp) | 7.635% (-0.61 pp) | 10.215% (+0.48 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.199% (-0.00 pp) | 0.695% (+0.18 pp) | 0.360% (-0.02 pp) | 0.589% (+0.01 pp) |
| Perf Context Switches | 39,039 (+0.3%) | 2,452 (-59.1%) | 35,362 (+50.3%) | 3,536 (+11.8%) |
| Perf CPU Migrations | 0 | 0 | 1,372 | 28 |
| Perf Page Faults | 2,186 (+87.3%) | 17,339 (-39.6%) | 15,554 (-1.7%) | 156 (-39.5%) |
| Perf Task-Clock ms | 23,722.64 (+0.9%) | 29,772.42 (+3.5%) | 29,323.26 (-2.3%) | 29,350.27 (+0.1%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | |
| Pass 3 RPS | 51,423.65 (-0.9%) | 20,464.42 (-39.0%) | 18,855.84 (-35.5%) | 16,843.20 (-34.7%) |
| Pass 3 Requests (6s) | 309,500 (-1.0%) | 123,272 (-39.1%) | 113,689 (-35.6%) | 101,392 (-34.8%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,411,149 (-10.5%) | 561,390 (-36.8%) | 1,166,378 (+0.3%) | 876,109 (-1.9%) |
| Syscalls / Request | 4.559 (-9.6%) | 4.554 (+3.8%) | 10.259 (+55.6%) | 8.641 (+50.5%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.316 (-3.4%) | 0.023 (-32.4%) | 0.250 (+762.1%) | 0.072 (+1.4%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.697 (-10.0%) | 1.713 (-1.1%) | 4.677 (+1.0%) | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg+sendmmsg`) / Req | 1.697 (-10.0%) | 1.925 (+11.3%) | 4.785 (+151.6%) | 4.758 (+152.1%) |
| Batched UDP `sendmmsg` Calls (6s) | 6 | 0 | 0 | 0 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) | 17,719 (155.855/1k) | 2,201 (21.708/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 47 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 331,702 (1,071.7/1k) | 313,663 (2,544.5/1k) | 353,987 (3,113.6/1k) | 344,696 (3,399.6/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | |
| Guest CPU User % (`/proc/stat`) | 10.69% (-1.38 pp) | 48.42% (+11.23 pp) | 40.96% (-2.17 pp) | 41.40% (-15.52 pp) |
| Guest CPU Sys % (`/proc/stat`) | 24.46% (-2.43 pp) | 14.18% (-11.98 pp) | 22.38% (+2.79 pp) | 19.94% (+6.55 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.80% (-1.47 pp) | 13.90% (-1.49 pp) | 13.56% (-2.07 pp) | 13.27% (-0.05 pp) |
| Guest CPU Idle % (`/proc/stat`) | 36.66% (+6.34 pp) | 15.86% (+6.29 pp) | 14.90% (+2.47 pp) | 15.86% (+7.46 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.396% (-1.07 pp) | 7.640% (-4.05 pp) | 8.204% (-1.04 pp) | 9.532% (+1.55 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 15,700 / 53,270 (77.24%) | 61,040 / 35,250 (36.61%) | 50,420 / 43,230 (46.16%) | 52,790 / 41,990 (44.30%) |
| Worker CPU ms (`schedstat`) | 68,958.78 (-0.2%) | 96,295.13 (+0.6%) | 93,639.44 (-1.8%) | 94,791.11 (-1.2%) |
| Aurora Front / Shadow CPU ms | 68,849.47 / 109.31 | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 643,907 (+2.6%) | 12,728 (+20.3%) | 554,068 (+1698.1%) | 25,144 (+177.4%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,390,505 (-0.8%) | 2,256,025 (-19.5%) | 2,927,237 (+11.9%) | 2,623,315 (+24.7%) |
| Worker Voluntary Csw Δ | 274,981 (+1.8%) | 765 (-62.9%) | 0 | 434 (+21.2%) |
| Worker Non-Voluntary Csw Δ | 1,710 (+4.5%) | 3,557 (+113.8%) | 0 | 31 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 4.918 | 4.017 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.006 | 5.073 | 0.000 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,509,528 (-0.8%) | 897,153 (-24.0%) | 974,586 (-11.6%) | 951,224 (+12.6%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 589,787 (-1.4%) | 624,838 (+20.0%) | 755,635 (+29.7%) | 549,044 (-16.4%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,753 / 24,868 / 1,458 | 18,590 / 3,322 / 14,786 | 17,662 / 16,749 / 1,694 | 34,571 / 9,468 / 1,582 |
| TCP `InSegs` / `OutSegs` Δ | 2,541,520 / 2,579,361 | 1,066,399 / 1,124,475 | 1,035,010 / 1,057,962 | 870,616 / 1,204,427 |
| TCP `RetransSegs` Δ | 0 | 0 | 0 | 0 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 69.64 (+10.0%) | 1,582.93 (+9.2%) | 238.78 (+8.7%) | 143.53 (+63.9%) |
| Peak PSS MiB | 41.76 (+6.8%) | 1,501.10 (+9.6%) | 238.77 (+8.7%) | 141.35 (+65.6%) |
| Peak VmSize MiB | 493.34 (+0.0%) | 14,151.00 (+0.9%) | 1,634.98 (+0.1%) | 3,285.91 (+0.0%) |
| Open FDs | 603 (-4.6%) | 516 (-18.4%) | 303 (-11.9%) | 4,019 (+675.9%) |
| Minor / Major Page Faults Δ | 42 / 0 | 97,309 / 0 | 17,235 / 0 | 975 / 0 |

### 3.2 Standard StatsD UDP Export & Collector Telemetry (`:8126`, Separated from `:8080`)

| Metric | Aurora | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|
| **Standard StatsD UDP Export & Collector Telemetry (`:8126`, Pass 1 Export Window, Separated from `:8080`)** | | | | |
| Run ID | `p2-aurora-statsd-std` | `p2-kong-statsd-std` | `p2-traefik-statsd-std` | `p2-envoy-statsd-std` |
| Export Window Seconds | 27.56 | 27.39 | 27.03 | 27.06 |
| Gateway Host `Udp.OutDatagrams` Δ (`velda-gw`) | 64 | 132,513 | 1,561,996 | 1,309,984 |
| Wire RX Packets on `:8126` (`iptables STATSD_ACCT_IN`) | 54 | 132,124 | 1,532,843 | 1,309,492 |
| Wire RX Bytes / Rate on `:8126` (`iptables`) | 42,340 B (1.50 KB/s) | 190,820,968 B (6,803.66 KB/s) | 113,583,412 B (4,103.77 KB/s) | 95,913,739 B (3,461.71 KB/s) |
| Avg Wire Bytes / UDP Datagram | 784.1 | 1,444.3 | 74.1 | 73.2 |
| Exporter UDP Packets Received (`statsd_exporter_udp_packets_total`) | 54 (2.0/s) | 131,701 (4,808.5/s) | 1,453,233 (53,765.4/s) | 1,305,655 (48,254.5/s) |
| Metric Samples Ingested (`statsd_exporter_samples_total`) | 1,083 (39.3/s) | 4,214,400 (153,869.5/s) | 1,453,233 (53,765.4/s) | 1,305,655 (48,254.5/s) |
| Avg Samples / Wire UDP Datagram | 20.06 | 31.90 | 0.95 | 1.00 |
| Lines Parsed (`statsd_exporter_lines_total`) | 1,137 | 4,214,400 | 2,906,466 | 1,305,655 |
| Events by Type (`counter / gauge / observer`) | 1,029 / 54 / 0 | 2,634,000 / 0 / 1,580,400 | 223 / 6 / 1,453,004 | 7,967 / 4,401 / 1,293,287 |
| Tags Parsed / Tag Errors | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Exporter App Drops (`udp_packet_drops_total`) | 0 | 0 | 0 | 0 |
| Collector Kernel `Udp.RcvbufErrors` Δ (`velda-obs`) | 0 | 423 | 79,610 | 3,837 |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 2` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part A — Phase 2):**
- **MTU-packed background `sendmmsg` vs per-metric/per-batch UDP emission**:
  - `Aurora` emitted `54` packed UDP datagrams (`784.1 B/pkt`, `1.50 KB/s` wire, `20.06` samples/pkt) over `~27s` (`6` `sendmmsg` calls in Pass 3), with `0` `Udp.RcvbufErrors`, `insns/req` `60,354.6` (`+1.1%` vs `P1`), and RPS `52,448.75` (`-0.8%` vs `P1`).
  - `Kong` (`statsd` plugin, `udp_packet_size=1432`) coalesced `31.9` samples/pkt (`1,444.3 B/pkt`) into `131,701` UDP packets (`4,214,400` samples, `6,803.66 KB/s`), with `user_insns_per_req` rising `+139.9%` (`187,982.6`) and RPS falling `-38.1%` (`21,736.43`); `velda-obs` recorded `423` kernel `Udp.RcvbufErrors`.
  - `Traefik` (`metrics.statsD`) and `Envoy` (`envoy.stat_sinks.statsd`) emitted unbatched `~73–74 B` single-metric UDP datagrams (`1,453,233` and `1,305,655` packets; `4,103.77 KB/s` and `3,461.71 KB/s`), raising Pass 3 socket writes/req from `~1.9` to `4.785` and `4.758`, `futex` to `17,719` (`Traefik`) and `2,201` (`Envoy`), and overflowing `velda-obs` `Udp.RcvbufErrors` (`79,610` and `3,837` dropped datagrams despite `0` `statsd_exporter_udp_packet_drops_total` inside the exporter process).

---

## 4. Part A — Phase 3A: High-Cardinality Standard StatsD Stress (500 Routes × 10 Statuses)

Target: `/tmp/wrk_p3_500r.lua` cycling all `5,000` `(route, status)` combinations pushing to `192.168.122.20:8126`.

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | |
| Run ID | `p3-aurora-statsd-std` | `p3-kong-statsd-std` | `p3-traefik-statsd-std` | `p3-envoy-statsd-std` |
| Routes Configured | 500 | 500 | 500 | 500 |
| Med RPS | 49,096.87 (-7.1%) | 19,774.48 (-43.6%) | 18,096.00 (-41.9%) | 15,797.16 (-40.9%) |
| Min..Max RPS (3 runs) | 48,864.85..50,347.88 | 19,390.16..20,368.80 | 17,563.87..18,605.37 | 15,594.26..16,289.40 |
| Med Requests (8s) | 397,704 (-6.3%) | 158,543 (-43.7%) | 145,259 (-42.0%) | 127,882 (-40.5%) |
| Transfer MB/s | 8.65 (-8.8%) | 6.47 (-44.1%) | 2.93 (-43.0%) | 2.84 (-41.7%) |
| Latency Avg ms | 10.26 (+6.8%) | 26.53 (+82.8%) | 28.18 (+72.4%) | 32.05 (+68.5%) |
| Latency Stdev ms | 2.31 (+7.4%) | 12.58 (+298.1%) | 9.05 (+88.5%) | 7.70 (+191.7%) |
| Latency P50 ms | 10.06 (+6.5%) | 21.84 (+53.6%) | 27.09 (+72.0%) | 31.15 (+63.8%) |
| Latency P75 ms | 11.61 (+6.7%) | 25.97 (+61.3%) | 32.86 (+73.7%) | 36.30 (+74.7%) |
| Latency P90 ms | 13.26 (+7.3%) | 42.02 (+130.4%) | 39.44 (+75.4%) | 42.23 (+88.9%) |
| Latency P99 ms | 16.71 (+6.7%) | 76.08 (+210.3%) | 56.96 (+82.0%) | 54.14 (+115.1%) |
| Latency Max ms | 26.54 (+6.5%) | 139.83 (+268.8%) | 97.82 (+87.0%) | 85.03 (+127.9%) |
| Non-2xx Responses (8s med) | 278,390 | 110,970 | 101,677 | 89,516 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | |
| Pass 2 RPS | 30,664.20 (-6.8%) | 13,651.08 (-41.5%) | 10,245.38 (-39.9%) | 10,520.36 (-41.7%) |
| Pass 2 Requests (8s) | 245,847 (-7.0%) | 110,556 (-41.0%) | 82,150 (-40.0%) | 84,351 (-41.8%) |
| Instructions / Request (Total) | 59,291.9 (-0.7%) | 231,894.1 (+83.4%) | 311,699.5 (+57.2%) | 257,776.5 (+69.5%) |
| User Instructions / Req (`:u`) | 17,652.6 (+0.3%) | 175,122.5 (+123.5%) | 233,085.1 (+62.3%) | 165,019.8 (+64.6%) |
| Kernel Instructions / Req (`:k`) | 41,205.6 (-0.7%) | 54,026.0 (+19.0%) | 77,624.1 (+41.0%) | 90,637.6 (+89.2%) |
| Kernel Instruction Share (`:k` / Total) | 69.50% (+0.02 pp) | 23.30% (-12.60 pp) | 24.90% (-2.88 pp) | 35.16% (+3.67 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 81.62% (-2.26 pp) | 36.43% (-12.16 pp) | 43.59% (-0.19 pp) | 40.69% (+9.40 pp) |
| IPC (Insns / Cycle) | 0.509 (-3.8%) | 0.440 (-5.8%) | 0.577 (+18.0%) | 0.397 (+6.1%) |
| Branch Miss % | 1.330% (+0.02 pp) | 2.214% (+0.46 pp) | 1.025% (-0.08 pp) | 2.605% (-0.96 pp) |
| L1d Cache Miss % | 10.171% (+0.01 pp) | 11.935% (-0.68 pp) | 7.345% (-0.90 pp) | 10.186% (+0.45 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.199% (-0.00 pp) | 0.781% (+0.26 pp) | 0.351% (-0.03 pp) | 0.525% (-0.06 pp) |
| Perf Context Switches | 31,557 (-19.0%) | 2,380 (-60.3%) | 31,460 (+33.7%) | 3,178 (+0.5%) |
| Perf CPU Migrations | 0 | 0 | 1,256 | 53 |
| Perf Page Faults | 31 (-97.3%) | 12,702 (-55.7%) | 8,062 (-49.0%) | 1,072 (+315.5%) |
| Perf Task-Clock ms | 23,969.56 (+2.0%) | 29,893.08 (+3.9%) | 29,317.44 (-2.3%) | 29,357.00 (+0.1%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | |
| Pass 3 RPS | 48,345.89 (-6.9%) | 18,247.11 (-45.6%) | 16,266.00 (-44.4%) | 15,037.70 (-41.7%) |
| Pass 3 Requests (6s) | 290,609 (-7.1%) | 111,316 (-45.0%) | 97,869 (-44.5%) | 90,398 (-41.9%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,441,148 (-8.6%) | 518,560 (-41.6%) | 1,036,394 (-10.9%) | 801,553 (-10.2%) |
| Syscalls / Request | 4.959 (-1.7%) | 4.658 (+6.2%) | 10.590 (+60.6%) | 8.867 (+54.4%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.273 (-16.5%) | 0.034 (+0.0%) | 0.288 (+893.1%) | 0.068 (-4.2%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.874 (-0.6%) | 1.740 (+0.5%) | 4.672 (+0.9%) | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg+sendmmsg`) / Req | 1.874 (-0.6%) | 1.956 (+13.1%) | 5.021 (+164.0%) | 4.944 (+162.0%) |
| Batched UDP `sendmmsg` Calls (6s) | 6 | 0 | 0 | 0 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) | 17,366 (177.441/1k) | 2,442 (27.014/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 0 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 347,687 (1,196.4/1k) | 291,830 (2,621.6/1k) | 354,935 (3,626.6/1k) | 334,769 (3,703.3/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | |
| Guest CPU User % (`/proc/stat`) | 11.18% (-0.89 pp) | 48.35% (+11.15 pp) | 41.58% (-1.55 pp) | 41.93% (-14.99 pp) |
| Guest CPU Sys % (`/proc/stat`) | 25.28% (-1.61 pp) | 13.23% (-12.92 pp) | 19.91% (+0.33 pp) | 18.89% (+5.50 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 17.07% (-1.19 pp) | 13.17% (-2.21 pp) | 13.07% (-2.56 pp) | 13.41% (+0.09 pp) |
| Guest CPU Idle % (`/proc/stat`) | 34.69% (+4.37 pp) | 17.88% (+8.31 pp) | 17.84% (+5.42 pp) | 16.54% (+8.14 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.777% (-0.69 pp) | 7.364% (-4.33 pp) | 7.601% (-1.64 pp) | 9.228% (+1.25 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,160 / 54,900 (77.26%) | 60,650 / 33,490 (35.57%) | 53,470 / 41,210 (43.53%) | 54,050 / 41,260 (43.29%) |
| Worker CPU ms (`schedstat`) | 71,073.83 (+2.8%) | 94,134.66 (-1.7%) | 94,681.15 (-0.7%) | 95,309.13 (-0.7%) |
| Aurora Front / Shadow CPU ms | 70,961.92 / 111.91 | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 490,257 (-21.8%) | 19,364 (+83.0%) | 561,565 (+1722.4%) | 23,528 (+159.6%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,116,517 (-8.8%) | 2,036,560 (-27.3%) | 2,730,051 (+4.3%) | 2,492,414 (+18.5%) |
| Worker Voluntary Csw Δ | 208,886 (-22.7%) | 681 (-67.0%) | 0 | 502 (+40.2%) |
| Worker Non-Voluntary Csw Δ | 2,102 (+28.5%) | 5,440 (+226.9%) | 0 | 104 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 4.923 | 4.019 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.006 | 5.063 | 0.000 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,356,662 (-10.9%) | 822,370 (-30.3%) | 931,692 (-15.5%) | 900,508 (+6.6%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 553,042 (-7.6%) | 583,926 (+12.1%) | 708,420 (+21.6%) | 531,339 (-19.1%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,765 / 23,490 / 1,586 | 23,088 / 3,405 / 15,235 | 26,992 / 16,340 / 1,890 | 38,507 / 8,811 / 1,517 |
| TCP `InSegs` / `OutSegs` Δ | 2,397,685 / 2,435,462 | 967,282 / 1,031,730 | 886,346 / 932,883 | 780,970 / 1,159,014 |
| TCP `RetransSegs` Δ | 1 | 0 | 0 | 26 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 70.18 (+10.9%) | 1,653.15 (+14.0%) | 239.57 (+9.1%) | 148.39 (+69.5%) |
| Peak PSS MiB | 42.21 (+7.9%) | 1,571.76 (+14.7%) | 239.57 (+9.1%) | 146.20 (+71.2%) |
| Peak VmSize MiB | 493.65 (+0.1%) | 14,216.33 (+1.4%) | 1,635.98 (+0.1%) | 3,285.91 (+0.0%) |
| Open FDs | 604 (-4.4%) | 512 (-19.0%) | 346 (+0.6%) | 3,942 (+661.0%) |
| Minor / Major Page Faults Δ | 15 / 0 | 80,665 / 0 | 15,880 / 0 | 4,144 / 0 |

### 4.2 Standard StatsD UDP Export & Collector Telemetry (`:8126`, Separated from `:8080`)

| Metric | Aurora | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|
| **Standard StatsD UDP Export & Collector Telemetry (`:8126`, Pass 1 Export Window, Separated from `:8080`)** | | | | |
| Run ID | `p3-aurora-statsd-std` | `p3-kong-statsd-std` | `p3-traefik-statsd-std` | `p3-envoy-statsd-std` |
| Export Window Seconds | 27.80 | 27.53 | 28.28 | 27.59 |
| Gateway Host `Udp.OutDatagrams` Δ (`velda-gw`) | 62 | 120,256 | 1,330,649 | 1,232,665 |
| Wire RX Packets on `:8126` (`iptables STATSD_ACCT_IN`) | 54 | 119,682 | 1,311,464 | 1,227,548 |
| Wire RX Bytes / Rate on `:8126` (`iptables`) | 48,641 B (1.71 KB/s) | 172,948,256 B (6,134.85 KB/s) | 97,394,855 B (3,363.49 KB/s) | 90,036,421 B (3,186.73 KB/s) |
| Avg Wire Bytes / UDP Datagram | 900.8 | 1,445.1 | 74.3 | 73.3 |
| Exporter UDP Packets Received (`statsd_exporter_udp_packets_total`) | 54 (1.9/s) | 119,574 (4,343.3/s) | 1,267,392 (44,819.3/s) | 1,221,176 (44,259.4/s) |
| Metric Samples Ingested (`statsd_exporter_samples_total`) | 1,241 (44.6/s) | 3,826,304 (138,984.7/s) | 1,267,392 (44,819.3/s) | 1,221,176 (44,259.4/s) |
| Avg Samples / Wire UDP Datagram | 22.98 | 31.97 | 0.97 | 0.99 |
| Lines Parsed (`statsd_exporter_lines_total`) | 1,295 | 3,826,304 | 2,534,784 | 1,221,176 |
| Events by Type (`counter / gauge / observer`) | 1,185 / 56 / 0 | 2,391,440 / 0 / 1,434,864 | 242 / 6 / 1,267,144 | 47,544 / 17,349 / 1,156,283 |
| Tags Parsed / Tag Errors | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Exporter App Drops (`udp_packet_drops_total`) | 0 | 0 | 0 | 0 |
| Collector Kernel `Udp.RcvbufErrors` Δ (`velda-obs`) | 0 | 108 | 44,072 | 6,372 |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 2` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part A — Phase 3A):**
- **500-route scaling across UDP encoders**: `Aurora` scaled from `1,083` to `1,241` samples across `54` UDP packets (`900.8 B/pkt`, `1.71 KB/s`, `0` `RcvbufErrors`, `insns/req` `59,291.9`, `-0.7%` vs `P1`). `Kong` pushed `3,826,304` samples across `119,574` packets (`6,134.85 KB/s`, `RPS -43.6%`). `Traefik` pushed `1,267,392` packets (`44,072` `RcvbufErrors`, `RPS -41.9%`). `Envoy` pushed `1,221,176` packets (`6,372` `RcvbufErrors`, `RPS -40.9%`).

---

## 5. Part A — Phase 3B: Standard StatsD Collector Blackhole (`:8126` Closed / ICMP Port Unreachable)

`statsd-only` container removed (`1.5s` settle) while `wrk -t4 -c512` runs `8s` against `:8080`.

### 5.1 Main Dataplane Traffic (`:8080`) & Kernel Impact During UDP Blackhole

| Metric | Aurora | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|
| **Main Dataplane Traffic (`:8080`, 8s, `wrk -t4 -c512`) During UDP Blackhole (`:8126` Closed / ICMP Unreachable)** | | | | |
| Run ID | `p3-aurora-statsd-std` | `p3-kong-statsd-std` | `p3-traefik-statsd-std` | `p3-envoy-statsd-std` |
| Front RPS | 49,773.52 (P1: -5.9%, P3A: +1.4%) | 20,594.05 (P1: -41.3%, P3A: +4.1%) | 21,974.65 (P1: -29.5%, P3A: +21.4%) | 15,870.08 (P1: -40.7%, P3A: +0.5%) |
| Front Requests (8s) | 399,116 | 166,777 | 177,985 | 128,549 |
| Front Transfer MB/s | 8.77 (P1: -7.5%, P3A: +1.4%) | 6.74 (P1: -41.8%, P3A: +4.2%) | 3.56 (P1: -30.7%, P3A: +21.5%) | 2.85 (P1: -41.5%, P3A: +0.4%) |
| Front Avg ms | 10.20 (P1: +6.1%, P3A: -0.6%) | 25.76 (P1: +77.5%, P3A: -2.9%) | 23.08 (P1: +41.2%, P3A: -18.1%) | 31.88 (P1: +67.6%, P3A: -0.5%) |
| Front Stdev ms | 2.36 (P1: +9.8%, P3A: +2.2%) | 14.24 (P1: +350.6%, P3A: +13.2%) | 7.31 (P1: +52.3%, P3A: -19.2%) | 7.34 (P1: +178.0%, P3A: -4.7%) |
| Front P50 ms | 9.99 (P1: +5.7%, P3A: -0.7%) | 21.29 (P1: +49.7%, P3A: -2.5%) | 22.38 (P1: +42.1%, P3A: -17.4%) | 31.18 (P1: +63.9%, P3A: +0.1%) |
| Front P75 ms | 11.54 (P1: +6.1%, P3A: -0.6%) | 25.20 (P1: +56.5%, P3A: -3.0%) | 26.97 (P1: +42.5%, P3A: -17.9%) | 35.84 (P1: +72.5%, P3A: -1.3%) |
| Front P90 ms | 13.19 (P1: +6.7%, P3A: -0.5%) | 40.48 (P1: +121.9%, P3A: -3.7%) | 32.10 (P1: +42.8%, P3A: -18.6%) | 41.10 (P1: +83.8%, P3A: -2.7%) |
| Front P99 ms | 16.81 (P1: +7.3%, P3A: +0.6%) | 84.69 (P1: +245.4%, P3A: +11.3%) | 45.87 (P1: +46.6%, P3A: -19.5%) | 53.71 (P1: +113.4%, P3A: -0.8%) |
| Front Max ms | 40.09 (P1: +60.9%, P3A: +51.1%) | 164.63 (P1: +334.3%, P3A: +17.7%) | 73.06 (P1: +39.6%, P3A: -25.3%) | 71.32 (P1: +91.2%, P3A: -16.1%) |
| Front Non-2xx (8s) | 279,375 | 116,737 | 124,588 | 89,979 |
| Front Socket Errors | `0` | `0` | `0` | `0` |
| **Kernel & OS Impact During UDP Collector Blackhole (8s Window)** | | | | |
| Blackhole Peak RSS MiB | 70.37 (P1: +11.2%, P3A: +0.3%) | 1,651.20 (P1: +13.9%, P3A: -0.1%) | 263.21 (P1: +19.9%, P3A: +9.9%) | 153.24 (P1: +75.0%, P3A: +3.3%) |
| Worker CPU ms (8s) | 23,833.37 | 32,310.63 | 32,040.91 | 31,949.49 |
| Aurora Front / Shadow CPU ms (8s) | 23,790.22 / 43.14 | N/A | N/A | N/A |
| Guest CPU User % / Sys % / SoftIRQ % | 10.3% / 22.9% / 14.6% | 46.8% / 13.6% / 10.8% | 47.1% / 15.1% / 11.5% | 39.4% / 16.8% / 12.6% |
| Blackhole Guest Steal (`%st`) | 10.456% (P1: -2.01 pp, P3A: -1.32 pp) | 7.066% (P1: -4.62 pp, P3A: -0.30 pp) | 7.175% (P1: -2.06 pp, P3A: -0.43 pp) | 8.409% (P1: +0.43 pp, P3A: -0.82 pp) |
| Blackhole `NET_RX` / `NET_TX` SoftIRQs Δ (8s) | 460,478 / 184,404 | 293,709 / 198,187 | 289,960 / 177,861 | 304,118 / 183,849 |
| Blackhole Voluntary / NonVol Csw Δ (8s) | 70,454 / 744 | 1,211 / 954 | 0 / 0 | 228 / 59 |
| Blackhole VFS `syscr` / `syscw` Δ (8s) | 0 / 800,090 | 0 / 334,568 | 870,448 / 360,217 | 516,754 / 50 |
| Blackhole TCP `RetransSegs` Δ (8s) | 0 | 0 | 0 | 0 |

### 5.2 UDP Blackhole & ICMP Unreachable Telemetry (`:8126`)

| Metric | Aurora | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|
| **UDP Collector Blackhole & ICMP Unreachable Telemetry (`:8126`, 8s Fault Window)** | | | | |
| Run ID | `p3-aurora-statsd-std` | `p3-kong-statsd-std` | `p3-traefik-statsd-std` | `p3-envoy-statsd-std` |
| Fault Window Seconds | 9.17 | 9.49 | 9.04 | 9.40 |
| Gateway Host `Udp.OutDatagrams` Δ (8s) | 21 | 41,806 | 3,133 | 415,113 |
| Wire UDP Packets / Bytes Hitting Dead `:8126` (`iptables`) | 17 pkts / 15,448 B | 41,242 pkts / 59,590,658 B | 2,377 pkts / 174,611 B | 415,112 pkts / 30,451,647 B |
| Collector `ICMP DestUnreach` Sent (`obs` `iptables`) | 13 | 13 | 13 | 10 |
| Gateway `Icmp.InDestUnreachs` Received (`velda-gw`) | 15 | 14 | 14 | 10 |
| New Gateway Error/Refused Log Lines During Blackhole | 0 | 24 | 0 | 0 |

**Sources of Measurement Variance / Error (Part A — Phase 3B):**
- **Kernel ICMP rate-limiting & socket error behavior**: With `:8126` closed, Linux on `velda-obs` emitted `10`–`13` rate-limited `ICMP Destination Unreachable` packets over `8s` across all four proxies. `Aurora` (`17` UDP packets / `15,448 B`) logged `0` new errors and held frontline RPS at `49,773.52` (`P1: -5.9%, P3A: +1.4%`). `Kong` (`41,242` packets / `59.59 MB`) logged `24` `send() failed (111: Connection refused)` lines (`statsd_logger.lua`). `Traefik` dropped UDP emissions to `2,377` packets (`174,611 B`) upon ICMP `ECONNREFUSED` (`bhRPS 21,974.65`, `P3A: +21.4%`), whereas `Envoy` kept emitting `415,112` packets (`30.45 MB`, `0` logged errors at `error` level).

---

# Part B — DogStatsD (`:8125`, `|#key:val` Tagged UDP)

## 6. Part B — Phase 2: Normal Production DogStatsD (10 Routes, `1s` Flush)

Target: `/tmp/wrk_p2_10r.lua` across 10 routes (`95% 200`, `2% 404`, `1% 401`, `1% 429`, `1% 502`) pushing DogStatsD UDP to `192.168.122.20:8125`.

### 6.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | APISIX | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p2-aurora-dogstatsd` | `p2-apisix-dogstatsd` | `p2-kong-dogstatsd` | `p2-traefik-dogstatsd` | `p2-envoy-dogstatsd` |
| Routes Configured | 10 | 10 | 10 | 10 | 10 |
| Med RPS | 49,314.24 (-6.7%) | 25,158.30 (-39.9%) | 16,166.41 (-53.9%) | 17,757.59 (-43.0%) | 16,864.40 (-37.0%) |
| Min..Max RPS (3 runs) | 48,973.02..49,999.85 | 25,091.09..25,439.30 | 15,589.44..16,722.92 | 17,751.30..18,754.64 | 16,756.17..17,484.77 |
| Med Requests (8s) | 395,635 (-6.8%) | 201,963 (-40.0%) | 129,795 (-53.9%) | 142,569 (-43.0%) | 135,207 (-37.1%) |
| Transfer MB/s | 8.30 (-12.4%) | 4.27 (-43.4%) | 5.16 (-55.4%) | 2.73 (-46.9%) | 2.90 (-40.5%) |
| Latency Avg ms | 10.29 (+7.1%) | 20.79 (+71.1%) | 36.66 (+152.7%) | 28.71 (+75.6%) | 30.20 (+58.8%) |
| Latency Stdev ms | 2.32 (+7.9%) | 10.34 (+329.0%) | 31.14 (+885.4%) | 8.73 (+81.9%) | 6.90 (+161.4%) |
| Latency P50 ms | 10.09 (+6.8%) | 17.66 (+46.7%) | 22.24 (+56.4%) | 27.63 (+75.4%) | 29.32 (+54.2%) |
| Latency P75 ms | 11.66 (+7.2%) | 22.54 (+66.0%) | 45.12 (+180.2%) | 32.99 (+74.4%) | 34.37 (+65.4%) |
| Latency P90 ms | 13.29 (+7.5%) | 35.67 (+136.7%) | 81.58 (+347.3%) | 39.26 (+74.6%) | 39.27 (+75.6%) |
| Latency P99 ms | 16.85 (+7.6%) | 56.32 (+205.3%) | 151.01 (+515.9%) | 56.12 (+79.4%) | 48.46 (+92.5%) |
| Latency Max ms | 26.24 (+5.3%) | 223.54 (+288.3%) | 245.92 (+548.7%) | 380.50 (+627.3%) | 79.01 (+111.8%) |
| Non-2xx Responses (8s med) | 19,773 | 10,088 | 6,482 | 7,120 | 6,750 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 30,420.40 (-7.5%) | 17,202.45 (-35.0%) | 11,824.16 (-49.3%) | 10,760.81 (-36.9%) | 11,576.36 (-35.8%) |
| Pass 2 Requests (8s) | 244,142 (-7.6%) | 138,296 (-34.9%) | 94,958 (-49.3%) | 86,373 (-37.0%) | 92,926 (-35.9%) |
| Instructions / Request (Total) | 58,885.5 (-1.4%) | 171,696.6 (+69.0%) | 285,845.1 (+126.0%) | 273,811.0 (+38.1%) | 210,430.3 (+38.3%) |
| User Instructions / Req (`:u`) | 17,290.9 (-1.8%) | 111,517.7 (+98.7%) | 187,297.3 (+139.0%) | 198,446.6 (+38.2%) | 121,264.6 (+20.9%) |
| Kernel Instructions / Req (`:k`) | 41,158.5 (-0.8%) | 57,258.0 (+30.9%) | 94,993.5 (+109.2%) | 74,449.4 (+35.2%) | 87,020.3 (+81.6%) |
| Kernel Instruction Share (`:k` / Total) | 69.90% (+0.42 pp) | 33.35% (-9.68 pp) | 33.23% (-2.67 pp) | 27.19% (-0.59 pp) | 41.35% (+9.86 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 82.05% (-1.83 pp) | 47.35% (-10.20 pp) | 43.81% (-4.78 pp) | 44.15% (+0.37 pp) | 41.63% (+10.34 pp) |
| IPC (Insns / Cycle) | 0.508 (-4.0%) | 0.467 (-3.9%) | 0.491 (+5.1%) | 0.540 (+10.4%) | 0.358 (-4.3%) |
| Branch Miss % | 1.310% (+0.00 pp) | 1.549% (+0.27 pp) | 1.805% (+0.05 pp) | 1.124% (+0.02 pp) | 3.122% (-0.44 pp) |
| L1d Cache Miss % | 10.123% (-0.04 pp) | 12.926% (+0.52 pp) | 11.156% (-1.46 pp) | 7.687% (-0.56 pp) | 10.048% (+0.31 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.200% (-0.00 pp) | 0.664% (+0.31 pp) | 0.600% (+0.08 pp) | 0.367% (-0.01 pp) | 0.586% (+0.00 pp) |
| Perf Context Switches | 30,625 (-21.3%) | 4,350 (-64.0%) | 2,227 (-62.9%) | 31,725 (+34.8%) | 3,334 (+5.4%) |
| Perf CPU Migrations | 0 | 0 | 0 | 1,338 | 22 |
| Perf Page Faults | 3,213 (+175.3%) | 20,435 (-38.4%) | 17,637 (-38.5%) | 7,412 (-53.1%) | 1,283 (+397.3%) |
| Perf Task-Clock ms | 24,027.70 (+2.2%) | 29,141.08 (+6.4%) | 29,641.57 (+3.0%) | 29,307.15 (-2.4%) | 29,498.78 (+0.6%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 49,192.23 (-5.2%) | 23,844.56 (-38.6%) | 14,517.81 (-56.7%) | 16,903.58 (-42.2%) | 16,194.16 (-37.2%) |
| Pass 3 Requests (6s) | 296,116 (-5.3%) | 143,753 (-38.6%) | 87,451 (-56.8%) | 101,843 (-42.3%) | 97,449 (-37.3%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,477,798 (-6.3%) | 820,340 (-26.5%) | 832,401 (-6.3%) | 1,032,517 (-11.2%) | 845,898 (-5.3%) |
| Syscalls / Request | 4.991 (-1.1%) | 5.707 (+19.7%) | 9.518 (+116.9%) | 10.138 (+53.8%) | 8.680 (+51.2%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.273 (-16.5%) | 0.031 (-35.4%) | 0.024 (-29.4%) | 0.260 (+796.6%) | 0.073 (+2.8%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.887 (+0.1%) | 1.883 (-0.1%) | 1.698 (-2.0%) | 4.702 (+1.6%) | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg+sendmmsg`) / Req | 1.887 (+0.1%) | 2.829 (+50.4%) | 6.913 (+299.6%) | 4.609 (+142.3%) | 4.765 (+152.5%) |
| Batched UDP `sendmmsg` Calls (6s) | 6 | 0 | 0 | 0 | 0 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 4 (0.028/1k) | 0 (0.000/1k) | 15,951 (156.623/1k) | 1,988 (20.400/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 115 | 16 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 335,825 (1,134.1/1k) | 354,377 (2,465.2/1k) | 283,835 (3,245.6/1k) | 350,954 (3,446.0/1k) | 324,867 (3,333.7/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 11.70% (-0.37 pp) | 37.82% (+6.76 pp) | 38.02% (+0.82 pp) | 41.31% (-1.82 pp) | 41.01% (-15.91 pp) |
| Guest CPU Sys % (`/proc/stat`) | 25.35% (-1.54 pp) | 24.04% (-6.82 pp) | 22.82% (-3.34 pp) | 20.58% (+1.00 pp) | 19.62% (+6.23 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 17.36% (-0.91 pp) | 12.89% (-2.13 pp) | 12.31% (-3.08 pp) | 13.32% (-2.31 pp) | 12.75% (-0.57 pp) |
| Guest CPU Idle % (`/proc/stat`) | 33.94% (+3.63 pp) | 15.19% (+5.09 pp) | 17.62% (+8.05 pp) | 17.02% (+4.60 pp) | 17.29% (+8.89 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.653% (-0.81 pp) | 10.056% (-2.90 pp) | 9.236% (-2.45 pp) | 7.775% (-1.46 pp) | 9.330% (+1.35 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,420 / 55,240 (77.09%) | 48,530 / 47,240 (49.33%) | 50,100 / 46,130 (47.94%) | 52,790 / 42,070 (44.35%) | 53,300 / 41,700 (43.89%) |
| Worker CPU ms (`schedstat`) | 71,653.61 (+3.7%) | 95,764.99 (+0.9%) | 96,231.62 (+0.5%) | 94,860.72 (-0.5%) | 94,994.91 (-1.0%) |
| Aurora Front / Shadow CPU ms | 71,551.86 / 101.75 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 465,151 (-25.8%) | 18,550 (-30.5%) | 14,231 (+34.5%) | 644,645 (+1992.1%) | 22,927 (+153.0%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,073,632 (-10.1%) | 2,559,892 (-15.2%) | 2,317,351 (-17.3%) | 2,872,636 (+9.8%) | 2,497,895 (+18.7%) |
| Worker Voluntary Csw Δ | 196,750 (-27.2%) | 2,392 (-67.2%) | 1,235 (-40.2%) | 0 | 424 (+18.4%) |
| Worker Non-Voluntary Csw Δ | 2,058 (+25.8%) | 4,848 (+45.3%) | 3,934 (+136.4%) | 0 | 3 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 0.000 | 4.936 | 4.018 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.005 | 2.007 | 5.075 | 0.000 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,315,814 (-13.6%) | 1,021,418 (-17.9%) | 868,690 (-26.4%) | 972,993 (-11.7%) | 909,091 (+7.6%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 540,232 (-9.7%) | 516,360 (+10.2%) | 496,636 (-4.6%) | 750,079 (+28.7%) | 526,844 (-19.8%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,453 / 24,063 / 1,729 | 17,709 / 3,794 / 18,507 | 20,388 / 3,328 / 12,237 | 25,833 / 17,845 / 1,963 | 34,980 / 8,527 / 1,675 |
| TCP `InSegs` / `OutSegs` Δ | 2,393,563 / 2,432,334 | 1,228,758 / 1,310,274 | 791,057 / 970,520 | 883,914 / 922,028 | 832,494 / 1,152,564 |
| TCP `RetransSegs` Δ | 0 | 0 | 9 | 0 | 0 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 70.24 (+11.0%) | 266.17 (+10.2%) | 1,562.70 (+7.8%) | 250.38 (+14.0%) | 142.17 (+62.4%) |
| Peak PSS MiB | 41.73 (+6.7%) | 187.25 (+14.9%) | 1,482.05 (+8.2%) | 250.37 (+14.0%) | 139.98 (+63.9%) |
| Peak VmSize MiB | 493.29 (-0.0%) | 5,134.05 (+0.5%) | 14,130.80 (+0.8%) | 1,635.29 (+0.1%) | 3,285.91 (+0.0%) |
| Open FDs | 586 (-7.3%) | 568 (+2.3%) | 506 (-19.9%) | 472 (+37.2%) | 3,861 (+645.4%) |
| Minor / Major Page Faults Δ | 0 / 0 | 63,777 / 0 | 106,717 / 0 | 12,100 / 0 | 2,451 / 0 |

### 6.2 DogStatsD UDP Export & Collector Telemetry (`:8125`, Separated from `:8080`)

| Metric | Aurora | APISIX | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|---:|
| **DogStatsD UDP Export & Collector Telemetry (`:8125`, Pass 1 Export Window, Separated from `:8080`)** | | | | | |
| Run ID | `p2-aurora-dogstatsd` | `p2-apisix-dogstatsd` | `p2-kong-dogstatsd` | `p2-traefik-dogstatsd` | `p2-envoy-dogstatsd` |
| Export Window Seconds | 27.55 | 27.22 | 28.11 | 27.75 | 27.59 |
| Gateway Host `Udp.OutDatagrams` Δ (`velda-gw`) | 65 | 610,098 | 2,068,243 | 1,335,916 | 1,238,833 |
| Wire RX Packets on `:8125` (`iptables STATSD_ACCT_IN`) | 54 | 608,318 | 2,064,852 | 1,315,118 | 1,238,775 |
| Wire RX Bytes / Rate on `:8125` (`iptables`) | 49,718 B (1.76 KB/s) | 568,791,366 B (20,407.56 KB/s) | 174,687,295 B (6,068.06 KB/s) | 173,644,679 B (6,110.43 KB/s) | 121,455,453 B (4,299.02 KB/s) |
| Avg Wire Bytes / UDP Datagram | 920.7 | 935.0 | 84.6 | 132.0 | 98.0 |
| Exporter UDP Packets Received (`statsd_exporter_udp_packets_total`) | 54 (2.0/s) | 574,279 (21,099.0/s) | 1,917,312 (68,199.5/s) | 1,254,788 (45,214.8/s) | 1,234,728 (44,753.2/s) |
| Metric Samples Ingested (`statsd_exporter_samples_total`) | 1,073 (39.0/s) | 3,445,674 (126,593.7/s) | 1,917,312 (68,199.5/s) | 1,254,788 (45,214.8/s) | 1,246,872 (45,193.4/s) |
| Avg Samples / Wire UDP Datagram | 19.87 | 5.66 | 0.93 | 0.95 | 1.01 |
| Lines Parsed (`statsd_exporter_lines_total`) | 1,127 | 3,445,674 | 1,917,312 | 2,509,576 | 1,246,872 |
| Events by Type (`counter / gauge / observer`) | 1,019 / 54 / 0 | 574,279 / 0 / 2,871,395 | 320,087 / 0 / 1,597,225 | 3,849 / 5 / 1,251,477 | 8,330 / 4,509 / 1,234,033 |
| Tags Parsed / Tag Errors | 695 / 0 | 3,445,674 / 0 | 1,917,312 / 0 | 1,254,788 / 0 | 1,246,035 / 0 |
| Exporter App Drops (`udp_packet_drops_total`) | 0 | 0 | 0 | 0 | 0 |
| Collector Kernel `Udp.RcvbufErrors` Δ (`velda-obs`) | 0 | 34,039 | 147,540 | 60,330 | 4,047 |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 11` | `0 / 2` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part B — Phase 2):**
- **Tag serialization & datagram packing mechanics**:
  - `Aurora` (`54` UDP packets, `1,073` samples, `695` tags, `0` tag errors, `920.7 B/pkt`, `1.76 KB/s` wire, `0` `RcvbufErrors`): `6` `sendmmsg` calls in Pass 3, `0` futex, `insns/req` `58,885.5` (`-1.4%` vs `P1`).
  - `APISIX` (`datadog` plugin, `6` samples/entry batching): emitted `574,279` UDP packets carrying `3,445,674` samples and `3,445,674` tags (`20,407.56 KB/s` = `~20 MB/s` wire rate), triggering `34,039` kernel `Udp.RcvbufErrors` on `velda-obs` and reducing RPS `-39.9%` (`25,158.30`, `P99 56.32 ms`).
  - `Kong` (`datadog` plugin, unbatched `1` metric/datagram via `statsd_logger.lua`): `2,068,243` `Udp.OutDatagrams`, `1,917,312` packets received (`84.6 B/pkt`, `147,540` `RcvbufErrors`), raising Pass 3 `syscalls/req` from `4.388` to `9.518`, `sock_write/req` to `6.913`, `P99` to `151.01 ms`, and dropping RPS `-53.9%`.
  - `Traefik` (`1,254,788` packets, `132.0 B/pkt`, `6,110.43 KB/s`, `60,330` `RcvbufErrors`, `RPS -43.0%`) emitted unbatched `go-kit/dogstatsd` datagrams (`futex = 15,951`), while `Envoy` (`max_bytes_per_datagram=1432`) still transmitted `1,234,728` packets (`1.01` samples/pkt, `98.0 B/pkt`, `4,299.02 KB/s`, `4,047` `RcvbufErrors`, `RPS -37.0%`) due to per-request histogram updates.

---

## 7. Part B — Phase 3A: High-Cardinality DogStatsD Stress (500 Routes × 10 Statuses)

Target: `/tmp/wrk_p3_500r.lua` cycling all `5,000` `(route, status)` combinations pushing to `192.168.122.20:8125`.

### 7.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | APISIX | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p3-aurora-dogstatsd` | `p3-apisix-dogstatsd` | `p3-kong-dogstatsd` | `p3-traefik-dogstatsd` | `p3-envoy-dogstatsd` |
| Routes Configured | 500 | 500 | 500 | 500 | 500 |
| Med RPS | 49,318.47 (-6.7%) | 19,804.69 (-52.7%) | 15,145.72 (-56.8%) | 15,750.96 (-49.5%) | 15,518.92 (-42.0%) |
| Min..Max RPS (3 runs) | 48,665.69..49,555.83 | 19,283.73..20,099.19 | 15,095.22..16,190.92 | 15,341.61..16,185.70 | 15,474.84..16,119.04 |
| Med Requests (8s) | 395,460 (-6.9%) | 158,839 (-52.8%) | 122,660 (-56.5%) | 126,311 (-49.5%) | 124,381 (-42.1%) |
| Transfer MB/s | 8.69 (-8.3%) | 3.62 (-52.1%) | 4.95 (-57.3%) | 2.55 (-50.4%) | 2.79 (-42.7%) |
| Latency Avg ms | 10.29 (+7.1%) | 27.95 (+130.0%) | 39.56 (+172.6%) | 32.41 (+98.2%) | 32.83 (+72.6%) |
| Latency Stdev ms | 2.35 (+9.3%) | 18.77 (+678.8%) | 33.45 (+958.5%) | 10.82 (+125.4%) | 7.25 (+174.6%) |
| Latency P50 ms | 10.07 (+6.6%) | 21.19 (+76.0%) | 22.97 (+61.5%) | 30.99 (+96.8%) | 31.85 (+67.5%) |
| Latency P75 ms | 11.64 (+7.0%) | 27.96 (+105.9%) | 51.51 (+219.9%) | 37.54 (+98.4%) | 36.98 (+78.0%) |
| Latency P90 ms | 13.30 (+7.6%) | 51.11 (+239.2%) | 90.74 (+397.5%) | 44.80 (+99.3%) | 42.29 (+89.1%) |
| Latency P99 ms | 17.01 (+8.6%) | 108.76 (+489.5%) | 154.82 (+531.4%) | 64.40 (+105.8%) | 53.65 (+113.2%) |
| Latency Max ms | 26.00 (+4.4%) | 394.61 (+585.4%) | 242.72 (+540.3%) | 198.95 (+280.3%) | 75.93 (+103.5%) |
| Non-2xx Responses (8s med) | 276,815 | 111,178 | 85,859 | 88,417 | 87,064 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 30,092.02 (-8.5%) | 12,936.34 (-51.1%) | 11,544.44 (-50.5%) | 8,665.20 (-49.2%) | 10,539.21 (-41.6%) |
| Pass 2 Requests (8s) | 241,336 (-8.7%) | 103,764 (-51.2%) | 92,576 (-50.6%) | 69,463 (-49.3%) | 84,463 (-41.7%) |
| Instructions / Request (Total) | 59,109.5 (-1.0%) | 223,605.2 (+120.0%) | 287,353.5 (+127.2%) | 354,577.6 (+78.9%) | 257,565.8 (+69.3%) |
| User Instructions / Req (`:u`) | 17,750.0 (+0.8%) | 158,381.6 (+182.2%) | 188,907.5 (+141.1%) | 274,206.6 (+90.9%) | 166,962.3 (+66.5%) |
| Kernel Instructions / Req (`:k`) | 41,131.7 (-0.9%) | 61,520.8 (+40.7%) | 95,288.5 (+109.9%) | 82,445.3 (+49.7%) | 88,575.0 (+84.9%) |
| Kernel Instruction Share (`:k` / Total) | 69.59% (+0.11 pp) | 27.51% (-15.52 pp) | 33.16% (-2.74 pp) | 23.25% (-4.53 pp) | 34.39% (+2.90 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 81.12% (-2.76 pp) | 39.23% (-18.32 pp) | 42.89% (-5.70 pp) | 41.71% (-2.07 pp) | 40.24% (+8.95 pp) |
| IPC (Insns / Cycle) | 0.508 (-4.0%) | 0.426 (-12.3%) | 0.477 (+2.1%) | 0.580 (+18.6%) | 0.396 (+5.9%) |
| Branch Miss % | 1.326% (+0.02 pp) | 1.769% (+0.49 pp) | 1.873% (+0.12 pp) | 1.022% (-0.08 pp) | 2.631% (-0.93 pp) |
| L1d Cache Miss % | 10.135% (-0.03 pp) | 11.976% (-0.43 pp) | 11.428% (-1.18 pp) | 7.619% (-0.62 pp) | 10.151% (+0.42 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.193% (-0.01 pp) | 0.857% (+0.50 pp) | 0.568% (+0.05 pp) | 0.376% (-0.00 pp) | 0.545% (-0.04 pp) |
| Perf Context Switches | 30,747 (-21.0%) | 2,613 (-78.3%) | 2,134 (-64.4%) | 32,500 (+38.1%) | 3,087 (-2.4%) |
| Perf CPU Migrations | 0 | 0 | 0 | 1,197 | 50 |
| Perf Page Faults | 46 (-96.1%) | 15,116 (-54.4%) | 12,120 (-57.8%) | 11,823 (-25.2%) | 164 (-36.4%) |
| Perf Task-Clock ms | 24,130.10 (+2.7%) | 29,636.42 (+8.2%) | 29,949.62 (+4.1%) | 29,263.55 (-2.5%) | 29,454.80 (+0.5%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 47,446.43 (-8.6%) | 18,779.39 (-51.7%) | 15,001.88 (-55.3%) | 14,477.03 (-50.5%) | 15,034.50 (-41.7%) |
| Pass 3 Requests (6s) | 285,367 (-8.7%) | 112,887 (-51.8%) | 91,525 (-54.8%) | 87,109 (-50.6%) | 91,711 (-41.0%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,418,066 (-10.1%) | 647,695 (-42.0%) | 952,909 (+7.2%) | 909,934 (-21.8%) | 795,816 (-10.9%) |
| Syscalls / Request | 4.969 (-1.5%) | 5.738 (+20.3%) | 10.411 (+137.3%) | 10.446 (+58.4%) | 8.677 (+51.1%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.259 (-20.8%) | 0.025 (-47.9%) | 0.028 (-17.6%) | 0.292 (+906.9%) | 0.070 (-1.4%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.884 (-0.1%) | 1.898 (+0.7%) | 1.858 (+7.3%) | 4.702 (+1.6%) | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg+sendmmsg`) / Req | 1.884 (-0.1%) | 2.841 (+51.0%) | 7.556 (+336.8%) | 4.808 (+152.8%) | 4.769 (+152.7%) |
| Batched UDP `sendmmsg` Calls (6s) | 6 | 0 | 0 | 0 | 0 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 8 (0.071/1k) | 0 (0.000/1k) | 14,455 (165.942/1k) | 2,035 (22.189/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 176 | 1 | 0 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 346,700 (1,214.9/1k) | 344,763 (3,054.1/1k) | 320,628 (3,503.2/1k) | 340,271 (3,906.3/1k) | 337,943 (3,684.9/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 11.68% (-0.39 pp) | 43.53% (+12.47 pp) | 37.85% (+0.66 pp) | 44.69% (+1.55 pp) | 41.61% (-15.31 pp) |
| Guest CPU Sys % (`/proc/stat`) | 26.56% (-0.33 pp) | 16.94% (-13.92 pp) | 21.89% (-4.27 pp) | 20.20% (+0.61 pp) | 18.24% (+4.85 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 16.84% (-1.42 pp) | 13.63% (-1.39 pp) | 11.80% (-3.59 pp) | 13.28% (-2.34 pp) | 13.41% (+0.09 pp) |
| Guest CPU Idle % (`/proc/stat`) | 33.13% (+2.82 pp) | 17.37% (+7.27 pp) | 19.51% (+9.94 pp) | 14.31% (+1.89 pp) | 17.67% (+9.27 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 11.776% (-0.69 pp) | 8.527% (-4.42 pp) | 8.950% (-2.74 pp) | 7.523% (-1.72 pp) | 9.060% (+1.08 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,670 / 56,160 (77.11%) | 56,560 / 39,610 (41.19%) | 51,310 / 45,440 (46.97%) | 56,860 / 40,940 (41.86%) | 54,210 / 40,890 (43.00%) |
| Worker CPU ms (`schedstat`) | 72,842.25 (+5.4%) | 96,170.90 (+1.4%) | 96,743.99 (+1.0%) | 97,807.75 (+2.6%) | 95,103.44 (-0.9%) |
| Aurora Front / Shadow CPU ms | 72,736.01 / 106.24 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 455,499 (-27.4%) | 15,480 (-42.0%) | 16,096 (+52.1%) | 804,377 (+2510.4%) | 20,753 (+129.0%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,026,959 (-11.5%) | 2,332,095 (-22.8%) | 2,347,009 (-16.2%) | 2,952,451 (+12.8%) | 2,436,649 (+15.8%) |
| Worker Voluntary Csw Δ | 191,887 (-29.0%) | 1,601 (-78.1%) | 2,491 (+20.7%) | 0 | 480 (+34.1%) |
| Worker Non-Voluntary Csw Δ | 2,208 (+35.0%) | 4,249 (+27.3%) | 3,578 (+115.0%) | 0 | 57 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.000 | 0.000 | 4.943 | 4.019 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 2.006 | 2.008 | 5.486 | 0.000 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,297,446 (-14.8%) | 925,168 (-25.6%) | 882,314 (-25.2%) | 966,331 (-12.4%) | 884,044 (+4.7%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 514,217 (-14.1%) | 569,085 (+21.4%) | 512,562 (-1.6%) | 794,093 (+36.3%) | 517,681 (-21.2%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,813 / 24,102 / 1,525 | 20,407 / 3,020 / 15,373 | 19,996 / 3,390 / 11,011 | 35,465 / 19,886 / 2,530 | 36,597 / 7,987 / 1,615 |
| TCP `InSegs` / `OutSegs` Δ | 2,386,296 / 2,425,273 | 963,118 / 1,097,067 | 761,542 / 933,795 | 775,166 / 848,219 | 769,292 / 1,153,471 |
| TCP `RetransSegs` Δ | 0 | 0 | 0 | 0 | 0 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 69.78 (+10.2%) | 456.55 (+89.0%) | 1,646.93 (+13.6%) | 293.80 (+33.8%) | 149.49 (+70.7%) |
| Peak PSS MiB | 41.90 (+7.1%) | 378.02 (+131.9%) | 1,564.16 (+14.2%) | 293.80 (+33.8%) | 147.31 (+72.5%) |
| Peak VmSize MiB | 493.80 (+0.1%) | 5,324.97 (+4.2%) | 14,211.01 (+1.4%) | 1,700.77 (+4.1%) | 3,285.91 (+0.0%) |
| Open FDs | 599 (-5.2%) | 528 (-4.9%) | 545 (-13.8%) | 319 (-7.3%) | 3,993 (+670.8%) |
| Minor / Major Page Faults Δ | 0 / 0 | 36,345 / 0 | 60,449 / 0 | 34,742 / 0 | 3,922 / 0 |

### 7.2 DogStatsD UDP Export & Collector Telemetry (`:8125`, Separated from `:8080`)

| Metric | Aurora | APISIX | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|---:|
| **DogStatsD UDP Export & Collector Telemetry (`:8125`, Pass 1 Export Window, Separated from `:8080`)** | | | | | |
| Run ID | `p3-aurora-dogstatsd` | `p3-apisix-dogstatsd` | `p3-kong-dogstatsd` | `p3-traefik-dogstatsd` | `p3-envoy-dogstatsd` |
| Export Window Seconds | 27.32 | 27.83 | 28.72 | 27.43 | 27.66 |
| Gateway Host `Udp.OutDatagrams` Δ (`velda-gw`) | 65 | 478,068 | 2,061,395 | 1,321,597 | 1,145,752 |
| Wire RX Packets on `:8125` (`iptables STATSD_ACCT_IN`) | 56 | 476,744 | 2,046,567 | 1,228,873 | 1,145,460 |
| Wire RX Bytes / Rate on `:8125` (`iptables`) | 58,615 B (2.10 KB/s) | 445,979,584 B (15,648.32 KB/s) | 173,164,426 B (5,888.79 KB/s) | 164,604,919 B (5,861.21 KB/s) | 116,713,131 B (4,120.12 KB/s) |
| Avg Wire Bytes / UDP Datagram | 1,046.7 | 935.5 | 84.6 | 133.9 | 101.9 |
| Exporter UDP Packets Received (`statsd_exporter_udp_packets_total`) | 56 (2.0/s) | 468,219 (16,822.9/s) | 1,911,490 (66,564.0/s) | 1,178,171 (42,958.9/s) | 1,142,527 (41,300.6/s) |
| Metric Samples Ingested (`statsd_exporter_samples_total`) | 1,242 (45.5/s) | 2,809,314 (100,937.6/s) | 1,911,490 (66,564.0/s) | 1,172,648 (42,757.5/s) | 1,208,592 (43,688.7/s) |
| Avg Samples / Wire UDP Datagram | 22.18 | 5.89 | 0.93 | 0.95 | 1.06 |
| Lines Parsed (`statsd_exporter_lines_total`) | 1,298 | 2,809,314 | 1,911,490 | 2,356,382 | 1,208,592 |
| Events by Type (`counter / gauge / observer`) | 1,186 / 56 / 0 | 468,368 / 0 / 2,341,842 | 319,535 / 0 / 1,591,955 | 135,578 / 5 / 1,039,739 | 51,996 / 17,923 / 1,138,673 |
| Tags Parsed / Tag Errors | 850 / 0 | 2,809,314 / 0 | 1,911,490 / 0 | 1,173,748 / 0 | 1,207,777 / 0 |
| Exporter App Drops (`udp_packet_drops_total`) | 0 | 0 | 0 | 0 | 0 |
| Collector Kernel `Udp.RcvbufErrors` Δ (`velda-obs`) | 0 | 8,525 | 135,077 | 37,956 | 2,933 |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 11` | `0 / 2` | `0 / 0` | `0 / 0` |

**Sources of Measurement Variance / Error (Part B — Phase 3A):**
- **500-route DogStatsD cardinality effects**:
  - `Aurora` (`1,242` samples, `850` tags, `56` UDP packets, `1,046.7 B/pkt`, `2.10 KB/s`, `0` `RcvbufErrors`): `RSS 69.78 MiB`, `insns/req 59,109.5` (`-1.0%` vs `P1`), `RPS 49,318.47` (`-6.7%`).
  - `APISIX` (`468,219` packets, `2,809,314` samples/tags, `15,648.32 KB/s`, `8,525` `RcvbufErrors`): Lua per-route batch tables expanded RSS from `266.17 MiB` (`P2`) to `456.55 MiB` (`+89.0%` vs `P1`) and increased `P99` to `108.76 ms` (`+489.5%`, `RPS -52.7%`).
  - `Kong` (`1,911,490` packets, `135,077` `RcvbufErrors`, `RPS -56.8%`): `syscalls/req` reached `10.411`, `sock_write/req` `7.556`, and `P99` `154.82 ms`.
  - `Traefik` (`1,178,171` packets, `37,956` `RcvbufErrors`, `RPS -49.5%`, `insns/req 354,577.6` `+78.9%`) and `Envoy` (`1,142,527` packets, `2,933` `RcvbufErrors`, `RPS -42.0%`) maintained multi-thousand-PPS UDP telemetry streams.

---

## 8. Part B — Phase 3B: DogStatsD Collector Blackhole (`:8125` Closed / ICMP Port Unreachable)

`statsd-only` container removed (`1.5s` settle) while `wrk -t4 -c512` runs `8s` against `:8080`.

### 8.1 Main Dataplane Traffic (`:8080`) & Kernel Impact During UDP Blackhole

| Metric | Aurora | APISIX | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Traffic (`:8080`, 8s, `wrk -t4 -c512`) During UDP Blackhole (`:8125` Closed / ICMP Unreachable)** | | | | | |
| Run ID | `p3-aurora-dogstatsd` | `p3-apisix-dogstatsd` | `p3-kong-dogstatsd` | `p3-traefik-dogstatsd` | `p3-envoy-dogstatsd` |
| Front RPS | 48,959.56 (P1: -7.4%, P3A: -0.7%) | 19,736.67 (P1: -52.9%, P3A: -0.3%) | 16,104.03 (P1: -54.1%, P3A: +6.3%) | 19,659.85 (P1: -36.9%, P3A: +24.8%) | 15,897.96 (P1: -40.6%, P3A: +2.4%) |
| Front Requests (8s) | 392,741 | 159,862 | 130,438 | 159,242 | 127,387 |
| Front Transfer MB/s | 8.62 (P1: -9.1%, P3A: -0.8%) | 3.61 (P1: -52.2%, P3A: -0.3%) | 5.27 (P1: -54.5%, P3A: +6.5%) | 3.18 (P1: -38.1%, P3A: +24.7%) | 2.86 (P1: -41.3%, P3A: +2.5%) |
| Front Avg ms | 10.36 (P1: +7.8%, P3A: +0.7%) | 27.72 (P1: +128.1%, P3A: -0.8%) | 36.46 (P1: +151.3%, P3A: -7.8%) | 25.81 (P1: +57.9%, P3A: -20.4%) | 32.05 (P1: +68.5%, P3A: -2.4%) |
| Front Stdev ms | 2.38 (P1: +10.7%, P3A: +1.3%) | 18.27 (P1: +658.1%, P3A: -2.7%) | 30.01 (P1: +849.7%, P3A: -10.3%) | 8.64 (P1: +80.0%, P3A: -20.1%) | 7.56 (P1: +186.4%, P3A: +4.3%) |
| Front P50 ms | 10.13 (P1: +7.2%, P3A: +0.6%) | 21.09 (P1: +75.2%, P3A: -0.5%) | 22.44 (P1: +57.8%, P3A: -2.3%) | 24.73 (P1: +57.0%, P3A: -20.2%) | 31.26 (P1: +64.4%, P3A: -1.9%) |
| Front P75 ms | 11.72 (P1: +7.7%, P3A: +0.7%) | 28.11 (P1: +107.0%, P3A: +0.5%) | 43.98 (P1: +173.2%, P3A: -14.6%) | 29.99 (P1: +58.5%, P3A: -20.1%) | 36.40 (P1: +75.2%, P3A: -1.6%) |
| Front P90 ms | 13.42 (P1: +8.6%, P3A: +0.9%) | 49.10 (P1: +225.8%, P3A: -3.9%) | 81.22 (P1: +345.3%, P3A: -10.5%) | 36.96 (P1: +64.4%, P3A: -17.5%) | 42.09 (P1: +88.2%, P3A: -0.5%) |
| Front P99 ms | 17.27 (P1: +10.3%, P3A: +1.5%) | 109.30 (P1: +492.4%, P3A: +0.5%) | 140.42 (P1: +472.7%, P3A: -9.3%) | 52.94 (P1: +69.2%, P3A: -17.8%) | 53.21 (P1: +111.4%, P3A: -0.8%) |
| Front Max ms | 27.68 (P1: +11.1%, P3A: +6.5%) | 271.59 (P1: +371.8%, P3A: -31.2%) | 229.40 (P1: +505.1%, P3A: -5.5%) | 81.39 (P1: +55.6%, P3A: -59.1%) | 75.42 (P1: +102.1%, P3A: -0.7%) |
| Front Non-2xx (8s) | 274,917 | 111,899 | 91,304 | 111,468 | 89,171 |
| Front Socket Errors | `0` | `0` | `0` | `0` | `0` |
| **Kernel & OS Impact During UDP Collector Blackhole (8s Window)** | | | | | |
| Blackhole Peak RSS MiB | 70.08 (P1: +10.7%, P3A: +0.4%) | 463.95 (P1: +92.1%, P3A: +1.6%) | 1,659.60 (P1: +14.5%, P3A: +0.8%) | 268.36 (P1: +22.2%, P3A: -8.7%) | 150.14 (P1: +71.5%, P3A: +0.4%) |
| Worker CPU ms (8s) | 24,153.59 | 32,289.08 | 32,310.56 | 32,107.52 | 31,730.54 |
| Aurora Front / Shadow CPU ms (8s) | 24,115.98 / 37.61 | N/A | N/A | N/A | N/A |
| Guest CPU User % / Sys % / SoftIRQ % | 11.4% / 25.1% / 16.1% | 40.7% / 16.2% / 11.2% | 37.3% / 20.1% / 11.4% | 46.3% / 12.5% / 10.1% | 39.6% / 16.5% / 12.6% |
| Blackhole Guest Steal (`%st`) | 11.469% (P1: -0.99 pp, P3A: -0.31 pp) | 7.766% (P1: -5.19 pp, P3A: -0.76 pp) | 8.405% (P1: -3.28 pp, P3A: -0.54 pp) | 6.295% (P1: -2.94 pp, P3A: -1.23 pp) | 8.277% (P1: +0.30 pp, P3A: -0.78 pp) |
| Blackhole `NET_RX` / `NET_TX` SoftIRQs Δ (8s) | 432,698 / 172,656 | 318,095 / 186,883 | 296,725 / 172,069 | 267,555 / 173,326 | 299,787 / 179,078 |
| Blackhole Voluntary / NonVol Csw Δ (8s) | 65,575 / 716 | 1,209 / 1,317 | 985 / 1,162 | 0 / 0 | 216 / 21 |
| Blackhole VFS `syscr` / `syscw` Δ (8s) | 0 / 787,281 | 0 / 320,733 | 0 / 261,910 | 777,941 / 321,416 | 512,000 / 50 |
| Blackhole TCP `RetransSegs` Δ (8s) | 0 | 0 | 0 | 0 | 0 |

### 8.2 UDP Blackhole & ICMP Unreachable Telemetry (`:8125`)

| Metric | Aurora | APISIX | Kong | Traefik | Envoy |
|---|---:|---:|---:|---:|---:|
| **UDP Collector Blackhole & ICMP Unreachable Telemetry (`:8125`, 8s Fault Window)** | | | | | |
| Run ID | `p3-aurora-dogstatsd` | `p3-apisix-dogstatsd` | `p3-kong-dogstatsd` | `p3-traefik-dogstatsd` | `p3-envoy-dogstatsd` |
| Fault Window Seconds | 8.93 | 9.04 | 9.13 | 9.35 | 9.18 |
| Gateway Host `Udp.OutDatagrams` Δ (8s) | 21 | 153,957 | 674,990 | 1,832 | 386,338 |
| Wire UDP Packets / Bytes Hitting Dead `:8125` (`iptables`) | 18 pkts / 18,594 B | 153,956 pkts / 144,032,608 B | 663,314 pkts / 56,116,723 B | 1,396 pkts / 203,209 B | 386,191 pkts / 39,363,700 B |
| Collector `ICMP DestUnreach` Sent (`obs` `iptables`) | 11 | 13 | 13 | 11 | 9 |
| Gateway `Icmp.InDestUnreachs` Received (`velda-gw`) | 12 | 13 | 14 | 12 | 10 |
| New Gateway Error/Refused Log Lines During Blackhole | 0 | 27 | 18 | 0 | 0 |

**Sources of Measurement Variance / Error (Part B — Phase 3B):**
- **Blackhole fault behavior across DogStatsD exporters**: `Aurora` sent `18` UDP packets (`18,594 B`), logged `0` new errors, and served `48,959.56 RPS` (`P1: -7.4%, P3A: -0.7%`). `APISIX` pushed `153,956` packets (`144.03 MB`) into the closed socket and logged `27` `batch-processor` retry/drop errors (`RPS 19,736.67`, `P3A: -0.3%`). `Kong` pushed `663,314` packets (`56.12 MB`) and logged `18` `connection refused` errors (`RPS 16,104.03`, `P3A: +6.3%`). `Traefik` throttled UDP emission to `1,396` packets (`203,209 B`, `bhRPS 19,659.85`, `P3A: +24.8%`), while `Envoy` kept emitting `386,191` packets (`39.36 MB`, `0` new logged errors, `bhRPS 15,897.96`, `P3A: +2.4%`).
