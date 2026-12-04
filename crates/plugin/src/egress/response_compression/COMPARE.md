# Response Compression Comparison (`response_compression` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `response_compression` egress plugin (commit `c0c35da`, Stage-HEAD `wants_response_body` gating + `zstd`/`br`/`gzip`/`deflate` codecs + RFC 9110 `Vary`/`ETag`/`Accept-Ranges`/`no-transform` compliance) against Vanilla NGINX `1.31.10` (`ngx_http_gzip_filter_module`) and Apache APISIX `3.21.0` (`gzip`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`response_compression`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML `gzip` plugin) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `/api/v1/json4k` (`4,096 B` JSON) `192,595.2 RPS` (`803.94 MB/s`); `/api/v1/img4k.png` (`4,096 B` binary PNG) `205,441.1 RPS` (`846.78 MB/s`).
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0`, and gateway processes were cleanly stopped and restarted between every plugin and candidate. All `11` benchmark entries recorded `0` socket errors and `0` non-2xx responses.

---

## 0. Native Response Compression Capability Audit

| Metric | Aurora Edge (`response_compression`) | Vanilla NGINX `1.31.10` (`ngx_http_gzip`) | Apache APISIX `3.21.0` (`gzip`) |
|---|---:|---:|---:|
| Supported Codecs (Verified on `velda-gw`) | Native `zstd` (optional precompiled `zstd_dict`), `br` (Brotli), `gzip`, and `deflate` with RFC 9110 `Accept-Encoding` quality negotiation | `gzip` only (`nginx -V` & `/usr/lib/nginx/modules` confirm no Brotli or Zstandard module) | `gzip` only via `resty.apisix.response.set_gzip`; `brotli.lua` fails `require("brotli")` (missing `lua-resty-brotli`); no `zstd` plugin |
| RFC 9110 `Vary`, `ETag` & `Accept-Ranges` Hygiene | Preserves existing `Vary` tokens (appends `Accept-Encoding`), weakens strong `ETag: "v1"` -> `W/"v1"`, strips `Accept-Ranges` | Appends `Vary: Accept-Encoding` preserving upstream `Vary: Origin`, weakens `ETag: "v1"` -> `W/"v1"`, strips `Accept-Ranges` | Appends `Vary: Accept-Encoding` preserving upstream `Vary: Origin`, weakens `ETag: "v1"` -> `W/"v1"`, strips `Accept-Ranges` |
| `Cache-Control: no-transform` Enforcement | Enforced unconditionally in Stage-HEAD `wants_response_body` (skips buffering & leaves payload untouched) | Bypassed when `gzip_proxied any` is configured (requires omitting `any` and avoiding `no-transform` flag) | Not checked in `gzip.lua` (compresses `Cache-Control: no-transform` responses) |
| Non-Compressible MIME Fast-Skip | Stage-HEAD `wants_response_body` returns `false` on non-matching `Content-Type` (`image/png`), bypassing `STAGE_BODY` buffering completely | `ngx_http_gzip_header_filter` skips body filter on non-matching `gzip_types` | `gzip.lua` `header_filter` skips `set_gzip` on non-matching `types` |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll]`, `OpenSSL 3.0.13 30 Jan 2024`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal). Cumulative session `tc -s qdisc` confirmed `0` drops on `netem 30:` (`54,833,367` pkts) and `0.0143%` emulated loss drops on `netem 20:` (`8,933 / 62,589,959` pkts).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU using split `cycles:k,cycles:u,instructions:k,instructions:u,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`response_compression`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` (`ngx_http_gzip_filter_module`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`gzip`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| Compression Policy Config | `algorithms: ["zstd", "br", "gzip", "deflate"]`, `min_length_bytes: 256`, `gzip_level: 6`, `zstd_level: 3`, `brotli_level: 4`, `content_types: ["application/json", "text/"]` | `gzip on; gzip_comp_level 6; gzip_min_length 256; gzip_proxied any; gzip_types application/json text/plain; gzip_vary on;` | `gzip: { types: ["application/json"], min_length: 256, comp_level: 6, http_version: 1.1, vary: true }` |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0`: `/api/v1/json4k` (`4,096 B` REST JSON + `ETag: "v1"`, `Accept-Ranges: bytes`, `Vary: Origin`, standalone `192,595.2 RPS`), `/api/v1/json4k-notransform`, `/api/v1/img4k.png` (`4,096 B` binary PNG, `205,441.1 RPS`) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Codec Decompression, Header Hygiene & Fast-Skip Probes

Executed from `velda-obs` against `velda-gw:8080` via raw HTTP/1.1 TCP client verifying exact byte-for-byte decompression (`gzip`, `zstd -d`, `libbrotlidec`, `zlib`), header mutations (`Vary`, `ETag`, `Accept-Ranges`), and bypass rules (`Cache-Control: no-transform`, `image/png`).

| Metric | Aurora Edge (`response_compression`) | Vanilla NGINX `1.31.10` (`gzip`) | Apache APISIX `3.21.0` (`gzip`) |
|---|---:|---:|---:|
| **1. Codec Wire Verification, Decompression & Header Hygiene (`4,096 B` Origin Payloads)** |  |  |  |
| **P0.1** `Accept-Encoding: gzip` (`/api/v1/json4k`) | `Content-Encoding: gzip`, `405 B` (`10.1x`), decompressed exact match (`4,096 B`), `Vary: Origin, Accept-Encoding`, `ETag: W/"v1"`, `Accept-Ranges` stripped | `Content-Encoding: gzip`, `428 B` (`9.6x`), decompressed exact match (`4,096 B`), `Vary: Accept-Encoding, Origin`, `ETag: W/"v1"`, `Accept-Ranges` stripped | `Content-Encoding: gzip`, `428 B` (`9.6x`), decompressed exact match (`4,096 B`), `Vary: Origin, Accept-Encoding`, `ETag: W/"v1"`, `Accept-Ranges` stripped |
| **P0.2** `Accept-Encoding: zstd` (`/api/v1/json4k`) | `Content-Encoding: zstd`, `344 B` (`11.9x`), `zstd -d` exact match (`4,096 B`), `Vary: Origin, Accept-Encoding`, `ETag: W/"v1"`, `Accept-Ranges` stripped | N/S | N/S |
| **P0.3** `Accept-Encoding: br` (`/api/v1/json4k`) | `Content-Encoding: br`, `340 B` (`12.0x`), `libbrotlidec` exact match (`4,096 B`), `Vary: Origin, Accept-Encoding`, `ETag: W/"v1"`, `Accept-Ranges` stripped | N/S | N/S (`brotli.lua` missing `lua-resty-brotli`) |
| **P0.4** `Accept-Encoding: deflate` (`/api/v1/json4k`) | `Content-Encoding: deflate`, `387 B` (`10.6x`), `zlib` exact match (`4,096 B`), `Vary: Origin, Accept-Encoding`, `ETag: W/"v1"`, `Accept-Ranges` stripped | N/S | N/S |
| **P0.5** `Cache-Control: no-transform` (`/api/v1/json4k-notransform`, `Accept-Encoding: gzip, br, zstd`) | Uncompressed (`4096 B`, no `Content-Encoding`, `ETag: "v1"` preserved) | Compressed (`Content-Encoding: gzip`, `428 B`; `gzip_proxied any` overrides `no-transform`) | Compressed (`Content-Encoding: gzip`, `428 B`; `gzip.lua` ignores `no-transform`) |
| **P0.6** Non-compressible binary `image/png` (`/api/v1/img4k.png`, `Accept-Encoding: gzip, br, zstd`) | Uncompressed (`4096 B`, no `Content-Encoding`, exact binary match, Stage-HEAD fast-skip) | Uncompressed (`4096 B`, no `Content-Encoding`, exact binary match) | Uncompressed (`4096 B`, no `Content-Encoding`, exact binary match) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Compressed Wire Sizes (`P0.1`–`P0.4`)**: On the exact `4,096 B` REST JSON payload, Aurora compressed to `340 B` (`br` L4, `12.0x`), `344 B` (`zstd` L3, `11.9x`), `387 B` (`deflate`, `10.6x`), and `405 B` (`gzip` L6 via `miniz_oxide`, `10.1x`), while Vanilla NGINX and APISIX `zlib` `gzip` (L6) produced `428 B` (`9.6x`). Every compressed stream decompressed byte-for-byte to the original `4,096 B` payload.
- **`Cache-Control: no-transform` Compliance (`P0.5`)**: Aurora left `/api/v1/json4k-notransform` uncompressed (`4,096 B`, strong `ETag: "v1"` preserved). Both Vanilla NGINX (`gzip_proxied any`) and APISIX (`gzip`) compressed the `no-transform` payload to `428 B`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/json4k` -> `:8081`, 4 KiB JSON Uncompressed)

