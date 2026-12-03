# OTLP Protobuf Access Log Provider Comparison (`log_exporter::providers::otlp/proto`)

Neutral Linux-native comparison of OTLP Protobuf access log export across supporting gateways on an isolated 2-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) feeding `otel/opentelemetry-collector-contrib:latest` (`logs` pipeline, `batch 200ms` -> `nop`):
- **Part A (Sections 2–5)**: **OTLP/HTTP Protobuf (`:4318/v1/logs`)** comparing **Aurora Edge**, **Kong `3.16.0.4`** (`opentelemetry` `access_logs.endpoint`), and **Traefik `v3.8.0`** (`accessLog.otlp.http`).
- **Part B (Sections 6–9)**: **OTLP/gRPC Protobuf (`:4317`, `LogsService/Export`)** comparing **Aurora Edge**, **Envoy `v1.40.2`** (`envoy.access_loggers.open_telemetry`), and **Traefik `v3.8.0`** (`accessLog.otlp.grpc`).
- **Non-Supporting Gateways**: **APISIX `3.21.0`** (`opentelemetry.lua` exports traces only) and **KrakenD CE `v3.0.6`** (no OTLP log exporter) are excluded after source/binary audit.

- **4-Pass Isolation**: Macro + `/proc` + OTel Collector/`:4318,:4317` `iptables` probe (`Pass 1`), Hardware PMU `:u/:k` (`Pass 2`), Syscall + SoftIRQ tracepoints (`Pass 3`), and Collector Blackhole (`Phase 3B`) ran cleanly in isolated windows.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM, `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: WAN `:8080` (`6 ms +/- 1.5 ms`, `0.02%` loss), Origin `:8081` (`1.5 ms +/- 0.3 ms`), OTel Collector `:4317,4318` (`3 ms +/- 0.5 ms`).

| Metric | Aurora Edge | Kong 3.16.0.4 | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, `libaurora_ffi.a`) + `aurora-control-worker` | `kong-enterprise-edition 3.16.0.4` (Free Mode, native `/usr/local/bin/kong`) | `envoy 1.40.2` (`/opt/bench/envoy-1.40`, Release) | `traefik v3.8.0` (Go `1.27.4`, static Linux `amd64`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `4` `SCHED_IDLE` shadow runtimes (`20 ms` flush tick) | `KONG_DATABASE=off`, `KONG_NGINX_WORKER_PROCESSES=4`, `KONG_NGINX_MAIN_WORKER_CPU_AFFINITY=auto`, `KONG_MEM_CACHE_SIZE=256m`, `KONG_PROXY_ACCESS_LOG=off` | `--concurrency 4 --log-level warn`, `per_connection_buffer_limit_bytes: 32768`, `circuit_breakers.max_connections: 1024` | `GOMAXPROCS=4`, `log.level: WARN`, `ulimit -n 1048576`, `serversTransport.maxIdleConnsPerHost: 512` |
| OTLP/HTTP Protobuf (`:4318/v1/logs`) | `mode: "etp"`, `protocol: "http"`, `flush_interval_ms: 100`, `max_batch_size: 2000`, `request_timeout_ms: 2000` | `opentelemetry` plugin: `access_logs.endpoint: http://192.168.122.20:4318/v1/logs`, `queue: { max_coalescing_delay: 1, max_batch_size: 1000 }` | Not supported (`OpenTelemetryAccessLogConfig` rejects `http_service`; excluded from Part A) | `experimental.otlpLogs: true`, `accessLog: { format: json, bufferingSize: 2000, otlp: { http: { endpoint: ...:4318/v1/logs } } }` |
| OTLP/gRPC Protobuf (`:4317`, `LogsService/Export`) | `mode: "etp"`, `protocol: "grpc"` (`h2c`), `flush_interval_ms: 100`, `max_batch_size: 2000`, `request_timeout_ms: 2000` | Not supported (`access_logs.endpoint` supports HTTP URLs only; excluded from Part B) | `envoy.access_loggers.open_telemetry`: `grpc_service.envoy_grpc`, `buffer_flush_interval: 0.100s`, `buffer_size_bytes: 65536` | `experimental.otlpLogs: true`, `accessLog: { format: json, bufferingSize: 2000, otlp: { grpc: { endpoint: ...:4317, insecure: true } } }` |

