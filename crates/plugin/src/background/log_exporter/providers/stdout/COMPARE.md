# Local Stream / File Access Log Provider Comparison (`log_exporter::providers::stdout`)

Neutral Linux-native empirical benchmark comparing Aurora Edge `log_exporter` (`mode: "local"`, `format: "json"`, implemented in [`providers/stdout/`](./)) against **5 Linux-native peer gateways** writing structured JSON access logs to local files on an isolated dual-KVM testbed (`velda-gw` <-> `velda-obs`) with deterministic `tc netem` WAN/LAN shaping.

- **Telemetry Isolation**: Unrelated background plugins (`metrics_exporter`, `trace_exporter`, `health_probe`) were disabled across all gateways.
- **4-Pass Isolation**: Macro + `/proc` + File-Ingest Domain Probe (`Pass 1`), Hardware PMU `:u/:k` (`Pass 2`), and Syscall + SoftIRQ tracepoints (`Pass 3`) ran in separate time windows (`P3B` `ENOSPC` ran as an isolated `8s` pass after pre-filling a dedicated `4 MiB` `tmpfs` mount).

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` `192.168.122.10` and `velda-obs` `192.168.122.20`), `ext4` root filesystem (`/`), `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Network Shaping (`velda-gw` `enp1s0`)**: Band `1:1` SSH unshaped; Band `1:2` frontline WAN (`6 ms +/- 1.5 ms`, `0.02%` loss); Band `1:3` origin LAN (`1.5 ms +/- 0.3 ms`); Band `1:4` aux (`3 ms +/- 0.5 ms`).

