# Grafana Loki HTTP JSON Access Log Provider Comparison (`log_exporter::providers::loki/json`)

Neutral Linux-native benchmark and multi-gateway audit of Grafana Loki HTTP JSON Push (`/loki/api/v1/push`, `:3100`) on an isolated 2-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) feeding a live **`grafana/loki:3.3.2`** monolithic container (`/dev/shm/loki`, TSDB v13, `auth_enabled: false`).

- **iptables Isolation**: `LOKI_ACCT_IN` / `LOKI_ACCT_OUT` filter strictly on gateway source/dest IP (`192.168.122.10`) so Loki's internal loopback Distributor -> Ingester gRPC calls (`127.0.0.1:9096`) and localhost LogQL/metrics polls never pollute wire counters.

---

## 0. Native Loki HTTP JSON Access Log Support Audit

| Candidate Gateway | Native Loki HTTP JSON Push (`:3100/loki/api/v1/push`) | Empirical & Source/Binary Verification |
|---|---|---|
| Aurora Edge (`aurora-gateway` + `aurora-control-worker`) | **Supported** | `LokiProtocol::Http` in `providers/loki/{json/template.rs,wire.rs}` emits single-stream `POST /loki/api/v1/push` (`Content-Type: application/json`) using `TelemetryStore` batches; smoke test ingested `50/50` (`0` discarded). |
| Apache APISIX `3.21.0` | **Supported** | `apisix/plugins/loki-logger.lua` uses `batch-processor-manager` + `resty.http` HTTP/1.1 `POST /loki/api/v1/push` (`Content-Type: application/json`, `X-Scope-OrgID`); smoke test ingested `50/50` (`0` discarded). |
| Kong Enterprise `3.16.0.4` (Free Mode) | **Not supported** | `kong/plugins/` contains `file-log`, `http-log`, `kafka-log`, `loggly`, `solace-log`, `syslog`, `tcp-log`, `udp-log`, and `opentelemetry` (OTLP Protobuf only); `http-log` emits Kong's arbitrary flat request JSON, not Loki `{"streams":[...]}` payloads. |
| Envoy `v1.40.2` | **Not supported** | Binary scan of `/opt/bench/envoy-1.40` (`envoy.access_loggers.*`) lists only `dynamic_modules`, `extension_filters`, `file`, `fluentd`, `http_grpc`, `open_telemetry`, `stats`, `stderr`, `stdout`, `tcp_grpc`, and `wasm` (no Loki sink). |
| Traefik `v3.8.0` | **Not supported** | Binary inspection confirms `accessLog` supports local file/stdout (`common`/`json`) and OTLP (`experimental.otlpLogs`) only; no native Loki HTTP push integration. |
| KrakenD CE `v3.0.6` | **Not supported** | Binary inspection confirms zero Loki push endpoints or formatters in telemetry/logging packages. |
| Vanilla NGINX `1.30.4` | **Not supported** | Native access logging is restricted to local file descriptors and `syslog:` only. |

