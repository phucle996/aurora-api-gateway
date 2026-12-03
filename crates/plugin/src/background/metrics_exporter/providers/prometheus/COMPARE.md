# Prometheus Provider Benchmark Comparison (100% Linux Native, Peak Tuned)

Dataset measured verbatim from isolated 2-KVM pure-Prometheus benchmarks. All 15 runs executed cleanly from reverted `bench-clean` VM snapshots with **zero Docker containers on `velda-gw`** and **Prometheus-only collection on `velda-obs`** (no OTLP or StatsD exporters/collectors active on any gateway).

Each section below uses a single transposed table per domain (columns = proxies, rows = metrics), separating main frontline dataplane throughput (`:8080`) from Prometheus scrape endpoint (`/metrics`) measurements.

**Delta notation:**
- `(±X.X%)`: relative change compared to each gateway's own Phase 1 raw baseline (`(value - P1) / P1 × 100%`).
- `(±X.XX pp)`: absolute percentage-point delta compared to each gateway's own Phase 1 raw baseline for ratio/rate metrics (`Kernel %`, `Branch Miss %`, `L1d Miss %`, `dTLB Miss %`, Guest `User/Sys/SoftIRQ/Idle/Steal %`).
- `(P1: ±X.X%, P3A: ±Y.Y%)` in Phase 3B: change relative to both the gateway's Phase 1 raw baseline (`P1`) and its Phase 3A steady-state stress run (`P3A`).
- Counters whose Phase 1 baseline is `0` or whose measurement window differs (`8s` storm CPU vs `24s` Pass 1 CPU) list raw values only.

---

## 1. Testbed Environment & Isolation

### 1.1 Physical Host & KVM Guest Topology

| Node | Role | Execution Mode | CPU Topology | RAM | OS / Kernel | Active Components |
|---|---|---|---|---|---|---|
| Bare-metal host | KVM hypervisor | Linux host | Intel Core i5-11400H @ 2.70GHz (6 cores / 12 threads, L3 12 MiB) | 31,280 MiB | Linux `7.0.0-44-generic` (`x86_64`) | `qemu-kvm`, `libvirt` (`bench-clean` snapshots) |
| `velda-gw` (`192.168.122.10`) | System Under Test (SUT) | **100% Linux Native** (zero containers) | 4 vCPUs (i5-11400H pass-through) | 3,915 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `perf stat`, `/proc/<pid>/{stat,io,status,smaps_rollup,schedstat}`, `/proc/{stat,softirqs,net/snmp,net/netstat}`, `tc netem` |
| `velda-obs` (`192.168.122.20`) | Load Gen, Origin & Prom Collector | Native `wrk` + Origin NGINX; containerized `prom-real` only | 4 vCPUs | 5,925 MiB | Ubuntu 24.04.5 LTS / Linux `6.8.0-147-generic` | `wrk 4.1.0`, `nginx/1.24.0` (`:8081`, 4 workers, `reuseport`, `access_log off`), `prom/prometheus:latest` (`:9091`, `1s` scrape interval, `900ms` timeout) |

- **Aurora source commit**: git `986aaaf`
- **`velda-gw` sysctls (preset in `bench-clean`)**: `net.core.somaxconn=65535`, `net.core.netdev_max_backlog=16384`, `net.ipv4.ip_local_port_range=1024 65535`, `net.ipv4.tcp_tw_reuse=1`
- **Reset boundary**: both `velda-gw` and `velda-obs` revert to `bench-clean` before every gateway measurement run and revert to `bench-clean` (`shut off`) on completion.

### 1.2 Network Emulation (`tc prio + netem` on `velda-gw:enp1s0`)

| Class / Handle | Port Filter | Queue Discipline & Parameters |
|---|---|---|
| `1:1` (`10:`) | `sport/dport 22` (SSH) | `pfifo limit 1000p` (unshaped) |
| `1:2` (`20:`) | `sport 8080` (WAN Client ↔ GW HTTP) | `netem limit 1000 delay 6ms 1.5ms distribution normal loss 0.02% 25%` |
| `1:3` (`30:`) | `dport 8081` (GW ↔ Origin Upstream) | `netem limit 1000 delay 1.5ms 0.3ms distribution normal` |
| `1:4` (`40:`) | `sport/dport` `9090, 9091, 8001, 8100, 4317, 4318, 8125, 8126` (Metrics Scrape & Control) | `netem limit 1000 delay 3ms 0.5ms distribution normal` |

### 1.3 Gateway Versions & Peak Configuration Matrix

| Configuration Dimension | Aurora | HAProxy | Apache APISIX | Kong Gateway | Envoy |
|---|---|---|---|---|---|
| **Binary / Package Version** | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, PCRE2 `10.44`, zlib `1.3.1`, `libaurora_ffi.a` @ `986aaaf`) + `aurora-control-worker` | `HAProxy 3.4.9-ab5581f` LTS native Ubuntu 24.04 (`USE_EPOLL=1`, `USE_THREAD=1`, `USE_PROMEX=1`, `USE_PCRE2_JIT=1`, `ADDLIB=-ljemalloc`) | `apisix 3.21.0` (`openresty/1.31.9.1`, native `/usr/bin/apisix`) | `kong-enterprise-edition 3.16.0.4` (Free Mode / Read-Only, native `/usr/local/bin/kong`) | `envoy v1.40.2` (`/opt/bench/envoy-1.40`, BoringSSL, Release) |
| **Event / Worker Model** | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `accept_mutex off`, `worker_rlimit_nofile 1048576` | `nbthread 4`, `cpu-map auto:1/1-4 0-3`, `maxconn 65536`, `tune.maxaccept 512`, `tune.bufsize 16384`, `tune.idle-pool.shared on` | `role: data_plane` (`yaml`), `worker_processes: 4`, `enable_cpu_affinity: true`, `worker_connections: 16384`, `worker_rlimit_nofile: 1048576` | `KONG_DATABASE=off`, `KONG_NGINX_WORKER_PROCESSES=4`, `KONG_NGINX_MAIN_WORKER_CPU_AFFINITY=auto`, `KONG_NGINX_EVENTS_MULTI_ACCEPT=on`, `KONG_NGINX_EVENTS_WORKER_CONNECTIONS=16384`, `KONG_MEM_CACHE_SIZE=256m` | `--concurrency 4 --log-level error --use-dynamic-base-id`, `per_connection_buffer_limit_bytes: 32768` |
| **Socket / Listen Tuning** | `listen 0.0.0.0:8080 reuseport backlog=65535`, `sendfile on`, `tcp_nopush on`, `tcp_nodelay on`, `reset_timedout_connection on` | `bind :8080 shards by-thread backlog 65535`, `option http-keep-alive`, `option splice-auto`, `no log` | `node_listen: 8080`, `enable_reuseport: true`, `enable_ipv6: false`, `enable_access_log: false` | `KONG_PROXY_LISTEN="0.0.0.0:8080 reuseport backlog=65535"`, `KONG_PROXY_ACCESS_LOG=off`, route `protocols: ["http", "https"]` | `enable_reuse_port: true`, `tcp_backlog_size: 65535`, `generate_request_id: false`, `use_remote_address: false` |
| **Upstream Keepalive Pool** | `keepalive 512`, `keepalive_requests 1000000`, `keepalive_timeout 65` | `http-reuse always`, `server ... maxconn 512 pool-max-conn 512` | `http.upstream.keepalive: 512`, `keepalive_requests: 1000000`, route `keepalive_pool.size: 512` | `KONG_UPSTREAM_KEEPALIVE_POOL_SIZE=512`, `KONG_UPSTREAM_KEEPALIVE_MAX_REQUESTS=1000000`, `keepalive_timeout 65s` | `common_http_protocol_options` (`idle_timeout: 65s`, `max_requests_per_connection: 1000000`), `circuit_breakers.max_connections: 1024` |
| **Routing Engine** | Aurora compiled radix/static route table (1 / 10 / 500 routes) | P1 `default_backend`; P2/P3 `use_backend %[path,map_beg(/tmp/haproxy_routes.map,be_000)]` | `router.http: radixtree_uri` (1 / 10 / 500 routes) | `KONG_ROUTER_FLAVOR=traditional_compatible` (1 / 10 / 500 services & routes) | Envoy prefix match (`virtual_hosts`); P3 maps 500 prefixes across 50 clusters (`c00..c49`) |
| **Prometheus Metrics Config** | Pure pull `:9090/metrics` (`max_concurrency=64`, `max_buffer_size_kb=512`), zero OTLP/StatsD targets | `fe_prom`: `bind :9090 shards by-thread`, `http-request use-service prometheus-exporter if { path /metrics }`, `no log` | `:9091/apisix/prometheus/metrics`; P2 `prometheus: {}` (`prometheus-metrics: 10m`), P3 `prefer_name: true` (`prometheus-metrics: 128m`) | `KONG_STATUS_LISTEN="0.0.0.0:8100 reuseport"` (`/metrics`), `status_code+latency+bandwidth`; P2 `5m` shdict, P3 `upstream_health_metrics=true` + `prometheus_metrics 128m` | `:9090/stats/prometheus` (`admin` only, zero StatsD sinks in all phases) |

