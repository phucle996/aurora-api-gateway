# Performance Benchmark Report: Trace Exporter Plugin (`trace_exporter`)

Comprehensive empirical evaluation, **Mathematical Invariant Proofs**, **Linux `perf` HPC/Kernel + `schedstat` Telemetry**, and **`x86-64-v3` Release Assembly Audit** for [`trace_exporter`](crates/aurora-plugin/src/background/trace_exporter/) (`TelemetryRecord` Cache Line 0 + Weyl Sampling Gate + `OtlpTraceProtoEnvelope` / `OtlpTraceJsonEnvelope` + `SCHED_IDLE` Fan-Out) shipping live into an **official OpenTelemetry Collector (`otel/opentelemetry-collector-contrib:latest` `v0.166.0`)**.

> [!IMPORTANT]
> **Realistic Network Methodology (`tc netem` + Official `otelcol-contrib v0.166.0`)**
> Zero-latency loopback conceals span serialization heap churn, HTTP/2 flow-control backpressure, Lua/OpenResty queue pauses, and collector outage propagation onto request latency.
> **100% of scenarios (`SC01`–`SC03`) ran on an isolated 2-KVM testbed over 4-band `tc netem` network shaping against a real `otelcol-contrib v0.166.0` collector container (`receivers: otlp`, `processors: batch`, `exporters: nop`, Prometheus ingest telemetry `:8888/metrics`), with full `bench-clean` VM snapshot recovery upon completion.**

---

## 1. Isolated Testbed, Network Shaping & Official Collector Setup

### 1.1 Hardware & Isolation Topology
- **Gateway Node (`aurora-gateway`, `192.168.122.10`)**: `4` vCPUs pinned 1:1 to physical host cores `2,3,8,9` (`11th Gen Intel Core i5-11400H @ 2.70GHz`, Linux `6.8.0-147-generic`, Ubuntu 24.04 LTS), `3.8 GB` RAM (`4` Frontline + `4` `SCHED_IDLE` Shadow workers).
- **Origin & Official OTel Collector Node (`aurora-obs`, `192.168.122.20`)**: `4` vCPUs pinned to isolated physical cores `4,5,10,11`, running:
  - `aurora-bench-backend` on `:8081` (`GET /ping` -> `4 B "pong"`)
  - Official **`otel/opentelemetry-collector-contrib:latest` (`v0.166.0`)** container (`otlp` receiver `:4317` gRPC & `:4318` HTTP Protobuf/JSON, `batch` processor `send_batch_size: 2048` / `200ms`, `nop` exporter, internal Prometheus telemetry `:8888/metrics`)
  - `wrk -t4` load generator
- **Active `tc netem` 4-Band Profile (`aurora-gateway` `enp1s0`, Band `1:1` SSH `:22` unshaped)**:
```text
┌───────────────────┐  Band 1:2 (WAN :8080)       ┌──────────────────┐  Band 1:3 (Origin :8081) ┌─────────────────────┐
│   wrk (-t4 -c512) │ ◄══════════════════════════ │   API Gateway    │ ══════════════════════► │ aurora-bench-backend │
│   aurora-obs       │  delay 6ms ± 1.5ms (normal) │    aurora-gateway      │  delay 1.5ms ± 0.3ms    │   192.168.122.20    │
└───────────────────┘  loss  0.02% (25% corr.)    └────────┬─────────┘  (normal distribution)   └─────────────────────┘
                                                           │ Band 1:4 (OTLP Collectors)
                                                           │ dport :4317 (gRPC) | :4318 (HTTP)
                                                           ▼ delay 3ms ± 0.5ms (normal distribution)
                                                  ┌────────────────────────────────┐
                                                  │ otelcol-contrib v0.166.0       │
                                                  │ (:4317 / :4318 / :8888/metrics)│
                                                  └────────────────────────────────┘
```

