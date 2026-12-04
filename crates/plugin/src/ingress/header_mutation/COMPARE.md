# Request Header Mutation Comparison (`header_mutation` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `header_mutation` ingress plugin (commit `0842787`, prehashed `HeaderKey` + contiguous value arena executing `remove -> set -> append` in one flat loop) against Vanilla NGINX `1.31.10` (`proxy_set_header`) and Apache APISIX `3.21.0` (`proxy-rewrite`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`header_mutation`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `285,847.9 RPS`, `v2` `:8082` `292,918.3 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP baselines were measured cleanly in the same VM session. All `6` benchmark entries recorded `0` socket errors.

---

## 0. Native Request Header Mutation Capability Audit

| Metric | Aurora Edge (`header_mutation`) | Vanilla NGINX `1.31.10` (`proxy_set_header`) | Apache APISIX `3.21.0` (`proxy-rewrite`) |
|---|---:|---:|---:|
| Remove / Set / Append Semantics | Native deterministic `remove -> set -> append` compiled into prehashed `HeaderKey` + contiguous value arena (zero per-request hashing or heap allocs) | Native `proxy_set_header Name ""` (remove) and `proxy_set_header Name val` (set); append emulated via `"$http_name, val"` (merges into single comma-joined header) | Native `proxy-rewrite` `headers: { remove, set, add }` via Lua `ngx.req.clear_header` / `ngx.req.set_header` |
| Multi-Value Header Append Preservation | Native (emits distinct upstream header lines preserving existing values, e.g. `hop-0` and `hop-1`) | Single-header variable concatenation (`hop-0, hop-1`) | Native (emits distinct upstream header lines preserving existing values, e.g. `hop-0` and `hop-1`) |
| Physical Upstream Header Removal | Physically strips matched headers via `ngx_http_gateway_apply_header_mutations` | Physically omits header when `proxy_set_header Name ""` is set | Physically strips matched headers via `core.request.set_header(ctx, name, nil)` |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`header_mutation`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `0842787`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`proxy-rewrite`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| 8-Op Mutation Rule Set | `2` remove (`x-remove-1`, `x-remove-2`) + `4` set (`x-overwrite-1`, `x-gateway`, `x-env`, `x-region`) + `2` append (`x-trace-1`, `x-trace-2`) | 8 `proxy_set_header` directives (`2` empty-string remove, `4` static set, `2` `"$http_x_trace_*, ..."` append) | `proxy-rewrite` `headers`: `2` `remove`, `4` `set`, `2` `add` |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `285,847.9 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Upstream Header Wire-Fidelity Probes

Executed from `velda-obs` against `velda-gw:8080` backed by a raw HTTP/1.1 header-list echo upstream on `:8081` sending `X-Remove-1`, `X-Remove-2`, `X-Overwrite-1`, `X-Trace-1`, and `X-Trace-2`.

| Metric | Aurora Edge (`header_mutation`) | Vanilla NGINX `1.31.10` (`proxy_set_header`) | Apache APISIX `3.21.0` (`proxy-rewrite`) |
|---|---:|---:|---:|
| **1. Upstream Wire-Header Mutation Probes (`2` remove + `4` set + `2` append)** | | | |
| **P0.1** `remove_headers` (`X-Remove-1`, `X-Remove-2`) | Physically absent upstream (`200`) | Physically absent upstream (`200`) | Physically absent upstream (`200`) |
| **P0.2** `set_headers` (`X-Overwrite-1: old-val-1` -> `aurora-new-1` + 3 injected) | `x-overwrite-1: aurora-new-1` + 3 static headers set | `x-overwrite-1: aurora-new-1` + 3 static headers set | `x-overwrite-1: aurora-new-1` + 3 static headers set |
| **P0.3** `append_headers` (`X-Trace-1` + `X-Trace-2` preserving client values) | `x-trace-1`: `['hop-0', 'hop-1']`; `x-trace-2`: `['edge-0', 'edge-1']` | `x-trace-1`: `['hop-0, hop-1']`; `x-trace-2`: `['edge-0, edge-1']` | `x-trace-1`: `['hop-0', 'hop-1']`; `x-trace-2`: `['edge-0', 'edge-1']` |

**Sources of Measurement Variance / Error (Pass 0):**
- **Multi-Header Append Fidelity (`P0.3`)**: Both Aurora (`header_mutation`) and APISIX (`proxy-rewrite` `headers.add`) preserved existing client values as distinct header lines (`['hop-0', 'hop-1']` and `['edge-0', 'edge-1']`), whereas Vanilla NGINX `proxy_set_header` concatenated values into single comma-separated header lines (`['hop-0, hop-1']` and `['edge-0, edge-1']`). All three gateways physically removed `X-Remove-1`/`X-Remove-2` and overwrote `X-Overwrite-1` to `aurora-new-1`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Mutation Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (mutation off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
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

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.32%` on Aurora (`52,659.4 RPS`), `13.22%` on Vanilla NGINX (`52,548.3 RPS`), and `13.44%` on APISIX (`40,089.6 RPS`).

