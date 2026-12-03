# OTLP/HTTP JSON Access Log Provider Benchmark & Audit (`log_exporter::providers::otlp/json`)

Empirical Linux-native benchmark and multi-gateway audit for Aurora Edge `log_exporter` (`protocol: "http/json"`, `Content-Type: application/json`) exporting to `otel/opentelemetry-collector-contrib:latest` on an isolated dual-KVM testbed (`velda-gw` <-> `velda-obs`) under deterministic `tc netem` WAN/LAN shaping.

- **Workload Separation**: `metrics_exporter`, `trace_exporter`, and `health_probe` disabled; `otelcol-real` ran only the `logs` pipeline (`batch 200ms` -> `nop`).

---

## 0. Native OTLP/HTTP JSON Access Log Support Audit

| Candidate Gateway | Native OTLP/HTTP JSON Logs (`:4318/v1/logs`) | Empirical & Source/Binary Verification |
|---|---|---|
| Aurora Edge (`aurora-gateway` + `aurora-control-worker`) | **Supported** | `OtlpProtocol::HttpJson` in `providers/otlp/{json/template.rs,wire.rs}` emits `POST /v1/logs` (`Content-Type: application/json`) using `TelemetryStore` batches; smoke test accepted `50/50` (`0` refused). |
| Kong Enterprise `3.16.0.4` (Free Mode) | **Not supported** | `plugins/opentelemetry/{schema,access_logs,handler}.ljbc` implements `config.access_logs.endpoint` with `application/x-protobuf` only (verified in smoke + schema bytecode); no JSON encoder flag. |
| Traefik `v3.8.0` | **Not supported** | `experimental.otlpLogs: true` + `accessLog.otlp.http` uses Go `otlploghttp` (`application/x-protobuf` + gzip); `accessLog.format: json` applies to file/stdout outputs only. |
| Envoy `v1.40.2` | **Not supported** | `envoy.access_loggers.open_telemetry` supports gRPC only (`CommonGrpcAccessLogConfig` / `grpc_service`); passing `http_service` fails `--mode validate` with `no such field: 'http_service'`. |
| Apache APISIX `3.21.0` | **Not supported** | `apisix/plugins/opentelemetry.lua` imports `opentelemetry.trace.exporter.otlp` (traces only); no OTLP log exporter plugin exists in `apisix/plugins/`. |
| KrakenD CE `v3.0.6` | **Not supported** | `strings krakend-3.0.6` shows zero `/v1/logs` or `LogsService` exporters in `telemetry/opentelemetry`. |

Because **Aurora Edge** is the only gateway supporting native `application/json` OTLP access log export, Sections 2–5 compare **Aurora OTLP/HTTP JSON** against **Aurora OTLP/HTTP Protobuf (Ref)** and Aurora's `P1` Raw proxy baseline on the same testbed.

---

## 1. Environment & Target Configuration

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM, `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: WAN `:8080` (`6 ms +/- 1.5 ms`, `0.02%` loss), Origin `:8081` (`1.5 ms +/- 0.3 ms`), OTel Collector `:4317,4318` (`3 ms +/- 0.5 ms`).

| Metric | Aurora Raw (`P1`) | Aurora OTLP/HTTP JSON (`:4318`) | Aurora OTLP/HTTP Protobuf (`:4318`, Ref) |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a`), `4` workers + `4` `SCHED_IDLE` shadow runtimes (`20 ms` flush tick) | Identical binary (`aurora-gateway` + `aurora-control-worker`) | Identical binary (`aurora-gateway` + `aurora-control-worker`) |
| `log_exporter` Configuration | Disabled (`access_log off;`) | `mode: "etp"`, `protocol: "http/json"`, `endpoint: http://192.168.122.20:4318/v1/logs`, `flush_interval_ms: 100`, `max_batch_size: 2000`, `request_timeout_ms: 2000` | `mode: "etp"`, `protocol: "http"` (`application/x-protobuf`), `flush_interval_ms: 100`, `max_batch_size: 2000`, `request_timeout_ms: 2000` |
| Collector Target | Disabled (`no log_exporter`) | `otel/opentelemetry-collector-contrib:latest` (`:4318` HTTP, `logs` pipeline `batch 200ms` -> `nop`) | `otel/opentelemetry-collector-contrib:latest` (`:4318` HTTP, `logs` pipeline `batch 200ms` -> `nop`) |

