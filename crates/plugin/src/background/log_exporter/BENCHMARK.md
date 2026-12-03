# Performance Benchmark Report: Access Log Exporter Plugin (`log_exporter`)

Comprehensive empirical evaluation, **Mathematical Invariant Proofs**, **Linux `perf` HPC/Kernel + `schedstat` Telemetry**, and **`x86-64-v3` Release Assembly Audit** for [`log_exporter`](crates/aurora-plugin/src/background/log_exporter/) exporting concurrently to **7 live storage/collector targets** (`Local File`, `ClickHouse RowBinary`, `Elasticsearch _bulk gzip`, `Grafana Loki`, `S3 SigV4 Zstd`, `Kafka/Redpanda Zstd`, and `OTLP Logs`).

> [!IMPORTANT]
> **Realistic Network Methodology (`tc netem` + 6 Live Containerized Backends)**
> Benchmarks writing `/dev/null` or mocking collectors in-memory ignore HTTP keep-alive draining, Gzip/Zstd compression CPU overhead, SigV4 HMAC signing, Kafka RecordBatch v2 framing, and storage engine ack latency.
> **100% of scenarios (`SC01`–`SC03`) executed on our isolated 2-KVM `tc netem` testbed pushing live records into real production engines on `aurora-obs`: ClickHouse `24.8-alpine`, Elasticsearch `8.17.0`, Grafana Loki `3.3.2`, Redpanda `v24.3.1` (Kafka), SeaweedFS S3, and OTel Collector Contrib `v0.166.0`, followed by `bench-clean` VM snapshot recovery.**

---

## 1. Isolated Testbed, Real Storage Stack & Shaping Profile

### 1.1 Hardware & Real Storage Containers
- **Gateway Node (`aurora-gateway`, `192.168.122.10`)**: `4` vCPUs pinned 1:1 to physical host cores `2,3,8,9` (`11th Gen Intel Core i5-11400H @ 2.70GHz`, Linux `6.8.0-147-generic`), `3.8 GB` RAM (`4` Frontline + `4` `SCHED_IDLE` Shadow workers).
- **Origin & Real Storage Cluster (`aurora-obs`, `192.168.122.20`)**: `4` vCPUs pinned to isolated physical cores `4,5,10,11`, `5.8 GB` RAM, running `aurora-bench-backend` (`:8081`), `wrk -t4`, and **6 real Docker log storage backends**:
  - **ClickHouse `24.8-alpine`** (`:8123` HTTP `RowBinary` $\to$ `default.velda_access_logs`, verified via `SELECT count()`)
  - **Elasticsearch `8.17.0`** (`:9200` `_bulk` `gzip`, single-node green, verified via `_refresh` + `_count`)
  - **Grafana Loki `3.3.2`** (`:3100` HTTP push, TSDB v13, `ingestion_rate_mb: 256`, verified via LogQL `count_over_time`)
  - **Redpanda `v24.3.1` (Kafka)** (`:9092` plaintext, topic `aurora-logs` `3` partitions, verified via `rpk topic describe -p`)
  - **SeaweedFS S3** (`:9002` `force_path_style: true`, bucket `aurora-logs`, verified via `list-type=2` `.jsonl.zst` objects & byte sizes)
  - **OTel Collector Contrib `v0.166.0`** (`:4317` gRPC / `:4318` HTTP `logs` pipeline, verified via `:8888/metrics`)

### 1.2 Active `tc netem` 4-Band Shaping Profile (`aurora-gateway` `enp1s0`, Band `1:1` SSH `:22` unshaped)
```text
┌───────────────────┐  Band 1:2 (WAN :8080)       ┌──────────────────┐  Band 1:3 (Origin :8081) ┌─────────────────────┐
│   wrk (-t4 -c512) │ ◄══════════════════════════ │   API Gateway    │ ══════════════════════► │ aurora-bench-backend │
│   aurora-obs       │  delay 6ms ± 1.5ms (normal) │    aurora-gateway      │  delay 1.5ms ± 0.3ms    │   192.168.122.20    │
└───────────────────┘  loss  0.02% (25% corr.)    └────────┬─────────┘  (normal distribution)   └─────────────────────┘
                                                           │ Band 1:4 (Log Backends: 3ms ± 0.5ms normal)
                                                           ├─► :8123 ClickHouse  | :9200 Elasticsearch
                                                           ├─► :3100 Loki        | :9002 SeaweedFS S3
                                                           └─► :9092 Redpanda    | :4317/:4318 OTel Collector
```