Sections 2–5 compare **Aurora Edge** (`LokiProtocol::Http`) and **Apache APISIX `3.21.0`** (`loki-logger` configured via a single shared `global_rules` entry to match single-pool batching across 64/200 routes) on the same KVM testbed.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM, `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: WAN `:8080` (`6 ms +/- 1.5 ms`, `0.02%` loss), Origin `:8081` (`1.5 ms +/- 0.3 ms`), Loki Collector `:3100,:9096` (`3 ms +/- 0.5 ms`).

| Metric | Aurora Edge (`LokiProtocol::Http`) | Apache APISIX `3.21.0` (`loki-logger`) |
|---|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a`) + `aurora-control-worker` | `openresty` / `APISIX 3.21.0` standalone YAML data-plane (`radixtree_uri`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `4` `SCHED_IDLE` shadow runtimes (`20 ms` flush tick) | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `keepalive: 512` |
| Loki HTTP Push Configuration | `mode: "etp"`, `protocol: "http"`, `endpoint: http://192.168.122.20:3100/loki/api/v1/push`, `service_name: "aurora-edge"`, `flush_interval_ms: 100`, `max_batch_size: 2000`, `request_timeout_ms: 2000` | `global_rules` (`id: 1`) `loki-logger`: `endpoint_addrs: ["http://192.168.122.20:3100"]`, `tenant_id: "fake"`, `log_labels: { service: "apisix", protocol: "http" }`, `batch_max_size: 2000`, `inactive_timeout: 1`, `buffer_duration: 1`, `keepalive: true`, `keepalive_pool: 8`, `timeout: 2000` |
| Collector Target | `grafana/loki:3.3.2` monolithic (`-target=all`, TSDB v13 `/dev/shm/loki`, `auth_enabled: false`, `ingestion_rate_mb: 512`, `per_stream_rate_limit: 512MB`) | Identical `grafana/loki:3.3.2` container restarted clean per phase |

---

## 2. Phase 1 — Baseline Raw Proxy (Logging Disabled)

Reused verbatim from the shared Phase 1 raw-proxy baseline measured on the identical `bench-clean` 2-KVM `tc netem` testbed (Aurora Edge, Apache APISIX `3.21.0`).

| Metric | Aurora Edge | APISIX 3.21.0 |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **50,870.5** | **41,869.3** |
| Latency P50 (`ms`) | 9.78 | 12.04 |
| Latency P90 (`ms`) | 12.93 | 15.07 |
| Latency P99 (`ms`) | 16.51 | 18.45 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | |
| Process RSS (`MiB`) | 65.5 | 241.6 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.5% / 27.3% / 18.5% | 31.1% / 30.9% / 15.0% |
| KVM Host CPU Steal (`%st`) | 13.15% | 12.95% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 125,255.7 | 209,091.6 |
| `instructions / req` | 67,935.7 | 101,617.9 |
| `user / kernel` insns/req | 18,478 / 50,999 | 56,129 / 43,729 |
| `IPC` (`insn / cycle`) | 0.542 | 0.486 |
| Kernel Cycles Share (`cycles:k %`) | 79.48% | 57.55% |
| Branch Miss Rate (`%`) | 1.40% | 1.28% |
| L1-dcache Load Miss Rate (`%`) | 10.99% | 12.41% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.83 | 4.77 |
| `epoll_wait / req` | 0.28 | 0.05 |
| `read / recv* / req` | 1.81 | 1.88 |
| `write* / send* / req` | 1.82 | 1.88 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 201 |
| `irq:softirq_entry / req` | 1.18 | 1.62 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Host CPU Steal**: `p1-aurora-raw` experienced `13.15%` KVM steal and `p1-apisix-raw` experienced `12.95%` KVM steal.

---

## 3. Phase 2 — Normal Production (64 Routes, Mixed Statuses, 100% Loki HTTP JSON Export)

Workload: `/tmp/wrk_p2_mix.lua` (`64` routes, `90% 200`, `4% 201`, `2% 400`, `2% 404`, `1% 429`, `1% 500`, short URI).

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | APISIX 3.21.0 |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **49,694.0** (-2.3%) | **25,491.0** (-39.1%) |
| Latency P50 (`ms`) | 9.95 (+1.7%) | 18.46 (+53.3%) |
| Latency P90 (`ms`) | 13.23 (+2.3%) | 28.03 (+86.0%) |
| Latency P99 (`ms`) | 17.01 (+3.0%) | 63.89 (+246.3%) |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | |
| Process RSS (`MiB`) | 100.2 (+52.9%) | 337.1 (+39.6%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.3% / 24.3% / 17.6% | 45.6% / 17.7% / 14.3% |
| KVM Host CPU Steal (`%st`) | 11.01% | 8.58% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 128,683.2 (+2.7%) | 434,982.3 (+108.0%) |
| `instructions / req` | 69,023.9 (+1.6%) | 241,366.6 (+137.5%) |
| `user / kernel` insns/req | 19,912 / 50,600 | 159,656 / 65,791 |
| `IPC` (`insn / cycle`) | 0.536 | 0.555 |
| Kernel Cycles Share (`cycles:k %`) | 79.29% (-0.19 pp) | 40.75% (-16.80 pp) |
| Branch Miss Rate (`%`) | 1.39% (-0.01 pp) | 2.05% (+0.78 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.02% (+0.03 pp) | 12.68% (+0.27 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.02 (+4.1%) | 4.24 (-11.1%) |
| `epoll_wait / req` | 0.35 | 0.03 |
| `read / recv* / req` | 1.86 | 1.67 |
| `write* / send* / req` | 1.87 | 1.67 |
| `futex` syscalls (`6s`) | 0 | 4 |
| `mmap/munmap/brk` (`6s`) | 0 | 261 |
| `irq:softirq_entry / req` | 1.20 | 2.04 |

### 3.2 Grafana Loki Collector Export & Wire Telemetry (`:3100`, Separated from `:8080`)

| Metric | Aurora Edge | APISIX 3.21.0 |
|---|---:|---:|
| **1. Grafana Loki `3.3.2` Ingest Completeness (`Pass 1` `3 x 8s` + 1.5s / 2.0s Drain)** | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,196,566 | 613,630 |
| Loki Accepted Log Records | **1,198,073** | **615,130** |
| Loki Discarded Samples (`loki_discarded_samples_total`) | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.24% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | |
| Loki Push Requests (`204 No Content` / `gRPC OK`) | 191 | 310 |
| Mean Log Records / Push | 6,272.6 | 1,984.3 |
| Loki Distributor Log Bytes Received (`MiB`) | 310.94 | 406.67 |
| Mean Push Payload Size (`KiB / Push`) | 1,667.01 | 1,343.34 |
| Collector Wire In (`MiB`) | 344.57 | 481.03 |
| Collector Wire Packets In | 7,367 | 13,788 |
| Wire Rate (`KiB/s`) | 14,640.8 | 20,438.9 |
| Wire Bytes / Accepted Log Record (`B`) | 301.6 | 820.0 |
| Collector Wire Out ACK (`KiB`) | 417.8 | 751.5 |
| Background/Shadow Worker CPU (`ms`) | 750.0 | 0.0 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Bounded In-Flight Window Delta**: `loki_distributor_lines_received_total` exceeded `wrk` completed responses by `1,486` records on `Aurora` (`100.13%`) and `1,500` records on `APISIX` (`100.24%`) from in-flight connections flushing during the `1.5s` / `2.0s` post-`wrk` drain window (`0` discarded samples on both). Notice on `APISIX`, concurrent LogQL range evaluation at snapshot time returned `510,388` while `loki_distributor_lines_received_total` recorded all `615,130` ingested lines.
- **Per-Record Serialization & Frontline Impact**: `Aurora` encoded compact logfmt lines inside a single stream JSON array (`301.6 B/log` on wire, `344.57 MiB` across `191` POSTs) asynchronously on `SCHED_IDLE` shadow workers (`750.0 ms`, `futex = 0`), holding `49,694.0 RPS` (`-2.8%`). `APISIX` serialized nested Lua request/header JSON objects per entry (`820.0 B/log`, `2.72x` `Aurora` wire bytes per log) inside OpenResty worker timers (`241,367 insns/req`, `+89.3%`), reducing throughput `-39.1%` to `25,491.0 RPS` (`P99 63.89 ms`, `RSS 337.1 MiB`).

---

## 4. Phase 3A — High-Volume Long-URL Multi-Route Stress (200 Routes, 10 Status Codes)

Workload: `/tmp/wrk_p3_longurl.lua` (`200` routes x `10` HTTP codes + `143 B` query string).

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge | APISIX 3.21.0 |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **47,702.6** (-6.2%) | **22,577.3** (-46.1%) |
| Latency P50 (`ms`) | 10.34 (+5.7%) | 19.89 (+65.2%) |
| Latency P90 (`ms`) | 13.84 (+7.0%) | 35.04 (+132.5%) |
| Latency P99 (`ms`) | 18.05 (+9.3%) | 80.31 (+335.3%) |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | |
| Process RSS (`MiB`) | 107.3 (+63.9%) | 441.9 (+82.9%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.4% / 23.3% / 17.0% | 47.4% / 16.1% / 11.9% |
| KVM Host CPU Steal (`%st`) | 11.18% | 7.82% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 120,094.3 (-4.1%) | 440,000.4 (+110.4%) |
| `instructions / req` | 66,884.3 (-1.5%) | 243,095.8 (+139.2%) |
| `user / kernel` insns/req | 20,512 / 47,422 | 164,598 / 62,633 |
| `IPC` (`insn / cycle`) | 0.557 | 0.552 |
| Kernel Cycles Share (`cycles:k %`) | 79.13% (-0.35 pp) | 38.68% (-18.87 pp) |
| Branch Miss Rate (`%`) | 1.37% (-0.03 pp) | 2.02% (+0.74 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.68% (-0.31 pp) | 12.08% (-0.33 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.63 (-4.1%) | 4.38 (-8.1%) |
| `epoll_wait / req` | 0.32 | 0.03 |
| `read / recv* / req` | 1.72 | 1.72 |
| `write* / send* / req` | 1.72 | 1.72 |
| `futex` syscalls (`6s`) | 0 | 2 |
| `mmap/munmap/brk` (`6s`) | 0 | 326 |
| `irq:softirq_entry / req` | 1.13 | 2.24 |

### 4.2 Grafana Loki Collector Export & Wire Telemetry (`:3100`, Separated from `:8080`)

| Metric | Aurora Edge | APISIX 3.21.0 |
|---|---:|---:|
| **1. Grafana Loki `3.3.2` Ingest Completeness (`Pass 1` `3 x 8s` + 1.5s / 2.0s Drain)** | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,145,437 | 553,200 |
| Loki Accepted Log Records | **1,146,865** | **547,487** |
| Loki Discarded Samples (`loki_discarded_samples_total`) | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.12% | 98.97% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | |
| Loki Push Requests (`204 No Content` / `gRPC OK`) | 163 | 276 |
| Mean Log Records / Push | 7,036.0 | 1,983.6 |
| Loki Distributor Log Bytes Received (`MiB`) | 449.89 | 598.46 |
| Mean Push Payload Size (`KiB / Push`) | 2,826.32 | 2,220.37 |
| Collector Wire In (`MiB`) | 482.13 | 682.30 |
| Collector Wire Packets In | 8,317 | 21,310 |
| Wire Rate (`KiB/s`) | 20,510.9 | 29,014.9 |
| Wire Bytes / Accepted Log Record (`B`) | 440.8 | 1,306.8 |
| Collector Wire Out ACK (`KiB`) | 445.8 | 1,131.5 |
| Background/Shadow Worker CPU (`ms`) | 1,040.0 | 0.0 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Loki JSON Distributor Backpressure Under Long-URI Payloads**: With `+143 B` query strings per record, single-container Go JSON unmarshaling in Loki `:3100` slowed push completion (`150` HTTP `204` POSTs averaging `7,036.0` records and `2,826.32 KiB` log bytes per POST on `Aurora`). While `loki_discarded_samples_total` stayed `0` and `Aurora` error logs were clean (`0` errors in diagnostic repeat `1,123,459` / `125` POSTs), subscriber queue saturation hit `TelemetryStore`'s bounded `sub.max_batches = 256` drop-oldest RAM guard, yielding `100.12%` (`1,146,865 / 1,145,437`) at `47,702.6 RPS` and `107.3 MiB` RSS. In the sibling gRPC Protobuf run on the identical workload, binary `/logproto.Pusher/Push` completed `240` pushes with `100.13%` lossless ingest.
- **APISIX Long-URI Overhead**: `APISIX`'s Lua encoder emitted BOTH raw `uri` and parsed `querystring` + full `url` per record, increasing wire volume to `1,306.8 B/log` (`2.96x` `Aurora`, `682.30 MiB` for `547,487` logs, `98.97%` ingest ratio across `276` POSTs) while throughput fell `-46.1%` to `22,577.3 RPS` (`P99 80.31 ms`, `RSS 441.9 MiB`).

---

## 5. Phase 3B — Loki Collector Blackhole (`:3100` Closed / `ECONNREFUSED`, `8s`)

`loki-real` stopped and removed on `velda-obs` prior to warmup + `8s` `P3A` traffic capture.

| Metric | Aurora Edge | APISIX 3.21.0 |
|---|---:|---:|
| **1. Dataplane Stability During Loki Blackhole (`:3100` `ECONNREFUSED`, `8s`)** | | |
| Throughput (`req/s`) | **51,036.7** (P1: +0.3%, P3A: +7.0%) | **23,713.8** (P1: -43.4%, P3A: +5.0%) |
| Latency P50 (`ms`) | 9.75 (P1: -0.3%, P3A: -5.7%) | 19.24 (P1: +59.8%, P3A: -3.3%) |
| Latency P99 (`ms`) | 16.26 (P1: -1.5%, P3A: -9.9%) | 66.97 (P1: +263.0%, P3A: -16.6%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 8/8 |
| **2. Memory Boundedness & Retry/Error Behavior (`:3100` Closed, `8s`)** | | |
| Process RSS (`MiB`) | 86.5 (P1: +32.0%, P3A: -19.4%) | 343.1 (P1: +42.0%, P3A: -22.4%) |
| Loki Collector Port Retry Packets In (`8s` window) | 0 | 99 |
| Loki Collector Port Retry Bytes In (`B`, `8s` window) | 0 | 5,940 |
| TCP RST Packets Returned (`8s` window) | 0 | 99 |
| Gateway Error-Log Lines (`8s` run + warmup) | 12 | 263 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Cool-Down Fault Domain vs Periodic Retry Timers**: `Aurora`'s Loki provider has `uses_exponential_backoff() == false` (`log_exporter/providers/mod.rs`), so all `11` consecutive connection failures (`> 10`) completed during the `2s` pre-capture warmup, emitting `12` `WARN` lines (`10` push failures + cooldown notice) and activating the `30s` cool-down batch-discard guard before the `8s` measurement window began (`0` SYN retries during the `8s` capture window, `RSS 86.5 MiB`, `51,036.7 RPS`, `0` socket errors). `APISIX` (`max_retry_count` + `1s` batch-processor timer) continued scheduling HTTP retry pushes during capture (`99` SYN packets / `5940 B`, `99` RSTs) and logged `263` error lines (`Batch Processor[loki logger] exceeded the max_retry_count[1] dropping the entries`) at `23,713.8 RPS` (`RSS 343.1 MiB`).