---

## 2. Part A (`:4318` HTTP Protobuf) — Phase 1: Baseline Raw Proxy

Reused verbatim from the shared Phase 1 raw-proxy baselines measured on the identical `bench-clean` 2-KVM `tc netem` testbed (`Aurora Edge`, `Kong 3.16.0.4`, `Traefik 3.8.0`).

| Metric | Aurora Edge | Kong 3.16.0.4 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **50,870.5** | **35,091.4** | **31,164.2** |
| Latency P50 (`ms`) | 9.78 | 14.22 | 15.75 |
| Latency P90 (`ms`) | 12.93 | 18.24 | 22.48 |
| Latency P99 (`ms`) | 16.51 | 24.52 | 31.29 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | |
| Process RSS (`MiB`) | 65.5 | 1,450.0 | 219.6 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.5% / 27.3% / 18.5% | 37.2% / 26.2% / 15.4% | 43.1% / 19.6% / 15.6% |
| KVM Host CPU Steal (`%st`) | 13.15% | 11.69% | 9.24% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 125,255.7 | 270,902.2 | 405,291.2 |
| `instructions / req` | 67,935.7 | 126,458.0 | 198,236.8 |
| `user / kernel` insns/req | 18,478 / 50,999 | 78,354 / 45,398 | 143,610 / 55,069 |
| `IPC` (`insn / cycle`) | 0.542 | 0.467 | 0.489 |
| Kernel Cycles Share (`cycles:k %`) | 79.48% | 48.59% | 43.78% |
| Branch Miss Rate (`%`) | 1.40% | 1.75% | 1.11% |
| L1-dcache Load Miss Rate (`%`) | 10.99% | 12.61% | 8.24% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.83 | 4.39 | 6.59 |
| `epoll_wait / req` | 0.28 | 0.03 | 0.03 |
| `read / recv* / req` | 1.81 | 1.73 | 4.63 |
| `write* / send* / req` | 1.82 | 1.73 | 1.90 |
| `futex` syscalls (`6s`) | 0 | 0 | 2,035 |
| `mmap/munmap/brk` (`6s`) | 0 | 1 | 0 |
| `irq:softirq_entry / req` | 1.18 | 1.67 | 2.21 |

**Sources of Measurement Variance / Error (Part A — Phase 1):**
- **Host CPU Steal**: `P1` baselines operated at `13.15%` (`Aurora`), `11.69%` (`Kong`), and `9.24%` (`Traefik`) KVM steal.

---

## 3. Part A (`:4318` HTTP Protobuf) — Phase 2: Normal Production (64 Routes)

