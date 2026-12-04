# HTTPS Redirect Comparison (`https_redirect` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `https_redirect` ingress plugin (commit `0842787`, single-branch `req.state.is_tls` fast-path + stack-staged RFC 3986 `Location` builder) against Vanilla NGINX `1.31.10` (`return 308`) and Apache APISIX `3.21.0` (`redirect` `http_to_https`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`https_redirect`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `285,847.9 RPS`, `v2` `:8082` `292,918.3 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP (:8080) and HTTPS/TLS (:8443) baselines were measured cleanly in the same VM session. All `12` benchmark entries recorded `0` socket errors.

---

## 0. Native HTTPS Redirect Capability Audit

| Metric | Aurora Edge (`https_redirect`) | Vanilla NGINX `1.31.10` (`return 308`) | Apache APISIX `3.21.0` (`redirect`) |
|---|---:|---:|---:|
| TLS Fast-Path Detection | Single-branch `req.state.is_tls` check (`r->connection->ssl != NULL`), zero header lookups on HTTPS | Separate `server {}` blocks for `:8080` (plaintext `return 308`) and `:8443 ssl` (proxy) | Lua `redirect.rewrite` inspects `X-Forwarded-Proto` (sanitized to `$scheme` by `more_set_input_headers`) on every HTTP & HTTPS request |
| Redirect Status & Port Configuration | Configurable `status_code` (`301`/`302`/`307`/`308`, default `308`) and `https_port` (omitted when `443`); stack-staged `Location` buffer up to 2 KiB | Configurable status (`return 308 https://$host:8443$request_uri;`) | `http_to_https: true` hardcodes `301` for `GET`/`HEAD` and `308` for other methods; port derived from `apisix.ssl.listen` |
| Missing/Malformed Authority Protection | Validates `Host`, `path`, and `query` as RFC 3986 bytes; rejects missing or invalid `Host` with `400` + `Cache-Control: no-store` | NGINX HTTP/1.1 parser rejects `@` in `Host` (`400`), but HTTP/1.0 missing `Host` redirects to `https://_:8443/...` using `server_name _` | NGINX HTTP/1.1 parser rejects `@` in `Host` (`400`), but HTTP/1.0 missing `Host` redirects to `https://_:8443/...` |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: HTTP phases run `wrk -t4 -c512 --timeout 5s` and HTTPS/TLS phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`https_redirect`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`radixtree_uri`, `redirect`) |
| TLS & Worker Configuration | `worker_processes 4`, `reuseport`, `:8080` HTTP + `:8443 ssl` ECDSA `prime256v1` (`TLSv1.2 TLSv1.3`, `ssl_session_cache shared:SSL:20m`), `keepalive 512` | Identical 4 workers, `:8080` HTTP + `:8443 ssl` ECDSA `prime256v1` cert, `ssl_session_cache shared:SSL:20m`, `keepalive 512` | Identical 4 workers, `:8080` HTTP + `:8443 ssl` ECDSA `prime256v1` cert (`fallback_sni: bench.local`), `ssl_session_cache shared:SSL:20m`, `keepalive: 512` |
| HTTPS Redirect Policy | `https_redirect`: `status_code: 308`, `https_port: 8443`, `trust_x_forwarded_proto: false` on `/api/v1/items` | `location /api/v1/items { return 308 https://$host:8443$request_uri; }` on `:8080`; proxy on `:8443 ssl` | `redirect`: `http_to_https: true` on `/api/v1/items*` (shared across `:8080` and `:8443 ssl`) |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `285,847.9 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, XFP Anti-Spoofing & Host Validation Probes

Executed from `velda-obs` against `velda-gw:8080` (HTTP) and `velda-gw:8443` (ECDSA P-256 TLS) backed by an echo upstream on `:8081`.

| Metric | Aurora Edge (`https_redirect`) | Vanilla NGINX `1.31.10` (`return 308`) | Apache APISIX `3.21.0` (`redirect`) |
|---|---:|---:|---:|
| **1. Plaintext Redirect, Spoofed XFP, Authority Hygiene & TLS Pass-Through Probes** | | | |
| **P0.1** Plaintext HTTP + spoofed `X-Forwarded-Proto: https` (`GET /api/v1/items?a=1`) | `308`, `Location: https://192.168.122.10:8443/api/v1/items?a=1` | `308`, `Location: https://192.168.122.10:8443/api/v1/items?a=1` | `301`, `Location: https://192.168.122.10:8443/api/v1/items?a=1` |
| **P0.2a** Open-redirect `Host: evil.com@good.com` (`HTTP/1.1`) | `400` (blocked at NGINX HTTP/1.1 host parser) | `400` (blocked at NGINX HTTP/1.1 host parser) | `400` (blocked at NGINX HTTP/1.1 host parser) |
| **P0.2b** Missing `Host` header (`GET /api/v1/items HTTP/1.0`) | `400`, `Cache-Control: no-store` | `308`, `Location: https://_:8443/api/v1/items` | `301`, `Location: https://_:8443/api/v1/items` |
| **P0.3** Real TLS `GET https://192.168.122.10:8443/api/v1/items` | `200` (proxied to `:8081`) | `200` (proxied to `:8081`) | `200` (proxied to `:8081`) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Spoofed `X-Forwarded-Proto: https` (`P0.1`)**: Aurora ignored `X-Forwarded-Proto: https` (`trust_x_forwarded_proto: false`) and redirected with `308` to `https://192.168.122.10:8443/api/v1/items?a=1`; Vanilla NGINX redirected `308` from its dedicated plaintext server block; APISIX `3.21.0` overwrote untrusted `X-Forwarded-Proto` via `more_set_input_headers "X-Forwarded-Proto: $scheme"` in its generated NGINX template and redirected with `301` (`http_to_https` hardcodes `301` for `GET`/`HEAD`).
- **Authority Hygiene (`P0.2a`, `P0.2b`)**: On `HTTP/1.1` with `Host: evil.com@good.com`, NGINX's HTTP/1.1 parser rejected `@` with `400` before plugin execution across all three gateways (Aurora's Rust `extract_valid_host` enforces the same character LUT natively across non-HTTP/1.1 paths). On `HTTP/1.0` without a `Host` header (`P0.2b`), Aurora's `https_redirect` rejected the request in Rust with `400` and `Cache-Control: no-store`, whereas Vanilla NGINX (`308`) and APISIX (`301`) emitted synthetic `Location: https://_:8443/api/v1/items` redirects using `server_name _`.