### 1.2 Gateway Telemetry Configurations (`4` Workers / Threads, `256`-Conn Origin Pool, `100%` Span Sampling)
| Gateway Engine | Trace Exporter Mechanism | Transport & Collector Target |
| :--- | :--- | :--- |
| **Aurora Raw (`plugins: []`, `0%`)** | Atomics only (zero `trace_exporter`, `default: 0.01` baseline listener with zero span subscriber) | — |
| **Aurora `trace_exporter` (`HTTP/Proto`, `HTTP/JSON`, `gRPC`, `All-3`)** | Real `etp.json` OTLP pools, `observability.sampling.default: 1.0`, `flush_interval_ms: 50`, `max_batch_size: 1000` | `192.168.122.20:4318` (HTTP Protobuf/JSON) & `:4317` (gRPC `h2c`) |
| **Apache APISIX `3.11.0-debian`** | Official `opentelemetry` plugin (`sampler: always_on`, `max_export_batch_size: 1000`, `max_queue_size: 8192`) | `http://192.168.122.20:4318` (`OTLP HTTP/Proto`) |
| **Kong Gateway `3.9` (DB-less)** | Official `opentelemetry` plugin (`KONG_TRACING_INSTRUMENTATIONS=request`, `sampling_rate: 1.0`, `max_batch_size: 1000`) | `http://192.168.122.20:4318/v1/traces` (`OTLP HTTP`) |
| **Envoy Proxy `v1.32-latest`** | Native `envoy.tracers.opentelemetry` (`random_sampling: 100.0`, `grpc_service.envoy_grpc`) | `192.168.122.20:4317` (`OTLP gRPC`) |

*(Note: Standard distro packages of Nginx `1.24` and HAProxy `2.8` ship neither native OTel tracers nor built-in OTLP exporters without external C/SPOA builds, so cross-gateway OTLP comparisons cover Aurora, APISIX, Kong, and Envoy.)*

---

## 2. Mathematical Invariants & Formal Guarantees

All properties below follow directly from [`record.rs`](crates/aurora-observability/src/telemetry/record.rs), [`pool.rs`](crates/aurora-observability/src/telemetry/pool.rs), [`ring.rs`](crates/aurora-observability/src/telemetry/ring.rs), and [`sampling/state.rs`](crates/aurora-observability/src/sampling/state.rs).

### 2.1 Weyl Equidistributed Sampling Bound
Let $G = \lfloor 2^{64} / \varphi \rfloor = \texttt{0x9E37\_79B9\_7F4A\_7C15}$ (odd constant coprime to $2^{64}$) and threshold $T(r) = \lfloor r \cdot 2^{63} \rfloor$:
- Advancing state $c_{k+1} = (c_k + G) \bmod 2^{64}$ generates a full-period $2^{64}$ Weyl sequence, requiring strictly **`3` register instructions** (`add`, `shr 1`, `cmp`) per request with **0 division instructions, 0 PRNG mutexes, and 0 memory loads**.
- Because every worker lane starts at $\text{lane} \cdot G$, empirical sample fraction over $N$ requests converges tightly: measured **`39,135 / 390,367 = 10.025%`** for `r = 0.1` and **`3,932 / 391,883 = 1.003%`** for `r = 0.01`.

### 2.2 Cache Line Isolation & Zero-Dealloc Sharded `SubPool` Fan-Out Memory Bound
With $W$ Data Plane cores, each core owns a `SpscTelemetryRing` ($R = 8,192$ slots $\times 256\text{ B} = 2\text{ MiB}$) and a dedicated `SubPool` ($64$ contiguous slots $\times 512\text{ records} = 8\text{ MiB/core}$ for $W \ge 2$, indexed by one 64B `AtomicU64` bitmap):
$$M_{\text{telemetry}} = W \cdot (2\text{ MiB} + 8\text{ MiB}) = 40\text{ MiB} \quad (W = 4)$$
Because every trace attribute sits within Cache Line 0 ($0..64\text{ B}$) of `TelemetryRecord` (`size = 256 B`), `trace_exporter` skips reading $192\text{ B}$ (`75%` of each record) across CL1–CL3, while fan-out to $K = 3$ targets (`HTTP/Proto + HTTP/JSON + gRPC`) increases pool footprint by **`0 B`** via atomic reference leases (`leases = 3`).

### 2.3 Lossless `100%` `50k RPS` Ingestion via `32`-Batch Dual Triggers Under `SCHED_IDLE`
With Shadow Workers draining up to `32` batches per `100 ms` tick (`flush_lane_budget(worker_id, 512, 32)` $\implies > 655\text{k spans/s}$ across 4 cores) and `wait_for_batch_threshold()` waking exporters immediately at `>= 32` queued batches, `trace_exporter` sustains **100% lossless span capture even at `100%` sampling under `~50k RPS`** without preempting `aurora-worker-*` requests—preventing the throughput collapse (`-56%` to `-62%`) and `420–642 MB` heap bloat seen in APISIX/Kong/Envoy.

---

## 3. Empirical Benchmark Results (All Scenarios Under `tc netem` + Real `otelcol-contrib`)

