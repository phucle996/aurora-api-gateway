# Performance Benchmark Report: Metrics Exporter Plugin (`metrics_exporter`)

Empirical 2-KVM evaluation under active 4-band `tc netem` shaping, **Chaotic Multi-Status & Full-Histogram Ceiling Verification**, **Linux `perf` PMU + `schedstat` Isolation Telemetry**, and **`x86-64-v3` Release Assembly Audit** (`HEAD` `1a2ed45`) for [`metrics_exporter`](./mod.rs) (`Dataplane v5`: `SharedMetricsArena` + `GatewaySlot` + `BackgroundScope::NodeSingleton`).

```text
  NGINX Master ──► SharedMetricsArena::allocate(workers) [MAP_SHARED | MAP_ANON]
                        │
        ┌───────────────┴───────────────┐  fork()
        ▼                               ▼
  Frontline Workers (0..N-1)      Shadow Worker (owner via reconcile_plugin_tasks_for_worker)
    |-- aurora_in_flight_enter/leave  |-- BackgroundScope::NodeSingleton (task_weight = 40)
    |-- aurora_phase_log() [SWMR]     |-- JoinSet: Pull (:9090) + OTLP (Proto/JSON/gRPC) + StatsD (sendmmsg)
    '-- zero lock, zero alloc         '-- tzcnt/blsr over [u64; 8] masks + delta_since(&prev)
```

---

## 1. Dataplane v5 Memory Layout & Isolation Invariants

Verified in [`slot.rs`](../../../observability/src/metrics/slot.rs), [`shm.rs`](../../../observability/src/metrics/shm.rs), [`store.rs`](../../../observability/src/metrics/store.rs), [`log.rs`](../../../ffi/src/log.rs), and [`coordinator.rs`](../../coordinator.rs):

- **`SharedMetricsArena` (`MAP_SHARED | MAP_ANON`)**: Allocated by NGINX master (`64 B` `MetricsShmHeader` `"AURORAM5"` + `128 B` `GlobalMetrics` + `[GatewaySlot; worker_count]` at `0x00C0`) and inherited across `fork()` via `attach_inherited()` (`single_writer = true` on each worker).
- **`GatewaySlot` (`#[repr(C, align(64))]`, `8,576 B` = `0x2180` = `134` cache lines)**:
  - `0x0000..0x0040`: `gateway_status_mask` (`[AtomicU64; 8]`, `64 B = 1 CL`, `512` bits covering `100..=599` + `"other"` at bit `500`)
  - `0x0040..0x0080`: `upstream_status_mask` (`[AtomicU64; 8]`, `64 B = 1 CL`)
  - `0x0080..0x0140`: `counters` (`[AtomicU64; 24]`, `192 B = 3 CL`: `bytes_in`, `bytes_out`, `request_dur[7]`, `gateway_dur[7]`, `upstream_dur[7]`, `compression_bytes_saved_total`)
  - `0x0140..0x0180`: `lifecycle` & duration sums (`64 B = 1 CL`, `0 B` pad: `requests_in_flight`, `ingress_rejected_total`, `cache_hits_total`, `request_duration_sum_ns`, `gateway_duration_sum_ns`, `upstream_duration_sum_ns`, `upstream_retries_total`, `ffi_errors_total`)
  - `0x0180..0x1180`: `gateway_status_counts` (`[AtomicU64; 512]`, `4 KiB = 64 CL`)
  - `0x1180..0x2180`: `upstream_status_counts` (`[AtomicU64; 512]`, `4 KiB = 64 CL`)
- **SWMR Wait-Free Recording + Load-Before-Or**: Each NGINX worker updates only its own `GatewaySlot` via `record_request_single_writer` (zero `lock` prefixes) and checks `(masks[word].load(Relaxed) & bit) == 0` before writing the status bitmask, keeping steady-state bitmask probes read-only.
- **`BackgroundScope::NodeSingleton` (`task_weight = 40`)**: `reconcile_plugin_tasks_for_worker()` assigns `metrics_exporter` to a single owner worker (`ss -tlpn | grep :9090` shows `1` socket listener across `4` NGINX workers), avoiding `EADDRINUSE` and duplicate push streams while aggregating all workers' `GatewaySlot`s from `SharedMetricsArena`.

