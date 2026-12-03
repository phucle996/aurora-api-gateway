# ClickHouse HTTP Access Log Provider Comparison (`log_exporter::providers::clickhouse`)

Neutral Linux-native benchmark and multi-gateway audit of direct ClickHouse HTTP (`:8123`) access-log ingestion (`RowBinary` and `JSONEachRow`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) feeding a live **`clickhouse/clickhouse-server:24.8-alpine`** container (`/dev/shm/clickhouse`).

- **Pre-Benchmark Schema Idempotency Verification**: Sequential smoke runs confirmed Aurora's `CREATE TABLE IF NOT EXISTS default.aurora_access_logs` preserves existing tables without dropping or overwriting prior rows (`57 -> 114` rows across consecutive `row_binary` and `json` runs, `0` warnings/errors).
- **iptables Isolation**: `CH_ACCT_IN` / `CH_ACCT_OUT` filter strictly on gateway IP (`192.168.122.10`) on TCP `:8123`, isolating gateway insert traffic from localhost ClickHouse `SYSTEM FLUSH LOGS` and SQL inspection queries on `velda-obs`.

---

## 0. Native ClickHouse Access Log Support Audit

| Candidate Gateway | Native ClickHouse HTTP Export (`:8123`) | Empirical & Source/Binary Verification |
|---|---|---|
| Aurora Edge (`aurora-gateway` + `aurora-control-worker`) | **Supported (`RowBinary` & `JSONEachRow`)** | `ClickHouseLogProvider` in `providers/clickhouse/` encodes typed `RowBinary` streams (default) and `JSONEachRow` objects using `TelemetryStore` batches, auto-creating `default.aurora_access_logs` (`13` columns) via `CREATE TABLE IF NOT EXISTS` (`57 -> 114` non-clobbering existing-table append check passed with `0` errors). |
| Apache APISIX `3.21.0` | **Supported (`JSONEachRow`)** | `apisix/plugins/clickhouse-logger.lua` uses `batch-processor-manager` + `resty.http` HTTP/1.1 `POST /` (`INSERT INTO <logtable> FORMAT JSONEachRow ...`, `X-ClickHouse-User/Key/Database`) against a pre-created table; live smoke ingested `50/50` rows. |
| Kong Enterprise `3.16.0.4` (Free Mode) | **Not supported** | `kong/plugins/` contains no ClickHouse access-log plugin (`file-log`, `http-log`, `kafka-log`, `syslog`, `tcp-log`, `udp-log`, `opentelemetry` only). |
| Envoy `v1.40.2` | **Not supported** | Binary scan of `/opt/bench/envoy-1.40` confirms `0` ClickHouse access-log symbols (`envoy.access_loggers.*` covers `file`, `fluentd`, `http_grpc`, `open_telemetry`, `stats`, `stderr`, `stdout`, `tcp_grpc`, `wasm`). |
| Traefik `v3.8.0` | **Not supported** | Native `accessLog` supports local file/stdout (`common`/`json`) and OTLP (`experimental.otlpLogs`) only. |
| KrakenD CE `v3.0.6` | **Not supported** | Binary inspection confirms no ClickHouse HTTP/`Native` log exporter exists. |
| Vanilla NGINX `1.31.10` / `1.30.4` | **Not supported** | Native `ngx_http_log_module` writes only to local files or `syslog:`; `strings /usr/sbin/nginx` confirms zero ClickHouse client symbols. |

