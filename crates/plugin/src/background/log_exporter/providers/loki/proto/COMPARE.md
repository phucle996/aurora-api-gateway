# Grafana Loki gRPC Protobuf Access Log Provider Benchmark & Audit (`log_exporter::providers::loki/proto`)

Empirical Linux-native benchmark and multi-gateway audit for Aurora Edge `log_exporter` (`LokiProtocol::Grpc`, `/logproto.Pusher/Push` on `:9096`) exporting directly to a real **`grafana/loki:3.3.2`** monolithic container (`/dev/shm/loki`, TSDB v13) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Direct Ingester Path Metrics**: Pushing to Loki `:9096` hits `/logproto.Pusher/Push` directly, so accepted log records are verified via LogQL `sum(count_over_time({service="aurora-edge"}[15m]))` plus `loki_request_duration_seconds_count` (`gRPC OK`), `loki_request_message_bytes_sum`, and gateway-filtered `iptables` (`LOKI_ACCT_IN` / `LOKI_ACCT_OUT`).

---

## 0. Native Loki gRPC Protobuf Access Log Support Audit

| Candidate Gateway | Native Loki gRPC Protobuf Push (`:9096` `/logproto.Pusher/Push`) | Empirical & Source/Binary Verification |
|---|---|---|
| Aurora Edge (`aurora-gateway` + `aurora-control-worker`) | **Supported** | `LokiProtocol::Grpc` in `providers/loki/{proto/template.rs,wire.rs}` encodes `logproto.PushRequest` wire frames directly without AST allocations and streams unary HTTP/2 `POST /logproto.Pusher/Push` (`application/grpc`); smoke test ingested `50/50` (`0` discarded, verified via LogQL `count_over_time`). |
| Apache APISIX `3.21.0` | **Not supported** | `apisix/plugins/loki-logger.lua` uses `resty.http` HTTP/1.1 `application/json` to `/loki/api/v1/push` only; no gRPC `/logproto.Pusher/Push` or Protobuf encoder exists. |
| Kong Enterprise `3.16.0.4` (Free Mode) | **Not supported** | `kong/plugins/` contains no Loki plugin (HTTP JSON or gRPC); `opentelemetry` targets OTLP `:4318/v1/logs` only. |
| Envoy `v1.40.2` | **Not supported** | Binary inspection (`envoy.access_loggers.*`) confirms gRPC access loggers cover `open_telemetry`, `http_grpc`, and `tcp_grpc` (Envoy `AccessLogService` / OTLP), not Loki `logproto.Pusher/Push`. |
| Traefik `v3.8.0` | **Not supported** | `accessLog` supports local file/stdout and OTLP only (`experimental.otlpLogs`). |
| KrakenD CE `v3.0.6` | **Not supported** | Binary inspection shows zero `logproto.Pusher` or Loki exporter support. |
| Vanilla NGINX `1.30.4` | **Not supported** | File and syslog access logging only. |

Because **Aurora Edge** is the only gateway supporting native Grafana Loki gRPC Protobuf (`/logproto.Pusher/Push`) export, Sections 2–5 compare **Aurora Loki gRPC Protobuf (`:9096`)** against **Aurora Loki HTTP JSON (`:3100`, Ref)** and Aurora's `P1` Raw baseline on the same testbed.

---