---

## 2. Isolated KVM Testbed & 4-Band `tc netem` Profile

All scenarios ran across two isolated KVM virtual machines with clean `virsh snapshot-revert ... bench-clean` before runs and mandatory `bench-clean` revert + `shut off` teardown on completion:

- **Gateway DUT (`velda-gw`, `192.168.122.10`)**: `4` vCPUs (`worker_processes 4`), running host-compiled `nginx 1.30.4` + `ngx_http_gateway_module-1.30.4.so` + `aurora-control-worker` (`--mode local --once`).
- **Load Generator, Origin & Real Collectors (`velda-obs`, `192.168.122.20`)**:
  - Origin NGINX (`:8081`, `worker_processes 4`, `390` distinct `/api/v1/s/<code>` routes for `200..=599`, `/api/v1/orders`, and `/api/v1/delay/<ms>` backed by async delay server `:18082`).
  - **4 Real Containerized Collectors**: `prom/prometheus:latest` (`:9091`, `1s` scrape), `otel/opentelemetry-collector-contrib:latest` (`:4317` gRPC, `:4318` HTTP Proto/JSON, `:8888` self-metrics), and two `prom/statsd-exporter:latest` instances (`:8125` -> `:9102` DogStatsD, `:8126` -> `:9103` Standard StatsD).

```text
  velda-obs (wrk -t4 -c512) ──► Band 1:2 (:8080, 6ms ± 1.5ms normal, 0.02% loss) ──► velda-gw
  velda-gw                  ──► Band 1:3 (:8081, 1.5ms ± 0.3ms normal)           ──► velda-obs Origin
  velda-gw <-> velda-obs    ──► Band 1:4 (:9090/:9091/:8001/:4317/:4318/:8125/:8126, 3ms ± 0.5ms)
  SSH (:22)                 ──► Band 1:1 (pfifo, unshaped)
```

---

## 3. Steady-State 8-Gateway Matrix (`GET /api/v1/orders`, `c = 512`)

### 3.1 Synchronized `10s` Pass 1 (Macro) + `10s` Pass 2 (`perf stat`) Matrix

Every gateway ran under identical `3s` warmup + `10s` Pass 1 (`wrk -t4 -c512 --latency`) + `10s` Pass 2 (`perf stat` across worker PIDs) after `bench-clean` revert and `tc netem` setup:

| Metric Tier | **Aurora Raw (`plugins: []`)** | **Aurora Pull (`:9090`)** | **Aurora Full (`6 Targets`)** *(1)* | **Vanilla NGINX `1.30.4`** *(2)* | **HAProxy `3.3.19` (`PROMEX`)** | **APISIX `3.11.0` (`Prom`)** | **Kong `3.9` (`Prom`)** | **Envoy `1.40` (`Prom+DogStatsD`)** |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Pass 1 RPS (`10s`)** | **42,164.88** | **40,164.03** | **40,048.66** | 42,510.97 | 35,812.98 | 25,442.23 | 20,257.96 | 14,493.55 |
| **Total Requests (`10s`)** | 423,675 | 403,533 | 401,944 | 427,009 | 359,696 | 255,311 | 203,147 | 145,543 |
| **P50 / P99 Latency (`ms`)** | 11.74 / 20.08 | 12.31 / 21.41 | 12.38 / 21.21 | 11.67 / 19.69 | 13.63 / 25.90 | 19.50 / 34.48 | 23.92 / 57.07 | 33.65 / 58.03 |
| **Socket Errors** | `0` | `0` | `0` | `0` | `0` | `0` | `0` | `0` |
| **VM Steal (`%st`)** | 13.787% | 14.102% | 13.848% | 13.863% | 16.021% | 13.745% | 12.708% | 11.305% |
| **Worker RSS (`MB`)** | 59.63 | 65.39 | 69.01 | 46.73 | **44.41** | 159.20 | 624.82 | 85.20 |
| **Scrape RTT (`ms` / `bytes`)** | — | 7.77 / 3,299 B | **7.02 / 3,299 B** | 6.80 / 108 B | 13.70 / 53,139 B | 7.97 / 11,537 B | 11.78 / 12,441 B | 19.25 / 75,618 B |
| **`prom-real` Health (`lastScrape`)** | — | `up` (`7.84 ms`) | `up` (`7.20 ms`) | `down` *(2)* | `up` (`10.75 ms`) | `up` (`4.42 ms`) | `up` (`9.42 ms`) | `up` (`12.34 ms`) |
| **Pass 2 `perf` RPS (`10s`)** | 34,146.23 | 33,260.46 | 33,136.25 | 34,486.31 | 28,842.90 | 21,539.37 | 17,816.55 | 11,987.06 |
| **`instructions / req`** | 101,979.6 | 101,117.4 | **101,408.1** | **97,093.1** | 122,523.2 | 199,685.0 | 241,843.6 | 310,726.1 |
| **IPC (`insn / cycle`)** | 0.483 | 0.479 | 0.478 | 0.491 | 0.481 | **0.504** | 0.479 | 0.402 |
| **Branch Miss `%`** | 1.462% | 1.463% | 1.467% | 1.432% | **1.190%** | 1.378% | 2.299% | 3.266% |
| **L1d Load Miss `%`** | 11.198% | 11.176% | 11.194% | 10.538% | **9.628%** | 13.029% | 13.413% | 10.964% |
| **Context Switches (`10s`)** | 24,842 | 22,659 | 22,253 | 26,621 | 22,659 | 2,344 | **2,187** | 3,117 |