### 1.4 Four-Pass Measurement Protocol per Entry

- **Warmup**: `wrk -t4 -c512 -d3s` (P1/P2) or `-d4s` (P3, covering all `5,000` `(route, status)` keys).
- **Pass 1 (Macro `:8080` + Zero-Overhead `/proc` Kernel Counters)**: `3 × 8s` `wrk -t4 -c512 -d8s --latency` on `velda-obs`; snapshots `/proc/stat`, `/proc/softirqs`, `/proc/net/{snmp,netstat}`, and per-PID `/proc/<pid>/{stat,io,status,smaps_rollup,schedstat}` spanning the `3 × 8s` window (`~24s` active traffic).
- **Observability Scrape Inspection**: single Python HTTP `GET` to `<scrape_url>`, followed by `1.2s` wait and Prometheus `/api/v1/targets` check.
- **Pass 2 (`8s` Hardware PMU with `:u` / `:k` Split)**: `wrk -t4 -c512 -d8s` concurrent with `perf stat -x, -e cycles,instructions,cycles:k,instructions:k,cycles:u,instructions:u,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses,dTLB-loads,dTLB-load-misses,context-switches,cpu-migrations,page-faults,task-clock -p <worker_pids> -- sleep 8`.
- **Pass 3 (`6s` Isolated Kernel Syscall & SoftIRQ Tracepoints)**: `wrk -t4 -c512 -d6s` concurrent with `perf stat -x, -e raw_syscalls:sys_enter,syscalls:sys_enter_{epoll_wait,epoll_pwait,read,recvfrom,recvmsg,write,writev,sendto,sendmsg,futex,mmap,munmap,brk},irq:softirq_entry -p <worker_pids> -- sleep 6`.
- **Phase 3B (Concurrent Scrape Storm, P3 only)**: simultaneous `wrk -t2 -c16 -d8s --timeout 5s --latency <scrape_url>` + frontline `wrk -t4 -c512 -d8s --latency http://192.168.122.10:8080` + `/proc` kernel deltas.

---

## 2. Phase 1: Baseline Raw Proxy (1 Route, Metrics Disabled)

Target: `GET http://192.168.122.10:8080/api/v1/orders` (`200 OK` JSON from `192.168.122.20:8081`).

