# OTLP Trace Exporter Comparison (`trace_exporter` vs APISIX `3.21.0` & Real OTel Collector)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `trace_exporter` background plugin (`BackgroundScope::NodeSingleton`, Cache-Line-0 span serializer, `aurora-etp` `kind: "otlp"` over both OTLP/HTTP Protobuf `:4318` and OTLP/gRPC HTTP/2 `:4317`) against Apache APISIX `3.21.0` (`opentelemetry` plugin, `sampler: always_on`, OTLP/HTTP `:4318`) and Vanilla NGINX `1.31.10` on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) feeding a real **`otel/opentelemetry-collector-contrib:latest`** (`otelcol-contrib version 0.166.0`) collector (`traces` pipeline, `batch 200ms` -> `nop`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`trace_exporter`)**: Static `aurora-gateway` (`nginx/1.30.4`, sha256 `62bc26874885a93888d0770067cdbd5c6e3d47537cdd6f79c91618d3267c9cba`) and `aurora-control-worker` (sha256 `bbd0880c1690a0b70a826e0a654a9818534c6da029270e9fa9dda4cb848f645f`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML `opentelemetry`) on `velda-gw` `bench-clean`.
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (Phase 1 pass-through baseline).
  - **Real OTLP Collector (`velda-obs`)**: `otel/opentelemetry-collector-contrib:latest` (`otelcol-contrib version 0.166.0`, `--network host`, OTLP gRPC `:4317` + OTLP HTTP `:4318` + Prometheus telemetry `:8888/metrics`).
- **Standalone Origin Headroom (`velda-obs`)**:
  - Primary `:8081` `nginx/1.24.0 (Ubuntu)` (`GET /api/v1/orders`, `wrk -t4 -c256 -d3s`): `262,984.5 RPS` (`0` errors).
- **VM Snapshot & Process Isolation**: Both `velda-gw` and `velda-obs` booted from `bench-clean` with deterministic 4-band `tc prio + netem` applied on `velda-gw` `enp1s0` and `net.ipv4.ip_local_reserved_ports=4317,4318,8888` set on `velda-obs`. All `6` benchmark entries completed with `0` socket errors and `0` non-2xx responses.

---

## 0. Native OTLP Trace Export Capability Audit