> *(1)* **Aurora Full (`6 Targets`)** simultaneously served Prometheus Pull (`:9090/metrics`), OTLP HTTP/Proto (`delta`, `1s`), OTLP HTTP/JSON (`delta`, `1s`), OTLP gRPC (`cumulative`, `1s`), DogStatsD (`:8125`, `1s`), and Standard StatsD (`:8126`, `1s`), delivering `494.0` HTTP + `253.0` gRPC points to `otelcol-real` (`0` refused) and `583.0` DogStatsD + `583.0` Standard StatsD counter events to `prom/statsd-exporter`.
> *(2)* `Vanilla NGINX 1.30.4` exposed `stub_status` (`108 B`), which `prom/prometheus` marked `down` (`strconv.ParseFloat` error) because `stub_status` is not OpenMetrics.

```mermaid
xychart-beta
    title "8-Gateway Throughput Under 4-Band tc netem (GET /api/v1/orders, c=512)"
    x-axis ["Aurora Raw", "Aurora Pull", "Aurora Full (6)", "Vanilla NGINX", "HAProxy PROMEX", "APISIX Prom", "Kong Prom", "Envoy Prom+StatsD"]
    y-axis "Requests / sec" 0 --> 45000
    bar [42165, 40164, 40049, 42511, 35813, 25442, 20258, 14494]
```

### 3.2 Three-Iteration `8s` Steady-State Repeatability (`e88ec2f` vs `1a2ed45` Baseline)

Post-C-first vDSO clock + `egress_flags == 0` bypass (`e88ec2f`) across `3` consecutive `8s` runs (`wrk -t4 -c512` `GET /api/v1/orders`) + `10s` `perf stat`:

| Candidate | `e88ec2f` Median RPS (`3 × 8s`) | `1a2ed45` Baseline RPS | P50 / P99 / Max (`ms`) | RSS (`MB`) | `insns / req` (`e88ec2f` vs `1a2ed45`) | `schedstat` (`front` / `shadow`) |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **`Aurora Raw (4w)`** | **42,970.14** (`42,796.71 / 42,970.14 / 43,098.97`) | 38,922.48 | 11.56 / 19.33 / 29.18 | 59.84 | `100,928.3` vs `101,016.2` | `74,355.61 ms` / `92.23 ms` |
| **`Aurora Pull (Prom)`** | **42,539.75** (`42,396.42 / 42,539.75 / 42,573.31`) | 38,037.21 | 11.67 / 19.47 / 35.86 | 65.27 | **`100,279.2`** vs `100,877.2` | `74,494.59 ms` / `109.03 ms` |
| **`Aurora Full (6 Targets)`** | **41,417.61** (`41,961.07 / 41,417.61 / 40,759.78`) | 38,587.99 | 11.96 / 19.96 / 33.87 | 69.44 | `101,299.0` vs `101,484.1` | `75,184.42 ms` / **`106.19 ms`** *(vs `124.90 ms`)* |