---

## 3. Phase 1A — Baseline Raw HTTP Proxy (`:8080` -> `:8081`)

Workload: Plaintext `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (HTTP raw) | Vanilla NGINX `1.31.10` (HTTP raw) | Apache APISIX `3.21.0` (HTTP raw) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **52,659.4** | **52,548.3** | **40,089.6** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.48 MiB/s (0.063 Gbps) | 7.52 MiB/s (0.063 Gbps) | 6.31 MiB/s (0.053 Gbps) |
| Latency P50 (`ms`) | 9.45 | 9.50 | 12.57 |
| Latency P90 (`ms`) | 12.44 | 12.41 | 15.89 |
| Latency P99 (`ms`) | 15.87 | 15.75 | 19.77 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 66.8 | 55.1 | 234.6 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,300 / 200 | 67,000 / 0 | 94,870 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 28.1% / 19.1% | 10.2% / 28.1% / 19.2% | 33.6% / 31.9% / 16.4% |
| KVM Host CPU Steal (`%st`) | 13.32% | 13.22% | 13.44% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 129,660.4 | 118,280.1 | 236,967.4 |
| `instructions / req` | 69,434.8 | 65,028.4 | 123,615.1 |
| `user / kernel` insns/req | 18,933 / 52,596 | 15,345 / 51,405 | 63,388 / 56,397 |
| `IPC` (`insn / cycle`) | 0.536 | 0.550 | 0.522 |
| Kernel Cycles Share (`cycles:k %`) | 80.14% | 83.54% | 55.71% |
| Branch Miss Rate (`%`) | 1.40% | 1.24% | 1.48% |
| L1-dcache Load Miss Rate (`%`) | 10.78% | 10.82% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.20 | 5.17 | 4.75 |
| `epoll_wait / req` | 0.37 | 0.34 | 0.05 |
| `read / recv* / req` | 1.93 | 1.93 | 1.87 |
| `write* / send* / req` | 1.93 | 1.93 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 1 | 10 |
| `irq:softirq_entry / req` | 1.24 | 1.20 | 1.55 |

**Sources of Measurement Variance / Error (Phase 1A):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.32%` on Aurora (`52,659.4 RPS`), `13.22%` on Vanilla NGINX (`52,548.3 RPS`), and `13.44%` on APISIX (`40,089.6 RPS`).

---

## 4. Phase 1B — Baseline Raw HTTPS/TLS Proxy (`:8443` -> `:8081`)