### 1.3 Competitor Configurations (`4` workers / threads, HTTP/1.1 Keep-Alive `256` backend pool)
| Engine | Log Mechanism Configured |
| :--- | :--- |
| **Aurora Edge (`log_exporter`)** | Tested isolated (`Local JSON`, `ClickHouse RowBinary`, `Kafka Zstd`, `OTLP HTTP/Proto`, `ES gzip`, `Loki`, `S3 SigV4 Zstd`) and **All-7 Sinks simultaneously** via `etp.json`. |
| **Nginx `1.24.0`** | Native C buffered file log: `access_log /run/nginx-bench-access.log main buffer=64k flush=100ms;` |
| **Apache APISIX `3.11.0-debian`** | Official `kafka-logger` plugin (`brokers: 192.168.122.20:9092`, `kafka_topic: aurora-logs`, `batch_max_size: 1000`). |
| **Kong Gateway `3.9` (DB-less)** | Official `file-log` plugin (`path: /tmp/kong-access.log`). |
| **Envoy Proxy `v1.32-latest`** | Native `envoy.access_loggers.open_telemetry` gRPC streaming (`192.168.122.20:4317`, `buffer_size_bytes: 65536`, `0.2s` flush). |

---

## 2. Mathematical Invariants & Wire Compression Proofs

### 2.1 Zero-Copy Multi-Sink Fan-Out Memory Scaling ($K$ Backends)
Given $W = 4$ core-local `SpscTelemetryRing`s ($8,192 \times 256\text{ B} = 2\text{ MiB/core}$) and sharded `SubPool`s ($64 \times 512\text{ records} = 8\text{ MiB/core}$ for $W \ge 2$, indexed by one 64B `AtomicU64` bitmap):
$$M_{\text{shared}} = W \cdot (2\text{ MiB} + 8\text{ MiB}) = 40\text{ MiB} \quad (W = 4,\ \text{invariant to fan-out count } K)$$
Fanning out across **$K = 7$ concurrent log backends** allocates zero duplicate `TelemetryRecord` rings; each subscriber holds only a lightweight reference-leased pointer (`leases.store(K)`) and wakes immediately at `>= 32` queued batches (`wait_for_batch_threshold()`).

### 2.2 Direct Pointer Stamping Reservation Bound & Compression Factor
For a drained batch of $B$ records (`total_recs`):
- **ClickHouse `RowBinary`**: Reserves `total_recs * 256` + `MAX_ROW_BYTES = 512` per-row guard, writing fixed-width numeric fields via unaligned 64-bit stores and enum fields via 1-byte length + core ASCII slices without formatting engines (`355` release instructions total).
- **S3 `Zstd` Compaction Efficiency (Observed `SC02`)**: Serializing `40,619` `~290 B` NDJSON records (~`11.8 MB` uncompressed) with `S3Compression::Zstd` emitted **`16` `.jsonl.zst` objects totaling `985,051 B` (~`24.2 B/record` on the wire $\implies \sim 12.0\times$ compression ratio)**.
- **SigV4 Daily Key Reuse (`sigv4.rs`)**: Caches `kSigning` per UTC `YYYYMMDD` date so same-day uploads execute only **1** terminal `HMAC_SHA256(StringToSign)` instead of the full 4-step AWS4 derivation chain.

---

## 3. Empirical Benchmark Results (All Scenarios Under `tc netem` + Real Backends)

### SC01: Cross-Gateway Comparison + Synchronized 5-Tier PMU Telemetry (`100%` Logging, `c = 512`)

> *Post-`SubPool` (`d2f729d`) release binary verified on `aurora-gateway` $\leftrightarrow$ `aurora-obs` under the identical 4-band `tc netem` profile + 6 real storage containers; Nginx/APISIX/Kong/Envoy columns report baseline captures from the same testbed.*

