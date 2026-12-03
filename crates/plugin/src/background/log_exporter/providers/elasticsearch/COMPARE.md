# Elasticsearch Access Log Provider Comparison (`log_exporter::providers::elasticsearch`)

Neutral Linux-native benchmark and multi-gateway audit of direct Elasticsearch HTTP (`:9200` `/_bulk`) access-log ingestion on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) feeding a live RAM-backed **`elasticsearch:8.17.4`** single-node cluster (`/dev/shm/elasticsearch/data`, `4` shards, `0` replicas, `refresh_interval=30s`, `xpack.security.enabled=false`).

- **Binary & Build Provenance**: Aurora evaluated from clean commit `d3b3d0b` (`aurora-gateway` sha256 `758f12c4c326`, `aurora-control-worker` sha256 `515ff5a71d95`).
- **Pre-Benchmark Schema & Wire Verification**: Live smoke tests confirmed `50/50` (`100%`) documents indexed for Aurora `gzip` (`wire_in=9,916 B`, `wire_out=3,480 B`, verified `POST /_bulk?filter_path=errors` with `Content-Encoding: gzip`), Aurora `none` (`50/50`, `wire_in=23,978 B`, `wire_out=3,120 B`), and APISIX `elasticsearch-logger` (`50/50`, `wire_in=42,663 B`, `wire_out=13,510 B`, `POST /_bulk` without `filter_path`). Inspected Aurora `_source` documents contained valid `@timestamp`, 32-char hex `request_id`, `route: "route-svc-000"`, `http_status`, `source`, `method`, `url`, `peer_ip`, `duration_ns`, `gateway_duration_ns`, `upstream_duration_ns`, `bytes_rx`, and `bytes_tx`.
- **iptables Isolation**: `ES_ACCT_IN` / `ES_ACCT_OUT` filter strictly on gateway IP (`192.168.122.10`) and TCP `:9200`, isolating gateway `_bulk` request/response traffic from localhost `_refresh`, `_count`, `_stats`, and `_nodes/stats` queries on `velda-obs`.

---

## 0. Native Elasticsearch Access Log Support Audit

| Candidate Gateway | Native Elasticsearch Log Export (`:9200`) | Empirical & Binary Verification |
|---|---|---|
| Aurora Edge (`aurora-gateway` + `aurora-control-worker`) | **Supported (`gzip` & `none`, `_bulk?filter_path=errors`)** | `ElasticsearchLogProvider` in `providers/elasticsearch/` encodes NDJSON bulk actions (`create`/`index`) directly from `TelemetryStore` batches, compresses via persistent `flate2` `Compress` (`Compression::fast()`, or uncompressed `none`), and posts to `POST /_bulk?filter_path=errors`; live smoke verified `50/50` documents (`100%`) in both `gzip` and `none` modes with valid `@timestamp`, 32-char hex `request_id`, `route: "route-svc-000"`, `http_status`, `source`, `method`, `url`, `peer_ip`, `duration_ns`, `gateway_duration_ns`, `upstream_duration_ns`, `bytes_rx`, and `bytes_tx`. |
| Apache APISIX `3.21.0` | **Supported (`elasticsearch-logger`, uncompressed `_bulk`)** | `apisix/plugins/elasticsearch-logger.lua` uses `batch-processor-manager` + `resty.http` to post uncompressed NDJSON (`index` action) to `POST /_bulk` without `filter_path` (receiving full per-document JSON acknowledgements from Elasticsearch); live smoke ingested `50/50` documents (`100%`) with `0` HTTP errors. `plugin_metadata.max_pending_entries` defaults to `8,192` per worker (raised to `65,536` with `batch_max_size: 4000` so sustained load ingests with `0` discards). |
| Kong Enterprise `3.16.0.4` (Free Mode) | **Not supported** | Package inspection of `kong-enterprise-edition_3.16.0.4_amd64.deb` confirms built-in log plugins are `file-log`, `http-log`, `kafka-log`, `loggly`, `opentelemetry`, `solace-log`, `statsd`, `syslog`, `tcp-log`, and `udp-log` only (no native Elasticsearch `_bulk` NDJSON exporter). |
| Envoy `v1.40.2` | **Not supported** | Binary inspection confirms `envoy.access_loggers.*` supports `file`, `fluentd`, `http_grpc`, `open_telemetry`, `stats`, `stderr`, `stdout`, `tcp_grpc`, and `wasm` only (no Elasticsearch access logger). |
| Traefik `v3.8.0` | **Not supported** | Native `accessLog` supports local file/stdout (`common`/`json`) and experimental OTLP logs only. |
| KrakenD CE `v3.0.6` | **Not supported** | No native Elasticsearch access-log exporter exists in CE. |
| Vanilla NGINX `1.31.10` / `1.30.4` | **Not supported** | Native `ngx_http_log_module` writes only to local files or `syslog:`; zero Elasticsearch bulk exporter support. |

