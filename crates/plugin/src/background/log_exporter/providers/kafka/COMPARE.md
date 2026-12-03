# Kafka Access Log Provider Comparison (`log_exporter::providers::kafka`)

Neutral Linux-native benchmark and multi-gateway audit of direct Kafka (`:9092`) access-log ingestion on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) feeding a live RAM-backed **`redpanda:v24.3.1`** broker (`/dev/shm/redpanda`, `4` partitions per topic, `acks=1`).

- **Binary & Build Provenance**: Aurora evaluated from clean commit `6f3b50c` (`aurora-gateway` + `aurora-control-worker`).
- **Pre-Benchmark Schema & Topic Verification**: Live smoke tests confirmed Aurora auto-topic creation (`26/26` records on `aurora-auto-smoke`), 4-partition round-robin (`51/51` records on `aurora-logs` binary and `aurora-json` JSON with valid JSON + `"route":"route-svc-000"`), APISIX `kafka-logger` (`4` batched JSON-array Kafka messages on `apisix-logs`), and Kong Enterprise `3.16.0.4` Free Mode `kafka-log` (`51/51` records on `kong-logs`).
- **iptables Isolation**: `KAFKA_ACCT_IN` / `KAFKA_ACCT_OUT` filter strictly on gateway IP (`192.168.122.10`) and TCP `:9092`, isolating gateway `Produce`/`Metadata` traffic from localhost `rpk` and `:9644/metrics` queries on `velda-obs`.

---

## 0. Native Kafka Access Log Support Audit

| Candidate Gateway | Native Kafka Log Export (`:9092`) | Empirical & Binary Verification |
|---|---|---|
| Aurora Edge (`aurora-gateway` + `aurora-control-worker`) | **Supported (`binary` & `json`, `zstd`/`gzip`/`none`)** | `KafkaLogProvider` in `providers/kafka/` speaks Kafka `Metadata` v1 (`allow_auto_topic_creation=true`) and `Produce` v7 (`RecordBatch` `magic=2`, CRC32-C, Zstd/Gzip/uncompressed) across `TelemetryStore` batches; smoke verified auto-topic creation (`26/26` on `aurora-auto-smoke`) and 4-partition round-robin (`51/51` on `aurora-logs` and `aurora-json`, valid JSON with `"route":"route-svc-000"`). |
| Apache APISIX `3.21.0` | **Supported (`kafka-logger`, JSON array batching)** | `apisix/plugins/kafka-logger.lua` uses `batch-processor-manager` + `resty.kafka.producer` (`Produce` v0/v1/v2, uncompressed). Because each batch-processor flush encodes a single JSON array `[{...}, ...]` as one Kafka message, `batch_max_size: 8000` (`~3.72 MiB`) and `batch_max_size: 500` + `producer_batch_size: 1048576` (`~1.15–1.37 MiB`) exceeded Redpanda's default `1 MiB` `max.message.bytes` (`MESSAGE_TOO_LARGE`, `0%` ingested); `batch_max_size: 200` + `producer_batch_size: 458752` stays within the `1 MiB` limit. |
| Kong Enterprise `3.16.0.4` (Free Mode) | **Supported (`kafka-log`, JSON + `lz4`/`gzip`/`snappy`/`none`)** | `kong/plugins/kafka-log` is permitted in Free Mode (`READ ONLY` notice only) using `resty.kafka.producer` (`new_kafka_async_producer: true`, `compression_type: lz4`, `producer_async_flush_timeout: 100`); live smoke ingested `51/51` records across 4 partitions. |
| Envoy `v1.40.2` | **Not supported** | Binary inspection confirms `envoy.access_loggers.*` supports `file`, `fluentd`, `http_grpc`, `open_telemetry`, `stats`, `stderr`, `stdout`, `tcp_grpc`, and `wasm` only (no Kafka access logger). |
| Traefik `v3.8.0` | **Not supported** | Native `accessLog` supports local file/stdout (`common`/`json`) and experimental OTLP logs only. |
| KrakenD CE `v3.0.6` | **Not supported** | No native Kafka access-log exporter exists in CE. |
| Vanilla NGINX `1.31.10` / `1.30.4` | **Not supported** | Native `ngx_http_log_module` writes only to local files or `syslog:`; zero Kafka producer symbols. |