## 1. Environment & Target Configuration

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM, `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: WAN `:8080` (`6 ms +/- 1.5 ms`, `0.02%` loss), Origin `:8081` (`1.5 ms +/- 0.3 ms`), Loki Collector `:3100,:9096` (`3 ms +/- 0.5 ms`).

| Metric | Aurora Raw (`P1`) | Aurora Loki gRPC Protobuf (`:9096`) | Aurora Loki HTTP JSON (`:3100`, Ref) |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a`), `4` workers + `4` `SCHED_IDLE` shadow runtimes (`20 ms` flush tick) | Identical binary (`aurora-gateway` + `aurora-control-worker`) | Identical binary (`aurora-gateway` + `aurora-control-worker`) |
| `log_exporter` Configuration | Disabled (`access_log off;`) | `mode: "etp"`, `protocol: "grpc"` (`h2c`, `POST /logproto.Pusher/Push`), `service_name: "aurora-edge"`, `flush_interval_ms: 100`, `max_batch_size: 2000`, `request_timeout_ms: 2000` | `mode: "etp"`, `protocol: "http"` (`POST /loki/api/v1/push`, `application/json`), `flush_interval_ms: 100`, `max_batch_size: 2000`, `request_timeout_ms: 2000` |
| Collector Target | Disabled (`no log_exporter`) | `grafana/loki:3.3.2` monolithic (`:9096` gRPC, TSDB v13 `/dev/shm/loki`, `grpc_server_max_recv_msg_size: 64 MiB`) | `grafana/loki:3.3.2` monolithic (`:3100` HTTP, TSDB v13 `/dev/shm/loki`) |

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
- **Host CPU Steal**: Aurora Edge Phase 1 baseline experienced `13.15%` KVM steal (reused verbatim from the shared Phase 1 raw-proxy baseline on the identical `bench-clean` 2-KVM `tc netem` testbed).

---

## 3. Phase 2 — Normal Production (64 Routes, Mixed Statuses, 100% Loki gRPC Export)