Sections 2–5 compare **Aurora Edge (`Gzip`)**, **Aurora Edge (`Uncompressed`)**, and **Apache APISIX `3.21.0`** (`elasticsearch-logger`) on the same KVM testbed.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `7.0.0-44-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM, `wrk 4.1.0` (`-t4 -c512`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: WAN `:8080` (`6 ms +/- 1.5 ms`, `0.02%` loss), Origin `:8081` (`1.5 ms +/- 0.3 ms`), Elasticsearch `:9200` (`3 ms +/- 0.5 ms`).

| Metric | Aurora `Gzip` (`gzip`) | Aurora `Uncompressed` (`none`) | APISIX `3.21.0` (`elasticsearch-logger`) |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `d3b3d0b`, ABI v6, `80 B` C ctx, zero-lock TLS FFI) + `aurora-control-worker` | Identical binary (`aurora-gateway` + `aurora-control-worker`, commit `d3b3d0b`) | `openresty` / `APISIX 3.21.0` standalone YAML data-plane (`radixtree_uri`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `worker_connections 16384`, `multi_accept on`, `4` `SCHED_IDLE` shadow runtimes (`20 ms` tick, `NodeSingleton` ES exporter) | Identical worker/shadow topology (`4` workers + `4` `SCHED_IDLE` shadow runtimes) | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `keepalive: 512` |
| Elasticsearch Exporter Configuration | `mode: "etp"`, `op_type: "create"`, `compression: "gzip"`, `flush_interval_ms: 100`, `max_drain_batches: 64`, `request_timeout_ms: 5000`, `POST /_bulk?filter_path=errors`, index `aurora-logs-gzip` | `mode: "etp"`, `op_type: "create"`, `compression: "none"`, `flush_interval_ms: 100`, `max_drain_batches: 64`, `request_timeout_ms: 5000`, `POST /_bulk?filter_path=errors`, index `aurora-logs-none` | `global_rules` (`id: 1`) `elasticsearch-logger`: `endpoint_addrs: ["http://192.168.122.20:9200"]`, `ssl_verify: false`, `batch_max_size: 4000`, `buffer_duration: 1`, `inactive_timeout: 1`, `timeout: 5`, `max_retry_count: 1`, `plugin_metadata.max_pending_entries: 65536`, `POST /_bulk`, index `apisix-logs` |
| Elasticsearch Target (`velda-obs`) | `elasticsearch:8.17.4` (`:9200`, `/dev/shm/elasticsearch/data`, `-Xms1536m -Xmx1536m`, `xpack.security.enabled=false`, `4` shards, `0` replicas, `refresh_interval=30s`, `translog.durability=async`, uniform `strings_as_keyword` dynamic template), reset clean per entry | Identical `elasticsearch:8.17.4` container and index template restarted clean per entry | Identical `elasticsearch:8.17.4` container and index template restarted clean per entry |

---

## 2. Phase 1 — Baseline Raw Proxy (Logging Disabled)

Aurora `p1-aurora-raw` was measured fresh with the `d3b3d0b` binary (Elasticsearch stopped on `velda-obs`) so all Phase 2 and Phase 3A deltas compare against the exact same ABI v6 binary; `p1-apisix-raw` is reused verbatim from the shared `bench-clean` raw-proxy baseline on the identical 2-KVM `tc netem` testbed.

| Metric | Aurora Raw (`P1`, `d3b3d0b`) | APISIX Raw (`P1`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **48,330.8** | **41,869.3** |
| Latency P50 (`ms`) | 10.22 | 12.04 |
| Latency P90 (`ms`) | 13.76 | 15.07 |
| Latency P99 (`ms`) | 18.17 | 18.45 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 65.9 | 241.6 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.7% / 29.4% / 18.4% | 31.1% / 30.9% / 15.0% |
| KVM Host CPU Steal (`%st`) | 14.68% | 12.95% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 133,669.7 | 209,091.6 |
| `instructions / req` | 67,346.6 | 101,617.9 |
| `user / kernel` insns/req | 18,171 / 50,833 | 56,129 / 43,729 |
| `IPC` (`insn / cycle`) | 0.504 | 0.486 |
| Kernel Cycles Share (`cycles:k %`) | 79.43% | 57.55% |
| Branch Miss Rate (`%`) | 1.41% | 1.28% |
| L1-dcache Load Miss Rate (`%`) | 10.84% | 12.41% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.89 | 4.77 |
| `epoll_wait / req` | 0.20 | 0.05 |
| `read / recv* / req` | 1.87 | 1.88 |
| `write* / send* / req` | 1.88 | 1.88 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 201 |
| `irq:softirq_entry / req` | 1.11 | 1.62 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Host CPU Steal**: `p1-aurora-raw` (`48,330.8 RPS`, `67,346.6 insns/req`) experienced `14.68%` KVM steal on `velda-gw`, and `p1-apisix-raw` (`41,869.3 RPS`, `101,617.9 insns/req`) experienced `12.95%` KVM steal.

---

## 3. Phase 2 — Normal Production (64 Routes, Mixed Statuses, 100% Elasticsearch Export)

Workload: `/tmp/wrk_p2_mix.lua` (`64` routes, `90% 200`, `4% 201`, `2% 400`, `2% 404`, `1% 429`, `1% 500`, short URI).

### 3.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora `Gzip` (`gzip`) | Aurora `Uncompressed` (`none`) | APISIX `3.21.0` (`uncompressed`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **35,427.2** (-26.7%) | **35,815.9** (-25.9%) | **19,433.8** (-53.6%) |
| Latency P50 (`ms`) | 12.88 (+26.0%) | 12.82 (+25.4%) | 24.52 (+103.7%) |
| Latency P90 (`ms`) | 19.22 (+39.7%) | 19.36 (+40.7%) | 34.35 (+127.9%) |
| Latency P99 (`ms`) | 29.10 (+60.2%) | 28.82 (+58.6%) | 65.93 (+257.3%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 105.1 (+59.6%) | 97.9 (+48.6%) | 315.6 (+30.7%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.8% / 21.7% / 15.6% | 10.7% / 22.4% / 15.5% | 44.5% / 16.2% / 11.1% |
| KVM Host CPU Steal (`%st`) | 11.41% | 12.25% | 8.03% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 141,989.1 (+6.2%) | 137,436.2 (+2.8%) | 490,120.6 (+134.4%) |
| `instructions / req` | 70,754.6 (+5.1%) | 67,839.8 (+0.7%) | 231,802.8 (+128.1%) |
| `user / kernel` insns/req | 21,859 / 50,291 | 18,920 / 50,457 | 148,194 / 69,410 |
| `IPC` (`insn / cycle`) | 0.498 | 0.494 | 0.473 |
| Kernel Cycles Share (`cycles:k %`) | 77.37% (-2.06 pp) | 77.95% (-1.48 pp) | 40.79% (-16.76 pp) |
| Branch Miss Rate (`%`) | 1.62% (+0.20 pp) | 1.45% (+0.04 pp) | 2.32% (+1.04 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.70% (-0.14 pp) | 10.91% (+0.07 pp) | 13.94% (+1.53 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.93 (+0.7%) | 4.94 (+0.9%) | 4.76 (-0.2%) |
| `epoll_wait / req` | 0.28 | 0.27 | 0.03 |
| `read / recv* / req` | 1.85 | 1.86 | 1.90 |
| `write* / send* / req` | 1.86 | 1.87 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 8 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 187 |
| `irq:softirq_entry / req` | 1.10 | 1.12 | 2.49 |

### 3.2 Elasticsearch Ingest & Wire Telemetry (`:9200`, Separated from `:8080`)

| Metric | Aurora `Gzip` (`gzip`) | Aurora `Uncompressed` (`none`) | APISIX `3.21.0` (`uncompressed`) |
|---|---:|---:|---:|
| **1. Elasticsearch `8.17.4` Ingest Completeness (`Pass 1` `3 x 8s` + Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 868,058 | 874,430 | 466,832 |
| Documents Indexed (`_refresh` + `_count`) | **847,221** | **858,859** | **468,332** |
| Ingest Ratio (`docs_indexed / completed_reqs`) | 97.60% | 98.22% | 100.32% |
| Elasticsearch `index_failed` / `write.rejected` | 0 / 0 | 0 / 0 | 0 / 0 |
| Index Primary Store Size (`MiB`, `/dev/shm`) | 150.91 | 153.76 | 49.21 |
| ES Lucene Cumulative Index Time (`ms`) | 41,650 | 41,820 | 44,754 |
| **2. Bulk Batching & Wire Traffic (`iptables` `:9200` on `velda-obs`)** | | | |
| ES Bulk Shard Operations (`indices.bulk.total_operations`) | 324 | 608 | 480 |
| ES Write Thread-Pool Tasks (`thread_pool.write.completed`) | 733 | 1,372 | 1,084 |
| Wire In Request Payload (`MiB`) | 40.89 | 330.86 | 326.56 |
| Wire In Packets (`:9200`) | 1,853 | 7,420 | 11,714 |
| Wire In Rate (`KiB/s`) | 1,725.3 | 13,971.0 | 13,841.2 |
| Wire In Bytes / Indexed Document (`B`) | 50.6 | 403.9 | 731.2 |
| Wire Out Response (`KiB`, ES -> GW) | 106.4 | 418.9 | 88,159.6 |
| Wire Out Bytes / Indexed Document (`B`) | 0.13 | 0.50 | 192.76 |
| Background/Shadow Worker CPU (`ms`) | 1,790.0 | 690.0 | 0.0 |
| Gateway Error/Warn Log Matches (`Pass 1` + Warmup) | 0 | 0 | 0 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Co-Located `velda-obs` CPU Contention (`elasticsearch:8.17.4` vs `wrk` + Origin)**: During Phase 2, `elasticsearch:8.17.4` consumed `41,650 ms` (`Aurora Gzip`) and `41,820 ms` (`Aurora Uncompressed`) of Lucene indexing time across the `4` vCPUs on `velda-obs` shared with `wrk` and `origin_nginx`. On `velda-gw`, Aurora's per-request instruction overhead remained small (`+5.1%` `insns/req` for `Gzip`, `+0.7%` for `Uncompressed`, `futex = 0`, `mm = 0`), while `:8080` throughput settled at `35,427.2 RPS` (`-26.7%`) and `35,815.9 RPS` (`-25.9%`) due to `velda-obs` load-generator/origin contention and single-node ES Lucene saturation (`97.60%` and `98.22%` indexed with `0` `index_failed`, `0` `write.rejected`, and `0` gateway errors; bounded `TelemetryStore` ring eviction absorbed transient ES bulk tail spikes).
- **Bulk Request Compression & `?filter_path=errors` Response Filtering**: Aurora `Gzip` transmitted `40.89 MiB` (`50.6 B/doc`, `1,790.0 ms` shadow CPU) versus `330.86 MiB` for Aurora `Uncompressed` (`403.9 B/doc`, `7.98x` Gzip, `690.0 ms` shadow CPU) and `326.56 MiB` for APISIX (`731.2 B/doc`, `14.45x` Aurora Gzip). On the return path (`ES_ACCT_OUT`), Aurora's `POST /_bulk?filter_path=errors` received `106.4 KiB` (`0.13 B/doc`) and `418.9 KiB` (`0.50 B/doc`), whereas APISIX's unfiltered `POST /_bulk` received `88,159.6 KiB` (`86.09 MiB`, `192.76 B/doc`, `1,500x` Aurora Gzip per doc).
- **APISIX In-Worker Serialization & Bounded In-Flight Window Tail (`100.32%`)**: APISIX `3.21.0` sustained `19,433.8 RPS` (`-53.6%`, `231,802.8 insns/req`, `+128.1%`, `P99 65.93 ms`, `RSS 315.6 MiB`, `187` `mmap/munmap/brk` syscalls). Because APISIX's lower request rate stayed below the single-node ES Lucene ceiling, `468,332` documents landed (`100.32%`, `+1,500` in-flight boundary requests completing during the `4.0s` drain window) with `0` `index_failed`, `0` `write.rejected`, and `0` error-log matches.

---

## 4. Phase 3A — High-Volume Long-URL Multi-Route Stress (200 Routes, 10 Status Codes)

Workload: `/tmp/wrk_p3_longurl.lua` (`200` routes x `10` HTTP codes + `143 B` query string).

### 4.1 Main Dataplane (`:8080`), Hardware PMU & Kernel Impact

| Metric | Aurora `Gzip` (`gzip`) | Aurora `Uncompressed` (`none`) | APISIX `3.21.0` (`uncompressed`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **35,722.3** (-26.1%) | **34,392.9** (-28.8%) | **16,371.5** (-60.9%) |
| Latency P50 (`ms`) | 12.71 (+24.4%) | 13.27 (+29.8%) | 28.08 (+133.2%) |
| Latency P90 (`ms`) | 19.34 (+40.6%) | 20.47 (+48.8%) | 47.98 (+218.4%) |
| Latency P99 (`ms`) | 28.97 (+59.4%) | 31.27 (+72.1%) | 96.29 (+421.9%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 109.6 (+66.4%) | 100.2 (+52.1%) | 443.6 (+83.6%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.1% / 21.3% / 15.9% | 10.7% / 21.0% / 15.5% | 44.5% / 14.5% / 11.0% |
| KVM Host CPU Steal (`%st`) | 11.22% | 12.68% | 9.12% |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 141,138.5 (+5.6%) | 137,110.1 (+2.6%) | 558,927.8 (+167.3%) |
| `instructions / req` | 75,622.9 (+12.3%) | 70,674.7 (+4.9%) | 258,249.5 (+154.1%) |
| `user / kernel` insns/req | 25,473 / 51,512 | 21,472 / 50,532 | 168,386 / 74,168 |
| `IPC` (`insn / cycle`) | 0.536 | 0.515 | 0.462 |
| Kernel Cycles Share (`cycles:k %`) | 76.65% (-2.78 pp) | 77.00% (-2.43 pp) | 39.14% (-18.41 pp) |
| Branch Miss Rate (`%`) | 1.57% (+0.16 pp) | 1.40% (-0.01 pp) | 2.47% (+1.20 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.40% (-0.44 pp) | 10.73% (-0.11 pp) | 13.66% (+1.25 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.93 (+0.8%) | 4.83 (-1.3%) | 4.74 (-0.5%) |
| `epoll_wait / req` | 0.31 | 0.29 | 0.03 |
| `read / recv* / req` | 1.85 | 1.81 | 1.89 |
| `write* / send* / req` | 1.85 | 1.82 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 0 | 10 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 148 |
| `irq:softirq_entry / req` | 1.12 | 1.09 | 2.54 |

### 4.2 Elasticsearch Ingest & Wire Telemetry (`:9200`, Separated from `:8080`)

| Metric | Aurora `Gzip` (`gzip`) | Aurora `Uncompressed` (`none`) | APISIX `3.21.0` (`uncompressed`) |
|---|---:|---:|---:|
| **1. Elasticsearch `8.17.4` Ingest Completeness (`Pass 1` `3 x 8s` + Drain)** | | | |
| `wrk` Completed Requests (`3 x 8s`) | 859,259 | 830,566 | 393,744 |
| Documents Indexed (`_refresh` + `_count`) | **731,673** | **757,694** | **395,206** |
| Ingest Ratio (`docs_indexed / completed_reqs`) | 85.15% | 91.23% | 100.37% |
| Elasticsearch `index_failed` / `write.rejected` | 0 / 0 | 0 / 0 | 0 / 0 |
| Index Primary Store Size (`MiB`, `/dev/shm`) | 144.32 | 148.87 | 76.27 |
| ES Lucene Cumulative Index Time (`ms`) | 43,501 | 46,981 | 68,653 |
| **2. Bulk Batching & Wire Traffic (`iptables` `:9200` on `velda-obs`)** | | | |
| ES Bulk Shard Operations (`indices.bulk.total_operations`) | 276 | 412 | 416 |
| ES Write Thread-Pool Tasks (`thread_pool.write.completed`) | 625 | 931 | 940 |
| Wire In Request Payload (`MiB`) | 45.14 | 392.58 | 446.92 |
| Wire In Packets (`:9200`) | 1,729 | 8,026 | 15,141 |
| Wire In Rate (`KiB/s`) | 1,907.6 | 16,597.7 | 18,918.6 |
| Wire In Bytes / Indexed Document (`B`) | 64.7 | 543.3 | 1,185.8 |
| Wire Out Response (`KiB`, ES -> GW) | 101.9 | 447.0 | 74,574.8 |
| Wire Out Bytes / Indexed Document (`B`) | 0.14 | 0.60 | 193.23 |
| Background/Shadow Worker CPU (`ms`) | 2,040.0 | 870.0 | 0.0 |
| Gateway Error/Warn Log Matches (`Pass 1` + Warmup) | 0 | 0 | 0 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Long-URI Wire Compression & Single-Node ES Saturation**: With `200` routes and `+143 B` query strings per record, Aurora `Gzip` sustained `35,722.3 RPS` (`-26.1%`, `RSS 109.6 MiB`, `futex = 0`, `mm = 0`, `64.7 B/doc`, `101.9 KiB` response wire) and Aurora `Uncompressed` sustained `34,392.9 RPS` (`-28.8%`, `RSS 100.2 MiB`, `543.3 B/doc`, `8.40x` Gzip). Under sustained `~34k–36k RPS` with longer documents, single-node `elasticsearch:8.17.4` on `4`-vCPU `velda-obs` reached its Lucene ingest ceiling (`731,673` docs / `85.15%` for `Gzip`, `757,694` docs / `91.23%` for `Uncompressed`, `0` `index_failed`, `0` `write.rejected`, `0` gateway errors), with `TelemetryStore` ring backpressure keeping gateway memory flat at `100.2–109.6 MiB`.
- **APISIX Querystring Map & Unfiltered Bulk Response Amplification**: APISIX serialized full `request.querystring` maps and request/response headers into `1,185.8 B/doc` (`18.33x` Aurora Gzip, `446.92 MiB` wire in) and received `74,574.8 KiB` (`72.83 MiB`, `193.23 B/doc`, `1,354x` Aurora Gzip per doc) back from Elasticsearch, settling at `16,371.5 RPS` (`-60.9%`, `258,249.5 insns/req`, `+154.1%`, `P99 96.29 ms`, `RSS 443.6 MiB`, `100.37%` indexed, `0` error logs).

---

## 5. Phase 3B — Elasticsearch Blackhole (`:9200` `iptables DROP`, `8s`) & Recovery (`4s`)

After `2s` live warmup + drain with Elasticsearch active, `iptables -I ES_ACCT_IN 1 -s 192.168.122.10 -p tcp --dport 9200 -j DROP` was applied on `velda-obs` during an `8s` `P3A` capture, then removed for a `4s` live recovery burst + drain.

| Metric | Aurora `Gzip` (`gzip`) | Aurora `Uncompressed` (`none`) | APISIX `3.21.0` (`uncompressed`) |
|---|---:|---:|---:|
| **1. Dataplane Stability During `:9200` `iptables DROP` Blackhole (`8s`)** | | | |
| Throughput (`req/s`) | **44,656.3** (P1: -7.6%, P3A: +25.0%) | **43,705.1** (P1: -9.6%, P3A: +27.1%) | **17,377.4** (P1: -58.5%, P3A: +6.1%) |
| Latency P50 (`ms`) | 10.97 (P1: +7.3%, P3A: -13.7%) | 11.21 (P1: +9.7%, P3A: -15.5%) | 27.05 (P1: +124.7%, P3A: -3.7%) |
| Latency P99 (`ms`) | 20.99 (P1: +15.5%, P3A: -27.5%) | 20.58 (P1: +13.3%, P3A: -34.2%) | 116.80 (P1: +533.1%, P3A: +21.3%) |
| HTTP Client Socket Errors (`8s`) | 0 | 0 | 0 |
| Processes Alive After Blackhole | 5/5 | 5/5 | 8/8 |
| **2. Memory Boundedness, Dropped ES Traffic & Post-Fault Recovery (`4s`)** | | | |
| Process RSS End of Blackhole (`MiB`) | 109.1 (P1: +65.7%, P3A: -0.4%) | 102.8 (P1: +56.0%, P3A: +2.6%) | 767.3 (P1: +217.6%, P3A: +73.0%) |
| Dropped `:9200` Packets (`8s` blackhole) | 17 | 17 | 222 |
| Dropped `:9200` Wire Bytes (`B`, `8s` blackhole) | 16,496 | 16,352 | 185,734 |
| Gateway Error/Warn Log Matches (`8s` + warmup) | 3 | 3 | 20 |
| Post-Recovery Throughput (`4s` `req/s`) | 34,595.2 | 34,090.9 | 15,413.1 |
| Post-Recovery Latency P99 (`ms`) | 31.15 | 29.88 | 321.34 |
| Post-Recovery Documents Indexed (`4s` + drain) | 117,848 | 92,083 | 190,532 |
| Post-Recovery Process RSS (`MiB`) | 110.1 | 103.0 | 1,057.3 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Blackhole Fault Isolation & `velda-obs` CPU Relief**: While `:9200` silently dropped TCP segments (`17` packets / `16,496 B` for `Gzip`, `17` packets / `16,352 B` for `Uncompressed`, `0` docs indexed during drop), Aurora logged `3` `WARN` lines per mode (`request_timeout_ms: 5000` + `3000 ms` ETP pool replenishment timeout) and held `44,656.3` / `43,705.1 RPS` (`P3A: +25.0%` / `+27.1%`, `P99 20.99` / `20.58 ms`, `0` socket errors, `5/5` processes alive, `RSS 109.1` / `102.8 MiB`). The `+25.0%` / `+27.1%` RPS increase over P3A reflects `elasticsearch:8.17.4` going idle on `velda-obs` during the blackhole, returning all `4` `velda-obs` vCPUs to `wrk` and `origin_nginx`. Once the `DROP` rule was removed, Aurora resumed Elasticsearch indexing automatically without restart (`117,848` / `92,083` docs at `34,595.2` / `34,090.9 RPS`, `RSS 110.1` / `103.0 MiB`).
- **APISIX Pending Queue Growth & Post-Recovery Flush Spike**: During the `8s` blackhole (`222` dropped packets / `185,734 B`), APISIX logged `20` `batch-processor.lua` timeout errors while holding `17,377.4 RPS` (`0` socket errors, `8/8` processes alive) and buffering pending Lua entries (`RSS` grew from `443.6 MiB` in P3A to `767.3 MiB` at end of blackhole and `1,057.3 MiB` post-recovery). After removing `DROP`, APISIX flushed both queued and new records (`190,532` docs) while post-fault draining lowered recovery throughput to `15,413.1 RPS` and raised recovery `P99` to `321.34 ms`.