Sections 2–5 compare **Aurora Edge (`Binary` + `Zstd`)**, **Aurora Edge (`JSON` + `Zstd`)**, **Apache APISIX `3.21.0`** (`kafka-logger`), and **Kong Enterprise `3.16.0.4`** (Free Mode, `kafka-log` + `LZ4`) on the same KVM testbed.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM, `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: WAN `:8080` (`6 ms +/- 1.5 ms`, `0.02%` loss), Origin `:8081` (`1.5 ms +/- 0.3 ms`), Kafka Broker `:9092` (`3 ms +/- 0.5 ms`).

| Metric | Aurora `Binary` (`zstd`) | Aurora `JSON` (`zstd`) | APISIX `3.21.0` (`kafka-logger`) | Kong `3.16.0.4` (`kafka-log` `lz4`) |
|---|---:|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, `libaurora_ffi.a`) + `aurora-control-worker` | Identical binary (`aurora-gateway` + `aurora-control-worker`) | `openresty` / `APISIX 3.21.0` standalone YAML data-plane (`radixtree_uri`) | `Kong Enterprise 3.16.0.4` Free Mode (`DB-less`, `traditional_compatible` router) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `4` `SCHED_IDLE` shadow runtimes (`20 ms` tick) | Identical worker/shadow topology (`4` workers + `4` `SCHED_IDLE` shadow runtimes) | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `keepalive: 512` | `KONG_NGINX_WORKER_PROCESSES=4`, `CPU_AFFINITY=auto`, `reuseport`, `WORKER_CONNECTIONS=16384`, `KEEPALIVE_POOL_SIZE=512`, `MEM_CACHE_SIZE=256m` |
| Kafka Producer Configuration | `mode: "etp"`, `format: "binary"`, `compression: "zstd"`, `acks: "leader"`, `partitioner: "round_robin"`, `flush_interval_ms: 100`, `max_batch_size: 8000`, `request_timeout_ms: 2000`, `metadata_refresh_ms: 300000`, topic `aurora-logs` | `mode: "etp"`, `format: "json"`, `compression: "zstd"`, `acks: "leader"`, `partitioner: "round_robin"`, `flush_interval_ms: 100`, `max_batch_size: 8000`, `request_timeout_ms: 2000`, `metadata_refresh_ms: 300000`, topic `aurora-json` | `global_rules` (`id: 1`) `kafka-logger`: `producer_type: "async"`, `required_acks: 1`, `batch_max_size: 200`, `producer_batch_num: 200`, `producer_batch_size: 458752`, `producer_max_buffering: 50000`, `producer_time_linger: 1`, `buffer_duration: 1`, `timeout: 3`, topic `apisix-logs` | Global `kafka-log`: `producer_async: true`, `new_kafka_async_producer: true`, `compression_type: "lz4"`, `producer_request_acks: 1`, `producer_async_flush_timeout: 100`, `producer_request_limits_messages_per_request: 8000`, `producer_async_buffering_limits_messages_in_memory: 50000`, `timeout: 3000`, topic `kong-logs` |
| Broker Target (`velda-obs`) | `redpanda:v24.3.1` (`:9092`, `/dev/shm/redpanda`, `4` partitions `-p 4 -r 1`), container reset clean per entry | Identical `redpanda:v24.3.1` container restarted clean per entry (`4` partitions) | Identical `redpanda:v24.3.1` container restarted clean per entry (`4` partitions) | Identical `redpanda:v24.3.1` container restarted clean per entry (`4` partitions) |

---

## 2. Phase 1 — Baseline Raw Proxy (Logging Disabled)

Reused verbatim from the shared Phase 1 raw-proxy baseline measured on the identical `bench-clean` 2-KVM `tc netem` testbed (`p1-aurora-raw`, `p1-apisix-raw`, `p1-kong-raw`).

| Metric | Aurora Raw (`P1`) | APISIX Raw (`P1`) | Kong Raw (`P1`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **50,870.5** | **41,869.3** | **35,091.4** |
| Latency P50 (`ms`) | 9.78 | 12.04 | 14.22 |
| Latency P90 (`ms`) | 12.93 | 15.07 | 18.24 |
| Latency P99 (`ms`) | 16.51 | 18.45 | 24.52 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 65.5 | 241.6 | 1,450.0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.5% / 27.3% / 18.5% | 31.1% / 30.9% / 15.0% | 37.2% / 26.2% / 15.4% |
| KVM Host CPU Steal (`%st`) | 13.15% | 12.95% | 11.69% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 125,255.7 | 209,091.6 | 270,902.2 |
| `instructions / req` | 67,935.7 | 101,617.9 | 126,458.0 |
| `user / kernel` insns/req | 18,478 / 50,999 | 56,129 / 43,729 | 78,354 / 45,398 |
| `IPC` (`insn / cycle`) | 0.542 | 0.486 | 0.467 |
| Kernel Cycles Share (`cycles:k %`) | 79.48% | 57.55% | 48.59% |
| Branch Miss Rate (`%`) | 1.40% | 1.28% | 1.75% |
| L1-dcache Load Miss Rate (`%`) | 10.99% | 12.41% | 12.61% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.83 | 4.77 | 4.39 |
| `epoll_wait / req` | 0.28 | 0.05 | 0.03 |
| `read / recv* / req` | 1.81 | 1.88 | 1.73 |
| `write* / send* / req` | 1.82 | 1.88 | 1.73 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 201 | 1 |
| `irq:softirq_entry / req` | 1.18 | 1.62 | 1.67 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Host CPU Steal**: `p1-aurora-raw` experienced `13.15%` KVM steal, `p1-apisix-raw` experienced `12.95%` KVM steal, and `p1-kong-raw` experienced `11.69%` KVM steal.

---

## 3. Phase 2 — Normal Production (64 Routes, Mixed Statuses, 100% Kafka Export)

Workload: `/tmp/wrk_p2_mix.lua` (`64` routes, `90% 200`, `4% 201`, `2% 400`, `2% 404`, `1% 429`, `1% 500`, short URI).

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora `Binary` (`zstd`) | Aurora `JSON` (`zstd`) | APISIX `3.21.0` (`JSON`) | Kong `3.16.0.4` (`JSON+lz4`) |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | |
| Throughput (`req/s`) | **46,572.5** (-8.4%) | **44,679.7** (-12.2%) | **22,429.7** (-46.4%) | **11,696.7** (-66.7%) |
| Latency P50 (`ms`) | 10.52 (+7.6%) | 10.99 (+12.4%) | 22.19 (+84.3%) | 37.99 (+167.2%) |
| Latency P90 (`ms`) | 14.37 (+11.1%) | 14.91 (+15.3%) | 27.14 (+80.1%) | 68.75 (+276.9%) |
| Latency P99 (`ms`) | 19.89 (+20.5%) | 20.37 (+23.4%) | 41.78 (+126.4%) | 224.19 (+814.3%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 87.5 (+33.7%) | 92.1 (+40.6%) | 485.8 (+101.1%) | 1,547.3 (+6.7%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.8% / 26.4% / 17.0% | 14.4% / 28.7% / 17.2% | 44.1% / 18.3% / 12.1% | 64.3% / 9.6% / 8.8% |
| KVM Host CPU Steal (`%st`) | 13.89% | 13.48% | 9.05% | 5.77% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 141,893.4 (+13.3%) | 142,606.1 (+13.9%) | 441,765.3 (+111.3%) | 929,508.7 (+243.1%) |
| `instructions / req` | 70,704.5 (+4.1%) | 72,255.6 (+6.4%) | 223,066.3 (+119.5%) | 505,782.5 (+300.0%) |
| `user / kernel` insns/req | 21,190 / 51,181 | 22,851 / 50,949 | 143,911 / 66,576 | 381,382 / 82,174 |
| `IPC` (`insn / cycle`) | 0.498 | 0.507 | 0.505 | 0.544 |
| Kernel Cycles Share (`cycles:k %`) | 77.31% (-2.17 pp) | 76.40% (-3.08 pp) | 42.90% (-14.65 pp) | 26.95% (-21.64 pp) |
| Branch Miss Rate (`%`) | 1.43% (+0.03 pp) | 1.49% (+0.09 pp) | 2.09% (+0.81 pp) | 1.92% (+0.17 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.90% (-0.09 pp) | 10.90% (-0.09 pp) | 13.09% (+0.68 pp) | 10.60% (-2.01 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.91 (+1.8%) | 4.89 (+1.4%) | 4.65 (-2.4%) | 4.88 (+11.3%) |
| `epoll_wait / req` | 0.19 | 0.20 | 0.03 | 0.02 |
| `read / recv* / req` | 1.88 | 1.87 | 1.83 | 1.88 |
| `write* / send* / req` | 1.89 | 1.87 | 1.83 | 1.88 |
| `futex` syscalls (`6s`) | 0 | 0 | 18 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 2,451 | 421 |
| `irq:softirq_entry / req` | 1.07 | 1.13 | 2.34 | 3.34 |

### 3.2 Kafka Broker Ingest & Wire Telemetry (`:9092`, Separated from `:8080`)

| Metric | Aurora `Binary` (`zstd`) | Aurora `JSON` (`zstd`) | APISIX `3.21.0` (`JSON`) | Kong `3.16.0.4` (`JSON+lz4`) |
|---|---:|---:|---:|---:|
| **1. Redpanda `v24.3.1` Ingest Completeness (`Pass 1` `3 x 8s` + Drain)** | | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,134,424 | 1,076,352 | 532,015 | 278,203 |
| Access Log Entries Ingested (Unpacked) | **1,135,935** | **1,077,792** | **416,563** | **279,732** |
| Kafka Messages / `Record` Offsets (`rpk` HW) | 1,135,935 | 1,077,792 | 2,085 | 279,732 |
| Redpanda `Produce` Handler Errors | 0 | 0 | 0 | 0 |
| Ingest Ratio (`ingested_entries / completed_reqs`) | 100.13% | 100.13% | 78.30% | 100.55% |
| **2. Produce RPC Batching, Broker Storage & Wire Traffic (`iptables` `:9092` on `velda-obs`)** | | | | |
| Kafka `Produce` RPCs (`vectorized_kafka_handler`) | 244 | 243 | 521 | 855 |
| Mean Log Entries / `Produce` RPC | 4,655.5 | 4,435.4 | 799.5 | 327.2 |
| Broker Partition Storage Delta (`MiB`) | 32.23 | 42.54 | 275.85 | 35.48 |
| Mean `Produce` Wire Size (`KiB / RPC`) | 135.6 | 180.1 | 543.4 | 45.2 |
| Broker Wire In (`MiB`) | 32.32 | 42.75 | 276.48 | 37.71 |
| Broker Wire Packets In | 1,365 | 1,548 | 8,818 | 11,622 |
| Wire Rate (`KiB/s`) | 1,371.1 | 1,817.0 | 11,762.3 | 1,604.5 |
| Wire Bytes / Ingested Log Entry (`B`) | 29.8 | 41.6 | 696.0 | 141.4 |
| Broker Wire Out ACK (`KiB`) | 106.6 | 117.4 | 493.7 | 576.5 |
| Background/Shadow Worker CPU (`ms`) | 750.0 | 1,650.0 | 0.0 | 0.0 |
| Gateway Error/Warn Log Matches (`Pass 1` + Warmup) | 0 | 0 | 0 | 0 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Bounded In-Flight Window Tail (`>100%` Ratio)**: Aurora `Binary` (`46,572.5 RPS`, `-8.4%`), Aurora `JSON` (`44,679.7 RPS`, `-12.2%`), and Kong `JSON+lz4` (`11,696.7 RPS`, `-66.7%`) each delivered `100.13%–100.55%` of Pass 1 completed requests (`+1,511`, `+1,440`, and `+1,529` records respectively) because in-flight requests open across the `obs0`/`obs1` capture boundaries completed during the `1.5s` drain window, with `0` Redpanda produce errors and `0` gateway error-log matches.
- **Wire Compression & RecordBatch Framing**: Aurora `Binary (Zstd)` transmitted `32.32 MiB` across `244` `Produce` RPCs (`29.8 B/row`, `750.0 ms` shadow CPU, `futex = 0`, `mm = 0`), while Aurora `JSON (Zstd)` transmitted `42.75 MiB` (`41.6 B/row`, `1.39x` Binary, `1,650.0 ms` shadow CPU). Kong `JSON+lz4` transmitted `37.71 MiB` (`141.4 B/row`, `4.74x` Aurora Binary) across `855` RPCs (`505,782 insns/req`, `+300.0%`, `P99 224.19 ms`).
- **APISIX Two-Stage Timer Pipeline & Uncompressed JSON Array Framing**: APISIX `kafka-logger` packs `200` log entries into each uncompressed JSON array Kafka message (`2,085` Kafka messages containing `416,563` unpacked entries, `696.0 B/row` or `23.33x` Aurora Binary, `276.48 MiB` wire in, `2,451` `mmap/munmap/brk` syscalls, `RSS 485.8 MiB`). Throughput settled at `22,429.7 RPS` (`-46.4%`); `78.30%` of completed requests landed in Redpanda within the `2.5s` post-Pass-1 drain window with `0` error-log matches and `0` Redpanda produce errors, reflecting the two `1s` timer stages (`buffer_duration: 1` + `producer_time_linger: 1`) queuing remaining batches in worker memory. (An earlier run with `batch_max_size: 8000` / `producer_batch_size: 1048576` triggered `MESSAGE_TOO_LARGE` at `1.31–3.72 MiB` per `Produce` request against Redpanda's default `1 MiB` `max.message.bytes`.)

---

## 4. Phase 3A — High-Volume Long-URL Multi-Route Stress (200 Routes, 10 Status Codes)

Workload: `/tmp/wrk_p3_longurl.lua` (`200` routes x `10` HTTP codes + `143 B` query string).

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora `Binary` (`zstd`) | Aurora `JSON` (`zstd`) | APISIX `3.21.0` (`JSON`) | Kong `3.16.0.4` (`JSON+lz4`) |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | |
| Throughput (`req/s`) | **42,032.1** (-17.4%) | **43,316.1** (-14.9%) | **19,265.2** (-54.0%) | **10,949.2** (-68.8%) |
| Latency P50 (`ms`) | 11.66 (+19.2%) | 11.30 (+15.5%) | 25.53 (+112.0%) | 42.30 (+197.5%) |
| Latency P90 (`ms`) | 15.91 (+23.0%) | 15.40 (+19.1%) | 31.91 (+111.7%) | 64.29 (+252.5%) |
| Latency P99 (`ms`) | 21.53 (+30.4%) | 20.60 (+24.8%) | 60.99 (+230.6%) | 180.12 (+634.6%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 87.9 (+34.2%) | 87.2 (+33.2%) | 658.9 (+172.8%) | 1,537.1 (+6.0%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.5% / 27.7% / 16.2% | 15.3% / 29.2% / 17.7% | 46.4% / 16.7% / 11.9% | 60.1% / 10.3% / 10.4% |
| KVM Host CPU Steal (`%st`) | 15.75% | 13.69% | 8.32% | 6.83% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 145,074.9 (+15.8%) | 142,520.4 (+13.8%) | 483,566.5 (+131.3%) | 884,960.6 (+226.7%) |
| `instructions / req` | 73,134.3 (+7.7%) | 75,849.7 (+11.6%) | 249,968.5 (+146.0%) | 449,610.4 (+255.5%) |
| `user / kernel` insns/req | 23,485 / 50,765 | 26,565 / 50,721 | 163,824 / 69,903 | 331,437 / 84,086 |
| `IPC` (`insn / cycle`) | 0.504 | 0.532 | 0.517 | 0.508 |
| Kernel Cycles Share (`cycles:k %`) | 76.61% (-2.87 pp) | 75.56% (-3.92 pp) | 40.98% (-16.57 pp) | 29.30% (-19.29 pp) |
| Branch Miss Rate (`%`) | 1.48% (+0.08 pp) | 1.47% (+0.07 pp) | 2.15% (+0.87 pp) | 2.12% (+0.37 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.72% (-0.27 pp) | 10.57% (-0.42 pp) | 12.76% (+0.36 pp) | 10.84% (-1.77 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.86 (+0.8%) | 4.88 (+1.1%) | 4.74 (-0.6%) | 4.83 (+10.1%) |
| `epoll_wait / req` | 0.21 | 0.20 | 0.03 | 0.02 |
| `read / recv* / req` | 1.86 | 1.87 | 1.86 | 1.86 |
| `write* / send* / req` | 1.86 | 1.87 | 1.86 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 2 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 2,226 | 419 |
| `irq:softirq_entry / req` | 1.13 | 1.13 | 2.50 | 3.17 |

### 4.2 Kafka Broker Ingest & Wire Telemetry (`:9092`, Separated from `:8080`)

| Metric | Aurora `Binary` (`zstd`) | Aurora `JSON` (`zstd`) | APISIX `3.21.0` (`JSON`) | Kong `3.16.0.4` (`JSON+lz4`) |
|---|---:|---:|---:|---:|
| **1. Redpanda `v24.3.1` Ingest Completeness (`Pass 1` `3 x 8s` + Drain)** | | | | |
| `wrk` Completed Requests (`3 x 8s`) | 990,090 | 1,045,051 | 470,183 | 267,143 |
| Access Log Entries Ingested (Unpacked) | **991,607** | **1,046,568** | **352,776** | **268,666** |
| Kafka Messages / `Record` Offsets (`rpk` HW) | 991,607 | 1,046,568 | 1,766 | 268,666 |
| Redpanda `Produce` Handler Errors | 0 | 0 | 0 | 0 |
| Ingest Ratio (`ingested_entries / completed_reqs`) | 100.15% | 100.15% | 75.03% | 100.57% |
| **2. Produce RPC Batching, Broker Storage & Wire Traffic (`iptables` `:9092` on `velda-obs`)** | | | | |
| Kafka `Produce` RPCs (`vectorized_kafka_handler`) | 244 | 244 | 717 | 794 |
| Mean Log Entries / `Produce` RPC | 4,064.0 | 4,289.2 | 492.0 | 338.4 |
| Broker Partition Storage Delta (`MiB`) | 34.09 | 46.61 | 385.99 | 49.83 |
| Mean `Produce` Wire Size (`KiB / RPC`) | 143.8 | 196.2 | 552.4 | 68.4 |
| Broker Wire In (`MiB`) | 34.27 | 46.75 | 386.76 | 53.00 |
| Broker Wire Packets In | 1,245 | 1,174 | 10,722 | 14,199 |
| Wire Rate (`KiB/s`) | 1,457.8 | 1,988.9 | 16,406.1 | 2,247.3 |
| Wire Bytes / Ingested Log Entry (`B`) | 36.2 | 46.8 | 1,149.6 | 206.9 |
| Broker Wire Out ACK (`KiB`) | 100.7 | 98.6 | 608.9 | 718.2 |
| Background/Shadow Worker CPU (`ms`) | 1,060.0 | 2,090.0 | 0.0 | 0.0 |
| Gateway Error/Warn Log Matches (`Pass 1` + Warmup) | 0 | 0 | 0 | 0 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Long-URI & High-Cardinality Scaling**: With `200` routes and `+143 B` query parameters per record, Aurora `Binary (Zstd)` sustained `42,032.1 RPS` (`-17.4%`, `RSS 87.9 MiB`, `futex = 0`, `mm = 0`, `36.2 B/row`, `100.15%` ingest), and Aurora `JSON (Zstd)` sustained `43,316.1 RPS` (`-14.9%`, `RSS 87.2 MiB`, `46.8 B/row`, `1.29x` Binary, `100.15%` ingest). Host CPU steal on `velda-gw` was `15.75%` for Aurora `Binary` vs `13.69%` for Aurora `JSON`, accounting for the small inter-run RPS variance between the two Aurora formats.
- **Peer Amplification Under Long Query Strings**: Kong `JSON+lz4` serialized full request `querystring` maps and `200`-route metadata into `206.9 B/row` (`5.71x` Aurora Binary, `100.57%` ingest) at `10,949.2 RPS` (`-68.8%`, `P99 180.12 ms`, `RSS 1,537.1 MiB`). APISIX `JSON` amplified to `1,149.6 B/row` (`31.73x` Aurora Binary, `386.76 MiB` wire in across `717` RPCs) at `19,265.2 RPS` (`-54.0%`, `RSS 658.9 MiB`, `2,226` alloc syscalls, `75.03%` landed within `2.5s` drain, `0` error logs).

---

## 5. Phase 3B — Kafka Broker Blackhole (`:9092` `iptables DROP`, `8s`) & Recovery (`4s`)

After `2s` live warmup + drain with Redpanda active, `iptables -I KAFKA_ACCT_IN 1 -s 192.168.122.10 -p tcp --dport 9092 -j DROP` was applied on `velda-obs` during an `8s` `P3A` capture, then removed for a `4s` live recovery burst + drain.

| Metric | Aurora `Binary` (`zstd`) | Aurora `JSON` (`zstd`) | APISIX `3.21.0` (`JSON`) | Kong `3.16.0.4` (`JSON+lz4`) |
|---|---:|---:|---:|---:|
| **1. Dataplane Stability During `:9092` `iptables DROP` Blackhole (`8s`)** | | | | |
| Throughput (`req/s`) | **44,327.7** (P1: -12.9%, P3A: +5.5%) | **44,946.4** (P1: -11.6%, P3A: +3.8%) | **19,139.8** (P1: -54.3%, P3A: -0.7%) | **13,158.4** (P1: -62.5%, P3A: +20.2%) |
| Latency P50 (`ms`) | 11.07 (P1: +13.2%, P3A: -5.1%) | 10.93 (P1: +11.8%, P3A: -3.3%) | 25.58 (P1: +112.5%, P3A: +0.2%) | 36.11 (P1: +153.9%, P3A: -14.6%) |
| Latency P99 (`ms`) | 20.67 (P1: +25.2%, P3A: -4.0%) | 20.14 (P1: +22.0%, P3A: -2.2%) | 75.64 (P1: +310.0%, P3A: +24.0%) | 104.20 (P1: +325.0%, P3A: -42.1%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 5/5 | 8/8 | 5/5 |
| **2. Memory Boundedness, Dropped Broker Traffic & Post-Fault Recovery (`4s`)** | | | | |
| Process RSS End of Blackhole (`MiB`) | 96.6 (P1: +47.6%, P3A: +10.0%) | 96.4 (P1: +47.1%, P3A: +10.5%) | 553.9 (P1: +129.3%, P3A: -15.9%) | 1,621.5 (P1: +11.8%, P3A: +5.5%) |
| Dropped `:9092` Packets (`8s` blackhole) | 19 | 19 | 63 | 112 |
| Dropped `:9092` Wire Bytes (`B`, `8s` blackhole) | 24,244 | 24,244 | 220,692 | 6,720 |
| Gateway Error/Warn Log Matches (`8s` + warmup) | 1 | 1 | 8 | 0 |
| Post-Recovery Throughput (`4s` `req/s`) | 44,127.3 | 44,756.2 | 11,652.3 | 9,781.9 |
| Post-Recovery Latency P99 (`ms`) | 19.85 | 19.20 | 98.11 | 246.16 |
| Post-Recovery Log Entries Delivered (`4s` + drain) | 207,379 | 206,377 | 77,289 | 145,736 |
| Post-Recovery Process RSS (`MiB`) | 98.1 | 98.1 | 613.9 | 1,966.0 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Blackhole Timeout Isolation & Automatic Recovery**: Because `:9092` silently dropped TCP segments (`iptables -j DROP`), Aurora's `2000 ms` `request_timeout_ms` / `3000 ms` ETP connect timeout logged `1` `WARN` line per mode while holding `44,327.7` / `44,946.4 RPS` (`0` socket errors, `5/5` processes alive, `RSS 96.6` / `96.4 MiB`). Once the `DROP` rule was removed, Aurora resumed Kafka delivery immediately without restart (`207,379` / `206,377` records at `44,127.3` / `44,756.2 RPS`, `RSS 98.1` / `98.1 MiB`).
- **APISIX & Kong Buffering Under Blackhole + Recovery Drain**: During the `8s` blackhole, APISIX logged `8` `producer.lua` timeout errors (`2` pre-rule in-flight Kafka messages landed at the `DROP` boundary), and after recovery delivered `77,289` entries while post-blackhole queue draining lowered recovery dataplane throughput from `19,139.8` to `11,652.3 RPS` (`RSS 553.9 -> 613.9 MiB`). Kong held `0` error logs during the `8s` blackhole (`ringbuffer` absorbed records up to `50,000` messages), growing `RSS` from `1,621.5 MiB` to `1,966.0 MiB` and delivering `145,736` records upon recovery (`9,781.9 RPS`, `P99 246.16 ms`).