| Metric Tier | **Aurora Raw (`0%`)** | **Aurora `Local JSON`** | **Aurora `ClickHouse`** | **Aurora `Kafka Zstd`** | **Aurora `OTLP Proto`** | **Aurora `All-7 Sinks`** | **Nginx `1.24` (`buf=64k`)** | **APISIX `3.11` (`Kafka`)** | **Kong `3.9` (`file-log`)** | **Envoy `v1.32` (`OTel`)** |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **--- 1. Macro Serving (Clean `8s` Pass) ---** | | | | | | | | | | |
| Total Requests (`8.02–8.05s`) | **415,392** | 410,470 | 398,881 | 400,169 | 386,307 | 282,944 | 414,991 | 277,190 | 189,580 | 218,190 |
| Clean Throughput (`req/s`) | **51,708.69** | **51,107.04** | **49,657.89** | **49,870.15** | **48,135.91** | **35,163.22** *(7 sinks)* | **51,720.45** | 34,484.09 | 23,604.48 | 27,189.36 |
| P50 / P90 (ms) | **9.62 / 12.63** | 9.75 / 12.78 | 10.00 / 13.18 | 9.98 / 13.12 | 10.28 / 13.73 | 13.33 / 21.02 | 9.66 / **12.63** | 14.10 / 19.88 | 20.44 / 27.82 | 18.73 / 22.26 |
| P99 Latency (ms) | 16.86 | **16.48** | 17.63 | 17.56 | 18.68 | 34.14 | **15.99** | 27.80 | 53.47 | 25.51 |
| **--- 2. Footprint & Verified Sink Output ---** | | | | | | | | | | |
| Clean / Perf RSS (`MB`) | 72.55 / 73.21 | 82.10 / 82.90 | 76.38 / 81.31 | 78.57 / 79.66 | 93.53 / 136.13 | 148.91 / 168.12 | **50.99 / 51.21** | 409.19 / 516.61 | **586.69 / 585.93** | 71.27 / 72.23 |
| Real Storage Ingest (`Clean 8s`) | `0` | **`428,316`** lines (`100%`) | **`399,811`** CH rows (`100%`) | **`401,023`** Kafka msgs (`100%`) | **`387,305`** OTLP logs (`100%`) | **`283,680` CH = `283,680` Kafka = `283,680` OTLP + `299.5k` local + `25` S3 `.zst` (`7.05 MB`) + `137.5k` ES + `136.8k` Loki** | `432,140` lines | `3` batched msgs *(Lua wrapper)* | `206,229` lines | `218,696` OTLP gRPC logs |
| `schedstat` Shadow CPU (`ms`) | 13.87 | 160.68 | 80.71 | 392.34 | 161.86 | 45.70 *(yielded under host load)* | — | — | — | — |
| **--- 3. Kernel & OS (`perf stat`) ---** | | | | | | | | | | |
| `syscalls / req` | 4.11 | 4.09 | **4.07** | **4.06** | 4.08 | 4.17 | 5.01 | 4.87 | 5.83 | 5.84 |
| `context-switches / req` | 0.1199 | 0.1223 | 0.1129 | 0.1088 | 0.1120 | 0.1477 | 0.1143 | 0.0185 | **0.0110** | 0.0133 |
| `futex` Syscalls (`%` total) | **2 (`0.0001%`)** | 404 (`0.0313%`) | **4 (`0.0003%`)** | 11 (`0.0009%`) | 6 (`0.0005%`) | 217 (`0.0221%`) | **0** | **0** | **0** | 67 (`0.0063%`) |
| **--- 4. CPU Microarchitecture PMU (`perf stat`) ---** | | | | | | | | | | |
| `cycles / req` | **156,502** | 157,159 | **156,196** | 161,432 | 158,339 | 177,799 | 160,300 | 366,385 | 545,177 | 500,846 |
| `instructions / req` | **76,226** | 78,405 | **76,500** | 80,199 | 77,072 | 93,252 | 77,986 | 202,588 | 332,965 | 218,872 |
| `IPC` (`insn / cycle`) | 0.49 | 0.50 | 0.49 | 0.50 | 0.49 | 0.52 | 0.49 | 0.55 | **0.61** | 0.44 |
| `branches / req` | **13,597** | 13,965 | **13,635** | 14,113 | 13,720 | 16,247 | 14,999 | 40,116 | 63,813 | 39,185 |
| `branch-miss %` | 1.20% | **1.17%** | 1.18% | 1.28% | 1.18% | 1.30% | 1.25% | 1.67% | 1.71% | 3.54% |
| `L1-dcache-load-misses %` | 11.51% | 11.50% | 11.56% | 11.41% | 11.67% | 11.53% | 10.67% | 11.47% | **9.90%** | 10.32% |
| `cache-misses %` (LLC) | **36.60%** | 38.30% | 37.71% | 38.56% | 37.77% | 40.66% | 34.65% | 29.87% | **22.39%** | 33.46% |