Workload: `/tmp/wrk_p2_mix.lua` (`64` routes, `90% 200 / 4% 201 / 2% 400 / 2% 404 / 1% 429 / 1% 500`, `100%` OTLP/HTTP export).

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | Kong 3.16.0.4 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **48,273.9** (-5.1%) | **12,023.6** (-65.7%) | **9,954.4** (-68.1%) |
| Latency P50 (`ms`) | 10.24 (+4.7%) | 30.16 (+112.1%) | 48.78 (+209.7%) |
| Latency P90 (`ms`) | 13.68 (+5.8%) | 100.21 (+449.4%) | 65.15 (+189.8%) |
| Latency P99 (`ms`) | 17.70 (+7.2%) | 258.47 (+954.1%) | 70.95 (+126.7%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | |
| Process RSS (`MiB`) | 104.8 (+60.1%) | 1,783.0 (+23.0%) | 261.4 (+19.0%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.0% / 25.0% / 17.1% | 64.1% / 8.3% / 9.1% | 50.4% / 6.5% / 11.5% |
| KVM Host CPU Steal (`%st`) | 11.71% | 5.14% | 4.38% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 114,951.9 (-8.2%) | 988,332.4 (+264.8%) | 930,085.5 (+129.5%) |
| `instructions / req` | 61,801.2 (-9.0%) | 718,202.2 (+467.9%) | 917,090.4 (+362.6%) |
| `user / kernel` insns/req | 17,346 / 45,964 | 572,550 / 78,299 | 750,929 / 83,419 |
| `IPC` (`insn / cycle`) | 0.538 | 0.727 | 0.986 |
| Kernel Cycles Share (`cycles:k %`) | 79.20% (-0.28 pp) | 23.88% (-24.71 pp) | 24.50% (-19.28 pp) |
| Branch Miss Rate (`%`) | 1.40% (-0.00 pp) | 1.78% (+0.03 pp) | 1.09% (-0.02 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.95% (-0.04 pp) | 8.41% (-4.20 pp) | 5.01% (-3.24 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.83 (-0.0%) | 4.83 (+10.0%) | 9.16 (+39.0%) |
| `epoll_wait / req` | 0.29 | 0.02 | 1.68 |
| `read / recv* / req` | 1.81 | 1.90 | 4.58 |
| `write* / send* / req` | 1.81 | 1.90 | 1.84 |
| `futex` syscalls (`6s`) | 0 | 0 | 11,560 |
| `mmap/munmap/brk` (`6s`) | 0 | 13 | 0 |
| `irq:softirq_entry / req` | 1.18 | 3.36 | 3.69 |

### 3.2 OTel Collector Export & Wire Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora Edge | Kong 3.16.0.4 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. OTel Collector Export Completeness (`Pass 1` `3 x 8s` + `1.5s` Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,162,892 | 290,550 | 240,920 |
| Collector Accepted Log Records | **1,164,397** | **292,079** | **242,449** |
| Collector Refused Log Records | 0 | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.53% | 100.63% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | | |
| OTLP Push Requests (`200 OK` / `OK`) | 243 | 294 | 548 |
| Mean Log Records / Push | 4,791.8 | 993.5 | 442.4 |
| Total HTTP Request Body Size (`MiB`) | 480.38 | 915.34 | 36.54 |
| Mean Push Body Size (`KiB / POST`) | 2,024.33 | 3,188.12 | 68.27 |
| Collector Wire In (`MiB`) | 481.05 | 916.56 | 36.82 |
| Collector Wire Packets In | 9,592 | 19,393 | 3,183 |
| Wire Rate (`KiB/s`) | 20,431.3 | 38,976.4 | 1,565.9 |
| Wire Bytes / Accepted Log Record (`B`) | 433.2 | 3,290.5 | 159.3 |
| Collector Wire Out ACK (`KiB`) | 539.8 | 1,083.0 | 238.7 |
| Background/Shadow Worker CPU (`ms`) | 630.0 | 0.0 | 0.0 |

**Sources of Measurement Variance / Error (Part A — Phase 2):**
- **Compression vs Uncompressed Batching Trade-offs**:
  - `Aurora` serialized `4,839.2` records/POST uncompressed (`428.0 B/log` on wire, `20,420.8 KiB/s`) on `SCHED_IDLE` shadow threads (`futex = 0`), resulting in `67,240 insns/req` (`-1.0%` vs `P1`) and `-4.2%` RPS (`48,748.4`).
  - `Kong` emitted verbose OTLP log attributes averaging `3,290.5 B/log` (`916.56 MiB` total for `292,079` logs, `38,976.4 KiB/s`) in LuaJIT (`+467.9%` `insns/req`, `RSS 1,783.0 MiB`), dropping throughput `-65.7%` (`12,023.6 RPS`, `P99 258.47 ms`).
  - `Traefik` enabled `gzip` via Go `otlploghttp` (`159.3 B/log` on wire, `36.82 MiB` total), but Go heap/gzip/mutex work increased `insns/req` by `+362.6%` (`917,090/req`) and `futex` to `11,560`, cutting throughput `-68.1%` (`9,954.4 RPS`).
- **Bounded Drain Delta**: `ingest_ratio_pct` reads `100.13%` (`Aurora`), `100.53%` (`Kong`), and `100.63%` (`Traefik`) because `~1,520` in-flight keepalive requests finish logging after `wrk`'s `8s` stop boundary.

---

## 4. Part A (`:4318` HTTP Protobuf) — Phase 3A: Long-URL Burst (200 Routes × 10 Codes)

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | Kong 3.16.0.4 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **46,816.9** (-8.0%) | **11,413.3** (-67.5%) | **9,500.2** (-69.5%) |
| Latency P50 (`ms`) | 10.48 (+7.2%) | 31.22 (+119.5%) | 50.92 (+223.3%) |
| Latency P90 (`ms`) | 14.17 (+9.6%) | 106.57 (+484.3%) | 68.38 (+204.2%) |
| Latency P99 (`ms`) | 18.47 (+11.9%) | 291.15 (+1087.4%) | 73.49 (+134.9%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | |
| Process RSS (`MiB`) | 88.5 (+35.1%) | 1,836.8 (+26.7%) | 243.7 (+11.0%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.1% / 25.4% / 17.0% | 64.8% / 7.8% / 8.4% | 52.8% / 6.7% / 9.8% |
| KVM Host CPU Steal (`%st`) | 11.80% | 5.12% | 4.28% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 120,064.0 (-4.1%) | 1,036,421.7 (+282.6%) | 969,470.1 (+139.2%) |
| `instructions / req` | 65,270.7 (-3.9%) | 723,097.3 (+471.8%) | 974,656.3 (+391.7%) |
| `user / kernel` insns/req | 19,906 / 47,049 | 576,582 / 79,061 | 799,639 / 82,954 |
| `IPC` (`insn / cycle`) | 0.544 | 0.698 | 1.005 |
| Kernel Cycles Share (`cycles:k %`) | 78.56% (-0.92 pp) | 23.12% (-25.47 pp) | 23.52% (-20.26 pp) |
| Branch Miss Rate (`%`) | 1.38% (-0.01 pp) | 1.82% (+0.07 pp) | 1.09% (-0.02 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.70% (-0.29 pp) | 8.82% (-3.79 pp) | 5.18% (-3.06 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.80 (-0.6%) | 4.42 (+0.8%) | 8.68 (+31.7%) |
| `epoll_wait / req` | 0.30 | 0.02 | 1.49 |
| `read / recv* / req` | 1.79 | 1.73 | 4.44 |
| `write* / send* / req` | 1.80 | 1.74 | 1.79 |
| `futex` syscalls (`6s`) | 0 | 0 | 9,722 |
| `mmap/munmap/brk` (`6s`) | 0 | 16 | 7 |
| `irq:softirq_entry / req` | 1.15 | 3.18 | 3.66 |

### 4.2 OTel Collector Export & Wire Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora Edge | Kong 3.16.0.4 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. OTel Collector Export Completeness (`Pass 1` `3 x 8s` + `1.5s` Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,135,518 | 274,841 | 228,122 |
| Collector Accepted Log Records | **1,136,983** | **276,368** | **229,650** |
| Collector Refused Log Records | 0 | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.56% | 100.67% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | | |
| OTLP Push Requests (`200 OK` / `OK`) | 244 | 279 | 521 |
| Mean Log Records / Push | 4,659.8 | 990.6 | 440.8 |
| Total HTTP Request Body Size (`MiB`) | 623.30 | 977.57 | 38.86 |
| Mean Push Body Size (`KiB / POST`) | 2,615.82 | 3,587.92 | 76.39 |
| Collector Wire In (`MiB`) | 624.31 | 978.80 | 39.13 |
| Collector Wire Packets In | 12,171 | 21,058 | 2,921 |
| Wire Rate (`KiB/s`) | 26,537.8 | 41,675.1 | 1,665.6 |
| Wire Bytes / Accepted Log Record (`B`) | 575.8 | 3,713.7 | 178.7 |
| Collector Wire Out ACK (`KiB`) | 665.6 | 1,163.7 | 217.9 |
| Background/Shadow Worker CPU (`ms`) | 750.0 | 0.0 | 0.0 |

**Sources of Measurement Variance / Error (Part A — Phase 3A):**
- **Long-URI Wire Scaling**: Under `+143 B` query strings across `200` routes, `Aurora` wire volume grew to `570.9 B/log` (`624.42 MiB` for `1,146,917` logs, `0` refused); `Kong` reached `3,713.7 B/log` (`978.80 MiB` for `276,368` logs, `P99 291.15 ms`, `RSS 1,836.8 MiB`); and gzip-compressed `Traefik` held `178.7 B/log` (`39.13 MiB`) at `974,656 insns/req` (`+391.7%`).

---

## 5. Part A (`:4318` HTTP Protobuf) — Phase 3B: Collector Blackhole (`ECONNREFUSED`, `8s`)

| Metric | Aurora Edge | Kong 3.16.0.4 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Dataplane Stability During Collector Blackhole (`:4318` `ECONNREFUSED`, `8s`)** | | | |
| Throughput (`req/s`) | **50,194.3** (P1: -1.3%, P3A: +7.2%) | **15,674.3** (P1: -55.3%, P3A: +37.3%) | **9,941.7** (P1: -68.1%, P3A: +4.6%) |
| Latency P50 (`ms`) | 9.90 (P1: +1.2%, P3A: -5.5%) | 28.71 (P1: +101.9%, P3A: -8.0%) | 49.01 (P1: +211.2%, P3A: -3.8%) |
| Latency P99 (`ms`) | 16.51 (P1: +0.0%, P3A: -10.6%) | 116.10 (P1: +373.5%, P3A: -60.1%) | 72.49 (P1: +131.7%, P3A: -1.4%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 5/5 | 1/1 |
| **2. Memory Boundedness & Retry/Error Behavior (`:4318` Closed, `8s`)** | | | |
| Process RSS (`MiB`) | 109.1 (P1: +66.5%, P3A: +23.2%) | 2,050.2 (P1: +41.4%, P3A: +11.6%) | 279.8 (P1: +27.4%, P3A: +14.8%) |
| Collector Port `:4318` Retry Packets In | 5 | 11 | 187 |
| Collector Port `:4318` Retry Bytes In (`B`) | 300 | 660 | 11,220 |
| TCP RST Packets Returned | 5 | 11 | 187 |
| Gateway Error-Log Lines (`8s` run + warmup) | 12 | 110,694 | 0 |

**Sources of Measurement Variance / Error (Part A — Phase 3B):**
- **Outage Queueing & Error-Log Behavior**:
  - `Aurora`: Logged `12` `WARN` lines, sent `5` SYN retries (`300 B`), entered `30s` cool-down batch discard (`RSS 107.7 MiB`, `49,958.8 RPS`, `P3A: +4.9%`).
  - `Kong`: Queue backpressure retained buffers up to `2,050.2 MiB` RSS (`+41.4%` vs `P1`, `+11.6%` vs `P3A`) and wrote `110,694` `[warn] ... [otel] access_logs` entries while serving `15,674.3 RPS`.
  - `Traefik`: Sent `187` SYN retry packets (`11,220 B`), `0` logged errors at `WARN` level, `9,941.7 RPS` (`RSS 279.8 MiB`).

---

## 6. Part B (`:4317` gRPC Protobuf) — Phase 1: Baseline Raw Proxy

Reused verbatim from the shared Phase 1 raw-proxy baselines measured on the identical `bench-clean` 2-KVM `tc netem` testbed (`Aurora Edge`, `Envoy 1.40.2`, `Traefik 3.8.0`).

| Metric | Aurora Edge | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **50,870.5** | **26,749.7** | **31,164.2** |
| Latency P50 (`ms`) | 9.78 | 19.02 | 15.75 |
| Latency P90 (`ms`) | 12.93 | 22.36 | 22.48 |
| Latency P99 (`ms`) | 16.51 | 25.17 | 31.29 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | |
| Process RSS (`MiB`) | 65.5 | 87.5 | 219.6 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.5% / 27.3% / 18.5% | 56.9% / 13.4% / 13.3% | 43.1% / 19.6% / 15.6% |
| KVM Host CPU Steal (`%st`) | 13.15% | 7.98% | 9.24% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 125,255.7 | 407,069.2 | 405,291.2 |
| `instructions / req` | 67,935.7 | 152,113.7 | 198,236.8 |
| `user / kernel` insns/req | 18,478 / 50,999 | 100,276 / 47,906 | 143,610 / 55,069 |
| `IPC` (`insn / cycle`) | 0.542 | 0.374 | 0.489 |
| Kernel Cycles Share (`cycles:k %`) | 79.48% | 31.29% | 43.78% |
| Branch Miss Rate (`%`) | 1.40% | 3.56% | 1.11% |
| L1-dcache Load Miss Rate (`%`) | 10.99% | 9.73% | 8.24% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.83 | 5.74 | 6.59 |
| `epoll_wait / req` | 0.28 | 0.07 | 0.03 |
| `read / recv* / req` | 1.81 | 0.00 | 4.63 |
| `write* / send* / req` | 1.82 | 1.89 | 1.90 |
| `futex` syscalls (`6s`) | 0 | 36 | 2,035 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 0 |
| `irq:softirq_entry / req` | 1.18 | 2.15 | 2.21 |

**Sources of Measurement Variance / Error (Part B — Phase 1):**
- **Host CPU Steal**: `P1` baselines experienced `13.15%` (`Aurora`), `7.98%` (`Envoy`), and `9.24%` (`Traefik`) steal.

---

## 7. Part B (`:4317` gRPC Protobuf) — Phase 2: Normal Production (64 Routes)

### 7.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **48,311.8** (-5.0%) | **21,491.8** (-19.7%) | **9,925.3** (-68.2%) |
| Latency P50 (`ms`) | 10.23 (+4.6%) | 23.69 (+24.6%) | 48.84 (+210.1%) |
| Latency P90 (`ms`) | 13.68 (+5.8%) | 28.07 (+25.5%) | 65.93 (+193.3%) |
| Latency P99 (`ms`) | 17.92 (+8.5%) | 32.56 (+29.4%) | 71.64 (+129.0%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | |
| Process RSS (`MiB`) | 90.8 (+38.7%) | 326.5 (+272.9%) | 278.8 (+26.9%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.2% / 25.5% / 17.1% | 55.7% / 10.8% / 13.4% | 51.4% / 6.7% / 9.9% |
| KVM Host CPU Steal (`%st`) | 11.76% | 8.10% | 4.28% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 124,370.9 (-0.7%) | 538,334.6 (+32.2%) | 867,464.6 (+114.0%) |
| `instructions / req` | 66,319.5 (-2.4%) | 220,577.9 (+45.0%) | 868,979.9 (+338.4%) |
| `user / kernel` insns/req | 18,739 / 49,381 | 137,385 / 70,775 | 715,562 / 75,920 |
| `IPC` (`insn / cycle`) | 0.533 | 0.410 | 1.002 |
| Kernel Cycles Share (`cycles:k %`) | 79.24% (-0.24 pp) | 31.55% (+0.26 pp) | 23.81% (-19.97 pp) |
| Branch Miss Rate (`%`) | 1.42% (+0.02 pp) | 3.50% (-0.06 pp) | 1.06% (-0.05 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.95% (-0.04 pp) | 10.89% (+1.16 pp) | 4.89% (-3.36 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.77 (-1.2%) | 5.71 (-0.5%) | 8.42 (+27.7%) |
| `epoll_wait / req` | 0.28 | 0.07 | 1.45 |
| `read / recv* / req` | 1.77 | 0.00 | 4.30 |
| `write* / send* / req` | 1.82 | 1.88 | 1.73 |
| `futex` syscalls (`6s`) | 0 | 48 | 9,494 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 0 |
| `irq:softirq_entry / req` | 1.14 | 2.57 | 3.51 |

### 7.2 OTel Collector Export & Wire Telemetry (`:4317`, Separated from `:8080`)

| Metric | Aurora Edge | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. OTel Collector Export Completeness (`Pass 1` `3 x 8s` + `1.5s` Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,163,939 | 516,846 | 240,225 |
| Collector Accepted Log Records | **1,165,428** | **518,366** | **241,751** |
| Collector Refused Log Records | 0 | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.29% | 100.64% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | | |
| OTLP Push Requests (`200 OK` / `OK`) | 244 | 4,508 | 535 |
| Mean Log Records / Push | 4,776.3 | 115.0 | 451.9 |
| Collector Wire In (`MiB`) | 482.27 | 72.97 | 36.74 |
| Collector Wire Packets In | 22,941 | 15,946 | 3,585 |
| Wire Rate (`KiB/s`) | 20,508.5 | 3,102.9 | 1,562.4 |
| Wire Bytes / Accepted Log Record (`B`) | 433.9 | 147.6 | 159.4 |
| Collector Wire Out ACK (`KiB`) | 1,187.3 | 1,280.1 | 267.9 |
| Background/Shadow Worker CPU (`ms`) | 920.0 | 0.0 | 0.0 |

**Sources of Measurement Variance / Error (Part B — Phase 2):**
- **gRPC Stream Batching Cadence**: `Aurora` flushed `4,753.1` records per unary H2 RPC (`244` RPCs total, `429.1 B/log` on wire); `Envoy` flushed at `64 KiB` / `100 ms` (`115.0` records/RPC, `4,508` RPCs total, `147.6 B/log` with fewer fixed attributes); `Traefik` compressed via gzip (`451.9` records/RPC, `159.4 B/log`, `9,494` `futex` calls).

---

## 8. Part B (`:4317` gRPC Protobuf) — Phase 3A: Long-URL Burst (200 Routes × 10 Codes)

### 8.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **47,058.9** (-7.5%) | **19,903.1** (-25.6%) | **9,746.5** (-68.7%) |
| Latency P50 (`ms`) | 10.47 (+7.1%) | 25.52 (+34.2%) | 49.88 (+216.7%) |
| Latency P90 (`ms`) | 14.07 (+8.8%) | 30.13 (+34.7%) | 68.01 (+202.5%) |
| Latency P99 (`ms`) | 18.42 (+11.6%) | 35.12 (+39.5%) | 74.23 (+137.2%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | | |
| Process RSS (`MiB`) | 119.5 (+82.4%) | 141.3 (+61.4%) | 303.1 (+38.0%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.4% / 25.4% / 17.1% | 55.1% / 10.8% / 13.3% | 53.0% / 6.7% / 10.3% |
| KVM Host CPU Steal (`%st`) | 11.90% | 7.82% | 4.37% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 128,109.5 (+2.3%) | 555,059.9 (+36.4%) | 945,689.8 (+133.3%) |
| `instructions / req` | 68,175.3 (+0.4%) | 242,692.9 (+59.5%) | 955,509.7 (+382.0%) |
| `user / kernel` insns/req | 20,554 / 48,727 | 158,302 / 69,690 | 783,149 / 81,680 |
| `IPC` (`insn / cycle`) | 0.532 | 0.437 | 1.010 |
| Kernel Cycles Share (`cycles:k %`) | 78.26% (-1.22 pp) | 30.71% (-0.58 pp) | 23.68% (-20.10 pp) |
| Branch Miss Rate (`%`) | 1.39% (-0.00 pp) | 3.23% (-0.33 pp) | 1.05% (-0.06 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.76% (-0.23 pp) | 10.59% (+0.86 pp) | 5.11% (-3.13 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.94 (+2.3%) | 5.48 (-4.5%) | 8.61 (+30.6%) |
| `epoll_wait / req` | 0.28 | 0.06 | 1.46 |
| `read / recv* / req` | 1.83 | 0.00 | 4.44 |
| `write* / send* / req` | 1.90 | 1.80 | 1.79 |
| `futex` syscalls (`6s`) | 0 | 27 | 9,870 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 1 |
| `irq:softirq_entry / req` | 1.20 | 2.55 | 3.63 |

### 8.2 OTel Collector Export & Wire Telemetry (`:4317`, Separated from `:8080`)

| Metric | Aurora Edge | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. OTel Collector Export Completeness (`Pass 1` `3 x 8s` + `1.5s` Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,135,293 | 477,935 | 236,757 |
| Collector Accepted Log Records | **1,136,736** | **479,457** | **238,287** |
| Collector Refused Log Records | 0 | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.32% | 100.65% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | | |
| OTLP Push Requests (`200 OK` / `OK`) | 244 | 12,346 | 531 |
| Mean Log Records / Push | 4,658.8 | 38.8 | 448.8 |
| Collector Wire In (`MiB`) | 625.24 | 197.58 | 40.66 |
| Collector Wire Packets In | 32,522 | 17,940 | 3,573 |
| Wire Rate (`KiB/s`) | 26,522.1 | 8,377.6 | 1,730.5 |
| Wire Bytes / Accepted Log Record (`B`) | 576.7 | 432.1 | 178.9 |
| Collector Wire Out ACK (`KiB`) | 1,640.2 | 2,174.2 | 260.5 |
| Background/Shadow Worker CPU (`ms`) | 1,100.0 | 0.0 | 0.0 |

**Sources of Measurement Variance / Error (Part B — Phase 3A):**
- **Envoy Buffer Threshold Splitting**: Under `154 B` request URIs, `Envoy`'s `64 KiB` log buffer filled nearly `3x` faster than in `P2`, increasing RPC pushes from `4,508` to `12,346` (`38.8` records/RPC) and wire overhead to `432.1 B/log` (`21,491.8` -> `19,903.1 RPS`). `Aurora` kept `244` RPCs (`4,649.2` records/RPC, `572.1 B/log`, `47,262.4 RPS`, `-7.1%` vs `P1`).

---

## 9. Part B (`:4317` gRPC Protobuf) — Phase 3B: Collector Blackhole (`ECONNREFUSED`, `8s`)

| Metric | Aurora Edge | Envoy 1.40.2 | Traefik 3.8.0 |
|---|---:|---:|---:|
| **1. Dataplane Stability During Collector Blackhole (`:4317` `ECONNREFUSED`, `8s`)** | | | |
| Throughput (`req/s`) | **49,048.2** (P1: -3.6%, P3A: +4.2%) | **19,249.9** (P1: -28.0%, P3A: -3.3%) | **10,122.4** (P1: -67.5%, P3A: +3.9%) |
| Latency P50 (`ms`) | 10.15 (P1: +3.8%, P3A: -3.1%) | 26.15 (P1: +37.5%, P3A: +2.5%) | 48.48 (P1: +207.8%, P3A: -2.8%) |
| Latency P99 (`ms`) | 16.86 (P1: +2.1%, P3A: -8.5%) | 39.62 (P1: +57.4%, P3A: +12.8%) | 71.52 (P1: +128.6%, P3A: -3.7%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 1/1 | 1/1 |
| **2. Memory Boundedness & Retry/Error Behavior (`:4317` Closed, `8s`)** | | | |
| Process RSS (`MiB`) | 108.4 (P1: +65.5%, P3A: -9.3%) | 147.1 (P1: +68.1%, P3A: +4.2%) | 291.5 (P1: +32.7%, P3A: -3.8%) |
| Collector Port `:4317` Retry Packets In | 5 | 2,883 | 2 |
| Collector Port `:4317` Retry Bytes In (`B`) | 300 | 172,980 | 120 |
| TCP RST Packets Returned | 5 | 2,883 | 2 |
| Gateway Error-Log Lines (`8s` run + warmup) | 12 | 1 | 0 |

**Sources of Measurement Variance / Error (Part B — Phase 3B):**
- **gRPC Reconnection & Retry Rates**: `Aurora` issued `6` SYN retries (`360 B`) with `12` throttled `WARN` entries; `Traefik`'s gRPC client backoff sent `2` SYN retries (`120 B`); `Envoy`'s gRPC reconnect timer drove `2,883` SYN retries (`172,980 B`) against closed port `:4317` over `8s` while holding `19,249.9 RPS` (`1/1` alive).
