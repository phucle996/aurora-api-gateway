# HMAC Request Authentication Comparison (`hmac_auth` vs APISIX `3.21.0`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `hmac_auth` ingress plugin (commit `b3958ac`, stack-staged `ring::hmac` + streaming NGINX SHA-256 + lock-free `NonceCache`) against Apache APISIX `3.21.0` (`hmac-auth`) and Vanilla NGINX `1.31.10` on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) with a clean 4-worker `nginx/1.24.0` primary upstream (`:8081`) and zero background services on `velda-obs`.

- **Binary & Build Provenance**:
  - **Aurora Edge (`hmac_auth`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `b3958ac`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, `hmac-auth`) on `velda-gw` `bench-clean`.
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (Phase 1 raw pass-through baseline).
- **Clean Origin Headroom (`velda-obs`, Zero Auxiliary Containers)**:
  - Standalone `velda-obs` `:8081` headroom (`0` errors): GET `260,566.7 RPS` (`wrk -t4 -c256 -d3s`); 2 KiB (`2,048 B`) POST `212,814.5 RPS` (`wrk -t4 -c128 -d2s`).
- **VM Snapshot Isolation**: Both `velda-obs` (clean `bench-clean`, zero Keycloak/Redis containers) and each gateway suite on `velda-gw` started from a fresh `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` re-applied on `enp1s0`. All `10` benchmark entries recorded `0` socket errors.

---

## 0. Native HMAC Request Authentication Capability Audit

Five candidate gateways installed on `velda-gw` were audited directly against installed binaries and source files (`/usr/local/apisix/apisix/plugins/hmac-auth.lua`, `/usr/lib/nginx/modules`, `/opt/bench/envoy-1.40`, `haproxy -vv`):

| Metric | Aurora Edge (`hmac_auth`) | Apache APISIX `3.21.0` (`hmac-auth`) | Vanilla NGINX `1.31.10` | Envoy `1.40.2` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|---:|
| Native HMAC-SHA256 / SHA512 Request Signing | Native (`hmac-sha256`, `hmac-sha512`; `hex` or `base64`; stack-staged canonical signing via `ring::hmac`, plaintext secrets dropped at load) | Native (`hmac-sha1`, `hmac-sha256`, `hmac-sha512` via `resty.hmac` / OpenSSL; base64 `Authorization: Signature ...`) | N/S (no native HMAC auth module in `/usr/lib/nginx/modules`) | N/S (no built-in HTTP HMAC request verification filter; requires `ext_authz` or custom Lua/Wasm) | N/S (requires custom `hmac()` converter + manual ACL rules; no built-in credential hiding or body hash) |
| Constant-Time Digest & Credential Table | Branchless constant-time `canonical::constant_time_eq`; flat contiguous `CredentialTable` + open-addressed `u16` index | Lua string inequality (`request_signature ~= generated_signature`) against `consumer.find_consumer` table | N/S | N/S | N/S |
| Request Body SHA-256 Integrity Verification | Native (`max_payload_hash` up to 128 MiB; zero-heap NGINX streaming `AuroraSha256Ctx` -> `req.body_sha256`, optional `content_sha256_header` cross-check) | Native (`validate_request_body: true` + `max_req_body_size`; reads body into Lua string via `core.request.get_body`, computes `resty.sha256`, compares `Digest` header) | N/S | N/S | N/S |
| Anti-Replay Nonce Enforcement (`NonceCache`) | Native (`enforce_nonce: true`: per-worker lock-free 4-way set-associative `NonceCache`, `4,096` slots, keyed SipHash-2-4-128, boundary-inclusive `now <= req_ts + skew`) | N/S (`hmac-auth.lua` enforces timestamp `clock_skew` only; no anti-replay nonce cache) | N/S | N/S | N/S |
| Header Hygiene, `hide_credentials` & `401` Headers | Rejects duplicate auth headers; sets or strips `x-consumer-id` (anti-spoof); strips all HMAC headers when `hide_credentials: true`; `401` emits `WWW-Authenticate: HMAC realm="aurora"` + `Cache-Control: no-store` | `hide_credentials: true` strips `Authorization`; leaves client-supplied `x-consumer-id` untouched; `401` emits `WWW-Authenticate: hmac realm="aurora"`, omits `Cache-Control: no-store` | N/S | N/S | N/S |

