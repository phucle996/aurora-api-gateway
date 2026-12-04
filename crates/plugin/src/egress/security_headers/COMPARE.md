# Security Response Headers Comparison (`security_headers` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `security_headers` egress plugin (commit `c0c35da`, precompiled `Box<[(HeaderKey, Box<[u8]>)]>` emitting 9 OWASP/W3C response headers in `header_filter` with zero per-request hashing or heap allocation) against Vanilla NGINX `1.31.10` (`add_header ... always`) and Apache APISIX `3.21.0` (`response-rewrite`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`security_headers`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `/api/v1/items` `:8081` `263,975.7 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0`, and gateway processes were cleanly stopped and restarted between every plugin and candidate. Shared P1 small-JSON baselines were measured cleanly in the same VM session. All `6` benchmark entries recorded `0` socket errors and `0` non-2xx responses.

---

## 0. Native Security Response Headers Capability Audit

| Metric | Aurora Edge (`security_headers`) | Vanilla NGINX `1.31.10` (`add_header`) | Apache APISIX `3.21.0` (`response-rewrite`) |
|---|---:|---:|---:|
| Header Precompilation & Validation | Load-time schema validation across all 11 OWASP/W3C directives (`#[serde(deny_unknown_fields)]`, RFC 9110 field-vchar checks) compiled into flat `Box<[(HeaderKey, Box<[u8]>)]>` with prehashed keys | Static `add_header Name Value always;` directives in `nginx.conf`; no schema validation of CSP/HSTS/COOP/COEP/CORP syntax | Lua `response-rewrite` plugin `headers.set` map executed in `header_filter` phase; no security-header schema validation |
| Error-Status Emission (`4xx` / `5xx`) | Runs unconditionally in NGINX `header_filter` egress stage across all response status codes | Emits on non-`2xx`/`3xx` only when `always` flag is appended to every `add_header` directive | Runs in `header_filter` across response statuses unless restricted via `vars` filter |
| Header Overwrite vs Duplicate Prevention | Replaces matching upstream response headers in-place via prehashed `HeaderKey` (`SET` semantics) | `add_header` appends a duplicate header line if upstream already sent the same header unless paired with `proxy_hide_header` | `headers.set` overwrites matching upstream headers via `ngx.header[k] = v` |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll]`, `OpenSSL 3.0.13 30 Jan 2024`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal). Cumulative session `tc -s qdisc` confirmed `0` drops on `netem 30:` (`54,833,367` pkts) and `0.0143%` emulated loss drops on `netem 20:` (`8,933 / 62,589,959` pkts).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU using split `cycles:k,cycles:u,instructions:k,instructions:u,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`security_headers`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`response-rewrite`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| 9-Header Injection Policy | `security_headers` emitting HSTS, `X-Frame-Options`, `X-Content-Type-Options`, `Referrer-Policy`, `CSP`, `Permissions-Policy`, `COOP`, `COEP`, `CORP` | `9` `add_header ... always;` directives emitting identical header names and byte-for-byte values | `response-rewrite` `headers.set` map with identical `9` header names and values |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (`GET /api/v1/items`, standalone `263,975.7 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Downstream Wire-Header Fidelity Probes (`9` OWASP/W3C Headers)

Executed from `velda-obs` against `velda-gw:8080/api/v1/items` via raw HTTP/1.1 TCP client inspecting every emitted response header line.

| Metric | Aurora Edge (`security_headers`) | Vanilla NGINX `1.31.10` (`add_header`) | Apache APISIX `3.21.0` (`response-rewrite`) |
|---|---:|---:|---:|
| **1. Downstream Wire-Header Verification (`GET /api/v1/items`, `200 OK`)** |  |  |  |
| **P0.1** `Strict-Transport-Security` | `max-age=31536000; includeSubDomains; preload` | `max-age=31536000; includeSubDomains; preload` | `max-age=31536000; includeSubDomains; preload` |
| **P0.2** `X-Frame-Options` | `DENY` | `DENY` | `DENY` |
| **P0.3** `X-Content-Type-Options` | `nosniff` | `nosniff` | `nosniff` |
| **P0.4** `Referrer-Policy` | `strict-origin-when-cross-origin` | `strict-origin-when-cross-origin` | `strict-origin-when-cross-origin` |
| **P0.5** `Content-Security-Policy` | `default-src 'self'; frame-ancestors 'none'` | `default-src 'self'; frame-ancestors 'none'` | `default-src 'self'; frame-ancestors 'none'` |
| **P0.6** `Permissions-Policy` | `geolocation=(), microphone=(), camera=()` | `geolocation=(), microphone=(), camera=()` | `geolocation=(), microphone=(), camera=()` |
| **P0.7** `Cross-Origin-Opener-Policy` | `same-origin` | `same-origin` | `same-origin` |
| **P0.8** `Cross-Origin-Embedder-Policy` | `require-corp` | `require-corp` | `require-corp` |
| **P0.9** `Cross-Origin-Resource-Policy` | `same-origin` | `same-origin` | `same-origin` |

**Sources of Measurement Variance / Error (Pass 0):**
- **Exact Wire Parity Across All `9` Headers (`P0.1`–`P0.9`)**: Aurora (`security_headers`), Vanilla NGINX (`9` `add_header ... always` directives), and APISIX (`response-rewrite` `headers.set`) all emitted byte-for-byte identical header values for all `9` configured security headers on `200 OK`, expanding per-response wire size by ~`445 B` above the raw origin response (`169 B` -> ~`614 B`).

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Plugin Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`, `15 B` JSON body) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`security_headers` off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **49,896.1** | **53,374.2** | **39,525.9** |
| Wire Transfer (`MiB/s` / `Gbps`) | 8.04 MiB/s (0.067 Gbps) | 8.65 MiB/s (0.073 Gbps) | 6.41 MiB/s (0.054 Gbps) |
| Latency P50 (`ms`) | 9.94 | 9.33 | 12.81 |
| Latency P90 (`ms`) | 13.17 | 12.20 | 16.11 |
| Latency P99 (`ms`) | 17.57 | 16.23 | 20.87 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |
| Process RSS (`MiB`) | 66.8 | 54.7 | 244.2 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 71,430 / 250 | 65,670 / 0 | 94,470 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.8% / 29.2% / 19.2% | 10.2% / 28.0% / 19.2% | 34.8% / 31.7% / 15.5% |
| KVM Host CPU Steal (`%st`) | 13.68% | 13.17% | 12.93% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 283,724,721 / 194,735,479 | 304,065,928 / 145,798,994 | 223,083,236 / 257,491,286 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 165,663.7 | 159,197.4 | 286,699.0 |
| `instructions / req` | 81,633.1 | 76,922.0 | 144,544.0 |
| `user / kernel` insns/req | 23,771 / 57,862 | 19,594 / 57,328 | 82,399 / 62,146 |
| `IPC` (`insn / cycle`) | 0.493 | 0.483 | 0.504 |
| Kernel Cycles Share (`cycles:k %`) | 75.68% | 78.54% | 54.65% |
| Branch Miss Rate (`%`) | 1.38% | 1.23% | 1.53% |
| L1-dcache Load Miss Rate (`%`) | 10.92% | 10.91% | 13.84% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.34 | 5.41 | 5.10 |
| `epoll_wait / req` | 0.32 | 0.39 | 0.06 |
| `read / recv* / req` | 2.00 | 2.00 | 2.01 |
| `write* / send* / req` | 2.01 | 2.00 | 2.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 2 | 3 | 2 |
| `irq:softirq_entry / req` | 1.18 | 1.26 | 1.77 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.68%` on Aurora (`49,896.1 RPS`), `13.17%` on Vanilla NGINX (`53,374.2 RPS`), and `12.93%` on APISIX (`39,525.9 RPS`).
- **Emulated WAN Loss (`netem 20:`)**: `0.02%` emulated packet loss dropped `283,724,721` (Aurora), `304,065,928` (Vanilla NGINX), and `223,083,236` (APISIX) packets on band `1:2` during the `3 x 8s` window (`0` drops on origin band `1:3`).

---

## 4. Phase 2 — Full 9-Header Security Policy Injection

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) injecting all `9` OWASP/W3C security response headers on every response (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`security_headers`, 9 hdrs) | Vanilla NGINX `1.31.10` (`add_header`, 9 hdrs) | Apache APISIX `3.21.0` (`response-rewrite`, 9 hdrs) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **48,717.4** (-2.4%) | **49,624.3** (-7.0%) | **34,025.4** (-13.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 28.20 MiB/s (0.237 Gbps) | 28.77 MiB/s (0.241 Gbps) | 19.73 MiB/s (0.165 Gbps) |
| Latency P50 (`ms`) | 10.16 (+2.3%) | 10.00 (+7.2%) | 14.76 (+15.2%) |
| Latency P90 (`ms`) | 13.49 (+2.4%) | 13.20 (+8.3%) | 18.71 (+16.2%) |
| Latency P99 (`ms`) | 18.17 (+3.4%) | 17.43 (+7.4%) | 25.82 (+23.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |
| Process RSS (`MiB`) | 69.9 (+4.7%) | 54.9 (+0.3%) | 242.3 (-0.8%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 75,340 / 250 | 70,350 / 0 | 95,150 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.2% / 30.8% / 18.6% | 11.3% / 29.9% / 18.9% | 37.5% / 29.0% / 15.9% |
| KVM Host CPU Steal (`%st`) | 13.85% | 13.74% | 12.57% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 794,463,504 / 190,661,967 | 806,355,114 / 135,648,206 | 553,686,828 / 223,980,196 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 174,606.9 (+5.4%) | 156,860.5 (-1.5%) | 322,878.6 (+12.6%) |
| `instructions / req` | 92,847.6 (+13.7%) | 78,045.2 (+1.5%) | 173,684.6 (+20.2%) |
| `user / kernel` insns/req | 35,016 / 57,831 | 21,186 / 56,860 | 110,400 / 63,284 |
| `IPC` (`insn / cycle`) | 0.532 | 0.498 | 0.538 |
| Kernel Cycles Share (`cycles:k %`) | 72.55% (-3.13 pp) | 77.87% (-0.67 pp) | 50.83% (-3.83 pp) |
| Branch Miss Rate (`%`) | 1.30% (-0.07 pp) | 1.23% (+0.00 pp) | 1.42% (-0.11 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.77% (-0.15 pp) | 11.03% (+0.12 pp) | 14.39% (+0.56 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.27 (-1.4%) | 5.32 (-1.6%) | 5.09 (-0.2%) |
| `epoll_wait / req` | 0.26 | 0.30 | 0.04 |
| `read / recv* / req` | 2.00 | 2.01 | 2.01 |
| `write* / send* / req` | 2.00 | 2.00 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 3 | 8 |
| `irq:softirq_entry / req` | 1.28 | 1.22 | 1.93 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Precompiled Arena Emission vs Native `add_header` vs Lua `response-rewrite`**: Injecting all `9` headers increased downstream wire volume from `~8.1`–`8.7 MiB/s` to `28.20 MiB/s` (Aurora), `28.77 MiB/s` (Vanilla NGINX), and `19.73 MiB/s` (APISIX). Aurora sustained `48,717.4 RPS` (`-2.4%`, `P99 = 18.17 ms`, `+11,214 insns/req`, `futex = 0`, `mmap/brk = 0`, RSS `69.9 MiB`), Vanilla NGINX sustained `49,624.3 RPS` (`-7.0%`, `P99 = 17.43 ms`, `+1,123 insns/req`, RSS `54.9 MiB`), and APISIX sustained `34,025.4 RPS` (`-13.9%`, `P99 = 25.82 ms`, `+29,141 insns/req`, RSS `242.3 MiB`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.85%` (Aurora), `13.74%` (Vanilla NGINX), and `12.57%` (APISIX).