Workload: TLS `GET https://192.168.122.10:8443/api/v1/items` (`wrk -t4 -c512 --timeout 5s`, ECDSA `prime256v1`, TLS 1.3 keep-alive) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (TLS raw) | Vanilla NGINX `1.31.10` (TLS raw) | Apache APISIX `3.21.0` (TLS raw) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8443 TLS`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **46,068.3** | **45,917.8** | **32,403.7** |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.55 MiB/s (0.055 Gbps) | 6.57 MiB/s (0.055 Gbps) | 5.10 MiB/s (0.043 Gbps) |
| Latency P50 (`ms`) | 10.62 | 10.60 | 15.43 |
| Latency P90 (`ms`) | 13.93 | 14.08 | 18.49 |
| Latency P99 (`ms`) | 18.72 | 19.20 | 21.95 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 99.3 | 81.1 | 264.5 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 84,900 / 250 | 83,670 / 0 | 95,860 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 22.9% / 32.6% / 17.4% | 21.4% / 32.1% / 17.0% | 42.0% / 26.7% / 15.1% |
| KVM Host CPU Steal (`%st`) | 13.40% | 13.26% | 11.45% |
| VFS `/proc/io` `syscr / syscw` per req | 2.01 / 2.01 | 2.01 / 2.01 | 2.02 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 175,449.1 | 165,501.8 | 321,103.6 |
| `instructions / req` | 89,466.6 | 87,678.3 | 153,407.9 |
| `user / kernel` insns/req | 34,973 / 54,695 | 33,808 / 54,143 | 86,252 / 59,830 |
| `IPC` (`insn / cycle`) | 0.510 | 0.530 | 0.478 |
| Kernel Cycles Share (`cycles:k %`) | 66.18% | 67.78% | 47.49% |
| Branch Miss Rate (`%`) | 1.43% | 1.24% | 1.94% |
| L1-dcache Load Miss Rate (`%`) | 10.81% | 10.77% | 13.71% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.96 | 5.96 | 5.92 |
| `epoll_wait / req` | 0.15 | 0.18 | 0.04 |
| `read / recv* / req` | 2.89 | 2.88 | 2.91 |
| `write* / send* / req` | 1.93 | 1.92 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 25 |
| `irq:softirq_entry / req` | 1.34 | 1.28 | 2.09 |

**Sources of Measurement Variance / Error (Phase 1B):**
- **TLS Framing & Guest CPU Steal (`%st`)**: TLS record encryption/decryption over `netem 20:` (`:8443`) reduced raw pass-through throughput relative to HTTP (`:8080`) to `46,068.3 RPS` on Aurora (`%st = 13.40%`), `45,917.8 RPS` on Vanilla NGINX (`%st = 13.26%`), and `32,403.7 RPS` on APISIX (`%st = 11.45%`).

---

## 5. Phase 2 — Plaintext HTTP -> `308` / `301` Redirect Flood (`:8080`)

Workload: Plaintext `GET /api/v1/items?a=1` (`wrk -t4 -c512 --timeout 5s`), returning `100%` `308` (Aurora, Vanilla NGINX) or `301` (APISIX `http_to_https`) at ingress with `0` upstream `:8081` requests and `0` socket errors.

| Metric | Aurora Edge (`https_redirect` -> `308`) | Vanilla NGINX `1.31.10` (`return 308`) | Apache APISIX `3.21.0` (`redirect` -> `301`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1A HTTP Raw)** | | | |
| Throughput (`req/s`) | **79,081.2** (+50.2%) | **77,881.6** (+48.2%) | **67,863.1** (+69.3%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 18.18 MiB/s (0.153 Gbps) | 29.19 MiB/s (0.245 Gbps) | 29.84 MiB/s (0.250 Gbps) |
| Latency P50 (`ms`) | 6.39 (-32.4%) | 6.48 (-31.8%) | 7.39 (-41.2%) |
| Latency P90 (`ms`) | 8.47 (-31.9%) | 8.60 (-30.7%) | 9.88 (-37.8%) |
| Latency P99 (`ms`) | 10.45 (-34.2%) | 10.78 (-31.6%) | 12.51 (-36.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 65.7 (-1.6%) | 51.1 (-7.3%) | 230.6 (-1.7%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 48,690 / 170 | 49,680 / 0 | 89,480 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 9.0% / 19.1% / 19.0% | 7.2% / 20.8% / 18.4% | 35.4% / 27.3% / 16.0% |
| KVM Host CPU Steal (`%st`) | 10.76% | 11.39% | 12.03% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 54,000.1 (-58.4%) | 49,292.3 (-58.3%) | 121,635.4 (-48.7%) |
| `instructions / req` | 34,966.9 (-49.6%) | 31,858.8 (-51.0%) | 79,468.9 (-35.7%) |
| `user / kernel` insns/req | 10,257 / 25,398 | 7,407 / 25,293 | 47,786 / 27,225 |
| `IPC` (`insn / cycle`) | 0.648 | 0.646 | 0.653 |
| Kernel Cycles Share (`cycles:k %`) | 81.64% (+1.50 pp) | 86.37% (+2.82 pp) | 47.90% (-7.81 pp) |
| Branch Miss Rate (`%`) | 1.37% (-0.03 pp) | 1.12% (-0.12 pp) | 1.17% (-0.31 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.82% (+0.05 pp) | 10.02% (-0.80 pp) | 15.72% (+1.98 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 2.25 (-56.8%) | 2.30 (-55.5%) | 2.02 (-57.5%) |
| `epoll_wait / req` | 0.38 | 0.37 | 0.10 |
| `read / recv* / req` | 0.93 | 0.96 | 0.96 |
| `write* / send* / req` | 0.93 | 0.96 | 0.96 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 9 |
| `irq:softirq_entry / req` | 0.57 | 0.56 | 0.88 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Stack-Staged Redirect vs NGINX `return 308` vs Lua `redirect`**: Terminating redirects at ingress without upstream traversal yielded `79,081.2 RPS` on Aurora (`+50.2%` vs P1A, `P99 = 10.45 ms`, `34,966.9 insns/req`, `futex = 0`), `77,881.6 RPS` on Vanilla NGINX (`+48.2%` vs P1A, `31,858.8 insns/req`), and `67,863.1 RPS` on APISIX (`+69.3%` vs P1A, `79,468.9 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `10.76%` (Aurora), `11.39%` (NGINX), and `12.03%` (APISIX).

