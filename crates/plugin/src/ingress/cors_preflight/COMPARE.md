# CORS Preflight Comparison (`cors_preflight` vs Apache APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `cors_preflight` ingress plugin (commit `99cb4a8`, single-branch non-`OPTIONS` fast path, prehashed `204 No Content` preflight synthesis, and RFC 9110 token-validated `Access-Control-Request-Headers` reflection) against Apache APISIX `3.21.0` (`cors` plugin) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`cors_preflight`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `261,571.0 RPS`, `v2` `:8082` `260,957.1 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP baselines were measured cleanly in the same VM session. All `8` benchmark entries recorded `0` socket errors.

---

## 0. Native CORS Preflight Capability Audit

| Metric | Aurora Edge (`cors_preflight`) | Apache APISIX `3.21.0` (`cors`) | Vanilla NGINX `1.31.10` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| Non-OPTIONS Fast Path | Single-branch `req.method != HttpMethod::Options` exit in pre-route phase; zero header lookups | Lua `cors.rewrite` caches `Origin` on every request and `cors.header_filter` evaluates origin matching on every response | Manual `if ($request_method = OPTIONS)` rewrite directives only (no native origin/ACRH policy plugin) | Manual ACLs + `http-request return` rules only |
| Valid Preflight Status & RFC 9110 `204` Hygiene | `204 No Content` with prehashed `Access-Control-Allow-*` + `Vary` headers and no `Content-Length` | `200 OK` (hardcoded `return 200` in `cors.rewrite`, omitting `Content-Length` via chunked/empty transfer) | Manual | Manual |
| Disallowed Origin & Invalid ACRH Enforcement | Rejects disallowed `Origin` and non-RFC-9110 `Access-Control-Request-Headers` with `403 Forbidden`, `Vary: Origin`, and `Cache-Control: no-store` | Returns `200 OK` omitting `Access-Control-Allow-Origin` on disallowed `Origin`; reflects `Access-Control-Request-Headers` verbatim under `allow_headers: "**"` | Manual | Manual |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`cors_preflight`) | Apache APISIX `3.21.0` (`cors`) |
|---|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`radixtree_uri`, `cors`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| CORS Policy (`/api/v1/items`) | `allowed_origins: [https://app.example.com, https://*.trusted.example]`, `allowed_methods: [GET, POST, PUT, DELETE]`, `allowed_headers: [*]`, `allow_credentials: true`, `max_age_secs: 3600` | `cors`: `allow_origins: "https://app.example.com"`, `allow_methods: "GET,POST,PUT,DELETE"`, `allow_headers: "**"`, `allow_credential: true`, `max_age: 3600` |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `261,571.0 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, `204` Hygiene & Rejection Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 echo upstream on `:8081`.

| Metric | Aurora Edge (`cors_preflight`) | Apache APISIX `3.21.0` (`cors`) |
|---|---:|---:|
| **1. Non-OPTIONS Pass-Through, Valid Preflight & Rejection Probes** | | |
| **P0.1** Non-OPTIONS `GET /api/v1/items` | `200` (proxied to `:8081`) | `200` (proxied to `:8081`) |
| **P0.2** Valid `OPTIONS` Preflight (`Origin: https://app.example.com`, `ACRM: POST`, `ACRH: Content-Type, Authorization`) | `204`, `Content-Length`: `omitted`, `ACAO: https://app.example.com`, `ACAH: Content-Type, Authorization`, `ACAC: true`, `Max-Age: 3600` | `200`, `Content-Length`: `omitted`, `ACAO: https://app.example.com`, `ACAH: Content-Type, Authorization`, `ACAC: true`, `Max-Age: 3600` |
| **P0.3** Disallowed `Origin: https://evil.example` `OPTIONS` | `403`, `Vary: Origin`, `Cache-Control: no-store` | `200`, `ACAO`: `omitted`, `Cache-Control`: `absent` |
| **P0.4** Invalid `Access-Control-Request-Headers: X-Bad;Inject` `OPTIONS` | `403`, `Vary: Origin`, `Cache-Control: no-store` | `200`, reflected `ACAH: X-Bad;Inject` |