| Metric | Aurora Edge (`trace_exporter`) | Apache APISIX `3.21.0` (`opentelemetry`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| OTLP Transport Protocols | Native via `aurora-etp` (`kind: "otlp"`): OTLP/HTTP Protobuf (`:4318/v1/traces`), OTLP/HTTP JSON (`:4318/v1/traces`), and OTLP/gRPC HTTP/2 (`:4317`, `TraceService/Export`) | OTLP/HTTP Protobuf (`:4318/v1/traces`) via `opentelemetry.trace.exporter.http_client` only; no native OTLP/gRPC (`:4317`) trace exporter | N/S (requires third-party `ngx_otel_module` dynamic module not installed on `velda-gw`) |
| Frontline Thread Isolation | Lock-free SPSC `TelemetryStore` ring (`512`-record `SubPool` batches) drained asynchronously by `SCHED_IDLE` shadow workers; zero hot-path socket I/O or locks | In-worker Lua `opentelemetry` hooks (`rewrite` / `header_filter` / `log`) with `ngx.timer`-driven `batch_span_processor` sharing frontline OpenResty worker CPU and LuaJIT heap | N/S |
| Batch Chunking & Backpressure | In-place zero-copy slicing capped at `max_batch_size` (`1..=10,000`), persistent `BytesMut` gRPC framing, reconnect-once retry, exponential backoff (`100..=2000 ms`) + `30s` cool-down RAM cap | `batch_span_processor` (`max_queue_size`, `max_export_batch_size`, `drop_on_queue_full`); drops spans when queue saturates under high RPS | N/S |
| Span Schema & Attributes | Cache-Line-0 `TelemetryRecord` serialization: `service.name`, `http.route`, `http.request.method`, `http.response.status_code`, `aurora.response.source`, `client.address`, error status on `>= 500` | W3C `traceparent` propagation + route/upstream/HTTP semantic attributes via `lua-resty-opentelemetry` | N/S |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Origin + Real `otelcol-contrib` at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Real OTLP Collector `:4317,:4318` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal).
- **Concurrency & Telemetry Isolation**: All load phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + OTel `:8888/metrics` + `iptables` `:4317,:4318` byte/pkt delta after `1.0s` drain), `Pass 2` (`8s` isolated PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`trace_exporter`) | Apache APISIX `3.21.0` (`opentelemetry`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`opentelemetry`) | Native `nginx/1.31.10` (Phase 1 raw pass-through baseline only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` |
| Trace Exporter Config | P2: `etp_id: otlp-http` (`protocol: http`, `:4318`); P3: `etp_id: otlp-grpc` (`protocol: grpc`, `:4317`); `service_name: aurora-edge`, `flush_interval_ms: 100`, `max_batch_size: 1000` | P2: `sampler: always_on`, `collector.address: 192.168.122.20:4318`, `max_queue_size: 4096`, `batch_timeout: 0.1`, `max_export_batch_size: 1000`, `drop_on_queue_full: true`; P3 gRPC: `N/S` | N/S (Phase 1 baseline only) |
| Real OTel Collector & Origin (`velda-obs`) | Real `otel/opentelemetry-collector-contrib:latest` (`otelcol-contrib version 0.166.0`, `:4318` HTTP + `:4317` gRPC, `batch 200ms` -> `nop`); Primary `:8081` `nginx/1.24.0` (`262,984.5 RPS`) | Identical real `otelcol-contrib` + Primary `:8081` `nginx/1.24.0` | Identical `velda-obs` host state (`otelcol-contrib` idle) |

---

## 2. Pass 0 — Real OTel Collector Span Decoding & `max_batch_size` Chunking Probes

Executed from `velda-obs` against `velda-gw:8080` (`10` keep-alive `GET /api/v1/orders` requests per probe) while `otelcol-real` ran with `exporters: [debug]` (`verbosity: detailed`) to verify decoded OTLP trace span structure and chunked export.

| Probe | Aurora Edge (`trace_exporter`) | Apache APISIX `3.21.0` (`opentelemetry`) |
|---|---:|---:|
| **P0.1** OTLP HTTP/Protobuf (`:4318`, `10` reqs, `max_batch_size: 4`) | `10/10` accepted (`0` refused) across `3` chunked HTTP POSTs (`4 + 4 + 2`); decoded `service.name: aurora-edge`, `http.route: orders_api`, `client.address: 192.168.122.20`, `http.request.method: GET`, `http.response.status_code: 200` | `10/10` accepted (`0` refused); decoded `service.name: apisix-edge` |
| **P0.2** OTLP gRPC H2 (`:4317`, `10` reqs, `max_batch_size: 4`) | `10/10` accepted (`0` refused) across `3` chunked gRPC `TraceService/Export` calls; decoded `service.name: aurora-edge`, `http.route: orders_api`, `client.address: 192.168.122.20` | N/S (HTTP/Protobuf `:4318` only) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Chunking & Wire Schema Verification (`P0.1`–`P0.2`)**: With `max_batch_size: 4` on a `10`-request burst, Aurora emitted `3` chunked OTLP/HTTP Protobuf POSTs (`4 + 4 + 2` spans, `2,726 B` total) and `3` chunked OTLP/gRPC `TraceService/Export` calls. Real `otelcol-contrib 0.166.0` decoded `10/10` spans (`0` refused) for both transports with `service.name: aurora-edge`, `http.route: orders_api`, `client.address: 192.168.122.20`, `http.request.method: GET`, `http.response.status_code: 200`, and `aurora.response.source: upstream`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/orders` -> `:8081`, Tracing Disabled)