- `Aurora Pull` dropped `insns/req` by `598` instructions/request and improved steady-state RPS by `+11.8%`; `Aurora Full (6 Targets)` reduced shadow thread CPU over `10s` from `124.90 ms` to **`106.19 ms`** (`-15.0%`), delivering `862` OTLP HTTP + `460` OTLP gRPC points (`0` refused) and `1,007` DogStatsD + `1,007` Standard StatsD counter events over `tc netem`.
- **`/block` Non-204 Short-Circuit Verification (`e88ec2f`, `wrk -t4 -c128 -d5s`)**: `104,952` HTTP `418` (`"teapot"`, `Content-Length: 6`) requests completed at `20,917.78 req/s` with **`0` socket errors** and `105,005 / 105,075` (`99.93%`) in `gateway_duration <= 100 us`.

---

## 4. Chaotic Multi-Status & Full-Histogram Verification (Dataplane v5)

### 4.1 Part A — `394`-Status & All-`7`-Bucket Ceiling Proof (`Aurora Full 6 Targets`)

Configured `Aurora Full (6 Targets)` (`worker_processes 4`, `generation: 202`) with Phase 1 ingress routes (`/block` -> `request_termination` `418`, `/waf` -> `waf_lite` `403`, `/cors` -> `cors_preflight` `204`, `/` -> `origin_pool`) and fired **`1,095` real HTTP requests** from `velda-obs`:
- `780` requests across **all `390` upstream status routes** (`/api/v1/s/<code>` `200..=599`, `2×` each) + `100` fast `/api/v1/orders` + `120` delayed `/api/v1/delay/{2,8,25,100,400,1200}` (`20×` each) = **`1,000` upstream responses**
- `50` `/block` (`418`) + `20` `/waf?q=union%20select` (`403`) + `20` `OPTIONS /cors` (`204`) + `5` malformed HTTP/1.1 (`400`) = **`95` gateway responses**

| Verification Check | Observed Result | Conservation / Invariant |
| :--- | :---: | :--- |
| **`velda-gw` `error.log` & `:9090` Sockets** | **`0` errors** / **`1` listener (`pid=2140`)** | Zero `EADDRINUSE` or `BufferOverflow`; `NodeSingleton` across `4` workers. |
| **Direct `/metrics` Payload** | **`26,368 B` (`25.75 KB`)** | `394` distinct `aurora_http_requests_total` series (`4` gateway: `204=20, 400=5, 403=20, 418=50`; `390` upstream: `200=222`, `201..599=2` each). |
| **`aurora_request_duration_seconds_bucket`** | `408 / 995 / 1009 / 1035 / 1055 / 1075 / 1095` | All `7` buckets (`<=0.001` through `+Inf`) populated; disjoint `[408, 587, 14, 26, 20, 20, 20]`, `_count = 1,095`. |
| **`aurora_upstream_duration_seconds_bucket`** | `313 / 900 / 914 / 940 / 960 / 980 / 1000` | All `7` buckets populated; disjoint `[313, 587, 14, 26, 20, 20, 20]`, `_count = 1,000` (`95` gateway responses excluded). |
| **`aurora_gateway_duration_seconds_bucket`** | `1095` in `le="0.0001"` (`_count = 1,095`) | `100%` of requests incurred `<= 100 us` gateway processing overhead. |
| **Real `prom/prometheus` (`:9091`)** | `health: "up"`, **`11.13 ms`** scrape | PromQL `count(aurora_http_requests_total) = 394`; `7` request histogram bucket series indexed. |
| **Real `otelcol-contrib` (`:8888`)** | **`11,076` gRPC + `1,504` HTTP** pts | **`0` refused** metric points across OTLP gRPC, HTTP/Proto, and HTTP/JSON. |
| **Real `statsd-exporter` (`:9102` / `:9103`)** | **`1,198` / `1,198`** counter events | **`394` / `394`** distinct `aurora_http_requests` series parsed in both DogStatsD and Standard dialects. |

### 4.2 Part B — Sustained Chaotic `200`-Status + Multi-Bucket High-RPS A/B (`c = 512`, `10s`)

Using `/tmp/chaotic.lua` (`204`-path per-thread cycle: `198` distinct `/api/v1/s/<code>` upstream statuses `200..=400`, `/block` `204`, `/waf?q=union%20select` `403`, `2× /api/v1/delay/2`, `2× /api/v1/delay/8`):