| Metric | Aurora Edge | Vanilla NGINX | APISIX 3.21.0 | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|---:|---:|
| Binary / Package Version | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a`) + `aurora-control-worker` | System `/usr/sbin/nginx` (`nginx/1.31.10`) | `apisix 3.21.0` (`openresty/1.31.9.1`, native `/usr/bin/apisix`) | `kong-enterprise-edition 3.16.0.4` (Free Mode, native `/usr/local/bin/kong`) | `envoy 1.40.2` (`/opt/bench/envoy-1.40`, Release) | `traefik v3.8.0` (Go `1.27.4`, static Linux `amd64`) |
| Worker / Event Concurrency | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `accept_mutex off`, `rlimit_nofile 1048576`; 4 `SCHED_IDLE` shadow runtimes (`20 ms` ring flush tick, budget `512 x 8` per lane) | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `accept_mutex off`, `rlimit_nofile 1048576` | `role: data_plane` (`yaml`), `worker_processes: 4`, `enable_cpu_affinity: true`, `worker_connections: 16384`, `rlimit_nofile: 1048576` | `KONG_DATABASE=off`, `KONG_NGINX_WORKER_PROCESSES=4`, `KONG_NGINX_MAIN_WORKER_CPU_AFFINITY=auto`, `KONG_NGINX_EVENTS_MULTI_ACCEPT=on`, `KONG_MEM_CACHE_SIZE=256m` | `--concurrency 4 --log-level warn --use-dynamic-base-id`, `per_connection_buffer_limit_bytes: 32768`, `ulimit -n 1048576` | `GOMAXPROCS=4`, `log.level: WARN`, `ulimit -n 1048576` |
| Listener & Keepalive Pool | `listen 0.0.0.0:8080 reuseport backlog=65535`, `keepalive 512`, `keepalive_requests 1000000` | `listen 0.0.0.0:8080 reuseport backlog=65535`, `keepalive 512`, `keepalive_requests 1000000` | `node_listen: 8080`, `enable_reuseport: true`, `keepalive_pool.size: 512`, `requests: 1000000` | `KONG_PROXY_LISTEN="0.0.0.0:8080 reuseport backlog=65535"`, `KONG_UPSTREAM_KEEPALIVE_POOL_SIZE=512`, `KONG_UPSTREAM_KEEPALIVE_MAX_REQUESTS=1000000` | `enable_reuse_port: true`, `tcp_backlog_size: 65535`, `idle_timeout: 65s`, `max_requests_per_connection: 1000000`, `circuit_breakers.max_connections: 1024` | `entryPoints.web.address: ":8080"`, `serversTransport.maxIdleConnsPerHost: 512`, `passHostHeader: true` |
| Routing Scope (`P1` / `P2` / `P3A`+`P3B`) | `1` / `64` / `200` routes (`FlatHostRouter`) | `1` / `64` / `200` explicit `location /rNNN/` prefix blocks | `1` / `64` / `200` routes (`radixtree_uri`) | `1` / `64` / `200` services + routes (`traditional_compatible`, `protocols: ["http", "https"]`) | `1` cluster / `50` clusters (`c00..c49`) across `1` / `64` / `200` prefix routes | `1` / `64` / `200` `PathPrefix` routers |
| Local File Access Log Configuration (`P2` / `P3A` / `P3B`) | `log_exporter` target `mode: "local"`, `format: "json"`, `flush_interval_ms: 100`, `max_batch_size: 2000`; NGINX `access_log off;` | NGINX `log_format json_access escape=json` (9 fields), `access_log ... buffer=64k flush=100ms;` | Global `file-logger` plugin (`include_req_body: false`, `include_resp_body: false`); NGINX `enable_access_log: false` | Global `file-log` plugin (`reopen: false`); `KONG_PROXY_ACCESS_LOG=off` | `envoy.access_loggers.file` (`log_format.json_format` 9 fields), `--file-flush-interval-msec 100 --file-flush-min-size-kb 64` | `accessLog: { format: json, bufferingSize: 2000 }` |

---

## 2. Phase 1 — Baseline Raw Proxy (Logging Disabled)

Single route (`/r000/s/200`), all access logging disabled (`access_log off;`). `Aurora Edge` and `Vanilla NGINX` were freshly measured on the current `build/bin/aurora-gateway` binary; `APISIX`, `Kong`, `Envoy`, and `Traefik` `P1` baselines are reused verbatim from the shared Phase 1 raw-proxy baselines measured on the identical `bench-clean` 2-KVM `tc netem` testbed.

| Metric | Aurora Edge | Vanilla NGINX | APISIX 3.21.0 | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | | | |
| Throughput (`req/s`) | **50,870.5** | **52,028.6** | **41,869.3** | **35,091.4** | **26,749.7** | **31,164.2** |
| Latency P50 (`ms`) | 9.78 | 9.59 | 12.04 | 14.22 | 19.02 | 15.75 |
| Latency P90 (`ms`) | 12.93 | 12.53 | 15.07 | 18.24 | 22.36 | 22.48 |
| Latency P99 (`ms`) | 16.51 | 15.75 | 18.45 | 24.52 | 25.17 | 31.29 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | | | | |
| Process RSS (`MiB`) | 65.5 | 55.0 | 241.6 | 1,450.0 | 87.5 | 219.6 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.5% / 27.3% / 18.5% | 9.6% / 26.2% / 18.4% | 31.1% / 30.9% / 15.0% | 37.2% / 26.2% / 15.4% | 56.9% / 13.4% / 13.3% | 43.1% / 19.6% / 15.6% |
| KVM Host CPU Steal (`%st`) | 13.15% | 12.50% | 12.95% | 11.69% | 7.98% | 9.24% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | | | |
| `cycles / req` | 125,255.7 | 112,700.5 | 209,091.6 | 270,902.2 | 407,069.2 | 405,291.2 |
| `instructions / req` | 67,935.7 | 61,530.5 | 101,617.9 | 126,458.0 | 152,113.7 | 198,236.8 |
| `user / kernel` insns/req | 18,478 / 50,999 | 14,607 / 48,941 | 56,129 / 43,729 | 78,354 / 45,398 | 100,276 / 47,906 | 143,610 / 55,069 |
| `IPC` (`insn / cycle`) | 0.542 | 0.546 | 0.486 | 0.467 | 0.374 | 0.489 |
| Kernel Cycles Share (`cycles:k %`) | 79.48% | 82.63% | 57.55% | 48.59% | 31.29% | 43.78% |
| Branch Miss Rate (`%`) | 1.40% | 1.25% | 1.28% | 1.75% | 3.56% | 1.11% |
| L1-dcache Load Miss Rate (`%`) | 10.99% | 10.76% | 12.41% | 12.61% | 9.73% | 8.24% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | | | |
| `raw_syscalls / req` | 4.83 | 4.80 | 4.77 | 4.39 | 5.74 | 6.59 |
| `epoll_wait / req` | 0.28 | 0.32 | 0.05 | 0.03 | 0.07 | 0.03 |
| `read / recv* / req` | 1.81 | 1.79 | 1.88 | 1.73 | 0.00 | 4.63 |
| `write* / send* / req` (Total) | 1.82 | 1.79 | 1.88 | 1.73 | 1.89 | 1.90 |
| VFS `write() / req` (`sys_enter_write`) | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 | 1.90 |
| VFS `writev() / req` (`sys_enter_writev`) | 1.81 | 1.79 | 1.88 | 1.73 | 0.00 | 0.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 | 36 | 2,035 |
| `mmap/munmap/brk` (`6s`) | 0 | 10 | 201 | 1 | 0 | 0 |
| `irq:softirq_entry / req` | 1.18 | 1.09 | 1.62 | 1.67 | 2.15 | 2.21 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Host CPU Steal**: KVM host steal during `Pass 1` ranged from `7.98%` (`Envoy`) and `9.24%` (`Traefik`) to `11.69%–13.15%` (`Kong`, `Vanilla NGINX`, `APISIX`, `Aurora Edge`), directly shifting peak ceiling throughput between runs.
- **VFS vs Socket Syscall Accounting**: `Envoy` uses `recvfrom`/`sendto` sockets and therefore records `0.00` `/proc/<pid>/io` `syscw/req` when file logging is off, whereas NGINX-based workers (`Aurora`, `Vanilla NGINX`, `APISIX`, `Kong`) issue `writev` (`1.73–1.88/req`) and `Go` (`Traefik`) issues `write` (`1.90/req`), both of which increment `/proc/<pid>/io` `syscw`.
- **Kong Route Table Footprint**: `Kong 3.16.0.4` DB-less traditional router pre-allocates LuaJIT tables resulting in `1,450.0 MiB` baseline RSS across `4` workers.

---

## 3. Phase 2 — Normal Production (64 Routes, Mixed Statuses, 100% JSON File Logging)

Workload: `/tmp/wrk_p2_mix.lua` cycling `64` routes (`/r000`–`/r063`) across `90% 200`, `4% 201`, `2% 400`, `2% 404`, `1% 429`, `1% 500`, logging every request in structured JSON to `/tmp/bench-logs/<gw>-access.log`.

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | Vanilla NGINX | APISIX 3.21.0 | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | | | |
| Throughput (`req/s`) | **50,180.8** (-1.4%) | **50,185.6** (-3.5%) | **24,189.3** (-42.2%) | **17,330.3** (-50.6%) | **22,598.5** (-15.5%) | **18,553.9** (-40.5%) |
| Latency P50 (`ms`) | 9.92 (+1.4%) | 9.92 (+3.4%) | 20.47 (+70.0%) | 27.07 (+90.4%) | 22.39 (+17.7%) | 26.09 (+65.7%) |
| Latency P90 (`ms`) | 13.12 (+1.5%) | 13.05 (+4.2%) | 25.32 (+68.0%) | 38.70 (+112.2%) | 26.70 (+19.4%) | 39.26 (+74.6%) |
| Latency P99 (`ms`) | 16.95 (+2.7%) | 16.52 (+4.9%) | 33.80 (+83.2%) | 88.05 (+259.1%) | 31.27 (+24.2%) | 56.01 (+79.0%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | | | | |
| Process RSS (`MiB`) | 84.1 (+28.4%) | 58.2 (+5.8%) | 249.1 (+3.1%) | 1,531.3 (+5.6%) | 343.9 (+292.8%) | 264.4 (+20.4%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.0% / 27.3% / 17.7% | 10.8% / 27.5% / 17.9% | 48.8% / 19.4% / 13.5% | 52.4% / 16.4% / 10.7% | 52.2% / 11.1% / 17.0% | 55.7% / 13.7% / 14.1% |
| KVM Host CPU Steal (`%st`) | 12.61% | 12.78% | 9.19% | 7.08% | 8.34% | 6.75% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | | | |
| `cycles / req` | 115,694.7 (-7.6%) | 105,711.3 (-6.2%) | 428,100.8 (+104.7%) | 649,165.5 (+139.6%) | 498,135.3 (+22.4%) | 585,500.3 (+44.5%) |
| `instructions / req` | 63,799.8 (-6.1%) | 58,549.9 (-4.8%) | 221,299.7 (+117.8%) | 364,932.4 (+188.6%) | 196,046.5 (+28.9%) | 423,630.5 (+113.7%) |
| `user / kernel` insns/req | 18,707 / 46,488 | 15,632 / 44,103 | 142,023 / 64,929 | 260,581 / 75,780 | 117,713 / 68,041 | 313,839 / 79,492 |
| `IPC` (`insn / cycle`) | 0.551 | 0.554 | 0.517 | 0.562 | 0.394 | 0.724 |
| Kernel Cycles Share (`cycles:k %`) | 78.58% (-0.90 pp) | 80.73% (-1.90 pp) | 42.17% (-15.38 pp) | 34.45% (-14.14 pp) | 31.59% (+0.30 pp) | 36.58% (-7.20 pp) |
| Branch Miss Rate (`%`) | 1.44% (+0.04 pp) | 1.26% (+0.01 pp) | 2.22% (+0.95 pp) | 2.21% (+0.46 pp) | 3.81% (+0.25 pp) | 1.17% (+0.06 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.84% (-0.15 pp) | 10.84% (+0.08 pp) | 13.12% (+0.72 pp) | 10.81% (-1.81 pp) | 11.64% (+1.91 pp) | 6.44% (-1.81 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | | | |
| `raw_syscalls / req` | 4.68 (-2.9%) | 4.43 (-7.7%) | 5.68 (+19.1%) | 5.63 (+28.3%) | 5.74 (+0.0%) | 7.29 (+10.6%) |
| `epoll_wait / req` | 0.28 | 0.27 | 0.03 | 0.02 | 0.06 | 0.06 |
| `read / recv* / req` | 1.76 | 1.66 | 1.87 | 1.85 | 0.00 | 4.37 |
| `write* / send* / req` (Total) | 1.76 | 1.66 | 2.81 | 2.77 | 1.91 | 2.64 |
| VFS `write() / req` (`sys_enter_write`) | 0.00 | 0.00 | 0.94 | 0.92 | 0.05 | 2.64 |
| VFS `writev() / req` (`sys_enter_writev`) | 1.76 | 1.66 | 1.87 | 1.85 | 0.00 | 0.00 |
| `futex` syscalls (`6s`) | 105 | 0 | 0 | 0 | 1,015 | 3,295 |
| `mmap/munmap/brk` (`6s`) | 4 | 4 | 82 | 32 | 0 | 0 |
| `irq:softirq_entry / req` | 1.11 | 1.05 | 2.39 | 2.75 | 2.60 | 2.42 |

### 3.2 Local File Sink Ingest & VFS I/O Telemetry (Separated from `:8080`)

| Metric | Aurora Edge | Vanilla NGINX | APISIX 3.21.0 | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|---:|---:|
| **1. Local Access Log Completeness & Schema (`Pass 1` `3 x 8s` + `400 ms` Drain)** | | | | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,203,416 | 1,217,178 | 581,328 | 410,780 | 546,509 | 448,948 |
| JSON Lines Written to Disk | **1,204,905** | **1,218,677** | **582,849** | **412,300** | **548,027** | **450,474** |
| Ingest Ratio (`lines / completed_reqs`) | 100.12% | 100.12% | 100.26% | 100.37% | 100.28% | 100.34% |
| Tail Sample Valid JSON (`n = 50`) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) |
| **2. On-Disk Footprint & Kernel VFS I/O (`/proc/<pid>/io`, `Pass 1` Window)** | | | | | | |
| Log Bytes Written (`MiB`) | 416.11 | 220.82 | 386.20 | 755.32 | 94.88 | 352.00 |
| Disk Write Rate (`MiB/s`) | 17.30 | 9.17 | 16.05 | 31.39 | 3.94 | 14.62 |
| Mean Line Size (`bytes / line`) | 362.1 | 190.0 | 694.8 | 1,921.0 | 181.5 | 819.4 |
| `/proc/<pid>/io` `syscw / req` | 2.01 (P1: 2.01) | 2.01 (P1: 2.00) | 3.01 (P1: 2.00) | 3.01 (P1: 2.00) | 0.05 (P1: 0.00) | 3.01 (P1: 2.00) |
| `/proc/<pid>/io` `wchar / req` (`B`) | 634.8 | 415.4 | 1,078.8 | 2,615.1 | 182.0 | 1,241.4 |
| `/proc/<pid>/io` `write_bytes` (`MiB`) | 416.1 | 220.8 | 386.2 | 755.3 | 94.9 | 352.0 |
| Background/Shadow Worker CPU (`ms`) | 1,540.0 | 0.0 | 0.0 | 0.0 | 0.0 | 0.0 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Bounded In-Flight Window Delta (`100.12%–100.37%`)**: Across all `6` gateways, `lines_written` exceeds `wrk` completed responses by `1,489–1,526` lines (`~3 x 512` keepalive connections) because `wrk -t4 -c512` stops counting responses at `t = 8.00s` while requests already forwarded by the gateway complete and flush into the log file during the `400 ms` post-run drain window.
- **Batch Buffering vs Per-Request VFS `write()`**: `Aurora Edge` (`syscw/req` unchanged at `2.01`, `write() 0.00/req`) and `Vanilla NGINX` (`syscw/req` `2.01`, `write() 0.00/req`, `buffer=64k flush=100ms`) amortize file appends across hundreds to thousands of records per syscall, while `Envoy` batches `64 KiB` buffers per thread (`+0.05` `syscw/req`). Conversely, `APISIX` (`file-logger`), `Kong` (`file-log`), and `Traefik` (`accessLog` despite `bufferingSize: 2000`) each increased `syscw/req` from `2.00` to `3.01` (`+1.01` VFS writes/req), adding `write_vfs/req` of `0.92–0.94` (`APISIX`/`Kong`) and `+0.74` (`Traefik` `2.64` vs `1.90` in `P1`).
- **JSON Schema Payload Size Differences**: `mean bytes/line` reflects each gateway's native JSON schema richness (`Envoy` `181.5 B` and `Vanilla NGINX` `190.0 B` minimal 9-field records; `Aurora` `362.1 B` fixed schema with `request_id`, route name, source tag, and 3 nanosecond latency counters; `APISIX` `694.8 B`, `Traefik` `819.4 B`, and `Kong` `1,921.0 B` serializing full headers and route/service metadata).
- **KVM Steal & Envoy RSS Variance**: `Aurora` (`12.61%` steal) and `Vanilla NGINX` (`12.78%`) operated under higher host steal than `APISIX` (`9.19%`), `Envoy` (`8.34%`), `Kong` (`7.08%`), and `Traefik` (`6.75%`); in `P2`, `Vanilla NGINX` `insns/req` dropped `4.8%` vs `P1` (`58,550` vs `61,531`) due to lower `kern_cyc_pct` (`-1.88 pp`). `Envoy` `RSS` rose to `343.9 MiB` in `P2` vs `145.4 MiB` in `P3A` across fresh process starts.

---

## 4. Phase 3A — High-Volume Long-URL Multi-Route Stress (200 Routes, 10 Status Codes)

Workload: `/tmp/wrk_p3_longurl.lua` cycling `2,000` combinations (`200` routes `/r000`–`/r199` x `10` HTTP codes `200, 201, 202, 400, 401, 403, 404, 429, 500, 502`) with a `143 B` query string (`~154 B` request URI), logging `100%` of traffic as JSON.

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | Vanilla NGINX | APISIX 3.21.0 | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | | | |
| Throughput (`req/s`) | **49,718.0** (-2.3%) | **49,585.4** (-4.7%) | **22,630.0** (-46.0%) | **17,471.8** (-50.2%) | **21,302.2** (-20.4%) | **18,069.2** (-42.0%) |
| Latency P50 (`ms`) | 10.02 (+2.5%) | 10.04 (+4.7%) | 21.53 (+78.8%) | 27.33 (+92.2%) | 23.69 (+24.6%) | 26.61 (+69.0%) |
| Latency P90 (`ms`) | 13.14 (+1.6%) | 13.23 (+5.6%) | 27.67 (+83.6%) | 34.45 (+88.9%) | 28.93 (+29.4%) | 40.90 (+81.9%) |
| Latency P99 (`ms`) | 16.86 (+2.1%) | 16.85 (+7.0%) | 40.05 (+117.1%) | 91.91 (+274.8%) | 35.38 (+40.6%) | 57.97 (+85.3%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | | | | |
| Process RSS (`MiB`) | 84.0 (+28.3%) | 63.8 (+15.9%) | 259.5 (+7.4%) | 1,515.8 (+4.5%) | 145.4 (+66.1%) | 232.4 (+5.8%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.7% / 27.9% / 18.2% | 11.6% / 27.3% / 17.5% | 50.0% / 18.5% / 12.5% | 57.6% / 14.5% / 10.9% | 55.1% / 12.2% / 14.8% | 56.7% / 13.3% / 10.9% |
| KVM Host CPU Steal (`%st`) | 12.80% | 12.56% | 8.63% | 7.23% | 8.37% | 6.42% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | | | |
| `cycles / req` | 128,069.8 (+2.2%) | 123,242.8 (+9.4%) | 471,020.6 (+125.3%) | 644,354.1 (+137.9%) | 444,440.1 (+9.2%) | 587,873.5 (+45.0%) |
| `instructions / req` | 72,107.8 (+6.1%) | 69,657.4 (+13.2%) | 243,540.5 (+139.7%) | 369,229.4 (+192.0%) | 188,709.5 (+24.1%) | 438,895.5 (+121.4%) |
| `user / kernel` insns/req | 23,550 / 50,072 | 20,669 / 50,254 | 160,253 / 67,539 | 266,417 / 74,467 | 118,914 / 59,504 | 330,525 / 77,072 |
| `IPC` (`insn / cycle`) | 0.563 | 0.565 | 0.517 | 0.573 | 0.425 | 0.747 |
| Kernel Cycles Share (`cycles:k %`) | 77.08% (-2.40 pp) | 79.37% (-3.26 pp) | 40.24% (-17.31 pp) | 33.56% (-15.03 pp) | 31.54% (+0.25 pp) | 35.51% (-8.27 pp) |
| Branch Miss Rate (`%`) | 1.37% (-0.02 pp) | 1.24% (-0.00 pp) | 2.26% (+0.98 pp) | 2.13% (+0.38 pp) | 3.39% (-0.17 pp) | 1.13% (+0.02 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.56% (-0.43 pp) | 10.62% (-0.14 pp) | 12.92% (+0.52 pp) | 10.49% (-2.12 pp) | 11.24% (+1.51 pp) | 6.44% (-1.80 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | | | |
| `raw_syscalls / req` | 4.60 (-4.6%) | 4.99 (+4.1%) | 5.47 (+14.7%) | 5.60 (+27.6%) | 5.28 (-8.0%) | 7.54 (+14.4%) |
| `epoll_wait / req` | 0.27 | 0.30 | 0.03 | 0.02 | 0.06 | 0.05 |
| `read / recv* / req` | 1.73 | 1.87 | 1.80 | 1.84 | 0.00 | 4.55 |
| `write* / send* / req` (Total) | 1.73 | 1.88 | 2.71 | 2.76 | 1.77 | 2.75 |
| VFS `write() / req` (`sys_enter_write`) | 0.00 | 0.01 | 0.90 | 0.92 | 0.07 | 2.75 |
| VFS `writev() / req` (`sys_enter_writev`) | 1.73 | 1.87 | 1.80 | 1.84 | 0.00 | 0.00 |
| `futex` syscalls (`6s`) | 206 | 0 | 0 | 0 | 1,314 | 3,218 |
| `mmap/munmap/brk` (`6s`) | 0 | 81 | 44 | 32 | 0 | 0 |
| `irq:softirq_entry / req` | 1.10 | 1.20 | 2.39 | 2.79 | 2.24 | 2.56 |

### 4.2 Local File Sink Ingest & VFS I/O Telemetry (Separated from `:8080`)

| Metric | Aurora Edge | Vanilla NGINX | APISIX 3.21.0 | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|---:|---:|
| **1. Local Access Log Completeness & Schema (`Pass 1` `3 x 8s` + `400 ms` Drain)** | | | | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,188,729 | 1,202,244 | 548,650 | 420,754 | 511,048 | 435,481 |
| JSON Lines Written to Disk | **1,190,254** | **1,203,759** | **550,170** | **422,276** | **512,575** | **437,007** |
| Ingest Ratio (`lines / completed_reqs`) | 100.13% | 100.13% | 100.28% | 100.36% | 100.30% | 100.35% |
| Tail Sample Valid JSON (`n = 50`) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) | 50/50 (100.0%) |
| **2. On-Disk Footprint & Kernel VFS I/O (`/proc/<pid>/io`, `Pass 1` Window)** | | | | | | |
| Log Bytes Written (`MiB`) | 568.85 | 377.69 | 602.10 | 1,008.79 | 156.32 | 413.88 |
| Disk Write Rate (`MiB/s`) | 23.65 | 15.65 | 24.95 | 41.81 | 6.50 | 17.15 |
| Mean Line Size (`bytes / line`) | 501.1 | 329.0 | 1,147.6 | 2,505.0 | 319.8 | 993.1 |
| `/proc/<pid>/io` `syscw / req` | 2.01 (P1: 2.01) | 2.01 (P1: 2.00) | 3.01 (P1: 2.00) | 3.01 (P1: 2.00) | 0.09 (P1: 0.00) | 3.01 (P1: 2.00) |
| `/proc/<pid>/io` `wchar / req` (`B`) | 920.1 | 700.6 | 1,685.1 | 3,347.5 | 320.7 | 1,562.2 |
| `/proc/<pid>/io` `write_bytes` (`MiB`) | 568.9 | 377.7 | 602.1 | 1,008.8 | 156.3 | 413.9 |
| Background/Shadow Worker CPU (`ms`) | 1,230.0 | 0.0 | 0.0 | 0.0 | 0.0 | 0.0 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Disk Write Volume Scaling**: Increasing URI length by `+143 B` expanded disk write rates across all gateways (`Envoy` `6.50 MiB/s`, `Vanilla NGINX` `15.65 MiB/s`, `Traefik` `17.15 MiB/s`, `Aurora` `23.65 MiB/s`, `APISIX` `24.95 MiB/s`, `Kong` `41.81 MiB/s` writing `1,008.8 MiB` in `24s`).
- **Aurora Fixed `182 B` URL Inline Buffer**: `TelemetryRecord` stores URLs inline up to `MAX_URL_BYTES = 182`; `http://192.168.122.10` (`21 B`) + `154 B` request URI = `175 B` fits inside the `182 B` inline buffer with zero truncation (`mean 501.1 B/line` vs `362.1 B/line` in `P2`).
- **Syscall & Lock Footprint**: `Aurora` issued `206` `futex` syscalls (`6s` Pass 3) from shadow worker wakeups on the `20 ms` ring flush tick while keeping frontline `write_vfs/req` at `0.00` (`syscw/req` `2.01`), whereas `APISIX`, `Kong`, and `Traefik` remained at `3.01` `syscw/req` and `Envoy` scaled `write_vfs/req` to `0.07` (`64 KiB` buffer fills roughly twice as often on longer lines).