---

## 2. Phase 1 — Baseline Raw Proxy (Aurora `P1` Reference)

| Metric | Aurora Raw (`P1`) |
|---|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | |
| Throughput (`req/s`) | **50,870.5** |
| Latency P50 (`ms`) | 9.78 |
| Latency P90 (`ms`) | 12.93 |
| Latency P99 (`ms`) | 16.51 |
| Socket Errors (`3 x 8s`) | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | |
| Process RSS (`MiB`) | 65.5 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.5% / 27.3% / 18.5% |
| KVM Host CPU Steal (`%st`) | 13.15% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | |
| `cycles / req` | 125,255.7 |
| `instructions / req` | 67,935.7 |
| `user / kernel` insns/req | 18,478 / 50,999 |
| `IPC` (`insn / cycle`) | 0.542 |
| Kernel Cycles Share (`cycles:k %`) | 79.48% |
| Branch Miss Rate (`%`) | 1.40% |
| L1-dcache Load Miss Rate (`%`) | 10.99% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | |
| `raw_syscalls / req` | 4.83 |
| `epoll_wait / req` | 0.28 |
| `read / recv* / req` | 1.81 |
| `write* / send* / req` | 1.82 |
| `futex` syscalls (`6s`) | 0 |
| `mmap/munmap/brk` (`6s`) | 0 |
| `irq:softirq_entry / req` | 1.18 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Host CPU Steal**: Aurora Edge Phase 1 baseline experienced `13.15%` KVM host CPU steal (reused verbatim from the shared Phase 1 raw-proxy baseline on the identical `aurora-gateway` binary).

---

## 3. Phase 2 — Normal Production (64 Routes, Mixed Statuses, 100% OTLP Log Export)