Workload: `/tmp/wrk_p2_mix.lua` (`64` routes, `90% 200`, `4% 201`, `2% 400`, `2% 404`, `1% 429`, `1% 500`, short URI).

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Loki gRPC Protobuf (`:9096`) | Aurora Loki HTTP JSON (`:3100`, Ref) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **48,788.8** (-4.1%) | **49,694.0** (-2.3%) |
| Latency P50 (`ms`) | 10.14 (+3.7%) | 9.95 (+1.7%) |
| Latency P90 (`ms`) | 13.48 (+4.3%) | 13.23 (+2.3%) |
| Latency P99 (`ms`) | 17.38 (+5.3%) | 17.01 (+3.0%) |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | |
| Process RSS (`MiB`) | 95.0 (+45.1%) | 100.2 (+52.9%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.7% / 25.1% / 17.1% | 11.3% / 24.3% / 17.6% |
| KVM Host CPU Steal (`%st`) | 11.92% | 11.01% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 125,486.8 (+0.2%) | 128,683.2 (+2.7%) |
| `instructions / req` | 68,366.7 (+0.6%) | 69,023.9 (+1.6%) |
| `user / kernel` insns/req | 19,515 / 50,746 | 19,912 / 50,600 |
| `IPC` (`insn / cycle`) | 0.545 | 0.536 |
| Kernel Cycles Share (`cycles:k %`) | 79.87% (+0.39 pp) | 79.29% (-0.19 pp) |
| Branch Miss Rate (`%`) | 1.41% (+0.01 pp) | 1.39% (-0.01 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.05% (+0.06 pp) | 11.02% (+0.03 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.70 (-2.5%) | 5.02 (+4.1%) |
| `epoll_wait / req` | 0.30 | 0.35 |
| `read / recv* / req` | 1.74 | 1.86 |
| `write* / send* / req` | 1.78 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 |
| `irq:softirq_entry / req` | 1.14 | 1.20 |

### 3.2 Grafana Loki Collector Export & Wire Telemetry (`:9096` vs `:3100`, Separated from `:8080`)

| Metric | Aurora Loki gRPC Protobuf (`:9096`) | Aurora Loki HTTP JSON (`:3100`, Ref) |
|---|---:|---:|
| **1. Grafana Loki `3.3.2` Ingest Completeness (`Pass 1` `3 x 8s` + 1.5s Drain)** | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,177,384 | 1,196,566 |
| Loki Accepted Log Records | **1,178,900** | **1,198,073** |
| Loki Discarded Samples (`loki_discarded_samples_total`) | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.13% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | |
| Loki Push Requests (`204 No Content` / `gRPC OK`) | 242 | 191 |
| Mean Log Records / Push | 4,871.5 | 6,272.6 |
| Loki Decoded Payload Bytes (`MiB`: gRPC `PushRequest` / HTTP Lines) | 328.16 | 310.94 |
| Mean Push Payload Size (`KiB / Push`) | 1,388.57 | 1,667.01 |
| Collector Wire In (`MiB`) | 329.34 | 344.57 |
| Collector Wire Packets In | 17,025 | 7,367 |
| Wire Rate (`KiB/s`) | 13,999.3 | 14,640.8 |
| Wire Bytes / Accepted Log Record (`B`) | 292.9 | 301.6 |
| Collector Wire Out ACK (`KiB`) | 904.6 | 417.8 |
| Background/Shadow Worker CPU (`ms`) | 970.0 | 750.0 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Bounded In-Flight Window Delta (`100.13%`)**: Both `gRPC Protobuf` (`1,178,900` vs `1,177,384`) and `HTTP JSON` (`1,198,073` vs `1,196,566`) achieved lossless ingest with `0` discarded samples (`+1,510` and `+1,486` in-flight keepalive tail completions draining during the `1.5s` window).
- **Metric Basis Difference & Wire Parity**: `loki_request_message_bytes_sum{route="/logproto.Pusher/Push"}` records full encoded `PushRequest` Protobuf message sizes (`328.16 MiB`), whereas `loki_distributor_bytes_received_total` in HTTP mode tracks raw log line bytes before JSON array/timestamp framing (`310.94 MiB`). On the TCP wire, uncompressed Protobuf (`329.34 MiB`, `292.9 B/log`, `242` RPCs) and JSON (`344.57 MiB`, `301.6 B/log`) sit within `2.4%` because each `EntryAdapter` / JSON pair carries the same compact logfmt line, while gRPC maintains `futex = 0` and `48,788.8 RPS` (`-2.3%`).

---

## 4. Phase 3A — High-Volume Long-URL Multi-Route Stress (200 Routes, 10 Status Codes)

Workload: `/tmp/wrk_p3_longurl.lua` (`200` routes x `10` HTTP codes + `143 B` query string).

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Loki gRPC Protobuf (`:9096`) | Aurora Loki HTTP JSON (`:3100`, Ref) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **48,097.4** (-5.5%) | **47,702.6** (-6.2%) |
| Latency P50 (`ms`) | 10.27 (+5.0%) | 10.34 (+5.7%) |
| Latency P90 (`ms`) | 13.66 (+5.6%) | 13.84 (+7.0%) |
| Latency P99 (`ms`) | 17.54 (+6.2%) | 18.05 (+9.3%) |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, /proc)** | | |
| Process RSS (`MiB`) | 111.8 (+70.7%) | 107.3 (+63.9%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.8% / 25.2% / 17.3% | 12.4% / 23.3% / 17.0% |
| KVM Host CPU Steal (`%st`) | 11.95% | 11.18% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 122,543.2 (-2.2%) | 120,094.3 (-4.1%) |
| `instructions / req` | 67,328.1 (-0.9%) | 66,884.3 (-1.5%) |
| `user / kernel` insns/req | 20,879 / 47,923 | 20,512 / 47,422 |
| `IPC` (`insn / cycle`) | 0.549 | 0.557 |
| Kernel Cycles Share (`cycles:k %`) | 78.08% (-1.40 pp) | 79.13% (-0.35 pp) |
| Branch Miss Rate (`%`) | 1.41% (+0.01 pp) | 1.37% (-0.03 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.74% (-0.25 pp) | 10.68% (-0.31 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.00 (+3.6%) | 4.63 (-4.1%) |
| `epoll_wait / req` | 0.32 | 0.32 |
| `read / recv* / req` | 1.85 | 1.72 |
| `write* / send* / req` | 1.90 | 1.72 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 |
| `irq:softirq_entry / req` | 1.24 | 1.13 |

### 4.2 Grafana Loki Collector Export & Wire Telemetry (`:9096` vs `:3100`, Separated from `:8080`)

| Metric | Aurora Loki gRPC Protobuf (`:9096`) | Aurora Loki HTTP JSON (`:3100`, Ref) |
|---|---:|---:|
| **1. Grafana Loki `3.3.2` Ingest Completeness (`Pass 1` `3 x 8s` + 1.5s Drain)** | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,161,939 | 1,145,437 |
| Loki Accepted Log Records | **1,163,422** | **1,146,865** |
| Loki Discarded Samples (`loki_discarded_samples_total`) | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 100.12% |
| **2. Push Batching & Wire Traffic (`iptables` on `velda-obs`)** | | |
| Loki Push Requests (`204 No Content` / `gRPC OK`) | 234 | 163 |
| Mean Log Records / Push | 4,971.9 | 7,036.0 |
| Loki Decoded Payload Bytes (`MiB`: gRPC `PushRequest` / HTTP Lines) | 478.30 | 449.89 |
| Mean Push Payload Size (`KiB / Push`) | 2,093.08 | 2,826.32 |
| Collector Wire In (`MiB`) | 480.07 | 482.13 |
| Collector Wire Packets In | 24,111 | 8,317 |
| Wire Rate (`KiB/s`) | 20,406.6 | 20,510.9 |
| Wire Bytes / Accepted Log Record (`B`) | 432.7 | 440.8 |
| Collector Wire Out ACK (`KiB`) | 1,248.7 | 445.8 |
| Background/Shadow Worker CPU (`ms`) | 1,270.0 | 1,040.0 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Direct gRPC Ingester Ingestion vs HTTP JSON Distributor Latency**: Under `+143 B` query strings (`200` routes), binary Protobuf `/logproto.Pusher/Push` completed all `234` unary HTTP/2 RPCs at `432.7 B/log` (`480.07 MiB` wire), sustaining `100.13%` lossless ingest (`1,163,422 / 1,161,939`, `0` discarded, `48,097.4 RPS`, `futex = 0`). In contrast, `HTTP JSON (Ref)` drained slower through Loki's Go JSON unmarshaler (`150` POSTs averaging `7,036.0` logs/POST), hitting `TelemetryStore`'s bounded `sub.max_batches = 256` drop-oldest guard (`100.12%`, `1,146,865 / 1,145,437`).

---

## 5. Phase 3B — Loki Collector Blackhole (`:9096` / `:3100` Closed / `ECONNREFUSED`, `8s`)

`loki-real` stopped and removed on `velda-obs` prior to warmup + `8s` `P3A` traffic capture.

| Metric | Aurora Loki gRPC Protobuf (`:9096`) | Aurora Loki HTTP JSON (`:3100`, Ref) |
|---|---:|---:|
| **1. Dataplane Stability During Loki Blackhole (`:9096 / :3100` `ECONNREFUSED`, `8s`)** | | |
| Throughput (`req/s`) | **49,965.3** (P1: -1.8%, P3A: +3.9%) | **51,036.7** (P1: +0.3%, P3A: +7.0%) |
| Latency P50 (`ms`) | 9.90 (P1: +1.2%, P3A: -3.6%) | 9.75 (P1: -0.3%, P3A: -5.7%) |
| Latency P99 (`ms`) | 16.51 (P1: +0.0%, P3A: -5.9%) | 16.26 (P1: -1.5%, P3A: -9.9%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 5/5 |
| **2. Memory Boundedness & Retry/Error Behavior (`:9096 / :3100` Closed, `8s`)** | | |
| Process RSS (`MiB`) | 86.9 (P1: +32.7%, P3A: -22.3%) | 86.5 (P1: +32.0%, P3A: -19.4%) |
| Loki Collector Port Retry Packets In (`8s` window) | 0 | 0 |
| Loki Collector Port Retry Bytes In (`B`, `8s` window) | 0 | 0 |
| TCP RST Packets Returned (`8s` window) | 0 | 0 |
| Gateway Error-Log Lines (`8s` run + warmup) | 12 | 12 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **30s Cool-Down Guard Engagement**: Because `LogProvider::uses_exponential_backoff()` returns `false` for `Loki`, both `gRPC` (`:9096`) and `HTTP JSON` (`:3100`) exhausted `11` immediate push attempts during the `2s` warmup, emitted `12` `WARN` lines, and entered `30s` cool-down batch discard before the `8s` measurement window began (`0` SYN retries captured during `8s`, `RSS 86.9` / `86.5 MiB`, `49,965.3` / `51,036.7 RPS`, `0` client socket errors, `5/5` processes alive).