Sections 2–5 compare **Aurora Edge (`RowBinary`)**, **Aurora Edge (`JSONEachRow`)**, and **Apache APISIX `3.21.0`** (`clickhouse-logger` configured via a shared `global_rules` entry to match single-pool batching across `64`/`200` routes) on the same KVM testbed.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM, `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: WAN `:8080` (`6 ms +/- 1.5 ms`, `0.02%` loss), Origin `:8081` (`1.5 ms +/- 0.3 ms`), ClickHouse Collector `:8123` (`3 ms +/- 0.5 ms`).

| Metric | Aurora `RowBinary` (`format: row_binary`) | Aurora `JSONEachRow` (`format: json`) | APISIX `3.21.0` (`clickhouse-logger`) |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, GCC `15.2.0`, OpenSSL `3.0.15`, `libaurora_ffi.a`) + `aurora-control-worker` | Identical binary (`aurora-gateway` + `aurora-control-worker`) | `openresty` / `APISIX 3.21.0` standalone YAML data-plane (`radixtree_uri`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `4` `SCHED_IDLE` shadow runtimes (`20 ms` flush tick) | Identical worker/shadow topology (`4` workers + `4` `SCHED_IDLE` shadow runtimes) | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `keepalive: 512` |
| ClickHouse Push Configuration | `mode: "etp"`, `format: "row_binary"`, `database: "default"`, `flush_interval_ms: 100`, `max_batch_size: 8000`, `request_timeout_ms: 2000`, auto-DDL `aurora_access_logs` (`13` cols) | `mode: "etp"`, `format: "json"` (`JSONEachRow`), `database: "default"`, `flush_interval_ms: 100`, `max_batch_size: 8000`, `request_timeout_ms: 2000`, auto-DDL `aurora_access_logs` (`13` cols) | `global_rules` (`id: 1`) `clickhouse-logger`: `endpoint_addrs: ["http://192.168.122.20:8123/"]`, `user: "default"`, pre-created `apisix_access_logs` (`10` cols), `batch_max_size: 8000`, `inactive_timeout: 1`, `buffer_duration: 1`, `timeout: 3` |
| Collector Target (`velda-obs`) | `clickhouse/clickhouse-server:24.8-alpine` (`:8123` HTTP, `/dev/shm/clickhouse`, `keep_alive_timeout: 60s`), container reset clean per entry | Identical `clickhouse-server:24.8-alpine` container restarted clean per entry | Identical `clickhouse-server:24.8-alpine` container restarted clean + pre-created `apisix_access_logs` per entry |

---

## 2. Phase 1 — Baseline Raw Proxy (Logging Disabled)

Reused verbatim from the shared Phase 1 raw-proxy baseline measured on the identical `bench-clean` 2-KVM `tc netem` testbed (Aurora Edge, Apache APISIX `3.21.0`).

| Metric | Aurora Raw (`P1`) | APISIX Raw (`P1`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **50,870.5** | **41,869.3** |
| Latency P50 (`ms`) | 9.78 | 12.04 |
| Latency P90 (`ms`) | 12.93 | 15.07 |
| Latency P99 (`ms`) | 16.51 | 18.45 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | |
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

## 3. Phase 2 — Normal Production (64 Routes, Mixed Statuses, 100% ClickHouse Export)

Workload: `/tmp/wrk_p2_mix.lua` (`64` routes, `90% 200`, `4% 201`, `2% 400`, `2% 404`, `1% 429`, `1% 500`, short URI).

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora `RowBinary` | Aurora `JSONEachRow` | APISIX `3.21.0` (`JSONEachRow`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **50,596.5** (-0.5%) | **49,478.1** (-2.7%) | **28,367.0** (-32.2%) |
| Latency P50 (`ms`) | 9.82 (+0.4%) | 10.03 (+2.6%) | 17.48 (+45.2%) |
| Latency P90 (`ms`) | 12.97 (+0.3%) | 13.26 (+2.6%) | 21.27 (+41.1%) |
| Latency P99 (`ms`) | 16.50 (-0.1%) | 17.20 (+4.2%) | 44.52 (+141.3%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 82.9 (+26.6%) | 85.7 (+30.8%) | 306.9 (+27.1%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.5% / 25.0% / 17.8% | 12.0% / 25.4% / 17.3% | 42.6% / 19.7% / 14.7% |
| KVM Host CPU Steal (`%st`) | 11.99% | 11.95% | 9.88% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 128,290.3 (+2.4%) | 124,615.6 (-0.5%) | 363,323.9 (+73.8%) |
| `instructions / req` | 69,762.9 (+2.7%) | 68,674.7 (+1.1%) | 184,662.3 (+81.7%) |
| `user / kernel` insns/req | 19,860 / 51,406 | 19,503 / 50,697 | 113,058 / 61,029 |
| `IPC` (`insn / cycle`) | 0.544 | 0.551 | 0.508 |
| Kernel Cycles Share (`cycles:k %`) | 79.57% (+0.09 pp) | 78.78% (-0.70 pp) | 43.94% (-13.61 pp) |
| Branch Miss Rate (`%`) | 1.40% (+0.00 pp) | 1.39% (-0.01 pp) | 2.05% (+0.77 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.91% (-0.08 pp) | 10.93% (-0.06 pp) | 14.42% (+2.01 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.03 (+4.2%) | 4.99 (+3.5%) | 4.75 (-0.5%) |
| `epoll_wait / req` | 0.35 | 0.31 | 0.03 |
| `read / recv* / req` | 1.86 | 1.87 | 1.87 |
| `write* / send* / req` | 1.87 | 1.87 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 16 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 162 |
| `irq:softirq_entry / req` | 1.20 | 1.19 | 2.20 |

### 3.2 ClickHouse Collector Ingest & Wire Telemetry (`:8123`, Separated from `:8080`)

| Metric | Aurora `RowBinary` | Aurora `JSONEachRow` | APISIX `3.21.0` (`JSONEachRow`) |
|---|---:|---:|---:|
| **1. ClickHouse `24.8-alpine` Ingest Completeness (`Pass 1` `3 x 8s` + Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,218,592 | 1,185,298 | 682,032 |
| ClickHouse Inserted Table Rows (`SELECT count()`) | **1,220,093** | **1,186,744** | **631,457** |
| ClickHouse Insert Exceptions (`system.query_log`) | 0 | 0 | 0 |
| Ingest Ratio (`inserted_rows / completed_reqs`) | 100.12% | 100.12% | 92.58% |
| **2. Batching, Query Log & Wire Traffic (`iptables` `:8123` on `velda-obs`)** | | | |
| HTTP `INSERT` Queries (`QueryFinish`) | 241 | 244 | 94 |
| Mean Rows / `INSERT` Push | 5,062.6 | 4,863.7 | 6,717.6 |
| MergeTree `written_bytes` (`MiB`, `system.query_log`) | 164.07 | 159.58 | 84.82 |
| Mean Push Wire Size (`MiB / Push`) | 0.70 | 1.55 | 1.31 |
| Collector Wire In (`MiB`) | 168.99 | 378.61 | 123.20 |
| Collector Wire Packets In | 4,364 | 8,171 | 18,047 |
| Wire Rate (`KiB/s`) | 7,189.3 | 16,100.2 | 5,226.0 |
| Wire Bytes / Inserted Row (`B`) | 145.2 | 334.5 | 204.6 |
| Collector Wire Out ACK (`KiB`) | 371.6 | 583.4 | 966.2 |
| Background/Shadow Worker CPU (`ms`) | 400.0 | 650.0 | 0.0 |
| Gateway Error/Warn Log Lines (`Pass 1` + Warmup) | 0 | 2 | 71 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Bounded In-Flight Window Delta (`100.12%`)**: Both Aurora modes delivered lossless ingest (`0` insert exceptions): `RowBinary` wrote `1,220,093` rows (`+1,501` in-flight connections completing during the `1.5s` drain) and `JSONEachRow` wrote `1,186,744` rows (`+1,446` in-flight tail).
- **`RowBinary` vs `JSONEachRow` Wire Framing & CPU**: `RowBinary` serialized all `13` schema columns in `145.2 B/row` (`168.99 MiB` wire vs `164.07 MiB` ClickHouse internal `written_bytes`, only `+3.0%` HTTP/varint framing overhead), holding `50,596.5 RPS` (`-0.5%`), `400.0 ms` shadow CPU, `futex = 0`, and `0` error logs. Aurora `JSONEachRow` emitted `334.5 B/row` (`2.30x` `RowBinary`, `378.61 MiB`), using `650.0 ms` shadow CPU and logging `2` single-attempt `2000 ms` ETP push timeouts retried cleanly without data loss.
- **APISIX In-Worker Serialization & Queue Drops**: `APISIX` serialized its `10`-column JSON schema on NGINX worker timers (`184,662 insns/req`, `+81.7%`, `RSS 306.9 MiB`), dropping throughput `-32.2%` to `28,367.0 RPS` (`P99 44.52 ms`, `204.6 B/row` or `1.41x` Aurora `RowBinary`). Because `clickhouse-logger.lua` does not enable `set_keepalive()` on its HTTP client and caps per-worker pending buffers at `max_pending_entries: 8192`, `71` worker `[error]` discard events dropped `50,575` rows (`92.58%` ingest ratio).

---

## 4. Phase 3A — High-Volume Long-URL Multi-Route Stress (200 Routes, 10 Status Codes)

Workload: `/tmp/wrk_p3_longurl.lua` (`200` routes x `10` HTTP codes + `143 B` query string).

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora `RowBinary` | Aurora `JSONEachRow` | APISIX `3.21.0` (`JSONEachRow`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **48,769.4** (-4.1%) | **47,299.5** (-7.0%) | **25,745.3** (-38.5%) |
| Latency P50 (`ms`) | 10.12 (+3.5%) | 10.42 (+6.5%) | 19.08 (+58.5%) |
| Latency P90 (`ms`) | 13.44 (+3.9%) | 13.92 (+7.7%) | 23.44 (+55.5%) |
| Latency P99 (`ms`) | 17.30 (+4.8%) | 17.94 (+8.7%) | 55.81 (+202.5%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 83.7 (+27.8%) | 97.1 (+48.3%) | 338.9 (+40.3%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 25.5% / 17.3% | 12.4% / 25.5% / 16.9% | 45.0% / 19.6% / 12.9% |
| KVM Host CPU Steal (`%st`) | 12.07% | 11.89% | 9.49% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 128,308.3 (+2.4%) | 126,618.1 (+1.1%) | 405,663.9 (+94.0%) |
| `instructions / req` | 71,460.8 (+5.2%) | 70,918.9 (+4.4%) | 199,541.0 (+96.4%) |
| `user / kernel` insns/req | 21,777 / 51,207 | 21,859 / 50,440 | 123,814 / 64,057 |
| `IPC` (`insn / cycle`) | 0.557 | 0.560 | 0.492 |
| Kernel Cycles Share (`cycles:k %`) | 78.84% (-0.64 pp) | 78.25% (-1.23 pp) | 42.45% (-15.10 pp) |
| Branch Miss Rate (`%`) | 1.41% (+0.01 pp) | 1.39% (-0.00 pp) | 2.24% (+0.96 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.79% (-0.20 pp) | 10.70% (-0.29 pp) | 14.44% (+2.03 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.06 (+4.9%) | 5.00 (+3.6%) | 4.67 (-2.2%) |
| `epoll_wait / req` | 0.34 | 0.31 | 0.03 |
| `read / recv* / req` | 1.89 | 1.87 | 1.84 |
| `write* / send* / req` | 1.89 | 1.87 | 1.85 |
| `futex` syscalls (`6s`) | 0 | 0 | 16 |
| `mmap/munmap/brk` (`6s`) | 0 | 12 | 178 |
| `irq:softirq_entry / req` | 1.24 | 1.22 | 2.16 |

### 4.2 ClickHouse Collector Ingest & Wire Telemetry (`:8123`, Separated from `:8080`)

| Metric | Aurora `RowBinary` | Aurora `JSONEachRow` | APISIX `3.21.0` (`JSONEachRow`) |
|---|---:|---:|---:|
| **1. ClickHouse `24.8-alpine` Ingest Completeness (`Pass 1` `3 x 8s` + Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 1,177,176 | 1,136,270 | 624,190 |
| ClickHouse Inserted Table Rows (`SELECT count()`) | **1,178,681** | **1,137,777** | **585,338** |
| ClickHouse Insert Exceptions (`system.query_log`) | 0 | 0 | 0 |
| Ingest Ratio (`inserted_rows / completed_reqs`) | 100.13% | 100.13% | 93.78% |
| **2. Batching, Query Log & Wire Traffic (`iptables` `:8123` on `velda-obs`)** | | | |
| HTTP `INSERT` Queries (`QueryFinish`) | 245 | 243 | 95 |
| Mean Rows / `INSERT` Push | 4,810.9 | 4,682.2 | 6,161.5 |
| MergeTree `written_bytes` (`MiB`, `system.query_log`) | 313.62 | 302.74 | 156.00 |
| Mean Push Wire Size (`MiB / Push`) | 1.31 | 2.12 | 2.03 |
| Collector Wire In (`MiB`) | 319.81 | 514.14 | 192.79 |
| Collector Wire Packets In | 7,222 | 10,573 | 22,781 |
| Wire Rate (`KiB/s`) | 13,594.2 | 21,836.5 | 8,185.0 |
| Wire Bytes / Inserted Row (`B`) | 284.5 | 473.8 | 345.4 |
| Collector Wire Out ACK (`KiB`) | 516.8 | 706.5 | 1,206.7 |
| Background/Shadow Worker CPU (`ms`) | 440.0 | 920.0 | 0.0 |
| Gateway Error/Warn Log Lines (`Pass 1` + Warmup) | 0 | 2 | 62 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Long-URI Wire Amplification & Retry Behavior**: With `+143 B` query parameters per record, `RowBinary` transmitted `319.81 MiB` across `245` `INSERT` batches (`284.5 B/row`, `1,178,681` rows, `100.13%`, `0` timeouts/errors, `440.0 ms` shadow CPU) while sustaining `48,769.4 RPS` (`-4.1%`). Aurora `JSONEachRow` pushed `514.14 MiB` (`1.67x` `RowBinary`, `473.8 B/row`), triggering `2` single-attempt `2000 ms` ETP push timeouts recovered via retry (`100.13%` lossless ingest, `RSS 97.1 MiB`, `920.0 ms` shadow CPU).
- **APISIX Worker Pressure Under `200` Routes**: `APISIX` reached `199,541 insns/req` (`+96.4%`, `RSS 338.9 MiB`), reducing throughput `-38.5%` to `25,745.3 RPS` (`P99 55.81 ms`), emitting `345.4 B/row` (`1.21x` Aurora `RowBinary`), and logging `62` `max_pending_entries: 8192` discard errors (`93.78%` ingest ratio).

---

## 5. Phase 3B — ClickHouse Collector Blackhole (`:8123` Closed / `ECONNREFUSED`, `8s`)

`clickhouse-real` stopped and removed on `velda-obs` prior to warmup + `8s` `P3A` traffic capture.

| Metric | Aurora `RowBinary` | Aurora `JSONEachRow` | APISIX `3.21.0` (`JSONEachRow`) |
|---|---:|---:|---:|
| **1. Dataplane Stability During ClickHouse Blackhole (`:8123` `ECONNREFUSED`, `8s`)** | | | |
| Throughput (`req/s`) | **50,982.9** (P1: +0.2%, P3A: +4.5%) | **50,256.9** (P1: -1.2%, P3A: +6.3%) | **26,201.4** (P1: -37.4%, P3A: +1.8%) |
| Latency P50 (`ms`) | 9.77 (P1: -0.1%, P3A: -3.5%) | 9.91 (P1: +1.3%, P3A: -4.9%) | 18.73 (P1: +55.6%, P3A: -1.8%) |
| Latency P99 (`ms`) | 16.32 (P1: -1.2%, P3A: -5.7%) | 16.55 (P1: +0.2%, P3A: -7.7%) | 58.60 (P1: +217.6%, P3A: +5.0%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 5/5 | 8/8 |
| **2. Memory Boundedness & Retry/Error Behavior (`:8123` Closed, `8s`)** | | | |
| Process RSS (`MiB`) | 83.5 (P1: +27.5%, P3A: -0.2%) | 84.3 (P1: +28.7%, P3A: -13.2%) | 321.8 (P1: +33.2%, P3A: -5.0%) |
| ClickHouse Port Retry Packets In (`8s` window) | 0 | 0 | 32 |
| ClickHouse Port Retry Bytes In (`B`, `8s` window) | 0 | 0 | 1,920 |
| TCP RST Packets Returned (`8s` window) | 0 | 0 | 32 |
| Gateway Error/Warn Log Lines (`8s` run + warmup) | 13 | 13 | 82 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Cool-Down Guard Engagement vs Periodic Retry Timers**: `Aurora`'s ClickHouse provider has `uses_exponential_backoff() == false` (`log_exporter/providers/mod.rs`), so both `RowBinary` and `JSONEachRow` exhausted `10` consecutive failed pushes during the `2s` warmup, logged `13` `WARN` lines (`entering 30s cool-down`), and silenced downstream dialing across the `8s` capture window (`0` SYN retries, `0` RSTs, `50,982.9` / `50,256.9 RPS`, `0` socket errors, `5/5` processes alive). `APISIX` continued scheduling `1s` batch-processor retry timers during capture (`32` SYN packets / `1920 B`, `32` RSTs, `82` error lines) at `26,201.4 RPS` (`RSS 321.8 MiB`).