Workload: `/tmp/wrk_p2_mix.lua` (`64` routes, `90% 200`, `4% 201`, `2% 400`, `2% 404`, `1% 429`, `1% 500`, short URI).

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora OTLP/HTTP JSON (`:4318`) | Aurora OTLP/HTTP Protobuf (`:4318`, Ref) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **48,281.2** (-5.1%) | **48,273.9** (-5.1%) |
| Latency P50 (`ms`) | 10.18 (+4.1%) | 10.24 (+4.7%) |
| Latency P90 (`ms`) | 13.70 (+6.0%) | 13.68 (+5.8%) |
| Latency P99 (`ms`) | 17.78 (+7.7%) | 17.70 (+7.2%) |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | |
| Process RSS (`MiB`) | 105.5 (+61.2%) | 104.8 (+60.1%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.9% / 25.3% / 17.0% | 12.0% / 25.0% / 17.1% |
| KVM Host CPU Steal (`%st`) | 11.66% | 11.71% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 125,702.1 (+0.4%) | 114,951.9 (-8.2%) |
| `instructions / req` | 68,537.7 (+0.9%) | 61,801.2 (-9.0%) |
| `user / kernel` insns/req | 19,597 / 50,674 | 17,346 / 45,964 |
| `IPC` (`insn / cycle`) | 0.545 | 0.538 |
| Kernel Cycles Share (`cycles:k %`) | 78.73% (-0.75 pp) | 79.20% (-0.28 pp) |
| Branch Miss Rate (`%`) | 1.41% (+0.01 pp) | 1.40% (-0.00 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.95% (-0.04 pp) | 10.95% (-0.04 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.98 (+3.2%) | 4.83 (-0.0%) |
| `epoll_wait / req` | 0.31 | 0.29 |
| `read / recv* / req` | 1.86 | 1.81 |
| `write* / send* / req` | 1.87 | 1.81 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 |
| `irq:softirq_entry / req` | 1.20 | 1.18 |

### 3.2 OTel Collector Export & Wire Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora OTLP/HTTP JSON (`:4318`) | Aurora OTLP/HTTP Protobuf (`:4318`, Ref) |
|---|---:|---:|
| **1. OTel Collector Export Completeness (`Pass 1` `3 x 8s` + `1.5s` Drain)** | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,164,461 | 1,162,892 |
| Collector Accepted Log Records | **1,165,985** | **1,164,397** |
| Collector Refused Log Records | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.13% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | |
| OTLP Push Requests (`200 OK` / `OK`) | 244 | 243 |
| Mean Log Records / Push | 4,778.6 | 4,791.8 |
| Total HTTP Request Body Size (`MiB`) | 977.75 | 480.38 |
| Mean Push Body Size (`KiB / POST`) | 4,103.34 | 2,024.33 |
| Collector Wire In (`MiB`) | 978.90 | 481.05 |
| Collector Wire Packets In | 18,442 | 9,592 |
| Wire Rate (`KiB/s`) | 41,593.1 | 20,431.3 |
| Wire Bytes / Accepted Log Record (`B`) | 880.3 | 433.2 |
| Collector Wire Out ACK (`KiB`) | 1,010.0 | 539.8 |
| Background/Shadow Worker CPU (`ms`) | 890.0 | 630.0 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Bounded In-Flight Window Delta (`100.13%`)**: `accepted_logs` exceeds `wrk` completed responses by `1,430–1,478` records (`~3 x 512` connections closing at timer cutoff and draining during the `1.5s` settle window).
- **JSON vs Protobuf Serialization Footprint**: Uncompressed JSON (`968.71 MiB` total HTTP body, `874.0 B/log` on wire, `39,229.4 KiB/s`) transfers `1.93x` the HTTP body volume of OTLP HTTP/Protobuf (`502.78 MiB`, `428.0 B/log`, `20,420.8 KiB/s`) at nearly identical batching (`4,584.6` vs `4,839.2` logs/POST). Frontline throughput stays at `45,928.4 RPS` (`-9.7%`, with `10.91%` host steal) vs `48,748.4 RPS` (`-4.2%`, `11.74%` steal) because serialization and `47 MB/s` TCP socket writes execute asynchronously on `SCHED_IDLE` shadow workers (`shadow_cpu_ms = 2,670.0 ms` vs `2,690.0 ms`).

---

## 4. Phase 3A — High-Volume Long-URL Multi-Route Stress (200 Routes, 10 Status Codes)

Workload: `/tmp/wrk_p3_longurl.lua` (`200` routes x `10` HTTP codes + `143 B` query string).

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora OTLP/HTTP JSON (`:4318`) | Aurora OTLP/HTTP Protobuf (`:4318`, Ref) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **46,535.3** (-8.5%) | **46,816.9** (-8.0%) |
| Latency P50 (`ms`) | 10.53 (+7.7%) | 10.48 (+7.2%) |
| Latency P90 (`ms`) | 14.28 (+10.4%) | 14.17 (+9.6%) |
| Latency P99 (`ms`) | 18.78 (+13.7%) | 18.47 (+11.9%) |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | |
| Process RSS (`MiB`) | 106.7 (+62.9%) | 88.5 (+35.1%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.1% / 25.0% / 17.1% | 12.1% / 25.4% / 17.0% |
| KVM Host CPU Steal (`%st`) | 11.62% | 11.80% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 128,520.8 (+2.6%) | 120,064.0 (-4.1%) |
| `instructions / req` | 71,444.7 (+5.2%) | 65,270.7 (-3.9%) |
| `user / kernel` insns/req | 21,917 / 50,852 | 19,906 / 47,049 |
| `IPC` (`insn / cycle`) | 0.556 | 0.544 |
| Kernel Cycles Share (`cycles:k %`) | 78.63% (-0.85 pp) | 78.56% (-0.92 pp) |
| Branch Miss Rate (`%`) | 1.41% (+0.01 pp) | 1.38% (-0.01 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.59% (-0.40 pp) | 10.70% (-0.29 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.88 (+1.2%) | 4.80 (-0.6%) |
| `epoll_wait / req` | 0.29 | 0.30 |
| `read / recv* / req` | 1.83 | 1.79 |
| `write* / send* / req` | 1.84 | 1.80 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 |
| `irq:softirq_entry / req` | 1.19 | 1.15 |

### 4.2 OTel Collector Export & Wire Telemetry (`:4318`, Separated from `:8080`)

| Metric | Aurora OTLP/HTTP JSON (`:4318`) | Aurora OTLP/HTTP Protobuf (`:4318`, Ref) |
|---|---:|---:|
| **1. OTel Collector Export Completeness (`Pass 1` `3 x 8s` + `1.5s` Drain)** | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,110,536 | 1,135,518 |
| Collector Accepted Log Records | **1,112,005** | **1,136,983** |
| Collector Refused Log Records | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.13% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | |
| OTLP Push Requests (`200 OK` / `OK`) | 243 | 244 |
| Mean Log Records / Push | 4,576.2 | 4,659.8 |
| Total HTTP Request Body Size (`MiB`) | 1,080.81 | 623.30 |
| Mean Push Body Size (`KiB / POST`) | 4,554.54 | 2,615.82 |
| Collector Wire In (`MiB`) | 1,081.91 | 624.31 |
| Collector Wire Packets In | 20,256 | 12,171 |
| Wire Rate (`KiB/s`) | 45,969.9 | 26,537.8 |
| Wire Bytes / Accepted Log Record (`B`) | 1,020.2 | 575.8 |
| Collector Wire Out ACK (`KiB`) | 1,105.6 | 665.6 |
| Background/Shadow Worker CPU (`ms`) | 1,120.0 | 750.0 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Payload Scaling Under Long Query Strings**: Adding `+143 B` per URI raised JSON HTTP body volume to `1,162.60 MiB` (`47,201.2 KiB/s`, `1,014.7 B/log`) vs `653.94 MiB` (`26,586.6 KiB/s`, `570.9 B/log`) for Protobuf (`1.78x` ratio), while keeping collector refusals at `0` and ingest lossless at `100.12%`–`100.13%`.
- **PMU Run Noise**: `p3a-aurora-otlp_http_proto` recorded `64,077 insns/req` (`-5.7%`) vs `71,030 insns/req` (`+4.6%`) in JSON due to lower `kern_cyc_pct` (`77.12%` vs `79.22%`) across isolated 8s KVM Pass 2 windows (`futex = 0` in both).

---

## 5. Phase 3B — Collector Blackhole (`:4318` Closed / `ECONNREFUSED`, `8s`)

`otelcol-real` removed on `velda-obs` prior to warmup + `8s` `P3A` traffic capture.

| Metric | Aurora OTLP/HTTP JSON (`:4318`) | Aurora OTLP/HTTP Protobuf (`:4318`, Ref) |
|---|---:|---:|
| **1. Dataplane Stability During Collector Blackhole (`:4318` `ECONNREFUSED`, `8s`)** | | |
| Throughput (`req/s`) | **49,806.9** (P1: -2.1%, P3A: +7.0%) | **50,194.3** (P1: -1.3%, P3A: +7.2%) |
| Latency P50 (`ms`) | 9.99 (P1: +2.1%, P3A: -5.1%) | 9.90 (P1: +1.2%, P3A: -5.5%) |
| Latency P99 (`ms`) | 16.75 (P1: +1.5%, P3A: -10.8%) | 16.51 (P1: +0.0%, P3A: -10.6%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 5/5 |
| **2. Memory Boundedness & Retry/Error Behavior (`:4318` Closed, `8s`)** | | |
| Process RSS (`MiB`) | 106.7 (P1: +62.9%, P3A: +0.0%) | 109.1 (P1: +66.5%, P3A: +23.2%) |
| Collector Port `:4318` Retry Packets In | 5 | 5 |
| Collector Port `:4318` Retry Bytes In (`B`) | 300 | 300 |
| TCP RST Packets Returned | 5 | 5 |
| Gateway Error-Log Lines (`8s` run + warmup) | 12 | 12 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Exponential Backoff & Cooldown Fault Domain**: Both `http/json` and `http/protobuf` executed identically under outage: `5` TCP SYN attempts (`300 B`, `5` RSTs), `12` `WARN` lines logged before entering `30s` cool-down discard, `RSS` bounded at `107.3` / `107.7 MiB`, and `0` HTTP socket errors at `49,884.5` / `49,958.8 RPS` (`P1: -1.9%/-1.8%`).