---

## 5. Phase 3B — Disk-Full (`ENOSPC`, `4 MiB tmpfs`) Resilience

Same `200`-route long-URI workload directed to a dedicated `4 MiB` `tmpfs` mount (`/tmp/bench-logs-full`), pre-filled to `100%` capacity (`0 B` free reported by `df`) prior to an isolated `8s` `wrk -t4 -c512` capture window.

| Metric | Aurora Edge | Vanilla NGINX | APISIX 3.21.0 | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|---:|---:|
| **1. Dataplane Stability During Active Disk-Full `ENOSPC` (`8s` Steady State)** | | | | | | |
| Throughput (`req/s`) | **50,209.1** (P1: -1.3%, P3A: +1.0%) | **50,817.5** (P1: -2.3%, P3A: +2.5%) | **20,409.9** (P1: -51.3%, P3A: -9.8%) | **17,400.2** (P1: -50.4%, P3A: -0.4%) | **21,971.5** (P1: -17.9%, P3A: +3.1%) | **17,743.3** (P1: -43.1%, P3A: -1.8%) |
| Latency P50 (`ms`) | 9.91 (P1: +1.3%, P3A: -1.1%) | 9.79 (P1: +2.1%, P3A: -2.5%) | 24.23 (P1: +101.2%, P3A: +12.5%) | 27.18 (P1: +91.1%, P3A: -0.5%) | 23.07 (P1: +21.3%, P3A: -2.6%) | 26.75 (P1: +69.8%, P3A: +0.5%) |
| Latency P99 (`ms`) | 16.65 (P1: +0.8%, P3A: -1.2%) | 16.52 (P1: +4.9%, P3A: -2.0%) | 45.27 (P1: +145.4%, P3A: +13.0%) | 87.76 (P1: +257.9%, P3A: -4.5%) | 33.08 (P1: +31.4%, P3A: -6.5%) | 57.08 (P1: +82.4%, P3A: -1.5%) |
| Socket Errors (`8s`) | 0 | 0 | 0 | 0 | 0 | 0 |
| Processes Alive After `ENOSPC` | 5/5 | 5/5 | 8/8 | 5/5 | 1/1 | 1/1 |
| **2. Memory Boundedness & Error-Log Behavior Under `ENOSPC`** | | | | | | |
| Process RSS (`MiB`) | 85.1 (P1: +29.9%, P3A: +1.2%) | 64.1 (P1: +16.4%, P3A: +0.4%) | 259.9 (P1: +7.6%, P3A: +0.2%) | 1,511.5 (P1: +4.2%, P3A: -0.3%) | 157.4 (P1: +79.7%, P3A: +8.2%) | 226.8 (P1: +3.3%, P3A: -2.4%) |
| Target File Size Cap (`MiB` on `4 MiB` `tmpfs`) | 4.00 | 4.00 | 4.00 | 4.00 | 4.00 | 4.00 |
| `/proc/<pid>/io` `syscw / req` | 2.01 (P3A: 2.01) | 2.00 (P3A: 2.01) | 5.02 (P3A: 3.01) | 3.01 (P3A: 3.01) | 0.09 (P3A: 0.09) | 4.02 (P3A: 3.01) |
| Gateway Error-Log Lines (`8s` run + warmup) | 11 | 52 | 205,708 | 0 | 0 | 173,926 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Different Error-Handling & Log-Storm Semantics Under `ENOSPC`**:
  - `Aurora Edge`: After `10` consecutive failed batch flushes, `log_exporter::plugin::run_target_loop` logged `11` throttled `WARN` entries (`No space left on device (os error 28)`) and entered a `30s` cool-down loop draining and discarding queued batches so `RSS` (`85.1 MiB`) and throughput (`50,209.1 RPS`, `P3A: +1.0%`) remained unimpaired.
  - `Vanilla NGINX`: Standard NGINX `error_log` buffered-write alert handler emitted `52` rate-limited `write() ... failed (28: No space left on device)` alerts (`50,817.5 RPS`, `RSS 64.1 MiB`).
  - `APISIX 3.21.0`: `file-logger.lua` emitted an error log line on every failed request write (`205,708` error lines in `error.log`), cutting throughput `-9.8%` vs `P3A` (`20,409.9` vs `22,630.0 RPS`) and pushing `P99` from `40.05 ms` to `45.27 ms`.
  - `Traefik 3.8.0`: Stderr logger wrote `173,926` `no space left on device` error lines (`-1.8%` RPS vs `P3A`).
  - `Kong 3.16.0.4` & `Envoy 1.40.2`: All workers survived (`5/5` and `1/1`, `0` HTTP socket errors), and `error.log`/`envoy.log` recorded `0` `ENOSPC` log entries (`file-log` ignored failed C writes silently; `Envoy` background flush thread dropped failed flushes without emitting warnings at `--log-level warn`).
- **Window Length Note**: `Phase 3B` captures `1 x 8s` steady-state window vs `3 x 8s` in `P1`/`P2`/`P3A`; raw `8s` event totals are therefore reported directly without `%` comparisons against `24s` totals.