| Metric | **Aurora Raw (Chaotic `200`-Status)** | **Aurora Full `6 Targets` (Chaotic `200`-Status)** | Delta (`Full` vs `Raw`) |
| :--- | :---: | :---: | :---: |
| **Pass 1 RPS / Requests (`10s`)** | **44,806.85** / `449,691` | **46,480.66** / `466,478` | `+3.74%` *(steal `13.59%` vs `14.62%`)* |
| **P50 / P99 / Max Latency (`ms`)** | 10.89 / 21.95 / 58.10 | 10.55 / 20.55 / 48.77 | `-0.34 ms` / `-1.40 ms` |
| **Socket Errors / `error.log`** | **`0` / empty** | **`0` / empty** | `0` |
| **RSS (`MB`)** | `64.96` | `72.04` | `+7.08 MB` |
| **Pass 1 `schedstat` (`front` / `shadow`)** | `31,178.86 ms` / `44.76 ms` | `31,540.84 ms` / `52.41 ms` | `+7.65 ms` shadow CPU over `10s` |
| **Pass 2 `perf` RPS (`10s`)** | `37,648.51` (`378,010` reqs) | `37,583.27` (`376,898` reqs) | `-0.17%` |
| **`instructions / req` (`perf`)** | `77,131.4` | `77,499.1` | **`+367.7` (`+0.48%`)** |
| **IPC / Branch-Miss / L1d-Miss** | `0.447` / `1.533%` / `11.690%` | `0.449` / `1.501%` / `11.695%` | Noise floor |
| **Context Switches (`10s`)** | `32,273` | `31,121` | `-1,152` |
| **Direct `/metrics` Scrape** | — | **`15,640 B`** (`28.06 ms` RTT, **`201` series**) *(1)* | `prom-real`: `up` (`10.44 ms`) |
| **Real Push Collectors** | — | `otelcol`: `3,846` gRPC + `6,466` HTTP (`0` refused); `statsd-dog`/`std`: `3,569`/`3,569` events (`201`/`201` series) | `0` drops |

> *(1)* `201` distinct `aurora_http_requests_total` series = `2` gateway (`204`, `403`) + `198` upstream (`200..=400`) + `1` upstream (`499` from `wrk` teardown socket close). Active histogram cumulative buckets spanned `[25,145, 551,987, 594,898, 603,309]` across `le="0.001"`, `le="0.005"`, `le="0.01"`, and `le="0.05"` (`_count = 603,309`).

### 4.3 Part C — Concurrent Scrape Storm (`SC03`) Under Chaotic `200`-Status Load

Simultaneous `8s` execution on `Aurora Full (6 Targets)` (`chaotic.lua` frontline `wrk -t4 -c512` on `:8080` + scrape storm `wrk -t2 -c16` on `:9090/metrics`):

| Plane | Measured Throughput & Latency | CPU / Payload Verification |
| :--- | :---: | :--- |
| **Frontline (`:8080`, `wrk -t4 -c512`)** | **42,125.38 RPS** (`338,165` reqs / `8s`), P50 `11.66 ms`, P99 `21.25 ms`, Max `35.71 ms`, **`0` socket errors** | `schedstat` **`front_ms = 24,597.08 ms`**, `error.log` empty. |
| **Scrape Storm (`:9090/metrics`, `wrk -t2 -c16`)** | **1,131.52 scrapes/sec** (`9,066` scrapes / `8s`), P50 `9.36 ms`, P99 `18.63 ms`, Max `34.31 ms`, **`0` socket errors** | **`17.03 MB/s`** sustained OpenMetrics read (`15,665 B` payload, `201` series), `schedstat` **`shadow_ms = 1,188.83 ms`** (`4.61%` of total worker+shadow CPU across `4` cores under `SCHED_IDLE`). |

---

## 5. Fresh `x86-64-v3` Release Assembly Audit (`HEAD` `1a2ed45`)

Emitted directly from `HEAD` `1a2ed45`:
- `RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-plugin --release --lib -- --emit=asm` -> `target/release/deps/aurora_plugin-1be8cf959407f8f8.s`
- `RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-ffi --release --lib -- --emit=asm` -> `target/release/deps/aurora_ffi.s`

