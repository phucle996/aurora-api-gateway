# IP Filter Comparison (`ip_filter` vs Vanilla NGINX & APISIX `3.21.0`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `ip_filter` ingress plugin (commit `99cb4a8`, 64-byte aligned `IpFilterEngine` with `O(log N)` merged disjoint CIDR intervals and right-to-left `trusted_proxies` XFF resolution) against Vanilla NGINX `1.31.10` (`allow`/`deny`) and Apache APISIX `3.21.0` (`ip-restriction`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`ip_filter`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean`.
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) on `velda-gw` `bench-clean`.
- **Clean Origin Headroom (`velda-obs`, Zero Background Services)**:
  - Standalone `velda-obs` `nginx/1.24.0 (Ubuntu)` headroom (`0` errors, `wrk -t4 -c256 -d3s`): `v1` `:8081` `261,571.0 RPS`, `v2` `:8082` `260,957.1 RPS`.
- **VM Snapshot & Process Isolation**: Both `velda-obs` and `velda-gw` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic `tc prio + netem` applied on `enp1s0` (`:8080`/`:8443` WAN `netem 20:`, `:8081`/`:8082` Origins `netem 30:`), and gateway processes were cleanly stopped and restarted between every plugin/mode with zero cross-plugin interference. Shared P1 HTTP baselines were measured cleanly in the same VM session. All `12` benchmark entries recorded `0` socket errors.

---

## 0. Native IP Filtering Capability Audit