| Metric | Aurora | HAProxy | APISIX | Kong | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p1-aurora-raw` | `p1-haproxy-raw` | `p1-apisix-raw` | `p1-kong-raw` | `p1-envoy-raw` |
| Routes Configured | 1 | 1 | 1 | 1 | 1 |
| Med RPS | 52,876.16 | 51,026.05 | 41,869.27 | 35,091.41 | 26,749.71 |
| Min..Max RPS (3 runs) | 52,796.29..52,948.83 | 50,575.51..51,700.81 | 41,411.60..42,498.78 | 34,777.26..36,647.99 | 26,314.45..27,300.59 |
| Med Requests (8s) | 424,573 | 409,764 | 336,498 | 281,824 | 214,895 |
| Transfer MB/s | 9.48 | 8.42 | 7.55 | 11.58 | 4.87 |
| Latency Avg ms | 9.61 | 9.96 | 12.15 | 14.51 | 19.02 |
| Latency Stdev ms | 2.15 | 2.36 | 2.41 | 3.16 | 2.64 |
| Latency P50 ms | 9.45 | 9.71 | 12.04 | 14.22 | 19.02 |
| Latency P75 ms | 10.88 | 11.28 | 13.58 | 16.10 | 20.78 |
| Latency P90 ms | 12.36 | 12.98 | 15.07 | 18.24 | 22.36 |
| Latency P99 ms | 15.66 | 16.88 | 18.45 | 24.52 | 25.17 |
| Latency Max ms | 24.91 | 28.55 | 57.57 | 37.91 | 37.31 |
| Non-2xx Responses (8s med) | 0 | 0 | 0 | 0 | 0 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 32,898.74 | 32,023.89 | 26,479.58 | 23,328.04 | 18,041.27 |
| Pass 2 Requests (8s) | 264,214 | 257,159 | 212,519 | 187,373 | 144,899 |
| Instructions / Request (Total) | 59,716.0 | 72,909.7 | 101,617.9 | 126,458.0 | 152,113.7 |
| User Instructions / Req (`:u`) | 17,607.8 | 31,105.6 | 56,129.3 | 78,354.3 | 100,275.5 |
| Kernel Instructions / Req (`:k`) | 41,488.6 | 41,769.4 | 43,729.2 | 45,397.6 | 47,906.3 |
| Kernel Instruction Share (`:k` / Total) | 69.48% | 57.29% | 43.03% | 35.90% | 31.49% |
| Kernel Cycle Share (`cycles:k` / Total) | 83.88% | 73.07% | 57.55% | 48.59% | 31.29% |
| IPC (Insns / Cycle) | 0.529 | 0.577 | 0.486 | 0.467 | 0.374 |
| Branch Miss % | 1.309% | 0.927% | 1.276% | 1.751% | 3.561% |
| L1d Cache Miss % | 10.163% | 8.128% | 12.407% | 12.612% | 9.733% |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.202% | 0.209% | 0.355% | 0.517% | 0.583% |
| Perf Context Switches | 38,937 | 30,357 | 12,067 | 6,002 | 3,163 |
| Perf CPU Migrations | 0 | 0 | 0 | 0 | 34 |
| Perf Page Faults | 1,167 | 2,863 | 33,185 | 28,695 | 258 |
| Perf Task-Clock ms | 23,505.36 | 24,285.40 | 27,399.89 | 28,770.07 | 29,314.00 |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 51,913.86 | 49,034.24 | 38,855.30 | 33,539.63 | 25,792.39 |
| Pass 3 Requests (6s) | 312,687 | 295,904 | 234,258 | 202,498 | 155,521 |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,577,069 | 1,354,221 | 1,116,862 | 888,640 | 892,993 |
| Syscalls / Request | 5.044 | 4.577 | 4.768 | 4.388 | 5.742 |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.327 | 0.266 | 0.048 | 0.034 | 0.071 |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.886 | 1.888 | 1.884 | 1.732 | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.886 | 1.886 | 1.881 | 1.730 | 1.887 |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) | 0 (0.000/1k) | 0 (0.000/1k) | 36 (0.231/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 0 | 201 | 1 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 387,665 (1,239.8/1k) | 386,692 (1,306.8/1k) | 378,717 (1,616.7/1k) | 337,621 (1,667.3/1k) | 333,820 (2,146.5/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 12.07% | 16.04% | 31.05% | 37.20% | 56.92% |
| Guest CPU Sys % (`/proc/stat`) | 26.89% | 26.20% | 30.87% | 26.16% | 13.39% |
| Guest CPU SoftIRQ % (`/proc/stat`) | 18.26% | 18.01% | 15.02% | 15.39% | 13.32% |
| Guest CPU Idle % (`/proc/stat`) | 30.32% | 27.14% | 10.11% | 9.57% | 8.40% |
| Guest CPU Steal `%st` (`/proc/stat`) | 12.463% | 12.617% | 12.951% | 11.689% | 7.979% |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 15,980 / 53,130 (76.88%) | 20,920 / 52,450 (71.49%) | 38,420 / 56,450 (59.50%) | 45,320 / 50,450 (52.68%) | 65,420 / 30,520 (31.81%) |
| Worker CPU ms (`schedstat`) | 69,119.89 | 73,375.92 | 94,868.05 | 95,755.30 | 95,938.38 |
| Aurora Front / Shadow CPU ms | 69,043.87 / 76.01 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 627,299 | 467,855 | 26,695 | 10,583 | 9,063 |
| System Interrupts Δ (`/proc/stat intr`) | 3,419,080 | 3,275,090 | 3,020,155 | 2,800,826 | 2,104,010 |
| Worker Voluntary Csw Δ | 270,222 | 50,408 | 7,295 | 2,064 | 358 |
| Worker Non-Voluntary Csw Δ | 1,636 | 606 | 3,337 | 1,664 | 0 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.004 | 0.000 | 0.000 | 4.012 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 0.002 | 2.003 | 2.004 | 0.000 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,522,082 | 1,429,381 | 1,243,998 | 1,180,246 | 844,583 |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 598,429 | 594,913 | 468,750 | 520,825 | 656,649 |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,703 / 19,128 / 1,472 | 5,536 / 33,552 / 21,675 | 9,000 / 5,506 / 10,587 | 8,950 / 2,992 / 3,589 | 8,928 / 3,371 / 1,619 |
| TCP `InSegs` / `OutSegs` Δ | 2,559,098 / 2,598,104 | 2,472,859 / 2,470,251 | 2,031,273 / 2,049,684 | 1,722,770 / 1,742,403 | 1,301,813 / 1,325,102 |
| TCP `RetransSegs` Δ | 0 | 0 | 0 | 0 | 1 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 63.30 | 39.87 | 241.55 | 1,449.99 | 87.55 |
| Peak PSS MiB | 39.11 | 35.71 | 162.98 | 1,369.85 | 85.38 |
| Peak VmSize MiB | 493.31 | 130.05 | 5,109.98 | 14,018.93 | 3,285.91 |
| Open FDs | 632 | 363 | 555 | 632 | 518 |
| Minor / Major Page Faults Δ | 96 / 0 | 5,694 / 0 | 61,326 / 0 | 193,945 / 0 | 174 / 0 |

**Sources of Measurement Variance / Error (Phase 1):**
- **KVM host CPU oversubscription (`%st`)**: `velda-gw` (4 vCPUs) + `velda-obs` (4 vCPUs) + QEMU/vhost-net threads share a 6-core / 12-thread host; `velda-gw` guest steal spans `7.979%` (`p1-envoy-raw`) to `12.951%` (`p1-apisix-raw`), scaling with `velda-obs` load-generator CPU demand.
- **PMU hardware counter multiplexing (Pass 2)**: 12 hardware PMU events (`cycles`, `instructions`, `:k`, `:u`, `branches`, `branch-misses`, `L1d`, `dTLB`) share 4 programmable PMCs per vCPU inside KVM; `perf stat` multiplexes event groups over the `8s` window (`perf_task_clock_ms` `23.5s`–`29.3s` across 4 threads) and scales counts proportionally. `LLC-loads`/`LLC-load-misses` return `<not supported>` in the KVM vPMU.
- **Syscall semantics across proxies (`Pass 1 /proc/io` vs `Pass 3 tracepoints`)**:
  - `syscr` / `syscw` (`/proc/<pid>/io`) count VFS `read`/`readv`/`write`/`writev` syscalls (`Aurora`/`APISIX`/`Kong` show `~2.00` `syscw/req` from upstream `writev`, `Envoy` shows `~4.01` `syscr/req` from `readv`), whereas socket-specific `recvfrom`/`sendto`/`splice` syscalls do not increment `/proc/<pid>/io` `syscr`/`syscw`.
  - Pass 3 `sock_read` (`read+recvfrom+recvmsg`) reports `0.000` for Envoy because Envoy reads sockets via `readv(2)` (captured inside `raw_syscalls:sys_enter` at `5.742 syscalls/req` and `/proc/io` `syscr = 4.012/req`), while HAProxy uses `recvfrom`/`sendto`/`recvmsg`/`writev` captured by Pass 3 tracepoints (`1.888 rd/req`, `1.886 wr/req`).
- **Tracepoint overhead isolation**: Pass 3 tracepoint capture runs separately from Pass 1 (`wrk` median RPS) and Pass 2 (PMU `:u/:k`) so tracepoint probe overhead never distorts macro RPS/latency or PMU IPC.
- **`tc netem` stochastic loss/jitter**: Band `1:2` injects `0.02%` packet loss and `6ms ± 1.5ms` normal jitter.

---

## 3. Phase 2: Normal Production Prometheus (10 Routes, Realistic Mix, `1s` Scrape)

Target: `/tmp/wrk_p2_10r.lua` cycling across 10 routes (`/r000/s/<code>`..`/r009/s/<code>`) with status mix `95% 200`, `2% 404`, `1% 401`, `1% 429`, `1% 502`; Prometheus scrapes `/metrics` every `1s` on `velda-obs`.

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | HAProxy | APISIX | Kong | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p2-aurora-prom` | `p2-haproxy-prom` | `p2-apisix-prom` | `p2-kong-prom` | `p2-envoy-prom` |
| Routes Configured | 10 | 10 | 10 | 10 | 10 |
| Med RPS | 50,989.87 (-3.6%) | 45,305.48 (-11.2%) | 31,121.62 (-25.7%) | 21,893.17 (-37.6%) | 22,974.56 (-14.1%) |
| Min..Max RPS (3 runs) | 50,715.79..52,490.69 | 45,162.70..46,317.28 | 30,274.50..32,166.57 | 21,756.26..22,101.21 | 22,645.99..23,854.05 |
| Med Requests (8s) | 409,104 (-3.6%) | 363,416 (-11.3%) | 249,545 (-25.8%) | 175,636 (-37.7%) | 184,494 (-14.1%) |
| Transfer MB/s | 8.58 (-9.5%) | 6.98 (-17.1%) | 5.28 (-30.1%) | 6.99 (-39.6%) | 3.94 (-19.1%) |
| Latency Avg ms | 9.96 (+3.6%) | 11.21 (+12.6%) | 16.46 (+35.5%) | 23.79 (+64.0%) | 22.16 (+16.5%) |
| Latency Stdev ms | 2.26 (+5.1%) | 2.70 (+14.4%) | 4.36 (+80.9%) | 8.66 (+174.1%) | 3.50 (+32.6%) |
| Latency P50 ms | 9.75 (+3.2%) | 10.89 (+12.2%) | 16.20 (+34.6%) | 21.66 (+52.3%) | 21.93 (+15.3%) |
| Latency P75 ms | 11.26 (+3.5%) | 12.71 (+12.7%) | 18.39 (+35.4%) | 24.24 (+50.6%) | 24.63 (+18.5%) |
| Latency P90 ms | 12.89 (+4.3%) | 14.73 (+13.5%) | 20.40 (+35.4%) | 27.68 (+51.8%) | 26.69 (+19.4%) |
| Latency P99 ms | 16.49 (+5.3%) | 19.03 (+12.7%) | 24.37 (+32.1%) | 65.81 (+168.4%) | 30.85 (+22.6%) |
| Latency Max ms | 25.21 (+1.2%) | 30.00 (+5.1%) | 198.28 (+244.4%) | 89.18 (+135.2%) | 48.37 (+29.6%) |
| Non-2xx Responses (8s med) | 20,446 | 18,162 | 12,471 | 8,773 | 9,217 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 31,149.05 (-5.3%) | 25,622.52 (-20.0%) | 21,496.83 (-18.8%) | 14,954.77 (-35.9%) | 15,871.56 (-12.0%) |
| Pass 2 Requests (8s) | 249,914 (-5.4%) | 205,479 (-20.1%) | 172,636 (-18.8%) | 119,838 (-36.0%) | 127,262 (-12.2%) |
| Instructions / Request (Total) | 58,998.6 (-1.2%) | 78,593.6 (+7.8%) | 129,001.8 (+26.9%) | 211,991.7 (+67.6%) | 158,450.7 (+4.2%) |
| User Instructions / Req (`:u`) | 17,585.1 (-0.1%) | 32,500.2 (+4.5%) | 80,246.1 (+43.0%) | 156,874.4 (+100.2%) | 101,652.6 (+1.4%) |
| Kernel Instructions / Req (`:k`) | 41,295.2 (-0.5%) | 45,686.5 (+9.4%) | 45,150.7 (+3.3%) | 49,969.6 (+10.1%) | 51,725.1 (+8.0%) |
| Kernel Instruction Share (`:k` / Total) | 69.99% (+0.51 pp) | 58.13% (+0.84 pp) | 35.00% (-8.03 pp) | 23.57% (-12.33 pp) | 32.64% (+1.15 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 81.98% (-1.90 pp) | 73.40% (+0.33 pp) | 47.89% (-9.66 pp) | 36.19% (-12.40 pp) | 32.40% (+1.11 pp) |
| IPC (Insns / Cycle) | 0.517 (-2.3%) | 0.514 (-10.9%) | 0.444 (-8.6%) | 0.441 (-5.6%) | 0.359 (-4.0%) |
| Branch Miss % | 1.309% (+0.00 pp) | 1.035% (+0.11 pp) | 1.357% (+0.08 pp) | 2.211% (+0.46 pp) | 3.454% (-0.11 pp) |
| L1d Cache Miss % | 10.089% (-0.07 pp) | 8.598% (+0.47 pp) | 13.975% (+1.57 pp) | 12.295% (-0.32 pp) | 10.202% (+0.47 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.175% (-0.03 pp) | 0.244% (+0.04 pp) | 0.792% (+0.44 pp) | 0.853% (+0.34 pp) | 0.674% (+0.09 pp) |
| Perf Context Switches | 33,603 (-13.7%) | 23,944 (-21.1%) | 4,498 (-62.7%) | 1,773 (-70.5%) | 3,306 (+4.5%) |
| Perf CPU Migrations | 0 | 0 | 0 | 0 | 34 |
| Perf Page Faults | 497 (-57.4%) | 3,726 (+30.1%) | 25,433 (-23.4%) | 19,509 (-32.0%) | 978 (+279.1%) |
| Perf Task-Clock ms | 23,863.32 (+1.5%) | 23,640.94 (-2.7%) | 28,933.10 (+5.6%) | 29,739.73 (+3.4%) | 29,178.32 (-0.5%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 49,719.32 (-4.2%) | 44,440.14 (-9.4%) | 29,847.44 (-23.2%) | 21,229.38 (-36.7%) | 22,318.10 (-13.5%) |
| Pass 3 Requests (6s) | 299,720 (-4.1%) | 267,784 (-9.5%) | 179,748 (-23.3%) | 127,898 (-36.8%) | 134,567 (-13.5%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,441,751 (-8.6%) | 1,220,039 (-9.9%) | 908,664 (-18.6%) | 610,865 (-31.3%) | 776,664 (-13.0%) |
| Syscalls / Request | 4.810 (-4.6%) | 4.556 (-0.5%) | 5.055 (+6.0%) | 4.776 (+8.8%) | 5.772 (+0.5%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.289 (-11.6%) | 0.177 (-33.5%) | 0.034 (-29.2%) | 0.024 (-29.4%) | 0.063 (-11.3%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.808 (-4.1%) | 2.004 (+6.1%) | 1.999 (+6.1%) | 1.889 (+9.1%) | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.808 (-4.1%) | 2.001 (+6.1%) | 1.999 (+6.3%) | 1.886 (+9.0%) | 1.899 (+0.6%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) | 0 (0.000/1k) | 0 (0.000/1k) | 38 (0.282/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 0 | 133 | 22 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 340,778 (1,137.0/1k) | 317,597 (1,186.0/1k) | 389,762 (2,168.4/1k) | 325,572 (2,545.6/1k) | 334,301 (2,484.3/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 12.09% (+0.02 pp) | 17.14% (+1.10 pp) | 41.03% (+9.97 pp) | 53.93% (+16.73 pp) | 54.88% (-2.03 pp) |
| Guest CPU Sys % (`/proc/stat`) | 27.52% (+0.63 pp) | 30.31% (+4.11 pp) | 24.85% (-6.02 pp) | 15.92% (-10.24 pp) | 13.37% (-0.01 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 18.69% (+0.43 pp) | 19.08% (+1.07 pp) | 16.16% (+1.14 pp) | 13.94% (-1.45 pp) | 15.36% (+2.04 pp) |
| Guest CPU Idle % (`/proc/stat`) | 28.93% (-1.39 pp) | 19.76% (-7.37 pp) | 6.46% (-3.64 pp) | 7.69% (-1.88 pp) | 7.29% (-1.11 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 12.774% (+0.31 pp) | 13.717% (+1.10 pp) | 11.501% (-1.45 pp) | 8.521% (-3.17 pp) | 9.093% (+1.11 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,030 / 54,560 (77.29%) | 21,620 / 58,160 (72.90%) | 48,020 / 47,900 (49.94%) | 61,940 / 34,190 (35.57%) | 63,120 / 32,840 (34.22%) |
| Worker CPU ms (`schedstat`) | 70,588.02 (+2.1%) | 79,787.32 (+8.7%) | 95,911.00 (+1.1%) | 96,143.40 (+0.4%) | 95,949.33 (+0.0%) |
| Aurora Front / Shadow CPU ms | 70,502.19 / 85.83 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 539,085 (-14.1%) | 239,742 (-48.8%) | 10,761 (-59.7%) | 7,993 (-24.5%) | 9,483 (+4.6%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,237,381 (-5.3%) | 2,994,242 (-8.6%) | 2,550,758 (-15.5%) | 2,002,330 (-28.5%) | 2,180,033 (+3.6%) |
| Worker Voluntary Csw Δ | 230,079 (-14.9%) | 25,057 (-50.3%) | 1,529 (-79.0%) | 726 (-64.8%) | 367 (+2.5%) |
| Worker Non-Voluntary Csw Δ | 1,878 (+14.8%) | 835 (+37.8%) | 2,599 (-22.1%) | 1,768 (+6.2%) | 24 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.005 | 0.000 | 0.000 | 4.014 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 0.002 | 2.004 | 2.006 | 0.000 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,422,346 (-6.6%) | 1,047,441 (-26.7%) | 1,089,540 (-12.4%) | 832,366 (-29.5%) | 834,999 (-1.1%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 561,542 (-6.2%) | 460,312 (-22.6%) | 504,272 (+7.6%) | 546,162 (+4.9%) | 615,402 (-6.3%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,468 / 23,282 / 1,447 | 64,540 / 22,731 / 16,089 | 9,151 / 3,001 / 7,938 | 16,523 / 2,995 / 4,507 | 41,350 / 3,481 / 1,480 |
| TCP `InSegs` / `OutSegs` Δ | 2,486,547 / 2,525,216 | 2,205,552 / 3,264,092 | 1,512,952 / 1,526,979 | 1,067,589 / 1,111,419 | 1,126,235 / 1,508,245 |
| TCP `RetransSegs` Δ | 7 | 13 | 15 | 9 | 8 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 67.98 (+7.4%) | 44.02 (+10.4%) | 260.41 (+7.8%) | 1,508.32 (+4.0%) | 140.22 (+60.2%) |
| Peak PSS MiB | 41.33 (+5.7%) | 39.79 (+11.4%) | 180.24 (+10.6%) | 1,426.30 (+4.1%) | 138.00 (+61.6%) |
| Peak VmSize MiB | 525.41 (+6.5%) | 130.05 (+0.0%) | 5,126.64 (+0.3%) | 14,075.92 (+0.4%) | 3,285.91 (+0.0%) |
| Open FDs | 567 (-10.3%) | 2,017 (+455.6%) | 509 (-8.3%) | 502 (-20.6%) | 3,794 (+632.4%) |
| Minor / Major Page Faults Δ | 0 / 0 | 7,471 / 0 | 39,434 / 0 | 74,198 / 0 | 691 / 0 |

### 3.2 Prometheus Scrape Endpoint (`/metrics`) & Cardinality (Separated from `:8080`)

| Metric | Aurora | HAProxy | APISIX | Kong | Envoy |
|---|---:|---:|---:|---:|---:|
| **Prometheus Scrape Endpoint (`/metrics`) & Collector Telemetry** | | | | | |
| Run ID | `p2-aurora-prom` | `p2-haproxy-prom` | `p2-apisix-prom` | `p2-kong-prom` | `p2-envoy-prom` |
| Scrape HTTP Status | 200 | 200 | 200 | 200 | 200 |
| Single Scrape RTT ms | 24.65 | 32.52 | 77.23 | 56.23 | 63.23 |
| Scrape Payload Bytes | 4,437 | 139,252 | 120,159 | 96,558 | 236,858 |
| Metric Families | 15 | 223 | 14 | 16 | 307 |
| Exported Time Series | 44 | 1,638 | 718 | 875 | 2,849 |
| Histogram Families | 3 | 0 | 1 | 4 | 13 |
| Histogram Bucket Series | 21 | 0 | 480 | 640 | 1,200 |
| Prometheus Collector (`1s` target) | up (8.25 ms) | up (15.23 ms) | up (12.44 ms) | up (19.84 ms) | up (20.89 ms) |
| Shared Dict Used / Capacity | - | - | prom-metrics: 1.17 / 128 MiB; prom-cache: 0.19 / 10 MiB | prometheus_metrics: 0.23 / 5 MiB | - |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 2` | `0 / 11` | `0 / 2` | `0 / 0` |

**Sources of Measurement Variance / Error (Phase 2):**
- **Scrape schema differences across gateways**:
  - `Aurora` (`44` series, `3` histogram families, `21` buckets, `4,437 B`): fixed bounded route×status aggregation; shadow exporter threads consumed `85.83 ms` CPU over the `~24s` Pass 1 window (`0.12%` of total worker CPU).
  - `HAProxy` (`1,638` series, `223` families, `0` histograms, `139,252 B`): per-frontend + per-backend counters (`be_000..be_009`); Open FDs rose to `2,017` (`+455.6%`), `TIMER` SoftIRQs rose from `5,536` to `64,540`.
  - `APISIX` (`718` series, `1` histogram family `apisix_http_latency`, `480` buckets, `120,159 B`): Lua `prometheus-metrics` dict enabled (`10m` config key; note runtime reports `134,217,728 B` capacity unless overridden lower/meta default).
  - `Kong` (`875` series, `4` histogram families, `640` buckets, `96,558 B`): served on dedicated `status_listen :8100` (`5m` shdict).
  - `Envoy` (`2,849` series, `307` families, `13` histogram families, `1,200` buckets, `236,858 B`): 10 static clusters (`c00..c09`), zero StatsD overhead.
- **Steal & retransmissions**: `%st` ranged from `8.521%` (`-3.17 pp` on `Kong`) to `13.717%` (`+1.10 pp` on `HAProxy`); `Tcp.RetransSegs` deltas (`7`–`15`) track the `0.02%` `tc netem` loss filter.

---

## 4. Phase 3A: High-Cardinality Prometheus Stress (500 Routes × 10 Statuses)

Target: `/tmp/wrk_p3_500r.lua` cycling across all `5,000` `(route, status)` combinations (`/r000/s/200`..`/r499/s/502`); Prometheus scrapes `/metrics` every `1s` on `velda-obs`.

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel/Syscall Impact

| Metric | Aurora | HAProxy | APISIX | Kong | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Macro Throughput & Latency (Pass 1, 3 × 8s, `:8080`, `wrk -t4 -c512`)** | | | | | |
| Run ID | `p3-aurora-prom` | `p3-haproxy-prom` | `p3-apisix-prom` | `p3-kong-prom` | `p3-envoy-prom` |
| Routes Configured | 500 | 500 | 500 | 500 | 500 |
| Med RPS | 49,623.68 (-6.2%) | 41,413.05 (-18.8%) | 18,001.72 (-57.0%) | 18,512.76 (-47.2%) | 20,754.88 (-22.4%) |
| Min..Max RPS (3 runs) | 49,610.25..49,986.50 | 41,060.82..42,526.81 | 17,261.28..18,359.67 | 18,130.40..19,135.23 | 20,091.43..21,619.13 |
| Med Requests (8s) | 401,919 (-5.3%) | 332,192 (-18.9%) | 145,786 (-56.7%) | 148,355 (-47.4%) | 168,098 (-21.8%) |
| Transfer MB/s | 8.74 (-7.8%) | 6.70 (-20.4%) | 3.29 (-56.4%) | 6.06 (-47.7%) | 3.72 (-23.6%) |
| Latency Avg ms | 10.22 (+6.3%) | 12.26 (+23.1%) | 30.15 (+148.1%) | 37.14 (+156.0%) | 24.39 (+28.2%) |
| Latency Stdev ms | 2.32 (+7.9%) | 3.23 (+36.9%) | 18.81 (+680.5%) | 47.19 (+1393.4%) | 4.50 (+70.5%) |
| Latency P50 ms | 10.02 (+6.0%) | 11.87 (+22.2%) | 25.20 (+109.3%) | 22.92 (+61.2%) | 24.24 (+27.4%) |
| Latency P75 ms | 11.58 (+6.4%) | 13.94 (+23.6%) | 29.06 (+114.0%) | 26.74 (+66.1%) | 26.82 (+29.1%) |
| Latency P90 ms | 13.21 (+6.9%) | 16.24 (+25.1%) | 47.00 (+211.9%) | 64.93 (+256.0%) | 29.23 (+30.7%) |
| Latency P99 ms | 16.77 (+7.1%) | 22.39 (+32.6%) | 106.13 (+475.2%) | 278.22 (+1034.7%) | 38.72 (+53.8%) |
| Latency Max ms | 25.80 (+3.6%) | 41.21 (+44.3%) | 404.11 (+601.9%) | 402.80 (+962.5%) | 59.96 (+60.7%) |
| Non-2xx Responses (8s med) | 281,340 | 232,530 | 102,040 | 103,842 | 117,666 |
| Socket Errors (3 runs) | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` | `0, 0, 0` |
| **Hardware PMU with User / Kernel Split (Pass 2, 8s, `perf stat -p <worker_pids>`)** | | | | | |
| Pass 2 RPS | 30,397.53 (-7.6%) | 24,101.98 (-24.7%) | 11,666.18 (-55.9%) | 11,277.78 (-51.7%) | 14,332.59 (-20.6%) |
| Pass 2 Requests (8s) | 243,863 (-7.7%) | 193,283 (-24.8%) | 94,498 (-55.5%) | 91,343 (-51.3%) | 114,839 (-20.7%) |
| Instructions / Request (Total) | 59,741.0 (+0.0%) | 85,805.6 (+17.7%) | 252,525.1 (+148.5%) | 300,342.4 (+137.5%) | 210,877.1 (+38.6%) |
| User Instructions / Req (`:u`) | 17,588.2 (-0.1%) | 37,368.3 (+20.1%) | 193,150.8 (+244.1%) | 241,517.1 (+208.2%) | 150,865.8 (+50.5%) |
| Kernel Instructions / Req (`:k`) | 41,401.3 (-0.2%) | 47,538.5 (+13.8%) | 54,864.8 (+25.5%) | 53,692.3 (+18.3%) | 54,058.1 (+12.8%) |
| Kernel Instruction Share (`:k` / Total) | 69.30% (-0.18 pp) | 55.40% (-1.89 pp) | 21.73% (-21.30 pp) | 17.88% (-18.02 pp) | 25.63% (-5.86 pp) |
| Kernel Cycle Share (`cycles:k` / Total) | 81.68% (-2.20 pp) | 69.50% (-3.57 pp) | 31.94% (-25.61 pp) | 28.53% (-20.06 pp) | 31.50% (+0.21 pp) |
| IPC (Insns / Cycle) | 0.510 (-3.6%) | 0.486 (-15.8%) | 0.409 (-15.8%) | 0.455 (-2.6%) | 0.424 (+13.4%) |
| Branch Miss % | 1.329% (+0.02 pp) | 1.120% (+0.19 pp) | 1.952% (+0.68 pp) | 1.959% (+0.21 pp) | 2.695% (-0.87 pp) |
| L1d Cache Miss % | 10.241% (+0.08 pp) | 8.710% (+0.58 pp) | 10.869% (-1.54 pp) | 10.378% (-2.23 pp) | 10.035% (+0.30 pp) |
| LLC Loads / Misses | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) | N/S (KVM vPMU) |
| dTLB Load Miss % | 0.213% (+0.01 pp) | 0.298% (+0.09 pp) | 0.895% (+0.54 pp) | 0.770% (+0.25 pp) | 0.539% (-0.04 pp) |
| Perf Context Switches | 30,215 (-22.4%) | 22,554 (-25.7%) | 2,194 (-81.8%) | 1,449 (-75.9%) | 3,034 (-4.1%) |
| Perf CPU Migrations | 0 | 0 | 0 | 0 | 51 |
| Perf Page Faults | 2,225 (+90.7%) | 2,411 (-15.8%) | 24,164 (-27.2%) | 18,040 (-37.1%) | 837 (+224.4%) |
| Perf Task-Clock ms | 24,205.46 (+3.0%) | 25,415.65 (+4.7%) | 30,174.60 (+10.1%) | 30,243.18 (+5.1%) | 29,327.09 (+0.0%) |
| **Kernel Syscall & SoftIRQ Tracepoints (Pass 3, 6s, `perf stat -e syscalls:*`)** | | | | | |
| Pass 3 RPS | 48,085.75 (-7.4%) | 40,983.49 (-16.4%) | 16,890.86 (-56.5%) | 16,870.81 (-49.7%) | 19,774.42 (-23.3%) |
| Pass 3 Requests (6s) | 289,509 (-7.4%) | 249,935 (-15.5%) | 101,572 (-56.6%) | 102,882 (-49.2%) | 120,617 (-22.4%) |
| Total Syscalls (`raw_syscalls:sys_enter`) | 1,422,847 (-9.8%) | 1,156,087 (-14.6%) | 488,607 (-56.3%) | 463,480 (-47.8%) | 692,908 (-22.4%) |
| Syscalls / Request | 4.915 (-2.6%) | 4.626 (+1.1%) | 4.810 (+0.9%) | 4.505 (+2.7%) | 5.745 (+0.1%) |
| Epoll Waits (`epoll_wait+pwait`) / Req | 0.262 (-19.9%) | 0.201 (-24.4%) | 0.022 (-54.2%) | 0.032 (-5.9%) | 0.070 (-1.4%) |
| Socket Reads (`read+recvfrom+recvmsg`) / Req | 1.861 (-1.3%) | 1.902 (+0.7%) | 1.898 (+0.7%) | 1.760 (+1.6%) | 0.000 |
| Socket Writes (`write+writev+sendto+sendmsg`) / Req | 1.861 (-1.3%) | 1.893 (+0.4%) | 1.894 (+0.7%) | 1.781 (+2.9%) | 1.887 (+0.0%) |
| Futex Syscalls (Total / per 1k Reqs) | 0 (0.000/1k) | 0 (0.000/1k) | 3,209 (31.593/1k) | 104 (1.011/1k) | 45 (0.373/1k) |
| Memory Alloc Syscalls (`mmap+munmap+brk`) | 0 | 0 | 212 | 34 | 0 |
| SoftIRQ Entries (`irq:softirq_entry`, Total / per 1k Reqs) | 342,594 (1,183.4/1k) | 268,296 (1,073.5/1k) | 296,085 (2,915.0/1k) | 261,861 (2,545.3/1k) | 310,854 (2,577.2/1k) |
| **Kernel CPU Mode, Scheduler, VFS IO, SoftIRQ & TCP Stack (`/proc`, Pass 1 ~24s Window)** | | | | | |
| Guest CPU User % (`/proc/stat`) | 12.46% (+0.39 pp) | 19.35% (+3.31 pp) | 60.06% (+29.01 pp) | 61.04% (+23.84 pp) | 56.65% (-0.27 pp) |
| Guest CPU Sys % (`/proc/stat`) | 28.17% (+1.28 pp) | 27.47% (+1.27 pp) | 13.29% (-17.57 pp) | 13.55% (-12.61 pp) | 11.99% (-1.40 pp) |
| Guest CPU SoftIRQ % (`/proc/stat`) | 18.42% (+0.15 pp) | 21.53% (+3.52 pp) | 12.71% (-2.31 pp) | 12.21% (-3.18 pp) | 15.22% (+1.90 pp) |
| Guest CPU Idle % (`/proc/stat`) | 28.31% (-2.00 pp) | 17.24% (-9.90 pp) | 6.57% (-3.53 pp) | 5.92% (-3.65 pp) | 7.65% (-0.75 pp) |
| Guest CPU Steal `%st` (`/proc/stat`) | 12.641% (+0.18 pp) | 14.419% (+1.80 pp) | 7.359% (-5.59 pp) | 7.283% (-4.41 pp) | 8.499% (+0.52 pp) |
| Process User / Sys CPU ms (`utime`/`stime`, Sys %) | 16,610 / 55,850 (77.08%) | 24,660 / 57,720 (70.07%) | 67,700 / 29,160 (30.11%) | 68,520 / 28,830 (29.61%) | 65,460 / 31,220 (32.29%) |
| Worker CPU ms (`schedstat`) | 72,466.11 (+4.8%) | 82,379.13 (+12.3%) | 96,860.94 (+2.1%) | 97,346.34 (+1.7%) | 96,678.30 (+0.8%) |
| Aurora Front / Shadow CPU ms | 72,377.15 / 88.96 | N/A | N/A | N/A | N/A |
| System Context Switches Δ (`/proc/stat ctxt`) | 467,054 (-25.5%) | 217,769 (-53.5%) | 19,376 (-27.4%) | 10,000 (-5.5%) | 12,679 (+39.9%) |
| System Interrupts Δ (`/proc/stat intr`) | 3,090,790 (-9.6%) | 2,694,547 (-17.7%) | 1,805,167 (-40.2%) | 1,813,168 (-35.3%) | 2,037,386 (-3.2%) |
| Worker Voluntary Csw Δ | 198,094 (-26.7%) | 22,158 (-56.0%) | 5,497 (-24.6%) | 1,833 (-11.2%) | 386 (+7.8%) |
| Worker Non-Voluntary Csw Δ | 2,241 (+37.0%) | 1,662 (+174.3%) | 3,069 (-8.0%) | 1,792 (+7.7%) | 168 |
| VFS `syscr` / Req (`/proc/<pid>/io`) | 0.000 | 0.024 | 0.000 | 0.000 | 4.015 |
| VFS `syscw` / Req (`/proc/<pid>/io`) | 2.004 | 0.012 | 2.007 | 2.029 | 0.001 |
| SoftIRQ `NET_RX` Δ (`/proc/softirqs`) | 1,330,086 (-12.6%) | 823,941 (-42.4%) | 734,497 (-41.0%) | 725,719 (-38.5%) | 753,859 (-10.7%) |
| SoftIRQ `NET_TX` Δ (`/proc/softirqs`) | 539,101 (-9.9%) | 393,156 (-33.9%) | 542,432 (+15.7%) | 551,865 (+6.0%) | 597,984 (-8.9%) |
| SoftIRQ `TIMER` / `SCHED` / `RCU` Δ | 7,714 / 22,028 / 1,830 | 61,719 / 23,971 / 46,067 | 18,680 / 5,524 / 8,250 | 16,613 / 2,835 / 4,864 | 46,383 / 3,969 / 1,478 |
| TCP `InSegs` / `OutSegs` Δ | 2,421,305 / 2,459,246 | 2,024,733 / 3,061,431 | 880,796 / 1,010,819 | 920,389 / 1,072,412 | 1,023,744 / 1,465,792 |
| TCP `RetransSegs` Δ | 7 | 10 | 162 | 30 | 1 |
| TCP Listen Overflows / Drops Δ | `0/0` | `0/0` | `0/0` | `0/0` | `0/0` |
| Peak RSS MiB | 68.73 (+8.6%) | 64.26 (+61.2%) | 784.86 (+224.9%) | 1,749.13 (+20.6%) | 152.80 (+74.5%) |
| Peak PSS MiB | 41.74 (+6.7%) | 60.00 (+68.0%) | 603.29 (+270.2%) | 1,635.60 (+19.4%) | 150.62 (+76.4%) |
| Peak VmSize MiB | 525.57 (+6.5%) | 151.55 (+16.5%) | 5,522.90 (+8.1%) | 14,886.58 (+6.2%) | 3,285.91 (+0.0%) |
| Open FDs | 572 (-9.5%) | 10,985 (+2926.2%) | 515 (-7.2%) | 623 (-1.4%) | 4,208 (+712.4%) |
| Minor / Major Page Faults Δ | 50 / 0 | 8,920 / 0 | 78,178 / 0 | 101,537 / 0 | 348 / 0 |

### 4.2 Prometheus Scrape Endpoint (`/metrics`), Shared Dict & Cardinality (Separated from `:8080`)

| Metric | Aurora | HAProxy | APISIX | Kong | Envoy |
|---|---:|---:|---:|---:|---:|
| **Prometheus Scrape Endpoint (`/metrics`) & Collector Telemetry** | | | | | |
| Run ID | `p3-aurora-prom` | `p3-haproxy-prom` | `p3-apisix-prom` | `p3-kong-prom` | `p3-envoy-prom` |
| Scrape HTTP Status | 200 | 200 | 200 | 200 | 200 |
| Single Scrape RTT ms | 24.40 | 81.48 | 199.15 | 688.40 | 69.59 |
| Scrape Payload Bytes | 4,759 | 4,790,793 | 6,023,691 | 4,459,779 | 997,925 |
| Metric Families | 15 | 223 | 14 | 16 | 307 |
| Exported Time Series | 49 | 74,158 | 31,624 | 42,133 | 12,749 |
| Histogram Families | 3 | 0 | 1 | 4 | 13 |
| Histogram Bucket Series | 21 | 0 | 22,479 | 32,000 | 5,200 |
| Prometheus Collector (`1s` target) | up (9.16 ms) | up (102.89 ms) | up (119.79 ms) | up (290.66 ms) | up (42.84 ms) |
| Shared Dict Used / Capacity | - | - | prom-metrics: 24.93 / 128 MiB; prom-cache: 5.70 / 10 MiB | prometheus_metrics: 11.03 / 128 MiB | - |
| Gateway Logs (`no_memory` / `flagged`) | `0 / 0` | `0 / 2` | `0 / 11` | `0 / 2` | `0 / 0` |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Explicit shared-dict sizing (`128m`) for APISIX & Kong**: raised to `128 MiB` so all 500-route series materialized without early `5m`/`10m` `no memory` truncation (`APISIX` used `24.93 MiB / 128 MiB` + `prom-cache 5.70 / 10 MiB` across `31,624` series; `Kong` used `11.03 MiB / 128 MiB` across `42,133` series).
- **Kernel & user-space cost attribution (Phase 3A vs Phase 1)**:
  - **Aurora**: User insns/req `17,588.2` (`-0.1%`), Kernel insns/req `41,401.3` (`-0.2%`), `futex = 0`, RSS `68.73 MiB` (`+8.6%`), `49` exported series (`4,759 B`).
  - **HAProxy**: User insns/req `+20.1%`, Kernel insns/req `+13.8%`, `Open FDs` `10,985` (`+2,926.2%` for 500 backends), `74,158` exported series (`4.79 MB`, `0` histograms).
  - **APISIX**: User insns/req `193,150.8` (`+244.1%`), Kernel insns/req `54,864.8` (`+25.5%`), `futex` jumped from `0` to `3,209` (`31.593 / 1k req`), `SoftIRQs/1k req` rose `1,616.7 -> 2,915.0`, RSS `784.86 MiB` (`+224.9%`), `P99` `106.13 ms` (`+475.2%`), `Tcp.RetransSegs = 162`.
  - **Kong**: User insns/req `241,517.1` (`+208.2%`), Kernel insns/req `53,692.3` (`+18.3%`), `futex` `0 -> 104`, `SoftIRQs/1k req` `1,667.3 -> 2,545.3`, RSS `1,749.13 MiB` (`+20.6%`), `P99` `278.22 ms` (`+1,034.7%`).
  - **Envoy**: Pure Prometheus (no DogStatsD) with 500 prefix routes mapped over `50` clusters (`c00..c49`): User insns/req `150,865.8` (`+50.5%`), Kernel insns/req `54,058.1` (`+12.8%`), `Med RPS 20,754.88` (`-22.4%`), `12,749` exported series (`997,925 B`).

---

## 5. Phase 3B: Concurrent Scrape Storm (`wrk -t2 -c16 --timeout 5s` vs `:8080` `wrk -t4 -c512`)

Simultaneous `8s` execution: scrape flood against `<scrape_url>` (`velda-gw:enp1s0` Band `1:4`: `3ms ± 0.5ms`) concurrent with frontline dataplane traffic on `:8080` (`Band 1:2`: `6ms ± 1.5ms`, `0.02%` loss). Frontline dataplane metrics and Prometheus scrape metrics are reported in separate tables below.

### 5.1 Main Dataplane Traffic (`:8080`) & Kernel Impact Under Concurrent Storm

| Metric | Aurora | HAProxy | APISIX | Kong | Envoy |
|---|---:|---:|---:|---:|---:|
| **Main Dataplane Traffic (`:8080`, 8s, `wrk -t4 -c512`) During Concurrent Scrape Storm** | | | | | |
| Run ID | `p3-aurora-prom` | `p3-haproxy-prom` | `p3-apisix-prom` | `p3-kong-prom` | `p3-envoy-prom` |
| Front RPS | 46,262.96 (P1: -12.5%, P3A: -6.8%) | 28,261.27 (P1: -44.6%, P3A: -31.8%) | 9,851.09 (P1: -76.5%, P3A: -45.3%) | 2,298.29 (P1: -93.5%, P3A: -87.6%) | 15,965.88 (P1: -40.3%, P3A: -23.1%) |
| Front Requests (8s) | 370,673 | 226,553 | 78,964 | 18,434 | 129,251 |
| Front Transfer MB/s | 8.15 (P1: -14.0%, P3A: -6.8%) | 4.57 (P1: -45.7%, P3A: -31.8%) | 1.80 (P1: -76.2%, P3A: -45.3%) | 0.75 (P1: -93.5%, P3A: -87.6%) | 2.87 (P1: -41.1%, P3A: -22.8%) |
| Front Avg ms | 10.97 (P1: +14.2%, P3A: +7.3%) | 18.04 (P1: +81.1%, P3A: +47.1%) | 54.08 (P1: +345.1%, P3A: +79.4%) | 250.44 (P1: +1626.0%, P3A: +574.3%) | 31.86 (P1: +67.5%, P3A: +30.6%) |
| Front Stdev ms | 2.49 (P1: +15.8%, P3A: +7.3%) | 3.80 (P1: +61.0%, P3A: +17.6%) | 35.48 (P1: +1372.2%, P3A: +88.6%) | 229.94 (P1: +7176.6%, P3A: +387.3%) | 12.16 (P1: +360.6%, P3A: +170.2%) |
| Front P50 ms | 10.74 (P1: +13.7%, P3A: +7.2%) | 17.76 (P1: +82.9%, P3A: +49.6%) | 48.79 (P1: +305.2%, P3A: +93.6%) | 226.04 (P1: +1489.6%, P3A: +886.2%) | 27.56 (P1: +44.9%, P3A: +13.7%) |
| Front P75 ms | 12.43 (P1: +14.2%, P3A: +7.3%) | 20.03 (P1: +77.6%, P3A: +43.7%) | 64.14 (P1: +372.3%, P3A: +120.7%) | 358.07 (P1: +2124.0%, P3A: +1239.1%) | 37.76 (P1: +81.7%, P3A: +40.8%) |
| Front P90 ms | 14.20 (P1: +14.9%, P3A: +7.5%) | 22.37 (P1: +72.3%, P3A: +37.7%) | 82.83 (P1: +449.6%, P3A: +76.2%) | 505.43 (P1: +2671.0%, P3A: +678.4%) | 50.64 (P1: +126.5%, P3A: +73.2%) |
| Front P99 ms | 18.04 (P1: +15.2%, P3A: +7.6%) | 28.95 (P1: +71.5%, P3A: +29.3%) | 144.24 (P1: +681.8%, P3A: +35.9%) | 1,080.00 (P1: +4304.6%, P3A: +288.2%) | 68.75 (P1: +173.1%, P3A: +77.6%) |
| Front Max ms | 27.85 (P1: +11.8%, P3A: +7.9%) | 67.90 (P1: +137.8%, P3A: +64.8%) | 774.17 (P1: +1244.7%, P3A: +91.6%) | 1,310.00 (P1: +3355.6%, P3A: +225.2%) | 100.86 (P1: +170.3%, P3A: +68.2%) |
| Front Non-2xx (8s) | 259,468 | 158,582 | 55,273 | 12,903 | 90,476 |
| Front Socket Errors | `0` | `0` | `0` | `0` | `0` |
| **Kernel & OS Impact Under Concurrent Scrape Storm (8s Window)** | | | | | |
| Storm Peak RSS MiB | 69.12 (P1: +9.2%, P3A: +0.6%) | 64.09 (P1: +60.7%, P3A: -0.3%) | 880.82 (P1: +264.7%, P3A: +12.2%) | 1,898.21 (P1: +30.9%, P3A: +8.5%) | 171.59 (P1: +96.0%, P3A: +12.3%) |
| Worker CPU ms (8s) | 24,608.23 | 31,912.95 | 32,040.19 | 32,175.60 | 32,275.91 |
| Aurora Front / Shadow CPU ms (8s) | 23,654.21 / 954.02 | N/A | N/A | N/A | N/A |
| Guest CPU User % / Sys % / SoftIRQ % | 12.5% / 27.2% / 20.3% | 33.8% / 23.9% / 17.7% | 47.0% / 15.5% / 13.5% | 79.2% / 2.5% / 3.2% | 56.8% / 9.3% / 13.0% |
| Storm Guest Steal (`%st`) | 12.936% (P1: +0.47 pp, P3A: +0.29 pp) | 12.898% (P1: +0.28 pp, P3A: -1.52 pp) | 9.963% (P1: -2.99 pp, P3A: +2.60 pp) | 1.605% (P1: -10.08 pp, P3A: -5.68 pp) | 7.212% (P1: -0.77 pp, P3A: -1.29 pp) |
| Storm `NET_RX` / `NET_TX` SoftIRQs Δ (8s) | 375,004 / 182,815 | 254,549 / 139,471 | 184,588 / 165,489 | 65,548 / 70,378 | 209,972 / 182,126 |
| Storm Voluntary / NonVol Csw Δ (8s) | 44,538 / 2,416 | 170 / 923 | 1,220 / 1,203 | 449 / 910 | 44 / 620 |
| Storm VFS `syscr` / `syscw` Δ (8s) | 0 / 743,158 | 60 / 30 | 0 / 167,458 | 111 / 59,571 | 520,195 / 5,625 |
| Storm TCP `RetransSegs` Δ (8s) | 2,057 | 346 | 2,279 | 434 | 270 |

### 5.2 Prometheus Scrape Endpoint (`/metrics`) Requests Under Concurrent Storm

| Metric | Aurora | HAProxy | APISIX | Kong | Envoy |
|---|---:|---:|---:|---:|---:|
| **Prometheus Scrape Endpoint (`/metrics`) Requests Under Storm (8s, `wrk -t2 -c16 --timeout 5s`)** | | | | | |
| Run ID | `p3-aurora-prom` | `p3-haproxy-prom` | `p3-apisix-prom` | `p3-kong-prom` | `p3-envoy-prom` |
| Scrape RPS | 1,408.39 | 23.49 | 136.32 | 7.90 | 36.85 |
| Scrape Requests (8s) | 11,281 | 188 | 1,091 | 64 | 295 |
| Scrape Transfer MB/s | 6.55 | 109.85 | 798.29 | 36.41 | 35.30 |
| Scrape Avg ms | 7.14 | 661.31 | 125.70 | 1,800.00 | 421.24 |
| Scrape Stdev ms | 3.00 | 159.46 | 81.44 | 863.02 | 117.20 |
| Scrape P50 ms | 6.32 | 694.95 | 103.01 | 1,490.00 | 413.69 |
| Scrape P75 ms | 8.17 | 790.00 | 136.31 | 2,220.00 | 457.24 |
| Scrape P90 ms | 11.17 | 844.20 | 191.29 | 3,040.00 | 531.80 |
| Scrape P99 ms | 17.94 | 929.81 | 523.06 | 4,440.00 | 840.28 |
| Scrape Max ms | 27.76 | 1,020.00 | 706.21 | 4,440.00 | 972.30 |
| Scrape Socket Errors | `0` | `0` | `0` | `0` | `0` |
| Single-Scrape Payload Bytes | 4,759 | 4,790,793 | 6,023,691 | 4,459,779 | 997,925 |
| Exported Time Series | 49 | 74,158 | 31,624 | 42,133 | 12,749 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Payload size & serialization isolation**:
  - **Aurora** (`4,759 B` / `49` series): `1,408.39` scrape RPS (`P50 6.32 ms`, `P99 17.94 ms`, `0` errors) on dedicated exporter threads; frontline dataplane achieves `46,262.96 RPS` (`P3A: -6.8%`, `P50 10.74 ms`).
  - **HAProxy** (`4.79 MB` / `74,158` series): `23.49` scrape RPS (`P50 694.95 ms`, `P99 929.81 ms`); shared worker serialization reduces frontline RPS from `41,413.05` (`P3A`) to `28,261.27` (`P3A: -31.8%`) and doubles frontline P99 (`28.95 ms`) and system `User CPU %` (`19.35%` -> `33.80%`).
  - **APISIX** (`6.02 MB` / `31,624` series): `136.32` scrape RPS saturates virtual NIC egress at `798.29 MB/s` (`P50 103.01 ms`, `P99 523.06 ms`), expands RSS to `880.82 MiB` (`P1: +264.7%`), and reduces frontline RPS to `9,851.09` (`P3A: -45.3%`).
  - **Kong** (`4.46 MB` / `42,133` series): `7.90` scrape RPS (`avg 1,800.00 ms`, `P99 4,440.00 ms`, near `--timeout 5s`), expands RSS to `1,898.21 MiB` (`P1: +30.9%`), drives Guest `User CPU` to `79.2%`, and reduces frontline RPS to `2,298.29` (`P1: -93.5%`, `P3A: -87.6%`, `P99 1,080.00 ms`).
  - **Envoy** (`997.9 KB` / `12,749` series): `36.85` scrape RPS (`P50 413.69 ms`, `P99 840.28 ms`); frontline RPS drops from `20,754.88` (`P3A`) to `15,965.88` (`P3A: -23.1%`, `P99 68.75 ms`).