Workload: `GET /api/v1/json4k` (`wrk -t4 -c512 --timeout 5s`, `4,096 B` uncompressed JSON, no `Accept-Encoding`) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (compression off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **34,232.6** | **38,285.1** | **26,224.2** |
| Wire Transfer (`MiB/s` / `Gbps`) | 141.90 MiB/s (1.190 Gbps) | 158.73 MiB/s (1.332 Gbps) | 108.72 MiB/s (0.912 Gbps) |
| Latency P50 (`ms`) | 14.43 | 12.93 | 19.29 |
| Latency P90 (`ms`) | 19.11 | 17.01 | 23.65 |
| Latency P99 (`ms`) | 24.53 | 21.75 | 29.20 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |
| Process RSS (`MiB`) | 67.0 | 55.0 | 239.8 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 75,030 / 320 | 70,570 / 0 | 93,870 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.0% / 27.9% / 26.6% | 9.4% / 26.4% / 26.3% | 27.0% / 29.2% / 23.3% |
| KVM Host CPU Steal (`%st`) | 14.53% | 14.20% | 15.28% |
| VFS `/proc/io` `syscr / syscw` per req | 1.01 / 2.01 | 1.01 / 2.01 | 1.00 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 3,842,941,231 / 190,332,886 | 4,267,629,036 / 166,853,554 | 2,944,357,398 / 216,895,504 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 254,134.1 | 247,419.8 | 402,234.3 |
| `instructions / req` | 126,722.7 | 120,014.2 | 197,862.7 |
| `user / kernel` insns/req | 29,496 / 97,226 | 24,605 / 95,409 | 88,558 / 109,305 |
| `IPC` (`insn / cycle`) | 0.499 | 0.485 | 0.492 |
| Kernel Cycles Share (`cycles:k %`) | 80.45% | 82.55% | 62.82% |
| Branch Miss Rate (`%`) | 1.32% | 1.23% | 1.51% |
| L1-dcache Load Miss Rate (`%`) | 10.80% | 10.93% | 13.20% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 7.18 | 7.19 | 7.10 |
| `epoll_wait / req` | 0.13 | 0.15 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 | 2.01 |
| `write* / send* / req` | 2.02 | 2.01 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 2 | 1 | 10 |
| `irq:softirq_entry / req` | 1.32 | 1.35 | 2.12 |

**Sources of Measurement Variance / Error (Phase 1):**
- **4 KiB Payload Wire & Syscall Baseline**: Compared to `15 B` small JSON, forwarding `4,096 B` responses increases `raw_syscalls/req` to `7.18` (Aurora), `7.19` (Vanilla NGINX), and `7.10` (APISIX) and raises downstream wire transfer to `141.90 MiB/s` (Aurora), `158.73 MiB/s` (Vanilla NGINX), and `108.72 MiB/s` (APISIX). Pass 1 guest `%st` measured `14.53%` (Aurora), `14.20%` (Vanilla NGINX), and `15.28%` (APISIX).

---

## 4. Phase 2 — `gzip` (Level 6) on 4 KiB JSON (`Accept-Encoding: gzip`)

Workload: `GET /api/v1/json4k` (`wrk -t4 -c512 --timeout 5s -s /tmp/s5_comp_p2_gzip.lua`, `Accept-Encoding: gzip`) compressing `4,096 B` JSON at level `6` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`gzip`, L6) | Vanilla NGINX `1.31.10` (`gzip`, L6) | Apache APISIX `3.21.0` (`gzip`, L6) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 4 KiB)** |  |  |  |
| Throughput (`req/s`) | **18,005.4** (-47.4%) | **29,286.5** (-23.5%) | **19,311.0** (-26.4%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 11.69 MiB/s (0.098 Gbps) | 20.22 MiB/s (0.170 Gbps) | 13.33 MiB/s (0.112 Gbps) |
| Latency P50 (`ms`) | 29.98 (+107.8%) | 17.37 (+34.4%) | 26.09 (+35.3%) |
| Latency P90 (`ms`) | 34.97 (+83.0%) | 20.87 (+22.7%) | 32.10 (+35.8%) |
| Latency P99 (`ms`) | 39.34 (+60.4%) | 25.72 (+18.2%) | 45.82 (+56.9%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |
| Process RSS (`MiB`) | 74.2 (+10.7%) | 55.0 (-0.1%) | 246.2 (+2.7%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 95,630 / 230 | 95,130 / 0 | 96,110 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 34.1% / 35.3% / 16.2% | 31.7% / 28.7% / 20.1% | 45.1% / 21.9% / 17.3% |
| KVM Host CPU Steal (`%st`) | 10.01% | 14.18% | 11.94% |
| VFS `/proc/io` `syscr / syscw` per req | 1.00 / 2.02 | 1.00 / 2.00 | 1.00 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 322,762,263 / 108,084,486 | 550,846,638 / 140,854,106 | 369,239,014 / 169,232,082 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 684,218.4 (+169.2%) | 349,771.5 (+41.4%) | 557,493.6 (+38.6%) |
| `instructions / req` | 552,171.2 (+335.7%) | 362,699.4 (+202.2%) | 456,130.5 (+130.5%) |
| `user / kernel` insns/req | 334,552 / 217,619 | 278,298 / 84,402 | 363,110 / 93,020 |
| `IPC` (`insn / cycle`) | 0.807 | 1.037 | 0.818 |
| Kernel Cycles Share (`cycles:k %`) | 56.17% (-24.28 pp) | 54.00% (-28.54 pp) | 43.72% (-19.10 pp) |
| Branch Miss Rate (`%`) | 0.81% (-0.51 pp) | 0.82% (-0.41 pp) | 1.42% (-0.10 pp) |
| L1-dcache Load Miss Rate (`%`) | 13.35% (+2.55 pp) | 4.46% (-6.46 pp) | 7.25% (-5.94 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 8.43 (+17.5%) | 7.08 (-1.5%) | 7.09 (-0.1%) |
| `epoll_wait / req` | 0.05 | 0.04 | 0.03 |
| `read / recv* / req` | 1.95 | 2.01 | 2.01 |
| `write* / send* / req` | 1.96 | 2.01 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 163,484 | 24 | 115 |
| `irq:softirq_entry / req` | 3.34 | 1.94 | 2.89 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Per-Request `miniz_oxide` Compressor Allocation (`mmap/brk`) vs C `zlib` Pool Reuse**: In Pass 3 tracepoints, Aurora `gzip` (L6) recorded `163,484` `mmap/munmap/brk` syscalls over `6s` (`8.43 syscalls/req`, `552,171.2 insns/req`, `18,005.4 RPS`, `P99 = 39.34 ms`) because `flate2::write::GzEncoder::new` allocates a `~280 KiB` `miniz_oxide` compressor state per request above glibc's `128 KiB` `M_MMAP_THRESHOLD` (`futex = 0`). Vanilla NGINX's C `ngx_http_gzip_filter_module` reuses NGINX request-pool `zlib` buffers (`24` `mmap/brk` in `6s`, `362,699.4 insns/req`, `29,286.5 RPS`, `P99 = 25.72 ms`), and APISIX invokes OpenResty's C `gzip` filter via Lua (`115` `mmap/brk`, `456,130.5 insns/req`, `19,311.0 RPS`, `P99 = 45.82 ms`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `10.01%` (Aurora), `14.18%` (Vanilla NGINX), and `11.94%` (APISIX).

---

## 5. Phase 3 — `zstd` (Level 3) & `br` (Level 4) on 4 KiB JSON

Workload: `GET /api/v1/json4k` (`wrk -t4 -c512 --timeout 5s`) with `Accept-Encoding: zstd` (`s5_comp_p3_zstd.lua`) and `Accept-Encoding: br` (`s5_comp_p3_br.lua`) on Aurora Edge (`0` socket errors, `0` non-2xx/3xx). Vanilla NGINX `1.31.10` and Apache APISIX `3.21.0` on `velda-gw` are `N/S` for native `zstd` and `br`.

| Metric | Aurora Edge (`zstd`, L3) | Aurora Edge (`br`, L4) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 4 KiB)** |  |  |  |  |
| Throughput (`req/s`) | **23,192.0** (-32.3%) | **18,407.3** (-46.2%) | N/S | N/S |
| Wire Transfer (`MiB/s` / `Gbps`) | 13.71 MiB/s (0.115 Gbps) | 10.78 MiB/s (0.090 Gbps) | N/S | N/S |
| Latency P50 (`ms`) | 21.92 (+51.9%) | 27.34 (+89.5%) | N/S | N/S |
| Latency P90 (`ms`) | 26.79 (+40.1%) | 34.96 (+82.9%) | N/S | N/S |
| Latency P99 (`ms`) | 32.51 (+32.5%) | 41.34 (+68.5%) | N/S | N/S |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | N/S | N/S |
| Socket Errors (`3 x 8s`) | 0 | 0 | N/S | N/S |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |  |
| Process RSS (`MiB`) | 77.6 (+15.8%) | 80.2 (+19.6%) | N/S | N/S |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 95,280 / 270 | 95,860 / 250 | N/S | N/S |
| Guest CPU User / Sys / SoftIRQ (`%`) | 44.6% / 20.2% / 19.1% | 47.5% / 19.9% / 17.0% | N/S | N/S |
| KVM Host CPU Steal (`%st`) | 12.05% | 11.31% | N/S | N/S |
| VFS `/proc/io` `syscr / syscw` per req | 1.00 / 2.01 | 1.00 / 2.02 | N/S | N/S |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 384,192,974 / 140,002,788 | 308,112,052 / 112,424,140 | N/S | N/S |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |  |
| `cycles / req` | 475,522.7 (+87.1%) | 578,304.2 (+127.6%) | N/S | N/S |
| `instructions / req` | 207,664.3 (+63.9%) | 499,487.6 (+294.2%) | N/S | N/S |
| `user / kernel` insns/req | 116,934 / 90,730 | 406,584 / 92,904 | N/S | N/S |
| `IPC` (`insn / cycle`) | 0.437 | 0.864 | N/S | N/S |
| Kernel Cycles Share (`cycles:k %`) | 48.07% (-32.39 pp) | 40.77% (-39.68 pp) | N/S | N/S |
| Branch Miss Rate (`%`) | 1.42% (+0.09 pp) | 0.88% (-0.45 pp) | N/S | N/S |
| L1-dcache Load Miss Rate (`%`) | 34.61% (+23.81 pp) | 15.10% (+4.30 pp) | N/S | N/S |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |  |
| `raw_syscalls / req` | 7.11 (-0.9%) | 7.12 (-0.8%) | N/S | N/S |
| `epoll_wait / req` | 0.05 | 0.05 | N/S | N/S |
| `read / recv* / req` | 2.01 | 2.01 | N/S | N/S |
| `write* / send* / req` | 2.02 | 2.02 | N/S | N/S |
| `futex` syscalls (`6s`) | 0 | 0 | N/S | N/S |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | N/S | N/S |
| `irq:softirq_entry / req` | 2.67 | 2.94 | N/S | N/S |

**Sources of Measurement Variance / Error (Phase 3):**
- **Zero-`mmap` Modern Codec Execution**: Unlike `gzip` (L6), both Aurora `zstd` (L3) and `br` (L4) recorded `0` `mmap/munmap/brk` syscalls and `0` `futex` syscalls over `6s` (`7.11` and `7.12` `syscalls/req`, matching P1's `7.18`). `zstd` (L3) sustained `23,192.0 RPS` (`P99 = 32.51 ms`, `207,664.3 insns/req`, `344 B` wire body), and `br` (L4) sustained `18,407.3 RPS` (`P99 = 41.34 ms`, `499,487.6 insns/req`, `340 B` wire body).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `12.05%` (`zstd` L3) and `11.31%` (`br` L4).

---

## 6. Phase 4 — Stage-HEAD Fast-Skip on Non-Compressible `image/png` (`4 KiB`, `Accept-Encoding: gzip, br, zstd`)

Workload: `GET /api/v1/img4k.png` (`wrk -t4 -c512 --timeout 5s -s /tmp/s5_comp_p4_png.lua`, `4,096 B` binary `image/png` with `Accept-Encoding: gzip, br, zstd`) with compression plugins active on all three gateways (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`image/png`, Stage-HEAD skip) | Vanilla NGINX `1.31.10` (`image/png` skip) | Apache APISIX `3.21.0` (`image/png` skip) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 4 KiB)** |  |  |  |
| Throughput (`req/s`) | **36,264.7** (+5.9%) | **36,614.4** (-4.4%) | **24,498.1** (-6.6%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 149.17 MiB/s (1.251 Gbps) | 150.64 MiB/s (1.264 Gbps) | 100.79 MiB/s (0.845 Gbps) |
| Latency P50 (`ms`) | 13.60 (-5.7%) | 13.46 (+4.1%) | 20.54 (+6.5%) |
| Latency P90 (`ms`) | 17.99 (-5.9%) | 18.04 (+6.1%) | 25.33 (+7.1%) |
| Latency P99 (`ms`) | 23.36 (-4.7%) | 23.37 (+7.4%) | 33.56 (+14.9%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |
| Process RSS (`MiB`) | 80.3 (+19.8%) | 55.2 (+0.3%) | 240.9 (+0.5%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 82,070 / 340 | 78,770 / 0 | 94,860 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.7% / 34.9% / 20.6% | 10.9% / 33.9% / 21.0% | 31.2% / 29.1% / 20.1% |
| KVM Host CPU Steal (`%st`) | 15.08% | 14.89% | 14.73% |
| VFS `/proc/io` `syscr / syscw` per req | 1.01 / 2.01 | 1.01 / 2.00 | 1.00 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 3,962,737,197 / 230,207,932 | 4,019,675,614 / 190,760,576 | 2,673,393,786 / 222,405,846 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 252,280.9 (-0.7%) | 236,627.7 (-4.4%) | 422,566.9 (+5.1%) |
| `instructions / req` | 124,631.4 (-1.7%) | 116,095.2 (-3.3%) | 202,329.5 (+2.3%) |
| `user / kernel` insns/req | 31,227 / 93,404 | 24,220 / 91,875 | 100,310 / 102,020 |
| `IPC` (`insn / cycle`) | 0.494 | 0.491 | 0.479 |
| Kernel Cycles Share (`cycles:k %`) | 78.61% (-1.84 pp) | 81.91% (-0.64 pp) | 57.72% (-5.10 pp) |
| Branch Miss Rate (`%`) | 1.40% (+0.07 pp) | 1.25% (+0.02 pp) | 1.74% (+0.23 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.37% (+0.57 pp) | 11.16% (+0.24 pp) | 14.78% (+1.58 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 7.16 (-0.2%) | 7.16 (-0.4%) | 7.10 (+0.0%) |
| `epoll_wait / req` | 0.12 | 0.12 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.00 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 6 | 36 |
| `irq:softirq_entry / req` | 1.47 | 1.43 | 2.04 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Stage-HEAD `wants_response_body` Fast-Skip Verification**: With `response_compression` active on the route, Aurora's Stage-HEAD check rejected `image/png` before body buffering (`36,264.7 RPS`, `+5.9%` vs P1 4 KiB JSON, `P99 = 23.36 ms`, `124,631.4 insns/req` vs `126,722.7` in P1, `7.16 syscalls/req`, `futex = 0`, `mmap/brk = 0`). Vanilla NGINX sustained `36,614.4 RPS` (`P99 = 23.37 ms`, `116,095.2 insns/req`) and APISIX sustained `24,498.1 RPS` (`P99 = 33.56 ms`, `202,329.5 insns/req`).
- **Response Header Byte Difference & Guest Steal**: `/api/v1/img4k.png` carries `3` fewer origin headers than `/api/v1/json4k` (no `ETag`/`Vary` custom headers), and Pass 1 guest `%st` measured `15.08%` (Aurora), `14.89%` (Vanilla NGINX), and `14.73%` (APISIX).