---

## 4. Phase 2 — Multi-Op Header Mutation (`2` Remove + `4` Set + `2` Append = `8` Ops/Req)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s -s /tmp/w2_hm_p2.lua`) carrying 5 incoming custom headers and applying 8 upstream mutations per request (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`header_mutation`, 8 ops) | Vanilla NGINX `1.31.10` (`proxy_set_header`, 8 ops) | Apache APISIX `3.21.0` (`proxy-rewrite`, 8 ops) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **48,903.2** (-7.1%) | **49,517.5** (-5.8%) | **32,477.9** (-19.0%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 6.95 MiB/s (0.058 Gbps) | 7.08 MiB/s (0.059 Gbps) | 5.11 MiB/s (0.043 Gbps) |
| Latency P50 (`ms`) | 10.15 (+7.4%) | 10.05 (+5.8%) | 15.52 (+23.5%) |
| Latency P90 (`ms`) | 13.50 (+8.5%) | 13.25 (+6.8%) | 19.48 (+22.6%) |
| Latency P99 (`ms`) | 17.45 (+10.0%) | 16.80 (+6.7%) | 24.03 (+21.5%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 72.2 (+8.1%) | 54.3 (-1.4%) | 235.6 (+0.4%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 76,040 / 230 | 71,540 / 0 | 95,650 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.9% / 29.7% / 19.7% | 12.3% / 29.6% / 19.3% | 39.5% / 28.0% / 15.6% |
| KVM Host CPU Steal (`%st`) | 13.79% | 13.52% | 12.15% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 140,395.0 (+8.3%) | 125,046.3 (+5.7%) | 284,246.7 (+20.0%) |
| `instructions / req` | 81,770.3 (+17.8%) | 70,885.7 (+9.0%) | 153,197.6 (+23.9%) |
| `user / kernel` insns/req | 29,454 / 52,691 | 20,719 / 51,392 | 88,523 / 57,352 |
| `IPC` (`insn / cycle`) | 0.582 | 0.567 | 0.539 |
| Kernel Cycles Share (`cycles:k %`) | 74.78% (-5.36 pp) | 80.38% (-3.16 pp) | 49.52% (-6.19 pp) |
| Branch Miss Rate (`%`) | 1.26% (-0.14 pp) | 1.16% (-0.08 pp) | 1.52% (+0.04 pp) |
| L1-dcache Load Miss Rate (`%`) | 9.96% (-0.81 pp) | 10.26% (-0.56 pp) | 14.11% (+0.37 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.09 (-2.1%) | 5.12 (-1.1%) | 4.87 (+2.4%) |
| `epoll_wait / req` | 0.25 | 0.28 | 0.04 |
| `read / recv* / req` | 1.93 | 1.93 | 1.92 |
| `write* / send* / req` | 1.94 | 1.93 | 1.92 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 11 | 0 | 6 |
| `irq:softirq_entry / req` | 1.25 | 1.19 | 1.92 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Compiled Arena + C Header Mutation vs Static `proxy_set_header` vs Lua `proxy-rewrite`**: Applying 8 mutations per request sustained `48,903.2 RPS` on Aurora (`-7.1%` vs P1, `P99 = 17.45 ms`, `81,770.3 insns/req`, `futex = 0`, RSS `72.2 MiB`), `49,517.5 RPS` on Vanilla NGINX (`-5.8%` vs P1, `P99 = 16.80 ms`, `70,885.7 insns/req`), and `32,477.9 RPS` on APISIX (`-19.0%` vs P1, `P99 = 24.03 ms`, `153,197.6 insns/req`, RSS `235.6 MiB`).
- **Incoming Header Wire Volume & Guest Steal**: Phase 2 transmits 5 additional client request headers (~110 B) compared to Phase 1 GET, adding minor HTTP parsing overhead alongside the 8 mutation operations. Pass 1 guest `%st` measured `13.79%` (Aurora), `13.52%` (NGINX), and `12.15%` (APISIX).