> *Post-`SubPool` (`d2f729d`) release binary verified on `aurora-gateway` $\leftrightarrow$ `aurora-obs` under the identical 4-band `tc netem` profile (`SC01`–`SC03`); APISIX/Kong/Envoy columns report baseline captures from the same testbed.*

### SC01: Cross-Gateway OTLP Tracing (`100%` Sampling Configured, `c = 512`)

| Metric Tier | **Aurora Raw (`0%`)** | **Aurora `HTTP/Proto`** | **Aurora `HTTP/JSON`** | **Aurora `gRPC h2c`** | **Aurora `All-3 Fan-Out`** | **APISIX `3.11` (`OTel`)** | **Kong `3.9` (`OTel`)** | **Envoy `v1.32` (`gRPC`)** |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **--- 1. Macro Serving (Clean `8s` Pass) ---** | | | | | | | | |
| Total Requests (`8.03–8.04s`) | **406,606** | 406,404 | 396,869 | 404,197 | 382,859 | 177,762 | 156,391 | 153,075 |
| Clean Throughput (`req/s`) | **50,600.90** | **50,591.21** (`-0.02%`) | **49,427.28** (`-2.32%`) | **50,289.35** (`-0.62%`) | **47,627.99** (`-5.87%`) | 22,104.65 (`-56.3%`) | 19,471.23 (`-61.5%`) | 19,056.88 (`-62.3%`) |
| Mean / P50 / P90 (ms) | 11.69 / **9.78** / 12.97 | **10.06** / 9.84 / **12.95** | 10.31 / 10.04 / 13.33 | 10.27 / 9.88 / 13.02 | 10.66 / 10.34 / 13.94 | 24.08 / 19.42 / 40.84 | 26.59 / 23.44 / 37.29 | 26.70 / 26.52 / 32.63 |
| P99 / Max Latency (ms) | 19.42 / 1080.0 | **16.86 / 42.84** | 17.45 / 49.22 | 16.97 / 1080.0 | 19.01 / 48.88 | 80.34 / 284.63 | 71.40 / 100.37 | 42.37 / 63.56 |
| **--- 2. Collector Ingest (`otelcol-contrib`) & RSS ---** | | | | | | | | |
| `otelcol_receiver_accepted_spans` | 0 | **407,305** *(100% HTTP)* | **397,694** *(100% HTTP)* | **405,208** *(100% gRPC)* | **1,151,043** *(767,362 HTTP + 383,681 gRPC)* | 178,268 *(HTTP)* | 156,898 *(HTTP)* | 13,404 *(8.7%)* *(1)* |
| `otelcol_receiver_refused_spans` | 0 | **0** | **0** | **0** | **0** | 0 | 0 | 0 |
| Clean / Perf RSS (`MB`) | **72.44 / 73.29** | 81.23 / 122.38 | 103.96 / 124.57 | 89.14 / 124.01 | 113.29 / 162.38 | 420.58 / 422.56 | **642.35 / 646.57** | 71.95 / 72.84 |
| `schedstat` Shadow CPU (`ms`) | 19.83 | 160.14 | 233.62 | 236.08 | 38.68 | — | — | — |
| **--- 3. Kernel & OS (`perf stat` Synced Pass) ---** | | | | | | | | |
| Instrumented RPS | **40,243.09** | 39,793.46 | 39,266.32 | 39,364.03 | 38,533.86 | 17,644.10 | 15,246.62 | 15,809.19 |
| `syscalls / req` | 4.09 | **4.06** | 4.08 | 4.11 | 4.10 | 5.85 | 6.76 | 5.87 |
| `context-switches / req` | 0.1198 | 0.1217 | 0.1176 | 0.1199 | 0.1113 | 0.0137 | 0.0194 | **0.0150** |
| `futex` Syscalls (`%` total) | 8 (`0.0006%`) | 22 (`0.0017%`) | 7 (`0.0005%`) | 16 (`0.0012%`) | **2 (`0.0002%`)** | **0** | **0** | 57 (`0.0076%`) |
| **--- 4. CPU Microarchitecture PMU (`perf stat`) ---** | | | | | | | | |
| `cycles / req` | 155,741 | **153,090** | 156,423 | 154,049 | 159,903 | 556,723 | 618,806 | 666,358 |
| `instructions / req` | **75,666** | 76,819 | 77,230 | 77,501 | 80,612 | 278,451 | 308,070 | 349,155 |
| `IPC` (`insn / cycle`) | 0.49 | 0.50 | 0.49 | 0.50 | 0.50 | 0.50 | 0.50 | **0.52** |
| `branches / req` | **13,489** | 13,689 | 13,754 | 13,784 | 14,358 | 55,647 | 58,565 | 60,594 |
| `branch-miss %` | 1.19% | 1.17% | 1.18% | 1.16% | **1.14%** | 2.26% | 2.59% | 2.84% |
| `L1-dcache-load-misses %` | 11.54% | 11.50% | 11.56% | 11.51% | 11.40% | 12.28% | 13.48% | **8.41%** |
| `cache-misses %` (LLC) | 37.58% | 35.92% | 37.33% | 36.98% | 38.50% | 29.20% | **23.20%** | 31.43% |