| Crate / Symbol | Total Insns | `tzcnt` / `blsr` | Vector (`vmovdqa` / `vmovdqu`) | `__rust_alloc` / `fmt` | `RawVec` Cold Guards | `jmpq *%reg` / `syscall` | `lock` Insns (Path Role) |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :--- |
| **`aurora_in_flight_enter`** | `56` | `0` / `0` | `0` / `0` | **`0` / `0`** | `0` | `0` / `0` | `1` *(multi-writer fallback only; SWMR uses plain `incq 320(%rax)`)* |
| **`aurora_in_flight_leave`** | `65` | `0` / `0` | `0` / `0` | **`0` / `0`** | `0` | `0` / `0` | `1` *(multi-writer fallback only; SWMR uses plain `movq`)* |
| **`aurora_phase_log`** | `377` | `0` / `0` | `0` / `0` | **`0` / `0`** | `0` | `0` / `0` | `7` *(multi-writer fallback only; SWMR uses `cmovbl`, `cmpq`+`setae`, `shlxq`, `0` locks)* |
| **`OtlpProtoTemplate::update_and_encode`** | `984` | `2` / `2` | `0` / `0` *(scalar LE writes)* | **`0` / `0`** | `21` | `0` / `0` | `0` |
| **`OtlpJsonTemplate::format_into`** | `2,099` | `14` / `1` | `11` / `34` | **`0` / `0`** | `21` | `0` / `0` | `0` |
| **`PrometheusTemplate::format_snapshot_into`** | `3,434` | `29` / `1` | `10` / `46` | **`0` / `0`** | `32` | `0` / `0` | `0` |
| **`format_statsd_snapshot` (dispatcher)** | `69` | `0` / `0` | `0` / `0` | **`0` / `0`** | `0` | `0` / `0` | `0` |
| **`format_statsd_snapshot` (DogStatsD TLS closure)** | `7,627` | `62` / `2` | `20` / `61` | `1` / `0` *(cold TLS `DogStatsdTemplate::new`)* | `60` | `0` / `0` | `0` |
| **`format_statsd_snapshot` (Standard TLS closure)** | `7,601` | `62` / `2` | `20` / `61` | `1` / `0` *(cold TLS `StandardTemplate::new`)* | `60` | `0` / `0` | `0` |

- **Zero Hot-Path Heap Allocation or Locks on NGINX Workers**: In `aurora_phase_log`, `single_writer` (`cmpb $0, 88(%r14)`) routes worker traffic onto the lock-free `own_slot` fast path with branchless `http_status_to_slot` (`cmovbl`), branchless `cmpq` + `setae` histogram bucket offsets, `shlxq` mask bits, and `emit_telemetry_record` outlined behind `telemetry.has_subscribers()`.
- **Pre-Baked Formatters**: `OtlpProtoTemplate::update_and_encode`, `OtlpJsonTemplate::format_into`, and `PrometheusTemplate::format_snapshot_into` emit `0` `__rust_alloc` calls, `0` `core::fmt` calls, `0` indirect jump tables (`jmpq *%reg`), `0` `lock` instructions, and `0` inline `syscall` instructions; only cold `RawVec::reserve` / `grow_one` capacity guards remain for initial scratch buffer expansion, plus one-time TLS template initialization in `format_statsd_snapshot` closures.
- **Post-Standardization 6-Provider 21-Bucket Overflow Audit**: All `6` isolated providers (`prometheus_pull`, `otlp_http_proto`, `otlp_http_json`, `otlp_grpc`, `statsd_dogstatsd`, `statsd_standard`) hit **`21/21` non-zero buckets** in native nanoseconds (`<= 100_000..+Inf` gateway via compressed `16k..512k` + `brotli`/`gzip`, `<= 1_000_000..+Inf` request/upstream via `/api/v1/delay/*`), `507/507` requests (`390` upstream + `10` gateway `418`), `42,523 B` rx / `973,490 B` tx, `0` OTLP refused points, real `startTimeUnixNano > 0`, and exact `request_sum_ns == gateway_sum_ns + upstream_sum_ns` conservation (`8,154,336,655 == 550,567,182 + 7,603,769,473` ns on Prometheus Pull).
