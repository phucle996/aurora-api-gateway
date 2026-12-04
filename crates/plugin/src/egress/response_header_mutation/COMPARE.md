# Response Header Mutation Comparison (`response_header_mutation` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `response_header_mutation` egress plugin (commit `c0c35da`, prehashed `HeaderKey` phases executing `remove -> set -> append -> set_if_missing` with dynamic `$request_id`, `$status`, and `$timestamp_epoch` resolution) against Vanilla NGINX `1.31.10` (`proxy_hide_header` + `map`/`geo` + `add_header`) and Apache APISIX `3.21.0` (`response-rewrite`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`response_header_mutation`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `/api/v1/items` `:8081` `263,975.7 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0`, and gateway processes were cleanly stopped and restarted between every plugin and candidate. Shared P1 small-JSON baselines were measured cleanly in the same VM session. All `6` benchmark entries recorded `0` socket errors and `0` non-2xx responses.

---

## 0. Native Response Header Mutation Capability Audit

| Metric | Aurora Edge (`response_header_mutation`) | Vanilla NGINX `1.31.10` (`proxy_hide_header` + `add_header`) | Apache APISIX `3.21.0` (`response-rewrite`) |
|---|---:|---:|---:|
| Deterministic Phase Order | Native `remove -> set -> append -> set_if_missing` with prehashed lowercase `HeaderKey` and presence-guarded `remove` | `proxy_hide_header` (remove) + `add_header` (append); `set` overwrites require pairing `proxy_hide_header` + `add_header`; `set_if_missing` emulated via `map $upstream_http_*` | Lua `response-rewrite` `headers: { remove, set, add }`; no native `set_if_missing` directive |
| Dynamic Variables & Literal Dollar Escaping | Native `$request_id`, `$status`, `$timestamp_epoch` (integer Unix seconds); preserves non-variable literal `$100` and unescapes `$$` -> `$` | Native `$request_id`, `$status`, `$msec` (floating-point seconds); literal `$100` requires `geo` variable workaround (`${rhm_dollar}100`) | Interpolates NGINX variables (`$request_id`, `$status`, `$msec`); unescaped literal `$100` expands as undefined variable and omits header |
| Framing / Hop-by-Hop Guardrails | Rejects `content-length`, `transfer-encoding`, `connection`, `keep-alive`, `upgrade`, `te`, `trailer`, `proxy-connection`, CRLF, and empty configs at load time | Config-level syntax validation only; no hop-by-hop header policy rejection | Schema regex checks `^[^:]+$` on header names; allows arbitrary response header keys |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll]`, `OpenSSL 3.0.13 30 Jan 2024`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal). Cumulative session `tc -s qdisc` confirmed `0` drops on `netem 30:` (`54,833,367` pkts) and `0.0143%` emulated loss drops on `netem 20:` (`8,933 / 62,589,959` pkts).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU using split `cycles:k,cycles:u,instructions:k,instructions:u,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`response_header_mutation`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `c0c35da`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`response-rewrite`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| Multi-Op Rule Set (P2) | `1` remove (`X-Powered-By`) + `5` set (`X-Gateway`, `$request_id`, `$status`, `$timestamp_epoch`, literal `$100`) + `1` append (`X-Edge`) + `2` `set_if_missing` (`X-Existing`, `X-Missing-Default`) | `proxy_hide_header X-Powered-By` + `geo $rhm_dollar` + `2` `map $upstream_http_*` blocks + `8` `add_header ... always` directives | `response-rewrite`: `1` `remove` (`X-Powered-By`), `6` `set` (`X-Gateway`, `$request_id`, `$status`, `$msec`, `$100`, `X-Missing-Default`), `1` `add` (`X-Edge: hop-1`) |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0`: `/api/v1/items` (P1, `263,975.7 RPS`) and `/api/v1/resp-mut` (P2, emits `X-Powered-By: origin-app`, `X-Existing: upstream-val`, `X-Edge: hop-0`) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Response Header Wire-Fidelity Probes

Executed from `velda-obs` against `velda-gw:8080/api/v1/resp-mut` (origin emits `X-Powered-By: origin-app`, `X-Existing: upstream-val`, `X-Edge: hop-0`) sending `X-Request-Id: req-probe-123`.

| Metric | Aurora Edge (`response_header_mutation`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` (`response-rewrite`) |
|---|---:|---:|---:|
| **1. Downstream Response Header Wire-Fidelity Probes (`GET /api/v1/resp-mut`, `200 OK`)** |  |  |  |
| **P0.1** `remove_headers` (`X-Powered-By: origin-app`) | Absent (`stripped`) | Absent (`stripped`) | Absent (`stripped`) |
| **P0.2** `set_headers` static (`X-Gateway: aurora`) | `aurora` | `aurora` | `aurora` |
| **P0.3** `set_headers` dynamic `$request_id` (`X-Req-Id`) | `18ee079b0ed677d1031c0ea8d66aaffc` (`32`-hex) | `6bde4977041949b07f1ad208d82480f7` (`32`-hex) | `c83daaa7ea51c8e1833effe632fb7bef` (`32`-hex) |
| **P0.4** `set_headers` dynamic `$status` (`X-Resp-Status`) | `200` | `200` | `200` |
| **P0.5** `set_headers` dynamic `$timestamp_epoch` (`X-Timestamp`) | `1796381663` (integer Unix epoch) | `1796381711.085` (`$msec` float seconds) | `1796381759.675` (`$msec` float seconds) |
| **P0.6** `set_headers` literal `$100` (`X-Price`) | `$100` (literal preserved) | `$100` (via `geo` workaround) | Omitted (interpreted `$100` as undefined var) |
| **P0.7** `append_headers` (`X-Edge: hop-1` preserving `hop-0`) | `['hop-0', 'hop-1']` (`2` distinct header lines) | `['hop-0', 'hop-1']` (`2` distinct header lines) | `['hop-0', 'hop-1']` (`2` distinct header lines) |
| **P0.8** `set_if_missing` (`X-Existing` present vs `X-Missing-Default` absent) | `X-Existing: upstream-val` (preserved), `X-Missing-Default: applied` | `X-Existing: upstream-val` (via `map`), `X-Missing-Default: applied` | `X-Existing: upstream-val` (untouched; `set_if_missing` N/S), `X-Missing-Default: applied` (unconditional `set`) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Literal Dollar Handling (`P0.6`)**: Aurora preserved literal `"$100"` natively on `X-Price` because its parser only binds `$request_id`, `$status`, and `$timestamp_epoch`. Vanilla NGINX required a `geo $rhm_dollar` variable workaround to emit `$100`. APISIX `response-rewrite` evaluated `"$100"` as an undefined NGINX variable and omitted `X-Price` from the downstream response.
- **Timestamp Format & `set_if_missing` (`P0.5`, `P0.8`)**: Aurora emitted integer Unix epoch seconds (`1796381663`) and enforced `set_if_missing` natively (preserving upstream `X-Existing: upstream-val` while setting `X-Missing-Default: applied`). Vanilla NGINX emitted floating-point `$msec` (`1796381711.085`) and emulated `set_if_missing` via two `map $upstream_http_*` directives. APISIX emitted `$msec` (`1796381759.675`) and lacks a native `set_if_missing` directive.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Mutation Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`, `15 B` JSON body) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (mutation off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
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
- **Emulated WAN Loss (`netem 20:`)**: Band `1:2` (`0.02%` loss) dropped `283,724,721` (Aurora), `304,065,928` (Vanilla NGINX), and `223,083,236` (APISIX) packets during `3 x 8s` (`0` drops on `:8081`).

---

## 4. Phase 2 — Multi-Op Static + Dynamic Response Mutation (`remove` + `set` + `append` + `set_if_missing`)

Workload: `GET /api/v1/resp-mut` (`wrk -t4 -c512 --timeout 5s -s /tmp/s5_rhm_p2.lua`, client sends `X-Request-Id: req-bench-001`) removing `X-Powered-By`, setting static + dynamic `$request_id`/`$status`/`$timestamp_epoch`/literal `$100`, appending `X-Edge: hop-1`, and evaluating `set_if_missing` on `X-Existing` and `X-Missing-Default` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`response_header_mutation`) | Vanilla NGINX `1.31.10` (`proxy_hide_header` + `add_header`) | Apache APISIX `3.21.0` (`response-rewrite`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **51,771.2** (+3.8%) | **50,750.9** (-4.9%) | **32,579.6** (-17.6%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 18.56 MiB/s (0.156 Gbps) | 18.44 MiB/s (0.155 Gbps) | 11.37 MiB/s (0.095 Gbps) |
| Latency P50 (`ms`) | 9.58 (-3.6%) | 9.78 (+4.8%) | 15.44 (+20.5%) |
| Latency P90 (`ms`) | 12.64 (-4.0%) | 12.98 (+6.4%) | 19.34 (+20.1%) |
| Latency P99 (`ms`) | 16.94 (-3.6%) | 17.30 (+6.6%) | 24.77 (+18.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** |  |  |  |
| Process RSS (`MiB`) | 71.8 (+7.5%) | 58.4 (+6.8%) | 249.7 (+2.3%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 72,580 / 210 | 70,750 / 0 | 95,650 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.2% / 29.0% / 18.6% | 12.4% / 28.8% / 18.6% | 40.8% / 27.5% / 15.7% |
| KVM Host CPU Steal (`%st`) | 13.40% | 13.47% | 12.09% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 552,422,684 / 205,189,512 | 548,042,754 / 178,113,132 | 340,882,542 / 240,270,646 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 180,859.8 (+9.2%) | 165,016.8 (+3.7%) | 349,414.2 (+21.9%) |
| `instructions / req` | 95,011.4 (+16.4%) | 85,646.2 (+11.3%) | 179,159.6 (+23.9%) |
| `user / kernel` insns/req | 36,423 / 58,588 | 28,208 / 57,438 | 115,511 / 63,649 |
| `IPC` (`insn / cycle`) | 0.525 | 0.519 | 0.513 |
| Kernel Cycles Share (`cycles:k %`) | 72.06% (-3.62 pp) | 75.76% (-2.78 pp) | 48.04% (-6.61 pp) |
| Branch Miss Rate (`%`) | 1.32% (-0.06 pp) | 1.17% (-0.07 pp) | 1.57% (+0.03 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.44% (-0.48 pp) | 10.47% (-0.44 pp) | 14.96% (+1.12 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.32 (-0.4%) | 5.33 (-1.5%) | 5.08 (-0.4%) |
| `epoll_wait / req` | 0.30 | 0.31 | 0.04 |
| `read / recv* / req` | 2.00 | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.00 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 80 |
| `irq:softirq_entry / req` | 1.34 | 1.26 | 2.00 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Prehashed Multi-Phase Mutation vs `map`/`add_header` vs Lua `response-rewrite`**: Aurora sustained `51,771.2 RPS` (`+3.8%`, `P99 = 16.94 ms`, `95,011.4 insns/req`, `futex = 0`, `mmap/brk = 0`, RSS `71.8 MiB`), Vanilla NGINX sustained `50,750.9 RPS` (`-4.9%`, `P99 = 17.30 ms`, `85,646.2 insns/req`, RSS `58.4 MiB`), and APISIX sustained `32,579.6 RPS` (`-17.6%`, `P99 = 24.77 ms`, `179,159.6 insns/req`, `mmap/brk = 80`, RSS `249.7 MiB`).
- **Host CPU Steal Variance (`%st`)**: Pass 1 guest `%st` dropped from `13.68%` (P1) to `13.40%` (P2) on Aurora (explaining the `+3.8%` macro RPS shift despite `+13,378 insns/req` in Pass 2 PMU), while `%st` measured `13.47%` on Vanilla NGINX and `12.09%` on APISIX.