**Sources of Measurement Variance / Error (Pass 0):**
- **Status Codes & Header Sanitization (`P0.2`–`P0.4`)**: On valid preflight (`P0.2`), Aurora returned `204 No Content` without `Content-Length`, whereas APISIX returned `200 OK` (also without `Content-Length`). On disallowed `Origin` (`P0.3`), Aurora returned `403 Forbidden` with `Vary: Origin` and `Cache-Control: no-store`, whereas APISIX returned `200 OK` omitting `Access-Control-Allow-Origin`. On malformed `Access-Control-Request-Headers: X-Bad;Inject` (`P0.4`), Aurora rejected with `403`, whereas APISIX reflected the unsanitized value under `allow_headers: "**"`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, CORS Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` with CORS disabled (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (CORS off) | Apache APISIX `3.21.0` (CORS off) |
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

## 4. Phase 2 — Non-OPTIONS `GET` Pass-Through

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) passing through with CORS preflight enabled (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`cors_preflight`, GET) | Apache APISIX `3.21.0` (`cors`, GET) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **50,147.9** (-4.7%) | **34,306.6** (-17.3%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.13 MiB/s (0.060 Gbps) | 5.86 MiB/s (0.049 Gbps) |
| Latency P50 (`ms`) | 9.90 (+4.3%) | 14.75 (+22.0%) |
| Latency P90 (`ms`) | 13.13 (+5.4%) | 18.23 (+17.8%) |
| Latency P99 (`ms`) | 17.01 (+7.0%) | 22.94 (+18.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 70.8 (+5.4%) | 233.0 (-0.5%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 72,100 / 240 | 95,450 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.3% / 29.6% / 19.2% | 37.5% / 29.5% / 16.0% |
| KVM Host CPU Steal (`%st`) | 13.70% | 12.89% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 127,962.2 (-1.9%) | 262,708.7 (+13.5%) |
| `instructions / req` | 69,469.1 (-1.0%) | 135,349.1 (+10.1%) |
| `user / kernel` insns/req | 19,214 / 51,764 | 72,745 / 56,856 |
| `IPC` (`insn / cycle`) | 0.543 | 0.515 |
| Kernel Cycles Share (`cycles:k %`) | 79.21% (-0.90 pp) | 52.17% (-3.76 pp) |
| Branch Miss Rate (`%`) | 1.37% (-0.01 pp) | 1.51% (+0.09 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.78% (+0.03 pp) | 15.11% (+1.37 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.12 (-1.4%) | 4.88 (-0.5%) |
| `epoll_wait / req` | 0.28 | 0.04 |
| `read / recv* / req` | 1.94 | 1.92 |
| `write* / send* / req` | 1.94 | 1.92 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 2 |
| `irq:softirq_entry / req` | 1.23 | 1.83 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Non-OPTIONS Overhead vs P1**: Aurora exited on `req.method != HttpMethod::Options` and sustained `50,147.9 RPS` (`-4.7%` vs P1, `P99 = 17.01 ms`, `69,469.1 insns/req`, `futex = 0`). APISIX evaluated `cors.rewrite` + `cors.header_filter` in Lua on every `GET`, measuring `34,306.6 RPS` (`-17.3%` vs P1, `P99 = 22.94 ms`, `135,349.1 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.70%` (Aurora) and `12.89%` (APISIX).

---

## 5. Phase 3 — Valid `OPTIONS` Preflight Flood (`204` / `200` at Ingress)

Workload: `OPTIONS /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w3_cors_valid.lua`) with allowed `Origin: https://app.example.com`, `Access-Control-Request-Method: POST`, and `Access-Control-Request-Headers: Content-Type, Authorization`, terminating `100%` of requests at ingress with `0` upstream `:8081` calls and `0` socket errors.

