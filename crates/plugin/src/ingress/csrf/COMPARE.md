# CSRF Protection Comparison (`csrf` vs Apache APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `csrf` ingress plugin (commit `99cb4a8`, single bit-test safe-method fast path, SWAR `Sec-Fetch-Site` classifier, scheme-bound `Origin`/`Referer` verification, and constant-time double-submit cookie/header verification) against Apache APISIX `3.21.0` (`csrf` plugin) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`). Vanilla NGINX `1.31.10` has no native CSRF plugin (`N/S`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`csrf`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `261,571.0 RPS`, `v2` `:8082` `260,957.1 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP baselines were measured cleanly in the same VM session. All `8` benchmark entries recorded `0` socket errors.

---

## 0. Native CSRF Protection Capability Audit

| Metric | Aurora Edge (`csrf`) | Apache APISIX `3.21.0` (`csrf`) | Vanilla NGINX `1.31.10` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| Safe-Method Fast Path | Single `u16` bit-test (`bt`) on `safe_methods` mask; zero header lookups on `GET`/`HEAD`/`OPTIONS` | Lua `table.array_find` on `SAFE_METHODS` in `access`, plus `header_filter` generating SHA-256 + Base64 `Set-Cookie` on every safe response | N/S (no native CSRF module) | N/S (manual ACL / Lua scripting only) |
| Fetch Metadata & Origin / Scheme Binding | SWAR `Sec-Fetch-Site` classifier, `Origin`/`Referer` vs `trusted_origins` & scheme-matched `Host` (`https://` iff `req.state.is_tls`), duplicate header rejection | Not enforced (checks signed cookie/header token only; cross-site `Origin` passes if token matches) | N/S | N/S |
| Double-Submit Cookie & Shadowed-Cookie Handling | Scans all `Cookie` headers/pairs and compares against prehashed header token using constant-time equality (`constant_time_eq`) | Compares `ctx.var['cookie_' .. name]` against header token + SHA-256 signature verification (OpenResty `$cookie_<name>` variable lookup) | N/S | N/S |
| Rejection Status & Cache Hygiene | `403 Forbidden` (`{"error":"csrf_rejected"}`) + `Cache-Control: no-store` | `401 Unauthorized` JSON error, no `Cache-Control: no-store` | N/S | N/S |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`csrf`) | Apache APISIX `3.21.0` (`csrf`) |
|---|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`radixtree_uri`, `csrf`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| CSRF Policy (`/api/v1/items`) | `safe_methods: [GET, HEAD, OPTIONS]`, `trusted_origins: [https://app.example.com]`, `allow_same_site: false`, `enforce_origin: true`, `double_submit: {cookie_name: csrf_token, header_name: x-csrf-token}` | `csrf`: `key: "bench-csrf-secret-key"`, `name: "csrf_token"`, `expires: 7200` |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `261,571.0 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, Shadowed Cookie & Origin Downgrade Probes

Executed from `velda-obs` against `velda-gw:8080` (HTTP) and `velda-gw:8443` (TLS, `P0.5`) backed by an HTTP/1.1 echo upstream on `:8081`.

| Metric | Aurora Edge (`csrf`) | Apache APISIX `3.21.0` (`csrf`) |
|---|---:|---:|
| **1. Safe Method, Double-Submit, Shadowed Cookie & Origin Downgrade Probes** | | |
| **P0.1** Safe `GET /api/v1/items` | `200` (proxied to `:8081`) | `200` (proxied to `:8081`, emits `Set-Cookie: csrf_token=...`) |
| **P0.2** Valid Unsafe `POST` (`Sec-Fetch-Site: same-origin` + double-submit) | `200` (proxied to `:8081`) | `200` (proxied to `:8081`, signed cookie + header verified) |
| **P0.3** Shadowed Duplicate Cookie (`Cookie: csrf_token=wrong; csrf_token=<valid>`) | `200` (all cookie instances scanned, valid token matched) | `200` (`$cookie_csrf_token` matched valid cookie) |
| **P0.4** Mismatched CSRF Token `POST` | `403`, `Cache-Control: no-store` | `401`, `Cache-Control`: `absent` |
| **P0.5** TLS `Origin` Scheme Downgrade / Cross-Site `Origin` with Valid Token | `403`, `Cache-Control: no-store` (TLS `Origin: http://...` rejected) | `200` (cross-site `Origin: https://evil.example` not checked when token matches) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Cookie & Origin Semantics (`P0.3`, `P0.5`)**: On a shadowed duplicate cookie (`Cookie: csrf_token=wrong-shadow-cookie; csrf_token=<valid>`), both Aurora (explicit multi-cookie scan) and APISIX (`$cookie_csrf_token`) returned `200`. On TLS `Origin` scheme downgrade (`Origin: http://192.168.122.10:8443` against `Host: 192.168.122.10:8443`), Aurora rejected with `403` and `Cache-Control: no-store`; APISIX's `csrf` plugin does not validate `Sec-Fetch-Site` or `Origin` headers and returned `200` on cross-site `Origin: https://evil.example` when the signed token matched.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, CSRF Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` with CSRF disabled (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (CSRF off) | Apache APISIX `3.21.0` (CSRF off) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **52,643.2** | **41,492.0** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.48 MiB/s (0.063 Gbps) | 6.53 MiB/s (0.055 Gbps) |
| Latency P50 (`ms`) | 9.49 | 12.09 |
| Latency P90 (`ms`) | 12.46 | 15.47 |
| Latency P99 (`ms`) | 15.89 | 19.41 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 67.2 | 234.2 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,390 / 210 | 94,510 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 27.9% / 19.1% | 33.0% / 32.2% / 15.7% |
| KVM Host CPU Steal (`%st`) | 13.47% | 13.43% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 130,479.5 | 231,559.2 |
| `instructions / req` | 70,194.5 | 122,951.1 |
| `user / kernel` insns/req | 19,140 / 52,916 | 62,963 / 55,951 |
| `IPC` (`insn / cycle`) | 0.538 | 0.531 |
| Kernel Cycles Share (`cycles:k %`) | 80.11% | 55.93% |
| Branch Miss Rate (`%`) | 1.37% | 1.42% |
| L1-dcache Load Miss Rate (`%`) | 10.76% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.19 | 4.91 |
| `epoll_wait / req` | 0.36 | 0.06 |
| `read / recv* / req` | 1.94 | 1.93 |
| `write* / send* / req` | 1.94 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 16 |
| `irq:softirq_entry / req` | 1.22 | 1.66 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.47%` on Aurora (`52,643.2 RPS`) and `13.43%` on APISIX (`41,492.0 RPS`).

---

## 4. Phase 2 — Safe `GET` Pass-Through (`safe_methods: [GET, HEAD, OPTIONS]`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) hitting the safe-method fast path (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`csrf`, Safe GET) | Apache APISIX `3.21.0` (`csrf`, Safe GET) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **51,819.3** (-1.6%) | **29,945.0** (-27.8%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.36 MiB/s (0.062 Gbps) | 11.71 MiB/s (0.098 Gbps) |
| Latency P50 (`ms`) | 9.62 (+1.4%) | 16.61 (+37.4%) |
| Latency P90 (`ms`) | 12.64 (+1.4%) | 21.36 (+38.1%) |
| Latency P99 (`ms`) | 16.19 (+1.9%) | 27.63 (+42.3%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 72.2 (+7.5%) | 233.3 (-0.4%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 70,600 / 200 | 95,890 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.2% / 28.8% / 18.9% | 43.3% / 25.6% / 15.2% |
| KVM Host CPU Steal (`%st`) | 13.74% | 11.57% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 122,582.2 (-6.1%) | 323,734.0 (+39.8%) |
| `instructions / req` | 66,563.1 (-5.2%) | 160,498.5 (+30.5%) |
| `user / kernel` insns/req | 18,507 / 49,764 | 92,804 / 59,561 |
| `IPC` (`insn / cycle`) | 0.543 | 0.496 |
| Kernel Cycles Share (`cycles:k %`) | 79.31% (-0.79 pp) | 47.24% (-8.69 pp) |
| Branch Miss Rate (`%`) | 1.36% (-0.01 pp) | 1.81% (+0.39 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.87% (+0.12 pp) | 14.78% (+1.03 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.15 (-0.9%) | 4.88 (-0.5%) |
| `epoll_wait / req` | 0.32 | 0.03 |
| `read / recv* / req` | 1.92 | 1.93 |
| `write* / send* / req` | 1.93 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 46 |
| `irq:softirq_entry / req` | 1.14 | 2.06 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Safe-Method Path Overhead vs P1**: Aurora executed a single bit-test (`bt`) with zero header lookups and sustained `51,819.3 RPS` (`-1.6%` vs P1, `P99 = 16.19 ms`, `66,563.1 insns/req`, `futex = 0`). APISIX's `csrf` plugin generated a fresh SHA-256 + Base64 `Set-Cookie` token in `header_filter` on every safe `GET` response, measuring `29,945.0 RPS` (`-27.8%` vs P1, `P99 = 27.63 ms`, `160,498.5 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.74%` (Aurora) and `11.57%` (APISIX).

---

## 5. Phase 3 — Valid Unsafe `POST` (`Sec-Fetch-Site` + Double-Submit)

Workload: `POST /api/v1/items` (`wrk -t4 -c512 --timeout 5s`, 2-byte `{}` body) carrying `Sec-Fetch-Site: same-origin` plus valid double-submit cookie & header token (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`csrf`, Valid POST) | Apache APISIX `3.21.0` (`csrf`, Valid POST) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **49,511.8** (-5.9%) | **25,441.9** (-38.7%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.04 MiB/s (0.059 Gbps) | 9.95 MiB/s (0.083 Gbps) |
| Latency P50 (`ms`) | 10.02 (+5.6%) | 19.40 (+60.5%) |
| Latency P90 (`ms`) | 13.30 (+6.7%) | 24.25 (+56.8%) |
| Latency P99 (`ms`) | 17.11 (+7.7%) | 34.75 (+79.0%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 72.7 (+8.2%) | 236.9 (+1.2%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 75,310 / 230 | 96,070 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.9% / 30.0% / 18.5% | 49.4% / 22.3% / 13.7% |
| KVM Host CPU Steal (`%st`) | 13.63% | 10.57% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 142,431.5 (+9.2%) | 403,373.1 (+74.2%) |
| `instructions / req` | 80,546.3 (+14.7%) | 204,663.7 (+66.5%) |
| `user / kernel` insns/req | 28,182 / 53,119 | 130,423 / 62,804 |
| `IPC` (`insn / cycle`) | 0.566 | 0.507 |
| Kernel Cycles Share (`cycles:k %`) | 75.11% (-5.00 pp) | 42.65% (-13.28 pp) |
| Branch Miss Rate (`%`) | 1.24% (-0.14 pp) | 1.88% (+0.46 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.12% (-0.64 pp) | 13.88% (+0.13 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.08 (-2.1%) | 4.72 (-3.8%) |
| `epoll_wait / req` | 0.26 | 0.03 |
| `read / recv* / req` | 1.92 | 1.87 |
| `write* / send* / req` | 1.93 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 34 |
| `irq:softirq_entry / req` | 1.26 | 2.21 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Verification Path Cost**: Aurora validated `Sec-Fetch-Site: same-origin` via SWAR and verified the double-submit cookie/header in constant time, sustaining `49,511.8 RPS` (`-5.9%` vs P1, `P99 = 17.11 ms`, `80,546.3 insns/req`, `futex = 0`). APISIX Base64-decoded, JSON-parsed, and SHA-256-verified its signed token on every `POST`, sustaining `25,441.9 RPS` (`-38.7%` vs P1, `P99 = 34.75 ms`, `204,663.7 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.63%` (Aurora) and `10.57%` (APISIX).

---

## 6. Phase 4 — CSRF Rejection Flood (`403` / `401` at Ingress)

Workload: `POST /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w3_csrf_reject.lua`) with cross-site `Sec-Fetch-Site: cross-site`, untrusted `Origin: https://evil.example`, and mismatched token, terminating `100%` of requests at ingress with `0` upstream `:8081` calls and `0` socket errors.