---

## 6. Phase 3 — HTTPS/TLS Pass-Through With Redirect Active (`:8443` -> `:8081`)

Workload: TLS `GET https://192.168.122.10:8443/api/v1/items` (`wrk -t4 -c512 --timeout 5s`) with HTTPS redirection configured on the route/gateway (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`is_tls` fast-path) | Vanilla NGINX `1.31.10` (TLS server) | Apache APISIX `3.21.0` (`redirect` active on TLS) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8443 TLS`, 3 x `8s` Median, vs P1B TLS Raw)** | | | |
| Throughput (`req/s`) | **45,549.4** (-1.1%) | **45,507.0** (-0.9%) | **26,832.8** (-17.2%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.47 MiB/s (0.054 Gbps) | 6.51 MiB/s (0.055 Gbps) | 4.22 MiB/s (0.035 Gbps) |
| Latency P50 (`ms`) | 10.72 (+0.9%) | 10.72 (+1.1%) | 18.72 (+21.3%) |
| Latency P90 (`ms`) | 14.02 (+0.6%) | 14.06 (-0.1%) | 22.64 (+22.4%) |
| Latency P99 (`ms`) | 18.46 (-1.4%) | 18.92 (-1.5%) | 26.36 (+20.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 96.4 (-3.0%) | 79.4 (-2.1%) | 267.2 (+1.0%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 85,470 / 230 | 84,810 / 0 | 95,940 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 23.3% / 32.4% / 17.9% | 21.0% / 34.0% / 17.2% | 44.9% / 25.0% / 14.1% |
| KVM Host CPU Steal (`%st`) | 13.27% | 13.55% | 11.22% |
| VFS `/proc/io` `syscr / syscw` per req | 2.01 / 2.01 | 2.01 / 2.01 | 2.03 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 174,454.8 (-0.6%) | 158,697.4 (-4.1%) | 347,407.3 (+8.2%) |
| `instructions / req` | 89,681.3 (+0.2%) | 84,289.0 (-3.9%) | 163,512.0 (+6.6%) |
| `user / kernel` insns/req | 35,420 / 54,310 | 32,549 / 51,603 | 94,104 / 61,551 |
| `IPC` (`insn / cycle`) | 0.514 | 0.531 | 0.471 |
| Kernel Cycles Share (`cycles:k %`) | 65.86% (-0.32 pp) | 67.60% (-0.17 pp) | 45.08% (-2.41 pp) |
| Branch Miss Rate (`%`) | 1.43% (+0.00 pp) | 1.22% (-0.03 pp) | 1.92% (-0.02 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.93% (+0.12 pp) | 10.90% (+0.13 pp) | 15.09% (+1.37 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.94 (-0.3%) | 5.99 (+0.6%) | 5.90 (-0.4%) |
| `epoll_wait / req` | 0.15 | 0.17 | 0.04 |
| `read / recv* / req` | 2.88 | 2.90 | 2.90 |
| `write* / send* / req` | 1.92 | 1.93 | 1.92 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 17 |
| `irq:softirq_entry / req` | 1.29 | 1.34 | 2.23 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Single-Branch `is_tls` Fast-Path vs Lua Plugin Execution**: On TLS pass-through, Aurora executed a single `req.state.is_tls` branch and sustained `45,549.4 RPS` (`-1.1%` vs P1B TLS raw, `P99 = 18.46 ms`, `89,681.3 insns/req`, `futex = 0`). Vanilla NGINX (separate TLS `server {}` block) sustained `45,507.0 RPS` (`-0.9%` vs P1B). APISIX ran `redirect.rewrite` in Lua on every TLS request, dropping to `26,832.8 RPS` (`-17.2%` vs P1B, `P99 = 26.36 ms`, `163,512.0 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.27%` (Aurora), `13.55%` (NGINX), and `11.22%` (APISIX).