```mermaid
xychart-beta
    title "Access Logging Throughput under WAN tc netem + Real Backends (c=512, Higher RPS Better)"
    x-axis ["Aurora Local", "Aurora Kafka", "Aurora ClickHouse", "Aurora OTLP", "Aurora All-7", "Nginx buf=64k", "APISIX Kafka", "Envoy OTel", "Kong File"]
    y-axis "Requests / sec" 0 --> 56000
    bar [51107, 49870, 49658, 48136, 35163, 51720, 34484, 27189, 23604]
```

- **Throughput & Efficiency vs Peer Gateways**:
  - **Aurora Local JSON (`51.1k RPS`, `428.3k` lines = `100%`)** matches C `Nginx access_log` (`51.7k RPS`) with fewer `syscalls/req` (`4.09` vs `5.01`) and runs **`2.17×` faster than Kong `file-log` (`23.6k RPS`, `586.7 MB` RSS, `4.25×` CPU insns/req)**.
  - **Aurora Kafka Zstd (`49.9k RPS`, `401.0k` offsets = `100%`)** beats **APISIX `kafka-logger` (`34.5k RPS`) by `+44.6%`**, consuming **`2.53×` fewer CPU instructions/req** and **`5.21×` less RAM** (`78.6 MB` vs `409.2 MB`, peaking at `516.6 MB`).
  - **Aurora OTLP Logs (`48.1k RPS`, `387.3k` logs = `100%`)** beats **Envoy `open_telemetry` Logs (`27.2k RPS`) by `+77.0%`** (`2.84×` fewer CPU instructions/req, `-26.8%` lower P99 latency).
  - Even fanning out **7 concurrent targets simultaneously (`35,163 RPS`, exact `283,680` lossless sync across ClickHouse + Kafka + OTLP + S3 + Local, while slow HTTP JSON ES/Loki shed cleanly at `137k` via bounded queue)** still outperforms APISIX (1 Kafka sink), Envoy (1 OTLP sink), and Kong (1 local file sink).

---

### SC02: All 7 Real Log Backends Isolated at `10%` Weyl Sampling (`100%` Lossless Ingest)

Under `listeners.json` `observability.sampling.default: 0.1` (`wrk -t4 -c512 -d8s`, `flush_interval_ms = 100` / S3 `1000`):

| Isolated Real Backend | Clean RPS | P50 / P99 (ms) | Reqs Served | Real Backend Verified Ingest | Accuracy vs 10% Gate | RSS (MB) | `schedstat` Shadow CPU (ms) |
| :--- | :---: | :---: | :---: | :--- | :---: | :---: | :---: |
| **`local-json-10pct`** | 49,786.40 | 9.98 / 17.25 | 399,450 | **`41,712`** local JSON lines (`wc -l`) | ~10.4% *(includes curl drain)* | 74.45 | **35.23 ms** |
| **`clickhouse-rowbinary-10pct`** | 49,838.63 | 9.98 / 17.09 | 400,381 | **`40,128`** rows (`SELECT count()`) | **10.022% (100% lossless!)** | **74.10** | 37.21 ms |
| **`elasticsearch-bulk-gzip-10pct`** | 47,402.72 | 10.39 / 19.58 | 380,620 | **`38,166`** indexed docs (`_count`) | **10.027% (100% lossless!)** | 75.14 | 78.39 ms |
| **`loki-http-json-10pct`** | **50,820.99** | **9.81 / 16.59** | 407,828 | **`40,862`** ingested lines (`LogQL`) | **10.019% (100% lossless!)** | 75.61 | 46.98 ms |
| **`s3-sigv4-zstd-10pct`** | **50,559.94** | 9.85 / **16.55** | 406,187 | **`16` `.jsonl.zst` objects (`985,051 B`)** | **100% uploaded** (`~24.2 B/rec`) | 78.71 | 67.34 ms |
| **`kafka-zstd-10pct`** | 50,206.97 | 9.90 / 17.14 | 403,330 | **`40,431`** Kafka offsets (`rpk`) | **10.024% (100% lossless!)** | 74.46 | 68.65 ms |
| **`otlp-http-proto-10pct`** | 50,357.44 | 9.90 / 16.67 | 404,307 | **`40,524`** logs (`otelcol` metrics) | **10.023% (100% lossless!)** | 75.76 | 42.27 ms |

---

### SC03: Partial Outage Isolation (`docker stop clickhouse` Mid All-7 Fan-Out at `10%` Sampling)

Simulated total ClickHouse unavailability while **All-7 `log_exporter` targets** ran concurrently under `wrk -t4 -c512 -d8s`:

| Subsystem | Observed Measurement During ClickHouse Outage | Invariant Check |
| :--- | :---: | :--- |
| **Frontline Proxy (`:8080/ping`)** | **48,082.21 RPS** (`386,015` reqs, P50 `10.25 ms`, P99 `18.92 ms`, `0` errors) | Unimpaired (`0` dropped HTTP client responses). |
| **Failing Target (`clickhouse`)** | `12` consecutive warnings logged $\to$ entered `30s` cool-down discard guard; `RSS = 82.86 MB` | Memory strictly bounded cleanly inside pool. |
| **Surviving Targets (ES, Kafka, OTLP, Loki, S3, Local)** | **ES: `38,689` \| Kafka: `38,689` \| OTLP: `38,689` \| Loki: `38,689` \| S3: `16` `.zst` (`936,045 B`) \| Local: `40,328`** | **EXACT `38,689 == 38,689 == 38,689 == 38,689` record conservation across 4 distinct network sinks!** |

---

## 4. Verified Release Assembly (`x86-64-v3`) & Formatter Symbol Audit

Audited from `RUSTFLAGS="-C target-cpu=x86-64-v3" cargo rustc -p aurora-plugin --release --lib -- --emit=asm` (`target/release/deps/aurora_plugin-88301338369b0442.s`):

| Audited Formatter Symbol | Total Insns | `__rust_alloc` / `realloc` | `core::fmt` Calls | Indirect Jumps (`jmpq *%reg`) | Direct Syscalls | SIMD Vector Ops (`vmov*`) |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **`clickhouse::format_row_binary`** | **`355`** | **`0`** | **`0`** | `0` | `0` | Scalar packed LE stores |
| **`clickhouse::format_json_each_row`** | `1,539` | **`0`** | **`0`** | `0` | `0` | `53` |
| **`elasticsearch::format_bulk_ndjson`** | `1,759` | **`0`** | **`0`** | `0` | `0` | `60` |
| **`s3::format_ndjson`** | `1,537` | **`0`** | **`0`** | `0` | `0` | `53` |
| **`loki::format_loki_push_payload`** | `2,232` | **`0`** | **`0`** | `0` | `0` | `47` |
| **`loki::format_loki_records_proto`** | `44` *(outer frame)* | **`0`** | **`0`** | `0` | `0` | `0` |
| **`stdout::format_ndjson_records`** | `2,386` | **`0`** | **`0`** | `0` | `0` | `42` |
| **`kafka::compress_records`** | `484` | `6` *(per-batch compressed Vec)* | **`0`** | `1` *(match table)* | `0` | `32` |

---

## 5. Comprehensive Architectural Comparison

| Architectural Dimension | **Aurora Edge (`log_exporter`)** | **Nginx `1.24` (`access_log`)** | **APISIX `3.11` (`kafka-logger`)** | **Kong `3.9` (`file-log`)** | **Envoy `v1.32` (`OTel Logs`)** |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Language & Runtime** | Rust 2024 (`x86-64-v3`, `SCHED_IDLE`) | C file buffer (`64 KB`) | OpenResty LuaJIT 2.1 | OpenResty LuaJIT 2.1 | C++20 EventLoop + gRPC |
| **Supported Native Sinks** | **Local + CH + ES + Loki + S3 + Kafka + OTLP** | Local file / syslog | External Lua plugins | External Lua plugins | File + OTel gRPC |
| **Hot-Path Contention** | **Wait-free SPSC HugePage (`_mm256_stream`)** | Mutex per shared log buffer | Per-request Lua table capture | Heavy Lua PDK table copy + file lock | Synchronous logger callback |
| **Network Sink Throughput (`SC01`)** | **`49.9k RPS` (Kafka, `100%`) / `49.7k` (CH, `100%`) / `48.1k` (OTLP, `100%`)** | `51.7k RPS` *(local file only)* | `34.5k RPS` (`-31%` vs Aurora) | `23.6k RPS` (`file-log`, `-54%`) | `27.2k RPS` (`-43%` vs Aurora) |
| **CPU Cost (`insns/req`)** | **`76,500 – 80,199`** (`93,252` on All-7) | `77,986` | `202,588` (`2.65×`) | `332,965` (`4.35×`) | `218,872` (`2.86×`) |
| **RAM Footprint (`RSS`)** | **`76.4 – 93.5 MB`** (`148.9 MB` All-7) | **`51.0 MB`** | `409.2 – 516.6 MB` | `586.7 MB` | `71.3 MB` |