| Metric | Aurora Edge (POST -> `403`) | Apache APISIX `3.21.0` (POST -> `401`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **50,453.8** (-4.2%) | **44,061.7** (+6.2%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 13.66 MiB/s (0.115 Gbps) | 19.92 MiB/s (0.167 Gbps) |
| Latency P50 (`ms`) | 7.55 (-20.4%) | 11.06 (-8.5%) |
| Latency P90 (`ms`) | 13.79 (+10.7%) | 14.60 (-5.6%) |
| Latency P99 (`ms`) | 171.59 (+979.9%) | 22.80 (+17.5%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,216,964 | 1,051,089 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 73.0 (+8.6%) | 235.6 (+0.6%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 67,190 / 360 | 96,060 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 7.7% / 21.6% / 36.3% | 56.7% / 17.6% / 13.0% |
| KVM Host CPU Steal (`%st`) | 15.84% | 8.81% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.01 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 13,993 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 120,761.8 (-7.4%) | 245,834.1 (+6.2%) |
| `instructions / req` | 70,603.4 (+0.6%) | 135,956.1 (+10.6%) |
| `user / kernel` insns/req | 11,489 / 61,466 | 95,583 / 30,665 |
| `IPC` (`insn / cycle`) | 0.585 | 0.553 |
| Kernel Cycles Share (`cycles:k %`) | 88.96% (+8.85 pp) | 34.57% (-21.37 pp) |
| Branch Miss Rate (`%`) | 1.46% (+0.08 pp) | 2.62% (+1.20 pp) |
| L1-dcache Load Miss Rate (`%`) | 8.80% (-1.95 pp) | 14.35% (+0.61 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.41 (-15.0%) | 1.99 (-59.5%) |
| `epoll_wait / req` | 0.23 | 0.02 |
| `read / recv* / req` | 1.20 | 0.96 |
| `write* / send* / req` | 0.96 | 0.96 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 3 | 0 |
| `irq:softirq_entry / req` | 0.64 | 1.22 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Ingress Rejection Path & Unread `POST` Body Close**: Terminating invalid `POST` requests (carrying `Content-Length: 2`, `{}`) before upstream proxying yielded `50,453.8 RPS` on Aurora (`-4.2%` vs P1, `P50 = 7.55 ms`, `P99 = 171.59 ms`, user/kernel `11,489 / 61,466` insns/req, `4.41` syscalls/req, `futex = 0`) and `44,061.7 RPS` on APISIX (`+6.2%` vs P1, `P50 = 11.06 ms`, `P99 = 22.80 ms`, user/kernel `95,583 / 30,665` insns/req, `1.99` syscalls/req). Because Aurora rejects `POST` with a non-zero `Content-Length` during `NGX_HTTP_ACCESS_PHASE` without draining the request body first, NGINX triggers connection teardown/reconnect (`4.41` syscalls/req and `61,466` kernel insns/req, exposing `P99` to TCP handshake retries under `0.02%` `netem 20:` packet loss).
- **Non-2xx Counter Accounting & Guest Steal**: Both gateways rejected `100.00%` of requests (`1,216,964/1,216,964` Aurora `403`, `1,051,089/1,051,089` APISIX `401`) with `0` socket errors. Pass 1 guest `%st` measured `15.84%` (Aurora) and `8.81%` (APISIX).