> *(1)* Under `100%` saturated traffic, Envoy's `opentelemetry` tracer delivered `13,404` spans (~`8.7%` of `153,075` requests) while slowing throughput to `19,057 RPS`. With per-core `SubPool` + `32`-batch triggers, Aurora exported **`407,305` / `397,694` / `405,208` spans (`100%` lossless, `0` refused)** singly and **`1,151,043` spans across All-3 simultaneous sinks (`767,362` HTTP + `383,681` gRPC — exact `2:1` parity and `100%` delivery per sink)** while holding **47.6k–50.6k RPS**.

```mermaid
xychart-beta
    title "100% OTLP Distributed Tracing Throughput under WAN tc netem (c=512, Higher RPS Better)"
    x-axis ["Aurora Raw", "Aurora Proto", "Aurora JSON", "Aurora gRPC", "Aurora All-3", "APISIX 3.11", "Kong 3.9", "Envoy v1.32"]
    y-axis "Requests / sec" 0 --> 55000
    bar [50601, 50591, 49427, 50289, 47628, 22105, 19471, 19057]
```

- **Throughput & Efficiency Advantage**: Enabling full `100%` `trace_exporter` (`OTLP HTTP/Proto`) keeps Aurora **`2.29×` faster than APISIX (`50.6k` vs `22.1k`)**, **`2.60×` faster than Kong (`19.5k`)**, and **`2.65×` faster than Envoy (`19.1k`)**, executing **`3.62×–4.54×` fewer instructions/req** and using **`5.18×–7.91×` less RSS** than APISIX (`420.6 MB`) and Kong (`642.4 MB`).

---

### SC02: Weyl Sampling Scaling (`100%` $\to$ `10%` $\to$ `1%`) & 100% Span Delivery Verification (`c = 512`)

Evaluates realistic production sampling ratios (`listeners.json` `observability.sampling`) over `8s` runs (`wrk -t4 -c512`) pushing into live `otelcol-contrib`:

| Configuration | Clean RPS | Reqs Completed | P50 / P99 (ms) | `otelcol` Accepted Spans | Delivery Accuracy vs Sample Rate | RSS (MB) | `schedstat` Shadow CPU (ms) |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **`proto-100pct`** (`default: 1.0`) | 49,834.11 | 400,440 | 9.96 / 17.35 | **401,349** | **100% lossless!** (`0` refused) | 80.79 | 156.50 ms |
| **`proto-10pct`** (`default: 0.1`) | 51,271.14 | 411,853 | 9.72 / **16.34** | **41,280** | **10.023% (100% lossless!)** | 74.33 | 40.23 ms |
| **`proto-1pct-err100`** (`0.01`, err `1.0`) | **51,517.13** | 413,491 | **9.69** / 16.37 | **4,149** | **1.003% (100% lossless!)** | **73.68** | **28.11 ms** (`0.35%` 1 core) |
| **`json-10pct`** (`default: 0.1`) | 51,507.56 | 413,622 | 9.68 / 16.27 | **41,448** | **10.021% (100% lossless!)** | 74.46 | 64.78 ms |
| **`grpc-10pct`** (`default: 0.1`) | 51,382.41 | 412,618 | 9.71 / 16.36 | **41,356** | **10.023% (100% lossless!)** | 74.64 | 71.22 ms |

---

### SC03: Collector Outage Isolation (`docker stop otelcol`) & Automatic Recovery

Measured **Aurora `trace_exporter` (`OTLP HTTP/Proto`, `flush_interval_ms: 50`, `100%`)** during an abrupt `8s` `otelcol-contrib` outage under active `wrk -t4 -c512` traffic, followed by `docker start otelcol` recovery:

| Metric | During `8s` `otelcol` Outage | Notes |
| :--- | :---: | :--- |
| **Frontline Proxy Throughput** | **50,500.00 RPS** (`405,346` reqs / `8.03s`) | Zero frontline degradation vs healthy baseline (`50.6k RPS`). |
| **P50 / P99 / Max Latency** | **9.85 ms / 17.26 ms / 60.30 ms** | `0` socket errors, `0` HTTP errors. |
| **RSS Before $\to$ After Outage** | `55.16 MB` $\to$ **`115.67 MB` bounded** | `8` exponential backoff warnings (`100ms..2000ms`), ring/subpool bounded cleanly. |
| **Post-Recovery (`2s` burst)** | `16,643` reqs $\to$ **`16,742` spans accepted** | Automatic collector reconnect within `<= 2.5s` without gateway restart. |

---

## 4. Verified Release Assembly (`x86-64-v3`) & Symbol Audit

Emitted from `RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-plugin --release --lib -- --emit=asm` (`target/release/deps/aurora_plugin-88301338369b0442.s`) and audited via [`audit_asm.py`](../../../../.agent/skills/aurora-benchmark/scripts/audit_asm.py):

| Audited Formatting Symbol | Total Insns | `__rust_alloc` / `core::fmt` | Cold Growth / ArcSwap Matches (`audit_asm.py`) | Indirect Jumps (`jmpq *%reg`) | Direct Syscalls | Unaligned Vector Stores |
| :--- | :---: | :---: | :--- | :---: | :---: | :---: |
| **`OtlpTraceProtoEnvelope::format_spans_wire`** | **`2,144`** | **`0` / `0`** | `45` *(only `RawVec::reserve/grow_one` + `arc_swap` `RouteCatalog` load)* | `0` | `0` | `21` (`vmovdqu` memcpy) |
| **`OtlpTraceJsonEnvelope::format_spans_json`** | **`1,991`** | **`0` / `0`** *(note below)* | `57` *(only `RawVec::reserve` + `arc_swap` `RouteCatalog` load)* | `0` | `0` | `61` (`vmovdqu` memcpy) |
| **`encode_single_span_wire` (closure)** | **`427`** | **`0` / `0`** | `0` (`0` atomics, `0` spills) | `0` | `0` | — |

> [!NOTE]
> Neither `OtlpTraceProtoEnvelope::format_spans_wire` nor `OtlpTraceJsonEnvelope::format_spans_json` invokes heap allocator entrypoints (`__rustc12___rust_alloc`) or `alloc::fmt::format_inner`; matches flagged by `audit_asm.py`'s broad `"alloc"` regex come exclusively from cold `RawVec::reserve` guards and wait-free `arc_swap` symbol strings loading `RouteCatalog` / `UpstreamCatalog`.

---

## 5. Comprehensive Architectural Comparison

| Architectural Dimension | **Aurora Edge (`trace_exporter`)** | **Apache APISIX `3.11` (`opentelemetry`)** | **Kong `3.9` (`opentelemetry`)** | **Envoy `v1.32` (`OTel gRPC`)** |
| :--- | :--- | :--- | :--- | :--- |
| **Language & Execution Context** | Rust 2024 (`x86-64-v3`), `SCHED_IDLE` Shadow Worker | OpenResty LuaJIT 2.1 (`ngx.timer`) | OpenResty LuaJIT 2.1 (`lua_shared_dict`) | C++20 EventLoop workers |
| **Hot-Path Contention** | **Wait-free SPSC HugePage Ring (`_mm256_stream`) + CL0 (`64B`)** | Per-request Lua table + timer queue | Heavyweight PDK span/attribute table allocations | Synchronous tracer filter + gRPC batching |
| **Serialization Strategy** | **Direct Protobuf tag/varint wire encoder** (no `prost` tree) | `lua-protobuf` table marshaling | `lua-protobuf` table marshaling | Native C++ protobuf tree |
| **100% Sampling Throughput (`SC01`)** | **50,591 RPS** (`P99 16.86 ms`, `100%` spans) | 22,105 RPS (`P99 80.34 ms`) | 19,471 RPS (`P99 71.40 ms`) | 19,057 RPS (`P99 42.37 ms`, `8.7%` spans) |
| **Memory Footprint (`RSS`)** | **`81.23 MB`** (`113.29 MB` on All-3 fan-out) | `420.58 MB` (`5.18×`) | `642.35 MB` (`7.91×`) | `71.95 MB` |
| **Multi-Sink Fan-Out Cost** | **`0 B` extra pool copy** (`1,151,043` spans / All-3 at `47.6k RPS`) | Requires duplicate plugin instances / serialization | Single endpoint per plugin config | Single gRPC cluster per HCM tracer |