Workload: `GET /api/v1/orders` (`wrk -t4 -c512 --timeout 5s`, `3 x 8s` median) proxied to `:8081` with trace export disabled (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`trace_exporter` off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` (`opentelemetry` off) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **52,676.1** | **50,228.8** | **39,769.6** |
| Wire Transfer (`MiB/s` / `Gbps`) | 8.29 MiB/s (0.070 Gbps) | 7.95 MiB/s (0.067 Gbps) | 6.30 MiB/s (0.053 Gbps) |
| Latency P50 (`ms`) | 9.46 | 9.90 | 12.69 |
| Latency P90 (`ms`) | 12.43 | 13.08 | 16.23 |
| Latency P99 (`ms`) | 15.95 | 16.74 | 20.14 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 66.6 | 54.9 | 243.9 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 69,000 / 230 | 69,430 / 0 | 94,790 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.6% / 28.4% / 18.9% | 10.9% / 29.3% / 19.1% | 33.7% / 31.9% / 15.9% |
| KVM Host CPU Steal (`%st`) | 13.37% | 13.70% | 13.20% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 166,972.5 | 158,119.8 | 288,946.5 |
| `instructions / req` | 81,820.5 | 77,049.8 | 144,828.3 |
| `user / kernel` insns/req | 23,961 / 57,859 | 19,636 / 57,414 | 82,709 / 62,120 |
| `IPC` (`insn / cycle`) | 0.490 | 0.487 | 0.501 |
| Kernel Cycles Share (`cycles:k %`) | 75.10% | 78.31% | 54.16% |
| Branch Miss Rate (`%`) | 1.38% | 1.22% | 1.57% |
| L1-dcache Load Miss Rate (`%`) | 10.86% | 10.98% | 14.13% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.33 | 5.32 | 5.10 |
| `epoll_wait / req` | 0.34 | 0.30 | 0.06 |
| `read / recv* / req` | 1.99 | 2.01 | 2.01 |
| `write* / send* / req` | 2.00 | 2.00 | 2.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 27 | 103 |
| `irq:softirq_entry / req` | 1.25 | 1.21 | 1.75 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.37%` (Aurora, `52,676.1 RPS`), `13.70%` (Vanilla NGINX, `50,228.8 RPS`), and `13.20%` (APISIX, `39,769.6 RPS`). `otelcol-real` remained idle on `velda-obs` (`nop` pipeline) so background VM conditions matched Phases 2–3.

---

## 4. Phase 2 — Real OTLP HTTP/Protobuf Trace Export (`:4318/v1/traces`, `100%` Sampling)

Workload: `GET /api/v1/orders` (`wrk -t4 -c512 --timeout 5s`, `3 x 8s` median, `0` socket errors, `0` non-2xx/3xx) exporting `100%` of requests as OTLP trace spans over HTTP/Protobuf (`:4318/v1/traces`) across `netem 40:` (`3 ms +/- 0.5 ms`) to real `otelcol-contrib 0.166.0`.

### 4.1 Primary Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge (`trace_exporter` OTLP/HTTP `:4318`) | Apache APISIX `3.21.0` (`opentelemetry` `:4318`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **48,391.3** (-8.1%) | **22,351.7** (-43.8%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.61 MiB/s (0.064 Gbps) | 3.54 MiB/s (0.030 Gbps) |
| Latency P50 (`ms`) | 10.22 (+8.1%) | 18.63 (+46.8%) |
| Latency P90 (`ms`) | 13.66 (+9.9%) | 43.39 (+167.4%) |
| Latency P99 (`ms`) | 17.48 (+9.6%) | 81.81 (+306.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |
| Process RSS (`MiB`) | 88.8 (+33.3%) | 436.1 (+78.8%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 71,540 / 870 | 96,280 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.8% / 28.3% / 18.3% | 52.7% / 18.1% / 12.8% |
| KVM Host CPU Steal (`%st`) | 13.07% | 8.80% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.03 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 171,032.1 (+2.4%) | 566,592.3 (+96.1%) |
| `instructions / req` | 83,701.1 (+2.3%) | 318,271.3 (+119.8%) |
| `user / kernel` insns/req | 25,326 / 58,375 | 248,614 / 69,657 |
| `IPC` (`insn / cycle`) | 0.489 | 0.562 |
| Kernel Cycles Share (`cycles:k %`) | 74.74% (-0.35 pp) | 35.32% (-18.84 pp) |
| Branch Miss Rate (`%`) | 1.37% (-0.01 pp) | 1.50% (-0.07 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.88% (+0.02 pp) | 11.45% (-2.68 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.32 (-0.3%) | 5.13 (+0.6%) |
| `epoll_wait / req` | 0.29 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.02 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 1 | 262 |
| `irq:softirq_entry / req` | 1.19 | 2.47 |

### 4.2 Real OTel Collector (`:4318`) Span & Wire Telemetry (Separated from `:8080`)

| Metric | Aurora Edge (`trace_exporter` OTLP/HTTP `:4318`) | Apache APISIX `3.21.0` (`opentelemetry` `:4318`) |
|---|---:|---:|
| **Real `otelcol-contrib 0.166.0` Export & Wire Telemetry (`:4318`, `3 x 8s` + `1.0s` Drain)** |  |  |
| Primary Dataplane Completed Requests (`3 x 8s`) | 1,162,390 | 540,886 |
| Collector Accepted Spans (`otelcol_receiver_accepted_spans`) | **1,163,885** | **530,741** |
| Collector Refused Spans (`otelcol_receiver_refused_spans`) | 0 | 0 |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | 98.12% |
| OTLP HTTP `200 OK` Push Requests (`:4318`) | 1,238 | 543 |
| Mean Spans / Push Request | 940.1 | 977.4 |
| Collector Wire In (`iptables :4318`, `MiB` / `pkts`) | 259.27 MiB (6,551 pkts) | 247.58 MiB (7,349 pkts) |
| Wire Bytes / Accepted Span (`B`) | 233.6 B | 489.1 B |
| Collector Wire Out ACK (`KiB`) | 531.1 KiB | 462.6 KiB |
| OTel Collector Process CPU (`ms`, `3 x 8s`) / RSS (`MiB`) | 4,970 ms / 236.6 MiB | 4,540 ms / 237.2 MiB |

**Sources of Measurement Variance / Error (Phase 2):**
- **Decoupled Shadow Ring vs In-Worker Lua Tracing**: Aurora's `trace_exporter` (`protocol: http`) sustained `48,391.3 RPS` (`-8.1%` vs P1, `P99 = 17.48 ms`, `83,701.1 insns/req`, `futex = 0`, `mmap/brk = 1`, shadow thread CPU `870 ms`, RSS `88.8 MiB`), shipping `1,163,885` accepted spans (`100.13%`, `0` refused, `233.6 B/span` across `1,238` HTTP pushes). The `0.13%` delta above `wrk` completed responses reflects in-flight connections (`c = 512`) finishing ingress/telemetry recording as each `8.0s` `wrk` window closed and draining during the `1.0s` post-window flush.
- **APISIX `opentelemetry` Overhead & Queue Shedding**: APISIX (`sampler: always_on`, `drop_on_queue_full: true`, `max_queue_size: 4096`) measured `22,351.7 RPS` (`-43.8%` vs P1, `P99 = 81.81 ms`, `318,271.3 insns/req`, `mmap/brk = 262`, RSS `436.1 MiB`), exporting `530,741` accepted spans (`98.12%` of `540,886` completed requests, `489.1 B/span`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.07%` (Aurora) and `8.80%` (APISIX), while `otelcol-real` consumed `4,970 ms` (Aurora) and `4,540 ms` (APISIX) on `velda-obs`.

---

## 5. Phase 3 — Real OTLP gRPC H2 Trace Export (`:4317`, `TraceService/Export`, `100%` Sampling)

Workload: `GET /api/v1/orders` (`wrk -t4 -c512 --timeout 5s`, `3 x 8s` median, `0` socket errors, `0` non-2xx/3xx) exporting `100%` of requests as OTLP trace spans over cleartext HTTP/2 gRPC (`:4317`, `opentelemetry.proto.collector.trace.v1.TraceService/Export`) across `netem 40:` (`3 ms +/- 0.5 ms`) to real `otelcol-contrib 0.166.0`. APISIX `3.21.0` is `N/S` for native OTLP/gRPC trace export.

### 5.1 Primary Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora Edge (`trace_exporter` OTLP/gRPC H2 `:4317`) | Apache APISIX `3.21.0` |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **47,863.8** (-9.1%) | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.53 MiB/s (0.063 Gbps) | N/S |
| Latency P50 (`ms`) | 10.33 (+9.2%) | N/S |
| Latency P90 (`ms`) | 13.82 (+11.2%) | N/S |
| Latency P99 (`ms`) | 17.86 (+12.0%) | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | N/S |
| Socket Errors (`3 x 8s`) | 0 | N/S |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |
| Process RSS (`MiB`) | 89.0 (+33.6%) | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 72,310 / 1,480 | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.3% / 29.4% / 18.3% | N/S |
| KVM Host CPU Steal (`%st`) | 13.27% | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 173,136.8 (+3.7%) | N/S |
| `instructions / req` | 83,990.5 (+2.7%) | N/S |
| `user / kernel` insns/req | 25,318 / 58,673 | N/S |
| `IPC` (`insn / cycle`) | 0.485 | N/S |
| Kernel Cycles Share (`cycles:k %`) | 74.55% (-0.55 pp) | N/S |
| Branch Miss Rate (`%`) | 1.38% (+0.00 pp) | N/S |
| L1-dcache Load Miss Rate (`%`) | 10.98% (+0.12 pp) | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.33 (-0.1%) | N/S |
| `epoll_wait / req` | 0.27 | N/S |
| `read / recv* / req` | 2.01 | N/S |
| `write* / send* / req` | 2.04 | N/S |
| `futex` syscalls (`6s`) | 0 | N/S |
| `mmap/munmap/brk` (`6s`) | 1 | N/S |
| `irq:softirq_entry / req` | 1.25 | N/S |

### 5.2 Real OTel Collector (`:4317`) Span & Wire Telemetry (Separated from `:8080`)

| Metric | Aurora Edge (`trace_exporter` OTLP/gRPC H2 `:4317`) | Apache APISIX `3.21.0` |
|---|---:|---:|
| **Real `otelcol-contrib 0.166.0` Export & Wire Telemetry (`:4317`, `3 x 8s` + `1.0s` Drain)** |  |  |
| Primary Dataplane Completed Requests (`3 x 8s`) | 1,155,730 | N/S |
| Collector Accepted Spans (`otelcol_receiver_accepted_spans`) | **1,157,252** | N/S |
| Collector Refused Spans (`otelcol_receiver_refused_spans`) | 0 | N/S |
| Ingest Ratio (`accepted / completed_reqs`) | 100.13% | N/S |
| OTLP gRPC `OK` Push Requests (`:4317`) | 1,231 | N/S |
| Mean Spans / Push Request | 940.1 | N/S |
| Collector Wire In (`iptables :4317`, `MiB` / `pkts`) | 259.36 MiB (35,410 pkts) | N/S |
| Wire Bytes / Accepted Span (`B`) | 235.0 B | N/S |
| Collector Wire Out ACK (`KiB`) | 2002.1 KiB | N/S |
| OTel Collector Process CPU (`ms`, `3 x 8s`) / RSS (`MiB`) | 4,760 ms / 241.5 MiB | N/S |

**Sources of Measurement Variance / Error (Phase 3):**
- **OTLP gRPC H2 vs OTLP HTTP/Protobuf Parity**: Over persistent HTTP/2 gRPC (`:4317`), Aurora's `trace_exporter` sustained `47,863.8 RPS` (`-9.1%` vs P1, `P99 = 17.86 ms`, `83,990.5 insns/req`, `futex = 0`, `mmap/brk = 1`, RSS `89.0 MiB`), shipping `1,157,252` accepted spans (`100.13%`, `0` refused, `1,231` gRPC calls, `235.0 B/span`). Shadow thread CPU measured `1,480 ms` over `24s` (vs `870 ms` for HTTP/1.1) reflecting HTTP/2 framing in `h2`.
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.27%`, while `otelcol-real` consumed `4,760 ms` CPU and `241.5 MiB` RSS on `velda-obs`.