| Metric | Aurora Edge (OPTIONS -> `204`) | Apache APISIX `3.21.0` (OPTIONS -> `200`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **76,226.2** (+44.8%) | **65,736.2** (+58.4%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 34.31 MiB/s (0.288 Gbps) | 26.64 MiB/s (0.223 Gbps) |
| Latency P50 (`ms`) | 6.61 (-30.3%) | 7.64 (-36.8%) |
| Latency P90 (`ms`) | 8.78 (-29.5%) | 10.10 (-34.7%) |
| Latency P99 (`ms`) | 11.09 (-30.2%) | 12.57 (-35.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 71.0 (+5.6%) | 234.9 (+0.3%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 57,310 / 180 | 92,200 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 21.3% / 18.1% | 37.8% / 26.5% / 15.5% |
| KVM Host CPU Steal (`%st`) | 11.79% | 11.73% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 61,297.2 (-53.0%) | 128,566.5 (-44.5%) |
| `instructions / req` | 44,335.3 (-36.8%) | 90,597.9 (-26.3%) |
| `user / kernel` insns/req | 18,760 / 25,790 | 57,773 / 27,300 |
| `IPC` (`insn / cycle`) | 0.723 | 0.705 |
| Kernel Cycles Share (`cycles:k %`) | 74.19% (-5.92 pp) | 44.88% (-11.05 pp) |
| Branch Miss Rate (`%`) | 1.14% (-0.24 pp) | 1.14% (-0.28 pp) |
| L1-dcache Load Miss Rate (`%`) | 9.69% (-1.06 pp) | 14.30% (+0.56 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 2.26 (-56.5%) | 2.05 (-58.2%) |
| `epoll_wait / req` | 0.33 | 0.07 |
| `read / recv* / req` | 0.96 | 0.96 |
| `write* / send* / req` | 0.97 | 0.96 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 |
| `irq:softirq_entry / req` | 0.65 | 0.90 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Local Preflight Termination**: Terminating valid preflights at ingress without traversing `netem 30:` (`:8081`) yielded `76,226.2 RPS` on Aurora (`+44.8%` vs P1, `P99 = 11.09 ms`, `44,335.3 insns/req`, `2.26` syscalls/req, `futex = 0`) and `65,736.2 RPS` on APISIX (`+58.4%` vs P1, `P99 = 12.57 ms`, `90,597.9 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `11.79%` (Aurora) and `11.73%` (APISIX).

---

## 6. Phase 4 — Disallowed `OPTIONS` Preflight Flood (`403` / `200` at Ingress)

Workload: `OPTIONS /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w3_cors_reject.lua`) with disallowed `Origin: https://evil.example`, terminating `100%` of requests at ingress with `0` socket errors.

| Metric | Aurora Edge (Disallowed -> `403`) | Apache APISIX `3.21.0` (Disallowed -> `200`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **76,437.0** (+45.2%) | **66,830.8** (+61.1%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 20.63 MiB/s (0.173 Gbps) | 12.17 MiB/s (0.102 Gbps) |
| Latency P50 (`ms`) | 6.58 (-30.7%) | 7.49 (-38.0%) |
| Latency P90 (`ms`) | 8.76 (-29.7%) | 10.02 (-35.2%) |
| Latency P99 (`ms`) | 11.12 (-30.0%) | 13.57 (-30.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,835,794 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 70.7 (+5.3%) | 234.4 (+0.1%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 56,430 / 200 | 89,360 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.6% / 21.8% / 18.3% | 35.8% / 26.7% / 15.9% |
| KVM Host CPU Steal (`%st`) | 11.95% | 11.87% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 57,927.2 (-55.6%) | 115,186.9 (-50.3%) |
| `instructions / req` | 39,751.4 (-43.4%) | 77,155.2 (-37.2%) |
| `user / kernel` insns/req | 14,550 / 25,562 | 47,485 / 25,601 |
| `IPC` (`insn / cycle`) | 0.686 | 0.670 |
| Kernel Cycles Share (`cycles:k %`) | 76.93% (-3.18 pp) | 47.14% (-8.79 pp) |
| Branch Miss Rate (`%`) | 1.22% (-0.15 pp) | 1.13% (-0.29 pp) |
| L1-dcache Load Miss Rate (`%`) | 9.88% (-0.88 pp) | 15.07% (+1.32 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 2.19 (-57.8%) | 2.04 (-58.3%) |
| `epoll_wait / req` | 0.33 | 0.10 |
| `read / recv* / req` | 0.93 | 0.96 |
| `write* / send* / req` | 0.93 | 0.96 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 1 |
| `irq:softirq_entry / req` | 0.61 | 0.88 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Rejection Status & Throughput**: Aurora rejected `100.00%` of disallowed preflights with `403 Forbidden` + `Vary: Origin` + `Cache-Control: no-store` (`1,835,794/1,835,794`) at `76,437.0 RPS` (`+45.2%` vs P1, `P99 = 11.12 ms`, `39,751.4 insns/req`, `futex = 0`). APISIX returned `200 OK` without `Access-Control-Allow-Origin` (`0` non-2xx/3xx) at `66,830.8 RPS` (`+61.1%` vs P1, `P99 = 13.57 ms`, `77,155.2 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `11.95%` (Aurora) and `11.87%` (APISIX).