| Metric | Aurora Edge (`ip_filter`) | Vanilla NGINX `1.31.10` (`allow`/`deny`) | Apache APISIX `3.21.0` (`ip-restriction`) | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| CIDR Lookup Data Structure | 64-byte aligned `IpFilterEngine`: partitions exact `/32`/`/128` from `O(N log N)` merged disjoint intervals; SIMD/branchless scan for small sets, `O(log N)` binary search (`partition_point`) for large lists | `ngx_http_access_module`: linear `O(N)` array scan over configured `allow`/`deny` rules in declaration order | `resty.ipmatcher`: prefix-length hash tables (checks up to 32 IPv4 masks in LuaJIT FFI) cached in `lrucache` | Native `ebtree` patricia trie (`src` ACL / map) |
| Forwarded-IP & `trusted_proxies` Right-to-Left Resolution | Native `peer_ip`, `x_forwarded_for`, or `x_real_ip` with `trusted_proxies` right-to-left hop walking; rejects octal IPv4, duplicate `X-Real-IP`, `>4` XFF headers, `>16` hops; canonicalizes IPv4-mapped/SIIT/NAT64 IPv6 | Separate `ngx_http_realip_module` (`set_real_ip_from` + `real_ip_recursive on`); not integrated into `allow`/`deny` alone | `ip-restriction` reads `$remote_addr` only (relies on global NGINX `realip` module for XFF) | Manual `hdr_ip` / ACL extraction |
| Rejection Response & Cache Hygiene | `403 Forbidden` (`{"error":"ip_blocked"}`) + `Cache-Control: no-store` | `403 Forbidden` HTML error page, no `Cache-Control: no-store` | `403 Forbidden` JSON (`{"message":"Your IP address is not allowed"}`), no `Cache-Control: no-store` | `403 Forbidden` default |

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Clean Origins at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, `OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13 30 Jan 2024)`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` & `:8443` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin Pool `:8081` & `:8082` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc`), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`ip_filter`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `99cb4a8`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | Native `nginx/1.31.10` (`ngx_http_access_module`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML (`ip-restriction`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` |
| CIDR Rule Sets (`/api/v1/items`, `peer_ip`) | P2: `16` disjoint non-adjacent `/24` allow CIDRs; P3: `1,024` disjoint `/24` allow CIDRs (`192.168.122.0/24` last); P4: `1,024` disjoint `/24` deny CIDRs | Identical `16` (`P2`) and `1,024` (`P3`) `allow <cidr>;` + `deny all;` rules; `1,024` `deny <cidr>;` + `allow all;` (`P4`) | Identical `16` (`P2`) and `1,024` (`P3`) `whitelist` CIDRs; `1,024` `blacklist` CIDRs (`P4`) |
| Clean Primary Origin (`velda-obs`) | `:8081` `nginx/1.24.0 (Ubuntu)` (standalone GET `261,571.0 RPS`, `0` errors) | Identical clean `velda-obs` `:8081` origin | Identical clean `velda-obs` `:8081` origin |

---

## 2. Pass 0 — Functional Correctness, Anti-Spoofing & `trusted_proxies` XFF Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 echo upstream on `:8081`.

| Metric | Aurora Edge (`ip_filter`) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Peer-IP Anti-Spoofing, 1,024-CIDR Match & Trusted-Proxy XFF Probes** | | | |
| **P0.1** Allow Match in `1,024`-CIDR List (`peer_ip`) | `200` (proxied to `:8081`) | `200` (proxied to `:8081`) | `200` (proxied to `:8081`) |
| **P0.2** `peer_ip` Deny With Forged `X-Forwarded-For: 8.8.8.8` | `403`, `Cache-Control: no-store` | `403`, `Cache-Control`: `absent` | `403`, `Cache-Control`: `absent` |
| **P0.3** `trusted_proxies` XFF Right-to-Left (`8.8.8.8, 203.0.113.5, 192.168.122.99`, `203.0.113.5` denied) | `403` (`Cache-Control: no-store`); non-denied hop `203.0.113.6` -> `200` | N/S (requires separate `ngx_http_realip_module`) | N/S (`ip-restriction` reads `$remote_addr` only) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Disjoint Interval Non-Coalescing**: All `16` and `1,024` benchmark CIDRs were constructed as non-adjacent `/24` blocks (`10.b.(2*c).0/24` with `192.168.122.0/24` last) so merged-interval engines retain all `N` disjoint ranges and linear scanners traverse all `N` rules before matching.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Filter Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to `:8081` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (filter off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **52,643.2** | **53,132.7** | **41,492.0** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.48 MiB/s (0.063 Gbps) | 7.60 MiB/s (0.064 Gbps) | 6.53 MiB/s (0.055 Gbps) |
| Latency P50 (`ms`) | 9.49 | 9.41 | 12.09 |
| Latency P90 (`ms`) | 12.46 | 12.27 | 15.47 |
| Latency P99 (`ms`) | 15.89 | 15.36 | 19.41 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 67.2 | 54.4 | 234.2 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,390 / 210 | 65,600 / 0 | 94,510 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 27.9% / 19.1% | 10.2% / 27.5% / 19.2% | 33.0% / 32.2% / 15.7% |
| KVM Host CPU Steal (`%st`) | 13.47% | 13.24% | 13.43% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 130,479.5 | 119,831.8 | 231,559.2 |
| `instructions / req` | 70,194.5 | 65,411.5 | 122,951.1 |
| `user / kernel` insns/req | 19,140 / 52,916 | 15,343 / 51,519 | 62,963 / 55,951 |
| `IPC` (`insn / cycle`) | 0.538 | 0.546 | 0.531 |
| Kernel Cycles Share (`cycles:k %`) | 80.11% | 84.29% | 55.93% |
| Branch Miss Rate (`%`) | 1.37% | 1.25% | 1.42% |
| L1-dcache Load Miss Rate (`%`) | 10.76% | 10.73% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.19 | 5.21 | 4.91 |
| `epoll_wait / req` | 0.36 | 0.37 | 0.06 |
| `read / recv* / req` | 1.94 | 1.93 | 1.93 |
| `write* / send* / req` | 1.94 | 1.93 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 40 | 16 |
| `irq:softirq_entry / req` | 1.22 | 1.15 | 1.66 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.47%` on Aurora (`52,643.2 RPS`), `13.24%` on Vanilla NGINX (`53,132.7 RPS`), and `13.43%` on APISIX (`41,492.0 RPS`).

---

## 4. Phase 2 — Allow Pass-Through (`16` Disjoint CIDRs, `peer_ip`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) matching `192.168.122.0/24` at position `16/16` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`16` CIDRs) | Vanilla NGINX `1.31.10` (`16` rules) | Apache APISIX `3.21.0` (`16` CIDRs) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **50,338.2** (-4.4%) | **49,782.9** (-6.3%) | **34,969.3** (-15.7%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.15 MiB/s (0.060 Gbps) | 7.12 MiB/s (0.060 Gbps) | 5.50 MiB/s (0.046 Gbps) |
| Latency P50 (`ms`) | 9.86 (+3.9%) | 10.00 (+6.3%) | 14.48 (+19.8%) |
| Latency P90 (`ms`) | 13.14 (+5.5%) | 13.19 (+7.5%) | 17.87 (+15.5%) |
| Latency P99 (`ms`) | 17.02 (+7.1%) | 16.78 (+9.2%) | 23.14 (+19.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 71.2 (+6.0%) | 54.9 (+0.9%) | 235.0 (+0.3%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 72,160 / 220 | 70,510 / 0 | 95,150 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.3% / 29.2% / 19.2% | 11.0% / 29.8% / 19.2% | 34.6% / 31.1% / 16.1% |
| KVM Host CPU Steal (`%st`) | 13.84% | 13.81% | 13.28% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 131,550.0 (+0.8%) | 121,649.1 (+1.5%) | 242,385.5 (+4.7%) |
| `instructions / req` | 70,116.1 (-0.1%) | 65,020.3 (-0.6%) | 124,101.9 (+0.9%) |
| `user / kernel` insns/req | 19,439 / 52,389 | 15,640 / 51,259 | 64,906 / 54,903 |
| `IPC` (`insn / cycle`) | 0.533 | 0.534 | 0.512 |
| Kernel Cycles Share (`cycles:k %`) | 78.34% (-1.77 pp) | 82.30% (-1.99 pp) | 54.83% (-1.11 pp) |
| Branch Miss Rate (`%`) | 1.35% (-0.02 pp) | 1.23% (-0.01 pp) | 1.25% (-0.18 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.79% (+0.03 pp) | 11.03% (+0.30 pp) | 15.38% (+1.63 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.09 (-2.0%) | 4.94 (-5.3%) | 4.87 (-0.7%) |
| `epoll_wait / req` | 0.27 | 0.28 | 0.05 |
| `read / recv* / req` | 1.92 | 1.86 | 1.92 |
| `write* / send* / req` | 1.93 | 1.86 | 1.92 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 16 |
| `irq:softirq_entry / req` | 1.23 | 1.12 | 1.72 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Small Rule-Set Overhead vs P1**: At `16` CIDRs, Aurora sustained `50,338.2 RPS` (`-4.4%` vs P1, `70,116.1 insns/req`, `futex = 0`), Vanilla NGINX sustained `49,782.9 RPS` (`-6.3%` vs P1, `65,020.3 insns/req`), and APISIX sustained `34,969.3 RPS` (`-15.7%` vs P1, `124,101.9 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.84%` (Aurora), `13.81%` (NGINX), and `13.28%` (APISIX).

---

## 5. Phase 3 — Allow Pass-Through (`1,024` Disjoint CIDRs, `peer_ip`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) matching `192.168.122.0/24` at position `1,024/1,024`, exercising Aurora's `O(log N)` binary search over merged intervals vs Vanilla NGINX's linear `allow` rule scan vs APISIX's `resty.ipmatcher` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`1,024` CIDRs) | Vanilla NGINX `1.31.10` (`1,024` rules) | Apache APISIX `3.21.0` (`1,024` CIDRs) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **49,422.2** (-6.1%) | **49,817.3** (-6.2%) | **34,588.2** (-16.6%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.02 MiB/s (0.059 Gbps) | 7.13 MiB/s (0.060 Gbps) | 5.44 MiB/s (0.046 Gbps) |
| Latency P50 (`ms`) | 10.07 (+6.1%) | 9.98 (+6.1%) | 14.64 (+21.1%) |
| Latency P90 (`ms`) | 13.30 (+6.7%) | 13.21 (+7.7%) | 18.30 (+18.3%) |
| Latency P99 (`ms`) | 16.94 (+6.6%) | 17.06 (+11.1%) | 23.36 (+20.4%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 71.6 (+6.6%) | 55.1 (+1.2%) | 235.4 (+0.5%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 73,390 / 250 | 71,660 / 0 | 95,430 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.0% / 30.3% / 18.8% | 11.8% / 30.4% / 19.2% | 36.0% / 30.5% / 16.1% |
| KVM Host CPU Steal (`%st`) | 13.78% | 13.81% | 13.08% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 131,202.7 (+0.6%) | 125,969.5 (+5.1%) | 257,437.5 (+11.2%) |
| `instructions / req` | 69,446.0 (-1.1%) | 72,174.2 (+10.3%) | 130,005.3 (+5.7%) |
| `user / kernel` insns/req | 19,263 / 51,926 | 21,697 / 51,783 | 68,671 / 56,836 |
| `IPC` (`insn / cycle`) | 0.529 | 0.573 | 0.505 |
| Kernel Cycles Share (`cycles:k %`) | 78.21% (-1.90 pp) | 80.35% (-3.94 pp) | 53.57% (-2.37 pp) |
| Branch Miss Rate (`%`) | 1.39% (+0.02 pp) | 1.09% (-0.16 pp) | 1.41% (-0.01 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.94% (+0.18 pp) | 11.50% (+0.77 pp) | 15.87% (+2.13 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.05 (-2.8%) | 5.08 (-2.5%) | 4.90 (-0.1%) |
| `epoll_wait / req` | 0.24 | 0.27 | 0.04 |
| `read / recv* / req` | 1.92 | 1.92 | 1.93 |
| `write* / send* / req` | 1.92 | 1.92 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 3 | 2 |
| `irq:softirq_entry / req` | 1.19 | 1.18 | 1.81 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Scaling From `16` to `1,024` CIDRs**: Aurora sustained `49,422.2 RPS` (`-6.1%` vs P1, `69,446.0 insns/req`, user insns `19,263/req`, `futex = 0`). Vanilla NGINX linearly scanned `1,024` rules per request (`49,817.3 RPS`, `-6.2%` vs P1, `72,174.2 insns/req`, user insns `21,697/req`). APISIX `ip-restriction` sustained `34,588.2 RPS` (`-16.6%` vs P1, `130,005.3 insns/req`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.78%` (Aurora), `13.81%` (NGINX), and `13.08%` (APISIX).

---

## 6. Phase 4 — Deny `403` Flood (`1,024` Disjoint CIDRs, `peer_ip`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) matching `192.168.122.0/24` at position `1,024/1,024` of the deny list, terminating `100%` of requests with `403 Forbidden` at ingress (`0` upstream `:8081` calls, `0` socket errors).

| Metric | Aurora Edge (`1,024` Deny -> `403`) | Vanilla NGINX `1.31.10` (`1,024` Deny -> `403`) | Apache APISIX `3.21.0` (`1,024` Deny -> `403`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **77,144.7** (+46.5%) | **75,294.3** (+41.7%) | **65,845.5** (+58.7%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 18.83 MiB/s (0.158 Gbps) | 22.26 MiB/s (0.187 Gbps) | 14.76 MiB/s (0.124 Gbps) |
| Latency P50 (`ms`) | 6.54 (-31.1%) | 6.66 (-29.2%) | 7.66 (-36.6%) |
| Latency P90 (`ms`) | 8.68 (-30.3%) | 8.94 (-27.1%) | 10.01 (-35.3%) |
| Latency P99 (`ms`) | 10.85 (-31.7%) | 11.82 (-23.0%) | 12.41 (-36.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,860,811 | 1,809,793 | 1,588,288 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 67.5 (+0.4%) | 50.9 (-6.4%) | 229.0 (-2.2%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 53,490 / 190 | 60,220 / 0 | 91,840 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 9.6% / 21.1% / 18.7% | 9.5% / 25.8% / 18.1% | 37.4% / 27.2% / 15.9% |
| KVM Host CPU Steal (`%st`) | 11.73% | 12.23% | 11.95% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 2.00 | 0.00 / 1.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 54,655.6 (-58.1%) | 61,948.6 (-48.3%) | 125,996.4 (-45.6%) |
| `instructions / req` | 35,031.7 (-50.1%) | 43,926.5 (-32.8%) | 80,380.5 (-34.6%) |
| `user / kernel` insns/req | 10,407 / 25,466 | 15,007 / 29,301 | 48,910 / 27,125 |
| `IPC` (`insn / cycle`) | 0.641 | 0.709 | 0.638 |
| Kernel Cycles Share (`cycles:k %`) | 80.45% (+0.34 pp) | 82.22% (-2.08 pp) | 46.66% (-9.27 pp) |
| Branch Miss Rate (`%`) | 1.32% (-0.05 pp) | 0.82% (-0.43 pp) | 1.20% (-0.22 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.90% (+0.14 pp) | 11.48% (+0.75 pp) | 15.54% (+1.80 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 2.29 (-55.9%) | 4.14 (-20.5%) | 2.00 (-59.3%) |
| `epoll_wait / req` | 0.35 | 0.29 | 0.06 |
| `read / recv* / req` | 0.97 | 0.96 | 0.97 |
| `write* / send* / req` | 0.97 | 1.92 | 0.97 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 10 |
| `irq:softirq_entry / req` | 0.61 | 0.71 | 0.90 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Ingress `403` Flood Under `1,024` Rules**: Aurora terminated `403` with `Cache-Control: no-store` at `77,144.7 RPS` (`+46.5%` vs P1, `P99 = 10.85 ms`, `35,031.7 insns/req`, `futex = 0`). Vanilla NGINX returned `403` at `75,294.3 RPS` (`+41.7%` vs P1, `43,926.5 insns/req`). APISIX returned `403` at `65,845.5 RPS` (`+58.7%` vs P1, `80,380.5 insns/req`).
- **Non-2xx Counter Accounting & Guest Steal**: All three gateways rejected `100.00%` of requests (`1,860,811/1,860,811` Aurora, `1,809,793/1,809,793` NGINX, `1,588,288/1,588,288` APISIX) with `0` socket errors. Pass 1 guest `%st` measured `11.73%` (Aurora), `12.23%` (NGINX), and `11.95%` (APISIX).