Vanilla NGINX `1.31.10`, Envoy `1.40.2`, and HAProxy `3.3.19` lack native HMAC request-signing plugins with body SHA-256 verification and credential hiding (Vanilla NGINX is measured in Phase 1 as the raw pass-through floor). Aurora Edge (`hmac_auth`) and Apache APISIX `3.21.0` (`hmac-auth`) are evaluated head-to-head across Pass 0 and Phases 1, 2, 3, and 5; Phase 4 evaluates Aurora Edge's native `enforce_nonce: true` anti-replay cache (`N/S` in APISIX `hmac-auth`).

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All five load phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`hmac_auth`) | Apache APISIX `3.21.0` (`hmac-auth`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `b3958ac`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`, `hmac-auth`) | Native `nginx/1.31.10` (P1 pass-through baseline only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, `client_body_buffer_size 16k`, primary `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, `client_body_buffer_size 16k`, primary `keepalive: 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` |
| HMAC Policy & Credential Store | `64` credentials (`hmac-sha256`, `hex`, `clock_skew_seconds: 300`, `hide_credentials: true`); P2/P5 `max_payload_hash: 0`, `enforce_nonce: false`; P3 `max_payload_hash: 4096`; P4 `enforce_nonce: true` | `64` YAML consumers (`hmac-sha256`, `clock_skew: 300`, `hide_credentials: true`); P2/P5 `signed_headers: [@request-target, host, date]`, `validate_request_body: false`; P3 `validate_request_body: true`, `max_req_body_size: 4096`, `signed_headers: [@request-target, host, date, digest]`; P4 N/S | N/S (raw proxy baseline only) |
| Clean Primary Origin (`velda-obs`, Zero Background Services) | Primary `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `260,566.7 RPS`, 2 KiB POST `212,814.5 RPS`, `0` errors; zero Keycloak or auxiliary containers running) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, Security Hardening & Streaming Body Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 header/body SHA-256 echo upstream on `:8081`.

| Metric | Aurora Edge (`hmac_auth`) | Apache APISIX `3.21.0` (`hmac-auth`) |
|---|---:|---:|
| **1. Authentication Hygiene, Anti-Spoofing, Body Hashing & Nonce Replay Probes** | | |
| **P0.1** Missing credentials (`GET /api/v1/items`) | `401`, `WWW-Authenticate: HMAC realm="aurora"`, `Cache-Control: no-store` | `401`, `WWW-Authenticate: hmac realm="aurora"`, no `Cache-Control` |
| **P0.2** Valid signed GET + `hide_credentials: true` + `x-consumer-id` anti-spoofing | `200` (`x-consumer-id: consumer-00`, all HMAC headers stripped); null consumer `200` (spoofed `x-consumer-id` stripped) | `200` (`Authorization` stripped, spoofed `x-consumer-id`: `evil-spoofed` forwarded) |
| **P0.3** Duplicate `x-signature` header rejection | `401`, `WWW-Authenticate: HMAC realm="aurora"`, `Cache-Control: no-store` | N/S (uses single `Authorization: Signature ...` header; no duplicate-header rejection policy) |
| **P0.4** 2 KiB POST SHA-256 (`max_payload_hash: 4096` / `validate_request_body: true`): valid & tampered | Valid 2 KiB POST `200` (`2048 B`, SHA-256 verified); tampered body `401` (`Cache-Control: no-store`) | Valid 2 KiB POST `200` (`2048 B`, SHA-256 verified); tampered body `401` (no `Cache-Control`) |
| **P0.5** Nonce replay blocked immediately and at exact `clock_skew_seconds = 2` boundary | First `200`, immediate replay `401`, boundary replay (`delta=2s`) `401` (`Cache-Control: no-store`) | N/S (`hmac-auth` has no native anti-replay nonce cache) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Header Hygiene & Anti-Spoofing (`P0.1`, `P0.2`, `P0.3`)**: Aurora emitted `WWW-Authenticate: HMAC realm="aurora"` and `Cache-Control: no-store` on all `401` rejections, overwrote spoofed `x-consumer-id: evil-spoofed` with the matched credential's `consumer-00`, stripped spoofed `x-consumer-id` when `consumer_id: null`, physically stripped `x-access-key`, `x-signature`, `x-timestamp`, and `x-nonce` upstream (`hide_credentials: true`), and rejected duplicate `x-signature` headers with `401`. APISIX `hmac-auth` stripped `Authorization` (`hide_credentials: true`), left client-supplied `x-consumer-id: evil-spoofed` forwarded upstream, and omitted `Cache-Control: no-store` on `401` responses.
- **2 KiB POST Body Integrity & Nonce Replay Boundary (`P0.4`, `P0.5`)**: Both Aurora (`max_payload_hash: 4096` via NGINX streaming `AuroraSha256Ctx`) and APISIX (`validate_request_body: true` via `resty.sha256` + `Digest` header) forwarded valid 2 KiB POST payloads unchanged (`2,048 B`, SHA-256 match) and rejected a 1-byte body tamper with `401`. On Aurora's `/api/v1/nonce` route (`enforce_nonce: true`, `clock_skew_seconds: 2`), the first signed request returned `200`, an immediate replay returned `401`, and a replay at the exact clock-skew boundary (`delta = 2s`, `now == req_timestamp + clock_skew_seconds`) also returned `401` with `Cache-Control: no-store`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Auth Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to Primary `:8081` with HMAC authentication disabled (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`hmac_auth` off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` (auth off) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **52,233.0** | **51,907.8** | **39,815.3** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.42 MiB/s (0.062 Gbps) | 7.43 MiB/s (0.062 Gbps) | 6.27 MiB/s (0.053 Gbps) |
| Latency P50 (`ms`) | 9.55 | 9.60 | 12.68 |
| Latency P90 (`ms`) | 12.57 | 12.59 | 16.11 |
| Latency P99 (`ms`) | 16.06 | 16.00 | 20.02 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 66.7 | 54.8 | 232.4 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,830 / 230 | 68,880 / 0 | 94,650 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.6% / 26.6% / 18.1% | 10.4% / 27.9% / 19.2% | 31.7% / 29.8% / 16.3% |
| KVM Host CPU Steal (`%st`) | 12.86% | 13.57% | 12.89% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 120,967.8 | 117,755.5 | 223,601.3 |
| `instructions / req` | 66,961.7 | 62,568.4 | 116,871.1 |
| `user / kernel` insns/req | 18,295 / 50,537 | 14,802 / 49,669 | 59,935 / 52,857 |
| `IPC` (`insn / cycle`) | 0.554 | 0.531 | 0.523 |
| Kernel Cycles Share (`cycles:k %`) | 80.49% | 82.91% | 55.72% |
| Branch Miss Rate (`%`) | 1.36% | 1.25% | 1.55% |
| L1-dcache Load Miss Rate (`%`) | 10.70% | 10.72% | 13.70% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.98 | 4.82 | 4.75 |
| `epoll_wait / req` | 0.33 | 0.31 | 0.05 |
| `read / recv* / req` | 1.86 | 1.80 | 1.87 |
| `write* / send* / req` | 1.86 | 1.80 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 2 | 8 |
| `irq:softirq_entry / req` | 1.16 | 1.09 | 1.69 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, Pass 1 guest `%st` measured `12.86%` on Aurora (`52,233.0 RPS`), `13.57%` on Vanilla NGINX (`51,907.8 RPS`), and `12.89%` on APISIX (`39,815.3 RPS`).
- **Clean VM State**: Zero auxiliary services ran on `velda-obs` during any phase (`nginx/1.24.0` `:8081` + `wrk` load generator only).

---

## 4. Phase 2 — HMAC-SHA256 Signed GET (`max_payload_hash: 0`, `enforce_nonce: false`, `hide_credentials: true`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` valid HMAC-SHA256 credentials with `hide_credentials: true` and body hashing disabled (`max_payload_hash: 0` on Aurora; `validate_request_body: false` on APISIX `hmac-auth`, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`hmac_auth`, GET) | Apache APISIX `3.21.0` (`hmac-auth`, GET) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **50,305.4** (-3.7%) | **26,120.6** (-34.4%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.15 MiB/s (0.060 Gbps) | 4.11 MiB/s (0.034 Gbps) |
| Latency P50 (`ms`) | 9.87 (+3.4%) | 19.33 (+52.4%) |
| Latency P90 (`ms`) | 13.14 (+4.5%) | 23.82 (+47.9%) |
| Latency P99 (`ms`) | 16.97 (+5.7%) | 29.17 (+45.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 70.6 (+5.9%) | 245.7 (+5.7%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 74,770 / 240 | 96,050 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.3% / 28.3% / 17.5% | 48.4% / 20.4% / 13.8% |
| KVM Host CPU Steal (`%st`) | 13.12% | 9.88% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 124,476.6 (+2.9%) | 378,240.0 (+69.2%) |
| `instructions / req` | 70,857.4 (+5.8%) | 193,855.3 (+65.9%) |
| `user / kernel` insns/req | 25,467 / 46,098 | 125,127 / 56,886 |
| `IPC` (`insn / cycle`) | 0.569 | 0.513 |
| Kernel Cycles Share (`cycles:k %`) | 74.87% (-5.62 pp) | 40.92% (-14.80 pp) |
| Branch Miss Rate (`%`) | 1.34% (-0.02 pp) | 1.58% (+0.04 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.24% (-0.46 pp) | 13.97% (+0.27 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.66 (-6.4%) | 4.32 (-9.1%) |
| `epoll_wait / req` | 0.24 | 0.03 |
| `read / recv* / req` | 1.76 | 1.67 |
| `write* / send* / req` | 1.77 | 1.67 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 130 |
| `irq:softirq_entry / req` | 1.20 | 2.02 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Stack-Staged `ring::hmac` vs Lua String Construction + `resty.hmac`**: Aurora computed canonical HMAC-SHA256 verification directly from raw request slices using precompiled `ring::hmac::Key` entries, stripped all HMAC headers, and injected `x-consumer-id` at `50,305.4 RPS` (`-3.7%` vs P1, `P99 = 16.97 ms`, `70,857.4 insns/req` = `+3,896` insns/req over P1, `futex = 0`, RSS `70.6 MiB`). APISIX `hmac-auth` parsed `Authorization: Signature ...` via Lua pattern matching, parsed RFC 7231 `Date`, constructed signing strings in Lua tables, and called OpenSSL `resty.hmac`, saturating all `4` vCPUs (`96,050 ms` over `24s`) at `26,120.6 RPS` (`-34.4%` vs P1, `P99 = 29.17 ms`, `193,855.3 insns/req`, RSS `245.7 MiB`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.12%` (Aurora) and `9.88%` (APISIX).

---

## 5. Phase 3 — HMAC-SHA256 Signed 2 KiB POST (`max_payload_hash: 4096` / `validate_request_body: true`)

Workload: `POST /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) with a `2,048 B` (`2 KiB`) payload rotating `64` valid HMAC-SHA256 credentials. Aurora hashes the incoming request body inline during NGINX body streaming (`AuroraSha256Ctx` -> `req.body_sha256`, `max_payload_hash: 4096`); APISIX `hmac-auth` runs with `validate_request_body: true`, `max_req_body_size: 4096`, and `digest` included in `signed_headers` (`Digest: SHA-256=<b64>` bound to the HMAC signature) for end-to-end body-integrity parity (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`max_payload_hash: 4096`, 2 KiB POST) | Apache APISIX `3.21.0` (`validate_request_body: true`, 2 KiB POST) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **39,976.7** (-23.5%) | **20,541.6** (-48.4%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 5.68 MiB/s (0.048 Gbps) | 3.23 MiB/s (0.027 Gbps) |
| Latency P50 (`ms`) | 12.41 (+29.9%) | 24.12 (+90.2%) |
| Latency P90 (`ms`) | 16.37 (+30.2%) | 31.15 (+93.4%) |
| Latency P99 (`ms`) | 21.51 (+33.9%) | 42.81 (+113.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 72.9 (+9.3%) | 243.8 (+4.9%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 82,920 / 270 | 96,080 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 17.3% / 28.7% / 22.4% | 42.9% / 20.2% / 17.7% |
| KVM Host CPU Steal (`%st`) | 13.73% | 11.03% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 161,200.2 (+33.3%) | 447,071.6 (+99.9%) |
| `instructions / req` | 92,666.0 (+38.4%) | 225,050.2 (+92.6%) |
| `user / kernel` insns/req | 33,203 / 59,972 | 135,916 / 76,289 |
| `IPC` (`insn / cycle`) | 0.575 | 0.503 |
| Kernel Cycles Share (`cycles:k %`) | 73.64% (-6.85 pp) | 43.61% (-12.11 pp) |
| Branch Miss Rate (`%`) | 1.41% (+0.04 pp) | 1.61% (+0.07 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.36% (-0.34 pp) | 13.81% (+0.11 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 6.16 (+23.8%) | 6.21 (+30.8%) |
| `epoll_wait / req` | 0.10 | 0.03 |
| `read / recv* / req` | 2.59 | 2.62 |
| `write* / send* / req` | 1.73 | 1.75 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 431 | 9 |
| `irq:softirq_entry / req` | 1.18 | 2.65 |

**Sources of Measurement Variance / Error (Phase 3):**
- **NGINX Streaming `AuroraSha256Ctx` vs Lua `core.request.get_body` + `resty.sha256`**: On 2 KiB signed POST requests, Aurora sustained `39,976.7 RPS` (`-23.5%` vs P1 GET, `P50 = 12.41 ms`, `P99 = 21.51 ms`, `92,666.0 insns/req`, `futex = 0`, RSS `72.9 MiB`), adding `21,809` insns/req over P2 GET for 2 KiB streaming SHA-256 hashing plus extra socket payload framing (`6.16` vs `4.66` syscalls/req). APISIX `hmac-auth` sustained `20,541.6 RPS` (`-48.4%` vs P1 GET, `P50 = 24.12 ms`, `P99 = 42.81 ms`, `225,050.2 insns/req`, RSS `243.8 MiB`).
- **Payload Wire-Volume Baseline Difference**: Phase 3 transmits an additional `2,048 B` request body per request across both `netem 20:` (`:8080`) and `netem 30:` (`:8081`) compared to Phase 1 GET (`0 B` body), increasing kernel TCP/virtio-net work alongside SHA-256 hashing. Pass 1 guest `%st` measured `13.73%` (Aurora) and `11.03%` (APISIX).

---

## 6. Phase 4 — HMAC-SHA256 Signed GET With `enforce_nonce: true` (Unique Nonces per Request)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) generating a cryptographically signed, globally unique monotonic `X-Nonce` per request (via `wrk` LuaJIT FFI calling OpenSSL `libcrypto` `HMAC-SHA256`) so `100%` of requests pass signature verification and insert into Aurora's per-worker lock-free 4-way set-associative keyed SipHash-2-4-128 `NonceCache` (`1,024` sets x `4` ways = `4,096` slots/worker, exercising both insertion and clock eviction at steady state; `0` socket errors, `0` non-2xx/3xx). Apache APISIX `3.21.0` (`hmac-auth`) is `N/S` for anti-replay nonce caching.

| Metric | Aurora Edge (`enforce_nonce: true`, unique nonces) |
|---|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | |
| Throughput (`req/s`) | **47,991.1** (-8.1%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.82 MiB/s (0.057 Gbps) |
| Latency P50 (`ms`) | 10.25 (+7.3%) |
| Latency P90 (`ms`) | 13.66 (+8.7%) |
| Latency P99 (`ms`) | 17.53 (+9.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 |
| Socket Errors (`3 x 8s`) | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | |
| Process RSS (`MiB`) | 72.4 (+8.6%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 70,290 / 220 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.8% / 26.4% / 17.7% |
| KVM Host CPU Steal (`%st`) | 12.43% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | |
| `cycles / req` | 134,640.8 (+11.3%) |
| `instructions / req` | 77,176.0 (+15.3%) |
| `user / kernel` insns/req | 28,888 / 48,906 |
| `IPC` (`insn / cycle`) | 0.573 |
| Kernel Cycles Share (`cycles:k %`) | 74.65% (-5.84 pp) |
| Branch Miss Rate (`%`) | 1.33% (-0.03 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.18% (-0.53 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | |
| `raw_syscalls / req` | 5.01 (+0.7%) |
| `epoll_wait / req` | 0.33 |
| `read / recv* / req` | 1.87 |
| `write* / send* / req` | 1.87 |
| `futex` syscalls (`6s`) | 0 |
| `mmap/munmap/brk` (`6s`) | 0 |
| `irq:softirq_entry / req` | 1.23 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Lock-Free `NonceCache` Overhead vs P2 (`enforce_nonce: false`)**: Adding per-request unique nonce verification, `x-nonce` canonical signing, SipHash-2-4-128 hashing, and 4-way `NonceCache` insert/eviction across `1,176,096` unique nonces sustained `47,991.1 RPS` (`-8.1%` vs P1, `P50 = 10.25 ms`, `P99 = 17.53 ms`, `77,176.0 insns/req` = `+6,319` insns/req above P2, `futex = 0`, RSS `72.4 MiB`).
- **Load Generator Headroom & Guest Steal**: Pre-flight verification confirmed `velda-obs` `wrk` LuaJIT OpenSSL `libcrypto.so.3` HMAC signing sustained `162,734.7 RPS` locally against `:8081` (`>3.3x` the gateway throughput), avoiding client-side saturation. Pass 1 guest `%st` measured `12.43%`.

---

## 7. Phase 5 — Invalid Signature Flood (`64` Credentials, Bad Signatures -> `401`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` valid access keys paired with valid timestamps and invalid HMAC-SHA256 signatures, forcing full canonical HMAC-SHA256 computation and constant-time comparison before returning `401 Unauthorized` at ingress (`100%` `401`, `0` socket errors, `0` upstream `:8081` requests).

| Metric | Aurora Edge (invalid sig -> `401`) | Apache APISIX `3.21.0` (invalid sig -> `401`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **77,960.5** (+49.3%) | **46,559.4** (+16.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 22.30 MiB/s (0.187 Gbps) | 12.43 MiB/s (0.104 Gbps) |
| Latency P50 (`ms`) | 6.47 (-32.3%) | 10.68 (-15.8%) |
| Latency P90 (`ms`) | 8.59 (-31.7%) | 14.18 (-12.0%) |
| Latency P99 (`ms`) | 10.67 (-33.6%) | 18.58 (-7.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,879,100 | 1,130,459 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 67.6 (+1.3%) | 240.5 (+3.5%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 55,360 / 200 | 96,010 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 19.5% / 17.5% | 53.8% / 18.0% / 12.5% |
| KVM Host CPU Steal (`%st`) | 10.70% | 8.53% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 57,819.7 (-52.2%) | 223,716.3 (+0.1%) |
| `instructions / req` | 40,254.4 (-39.9%) | 132,966.3 (+13.8%) |
| `user / kernel` insns/req | 16,515 / 23,686 | 94,222 / 29,132 |
| `IPC` (`insn / cycle`) | 0.696 | 0.594 |
| Kernel Cycles Share (`cycles:k %`) | 73.09% (-7.40 pp) | 36.48% (-19.24 pp) |
| Branch Miss Rate (`%`) | 1.25% (-0.12 pp) | 1.40% (-0.14 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.24% (-0.46 pp) | 12.97% (-0.73 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 2.05 (-58.8%) | 1.87 (-60.5%) |
| `epoll_wait / req` | 0.32 | 0.02 |
| `read / recv* / req` | 0.86 | 0.88 |
| `write* / send* / req` | 0.86 | 0.88 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 183 |
| `irq:softirq_entry / req` | 0.59 | 1.10 |

**Sources of Measurement Variance / Error (Phase 5):**
- **Ingress Short-Circuit Rejection Throughput**: Because `401` rejections terminate at the gateway without forwarding to `:8081` (`netem 30:`), Aurora reached `77,960.5 RPS` (`+49.3%` vs P1, `1,879,100` rejections over `24s`, `P99 = 10.67 ms`, `40,254.4 insns/req`, `futex = 0`, RSS `67.6 MiB`). APISIX `hmac-auth` saturated all `4` vCPUs (`96,010 ms`) at `46,559.4 RPS` (`+16.9%` vs P1, `P99 = 18.58 ms`, `132,966.3 insns/req`, RSS `240.5 MiB`).
- **Non-2xx Counter Accounting & Guest CPU Steal**: In `wrk`, HTTP `401 Unauthorized` responses are reported under `Non-2xx / 3xx Responses`; both gateways returned `100.00%` `401` (`1,879,100/1,879,100` Aurora, `1,130,459/1,130,459` APISIX) with `0` socket errors. Pass 1 guest `%st` measured `10.70%` (Aurora) and `8.53%` (APISIX).
