# API Metering Comparison (`api_metering` vs APISIX `3.21.0` & Real Redis `7.0.15`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `api_metering` ingress plugin (commit `34c254d`, local sharded micro-leases + `redis` ETP background `HINCRBY` sync) against Apache APISIX `3.21.0` (`limit-count` local, delayed Redis sync, and synchronous Redis) and Vanilla NGINX `1.31.10` on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a real **`redis-server 7.0.15`** instance (`:6379`, `io-threads 2`) and a 4-worker `nginx/1.24.0` primary upstream (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`api_metering`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `34c254d`, sha256 `62bc26874885a93888d0770067cdbd5c6e3d47537cdd6f79c91618d3267c9cba`) and `aurora-control-worker` (sha256 `bbd0880c1690a0b70a826e0a654a9818534c6da029270e9fa9dda4cb848f645f`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, `limit-count`) on `velda-gw` `bench-clean`.
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (Phase 1 pass-through baseline).
  - **Real Backing Store (`velda-obs`)**: Native `redis-server 7.0.15` (`192.168.122.20:6379`, `save ""`, `appendonly no`, `io-threads 2`, `io-threads-do-reads yes`, `maxclients 10000`).
- **Standalone Headroom (`velda-obs`, `0` errors)**:
  - Primary origin `:8081` (`nginx/1.24.0`): `288,260.8 RPS` (`wrk -t4 -c256 -d3s`).
  - Real Redis `7.0.15` `:6379` `HINCRBY`: `198,609.7 RPS` (`p50 = 0.159 ms`, `c = 128`, `--threads 4`, baseline RSS `7.8 MiB`).
- **VM Isolation & Zero Errors**: Both `velda-gw` and `velda-obs` booted from clean `bench-clean` snapshots with deterministic 4-band `tc prio + netem` applied on `velda-gw` `enp1s0`. All `11` benchmark entries completed with `0` socket errors.

---

## 0. Native API Metering & Distributed Quota Capability Audit

Five candidate gateways installed on `velda-gw` were audited directly against binaries and source files (`/usr/local/apisix/apisix/plugins/limit-count/`, `/usr/sbin/nginx -V`, `/opt/bench/envoy-1.40`, `haproxy -vv`):

| Metric | Aurora Edge (`api_metering`) | Apache APISIX `3.21.0` (`limit-count`) | Vanilla NGINX `1.31.10` | Envoy `1.40.2` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|---:|
| Multi-Tenant Hierarchical Quotas & Tiers | Native (`account_headers` up to 3 levels L0->L1->L2 with 2-phase check-then-commit; `tier_header` + per-tier windows up to 4) | Single-key rate limit (`key_type`/`key` var; no multi-level parent/child atomic deduction) | N/S (`limit_req` is fixed leaky-bucket rate shaping only; no multi-tier quota windows) | N/S (`local_ratelimit` is token-bucket only; multi-tenant quota requires external gRPC RLS) | Partial (stick-table counters per key; no built-in tier or credit accounting) |
| Prepaid Micro-Credit Balance & `402` Billing Action | Native (`initial_balance_micro_credits`, `cost_per_req_micro_credits`, `reject_402`, `reject_429`, `passthrough` overage) | N/S (request-count rate limiting only; configurable `rejected_code`, no prepaid credit ledger) | N/S | N/S | N/S |
| Distributed Backing Store & Async Batch Sync | Native via `aurora-etp`: pipelined RESP2 `HINCRBY` (`redis`, `valkey`, `dragonfly`, `aws_elasticache`, `gcp_memorystore` standalone + cluster), Upstash, Postgres, MySQL, DynamoDB; background `sync_interval_ms` flush + graceful shutdown drain | Native (`policy: redis`, `redis-cluster`, `redis-sentinel`); supports synchronous per-request `EVALSHA` or batched `sync_interval` (`delayed-syncer.lua`, Redis only) | N/S (local shared-memory zone only) | External gRPC Rate Limit Service (`envoy.filters.http.ratelimit`) | Peer-to-peer stick-table replication (`peers` section, no Redis/SQL SoT) |
| Rejection Security Hygiene (`400`/`402`/`429`) | Missing tenant -> `400`, exhausted -> `402`/`429`; all rejections emit `Cache-Control: no-store`, JSON body, and `Retry-After` | Missing header var passes through (`200`); `429` emits `X-RateLimit-Reset`, omits `Cache-Control: no-store` | `503` (configurable `limit_req_status`), omits `Cache-Control: no-store` | `429`, omits `Cache-Control: no-store` by default | Custom `http-request deny` status; no default `Cache-Control: no-store` |

Vanilla NGINX `1.31.10`, Envoy `1.40.2`, and HAProxy `3.3.19` lack native multi-tier prepaid micro-credit metering with Redis SoT delta synchronization (Vanilla NGINX is measured in Phase 1 as the raw pass-through floor). Apache APISIX `3.21.0` (`limit-count`) is evaluated head-to-head against Aurora Edge across local counters (P2), distributed real Redis `7.0.15` synchronization in both `sync_interval: 0.5` delayed-batch and default synchronous modes (P3), and exhausted quota rejection floods (P4).

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Real Redis `7.0.15` + Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Real Redis ETP `:6379` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal).
- **Concurrency & Telemetry Isolation**: All load phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc` + Redis `INFO commandstats` / `HGETALL` / `/proc` delta), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`api_metering`) | Apache APISIX `3.21.0` (`limit-count`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `34c254d`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML data-plane (`limit-count`) | Native `nginx/1.31.10` (Phase 1 pass-through baseline only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, primary `keepalive: 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` |
| Metering / Rate-Limit Configuration | P2: local `64` tenants (`FixedWindow`, `limit: 100,000,000`, `cost: 100` micro-credits, `etp_id: null`); P3: `etp_id: redis-metering` (`pool_size: 16`, `sync_interval_ms: 500`); P4: `402` (`initial_balance: 0`, `cost: 100`) & `429` (`limit: 1`) | P2: `policy: local`, `key: http_x_tenant_id`, `count: 100,000,000`, `time_window: 3600`; P3: `policy: redis` (`sync_interval: 0.5` & default sync, `redis_keepalive_pool: 128`); P4: `policy: local`, `count: 1`, `rejected_code: 429` | N/S (raw proxy baseline only) |
| Real Redis & Primary Origin (`velda-obs`) | Real `redis-server 7.0.15` (`192.168.122.20:6379`, `io-threads 2`, standalone `HINCRBY` `198,609.7 RPS`, `p50 = 0.159 ms`, baseline RSS `7.8 MiB`); Primary `:8081` `nginx/1.24.0` (`288,260.8 RPS`) | Identical `velda-obs` host state (real `redis-server 7.0.15` `:6379` + Primary `:8081` `nginx/1.24.0`) | Identical `velda-obs` host state (real `redis-server 7.0.15` `:6379` idle + Primary `:8081` `nginx/1.24.0`) |

---

## 2. Pass 0 — Functional Correctness, Rejection Hygiene & Real Redis Sync Probes

Executed from `velda-obs` against `velda-gw:8080` over keep-alive connections backed by an HTTP/1.1 header echo upstream on `:8081` and real Redis `7.0.15` on `:6379`.

| Metric | Aurora Edge (`api_metering`, Redis `7.0.15` ETP) | Apache APISIX `3.21.0` (`limit-count`) |
|---|---:|---:|
| **1. Identity Validation, Allowed Metering Headers & Quota Exhaustion** |  |  |
| **P0.1** Missing `x-tenant-id` header | `400`, `Cache-Control: no-store` | `200` (passes through when `http_x_tenant_id` is empty) |
| **P0.2** Valid allowed request (`x-tenant-id` + tier) | `200`, upstream injected `x-metering-tier: paid_bal`, `x-metering-window: hourly`, `x-metering-remaining: 99`, `x-metering-balance: 100` | `200`, client response `X-RateLimit-Limit: 2`, `X-RateLimit-Remaining: 1` |
| **P0.3** Exhausted prepaid balance (`cost_per_req_micro_credits` exceeded) | `402`, `Cache-Control: no-store`, `x-metering-exhausted-window: credit_balance` | N/S (no prepaid micro-credit balance ledger) |
| **P0.4** Exhausted quota window (`limit: 2`, req #3) | `429`, `Cache-Control: no-store`, `Retry-After: 8` | `429`, omits `Cache-Control: no-store`, `X-RateLimit-Reset: 59.98` |
| **2. Real Redis `7.0.15` Background Flush Verification (`velda-obs:6379`)** |  |  |
| **P0.5** `10` reqs x `100` micro-credits (`sync_interval_ms: 250` -> `HGETALL aurora:metering:consumed`) | `10/10` `200 OK`; `redis-cli HGETALL` returned `311465038068076559 -> 1,000` micro-credits (`1` `HINCRBY` call) | N/A (`limit-count` stores per-key request counters via `EVALSHA` + `INCRBY`, not micro-credit hashes) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Missing Tenant Identity (`P0.1`)**: Aurora rejects requests lacking configured `account_headers` (`x-tenant-id`) with `400 Bad Request` and `Cache-Control: no-store`. APISIX `limit-count` with `key: http_x_tenant_id` skips limiting and forwards the request (`200 OK`) when the header variable is absent.
- **Allowed Metadata & Rejection Headers (`P0.2`–`P0.4`)**: On allowed requests, Aurora injects `x-metering-tier`, `x-metering-window`, `x-metering-remaining`, and `x-metering-balance` onto upstream requests; on balance exhaustion (`402`) and window exhaustion (`429`), Aurora emits `Cache-Control: no-store` alongside `Retry-After` and JSON error details. APISIX `limit-count` emits `X-RateLimit-Limit` / `X-RateLimit-Remaining` on allowed responses and `429` with `X-RateLimit-Reset` (without `Cache-Control: no-store`) when exhausted.
- **Real Redis `HINCRBY` Delta Verification (`P0.5`)**: After `10` allowed requests costing `100` micro-credits each (`sync_interval_ms: 250`), `redis-cli HGETALL aurora:metering:consumed` on `velda-obs:6379` returned the exact flushed balance delta (`1,000` micro-credits) committed in `1` pipelined `HINCRBY` command via `aurora-etp`.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Metering Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to Primary `:8081` with metering/rate-limiting disabled (`0` Redis commands, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`api_metering` off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` (`limit-count` off) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **52,547.8** | **52,888.3** | **40,686.3** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.47 MiB/s (0.063 Gbps) | 7.57 MiB/s (0.064 Gbps) | 6.40 MiB/s (0.054 Gbps) |
| Latency P50 (`ms`) | 9.50 | 9.44 | 12.41 |
| Latency P90 (`ms`) | 12.48 | 12.37 | 15.50 |
| Latency P99 (`ms`) | 15.75 | 15.82 | 19.19 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 67.6 | 54.7 | 233.4 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,420 / 190 | 66,290 / 0 | 94,830 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.6% / 28.4% / 18.9% | 10.4% / 27.9% / 19.4% | 33.6% / 31.0% / 16.5% |
| KVM Host CPU Steal (`%st`) | 13.29% | 13.35% | 13.09% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 131,786.6 | 121,013.2 | 236,859.5 |
| `instructions / req` | 70,095.8 | 65,025.6 | 124,221.9 |
| `user / kernel` insns/req | 19,191 / 53,002 | 15,431 / 51,526 | 64,188 / 56,454 |
| `IPC` (`insn / cycle`) | 0.532 | 0.537 | 0.524 |
| Kernel Cycles Share (`cycles:k %`) | 80.45% | 83.61% | 55.27% |
| Branch Miss Rate (`%`) | 1.38% | 1.23% | 1.48% |
| L1-dcache Load Miss Rate (`%`) | 10.78% | 10.89% | 13.76% |
| `dTLB-load-misses / req` | 43.76 | 40.00 | 142.01 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.02 | 5.23 | 4.90 |
| `epoll_wait / req` | 0.35 | 0.38 | 0.06 |
| `read / recv* / req` | 1.86 | 1.94 | 1.93 |
| `write* / send* / req` | 1.87 | 1.94 | 1.93 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 35 |
| `irq:softirq_entry / req` | 1.17 | 1.13 | 1.67 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU; Pass 1 guest `%st` measured `13.29%` (Aurora, `52,547.8 RPS`), `13.35%` (Vanilla NGINX, `52,888.3 RPS`), and `13.09%` (APISIX, `40,686.3 RPS`).
- **Idle Redis Presence**: Real `redis-server 7.0.15` remained running on `velda-obs` during P1 (`0` data commands, `20`–`40 ms` idle CPU over `24s`, RSS `7.8 MiB`) so background VM conditions stayed uniform across Phases 1–4.

---

## 4. Phase 2 — Local Metering Allowed (`64` Rotating Tenants, `FixedWindow` + Micro-Credit Deduction)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` distinct tenants (`x-tenant-id: tenant-00..63`, `x-plan-tier: pro`). Aurora runs `api_metering` (`etp_id: null`, `FixedWindow`, `limit: 100,000,000`, `cost_per_req_micro_credits: 100`); APISIX runs `limit-count` (`policy: local`, `key: http_x_tenant_id`, `count: 100,000,000`, `time_window: 3600`). Both recorded `0` Redis commands, `0` socket errors, and `0` non-2xx/3xx.

| Metric | Aurora Edge (`api_metering` local) | Apache APISIX `3.21.0` (`limit-count` local) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **50,342.7** (-4.2%) | **29,047.2** (-28.6%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.15 MiB/s (0.060 Gbps) | 7.09 MiB/s (0.059 Gbps) |
| Latency P50 (`ms`) | 9.88 (+4.0%) | 17.23 (+38.8%) |
| Latency P90 (`ms`) | 13.09 (+4.9%) | 21.72 (+40.1%) |
| Latency P99 (`ms`) | 16.97 (+7.7%) | 28.58 (+48.9%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |
| Process RSS (`MiB`) | 74.1 (+9.6%) | 235.6 (+0.9%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 74,690 / 260 | 95,990 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.2% / 29.8% / 18.7% | 45.9% / 23.7% / 15.4% |
| KVM Host CPU Steal (`%st`) | 13.60% | 11.16% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 140,510.5 (+6.6%) | 354,901.6 (+49.8%) |
| `instructions / req` | 77,484.3 (+10.5%) | 188,653.2 (+51.9%) |
| `user / kernel` insns/req | 26,260 / 52,371 | 118,177 / 59,470 |
| `IPC` (`insn / cycle`) | 0.551 | 0.532 |
| Kernel Cycles Share (`cycles:k %`) | 75.82% (-4.63 pp) | 44.16% (-11.12 pp) |
| Branch Miss Rate (`%`) | 1.31% (-0.07 pp) | 1.60% (+0.12 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.38% (-0.39 pp) | 13.27% (-0.49 pp) |
| `dTLB-load-misses / req` | 43.43 | 377.30 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.13 (+2.1%) | 4.72 (-3.8%) |
| `epoll_wait / req` | 0.27 | 0.03 |
| `read / recv* / req` | 1.94 | 1.86 |
| `write* / send* / req` | 1.94 | 1.86 |
| `futex` syscalls (`6s`) | 0 | 14 |
| `mmap/munmap/brk` (`6s`) | 0 | 2 |
| `irq:softirq_entry / req` | 1.21 | 2.15 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Per-Core Lock-Free Micro-Leases vs Shared-Dict Rate Limiter**: Aurora's `api_metering` local hot path added `7,388.4 insns/req` (`+10.5%` vs P1) with `futex = 0`, sustaining `50,342.7 RPS` (`-4.2%` vs P1, `P99 = 16.97 ms`, RSS `74.1 MiB`). APISIX `limit-count` (`policy: local`) executed `188,653.2 insns/req` (`+51.9%` vs P1, `futex = 14`), sustaining `29,047.2 RPS` (`-28.6%` vs P1, `P99 = 28.58 ms`, RSS `235.6 MiB`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.60%` (Aurora) and `11.16%` (APISIX).

---

## 5. Phase 3 — Distributed Real Redis `7.0.15` Sync Metering (`64` Rotating Tenants, `velda-obs:6379`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` distinct tenants (`x-tenant-id: tenant-00..63`) backed by real `redis-server 7.0.15` on `velda-obs:6379` across `tc netem 40:` (`3 ms +/- 0.5 ms`). Aurora runs `api_metering` with `etp_id: "redis-metering"` (`sync_interval_ms: 500`, `cost_per_req_micro_credits: 100`). APISIX `limit-count` (`policy: redis`, `redis_keepalive_pool: 128`) is evaluated in both asynchronous batched mode (`sync_interval: 0.5`) and default synchronous per-request mode.

| Metric | Aurora Edge (`api_metering` ETP Redis `500 ms`) | APISIX `3.21.0` (`limit-count` Redis `sync_interval: 0.5`) | APISIX `3.21.0` (`limit-count` Redis sync default) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **49,789.5** (-5.2%) | **24,750.9** (-39.2%) | **14,016.9** (-65.5%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.07 MiB/s (0.059 Gbps) | 6.04 MiB/s (0.051 Gbps) | 3.42 MiB/s (0.029 Gbps) |
| Latency P50 (`ms`) | 9.98 (+5.1%) | 19.91 (+60.4%) | 33.90 (+173.2%) |
| Latency P90 (`ms`) | 13.23 (+6.0%) | 24.92 (+60.8%) | 50.81 (+227.8%) |
| Latency P99 (`ms`) | 17.19 (+9.1%) | 35.49 (+84.9%) | 63.29 (+229.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 80.4 (+18.9%) | 238.4 (+2.1%) | 244.9 (+4.9%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 75,430 / 280 | 96,010 / 0 | 96,170 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.9% / 30.2% / 18.5% | 51.8% / 20.2% / 14.8% | 54.2% / 17.8% / 14.2% |
| KVM Host CPU Steal (`%st`) | 13.72% | 10.00% | 9.58% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.01 | 0.00 / 2.01 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 138,163.1 (+4.8%) | 436,894.9 (+84.5%) | 770,219.8 (+225.2%) |
| `instructions / req` | 77,605.7 (+10.7%) | 230,060.4 (+85.2%) | 424,185.8 (+241.5%) |
| `user / kernel` insns/req | 26,559 / 52,223 | 152,223 / 63,014 | 287,673 / 108,666 |
| `IPC` (`insn / cycle`) | 0.562 | 0.527 | 0.551 |
| Kernel Cycles Share (`cycles:k %`) | 75.80% (-4.65 pp) | 39.97% (-15.30 pp) | 40.00% (-15.27 pp) |
| Branch Miss Rate (`%`) | 1.30% (-0.08 pp) | 1.97% (+0.49 pp) | 1.86% (+0.38 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.36% (-0.42 pp) | 12.55% (-1.22 pp) | 10.03% (-3.74 pp) |
| `dTLB-load-misses / req` | 47.68 | 515.01 | 696.54 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.11 (+1.7%) | 4.89 (-0.3%) | 6.80 (+38.7%) |
| `epoll_wait / req` | 0.27 | 0.03 | 0.04 |
| `read / recv* / req` | 1.93 | 1.93 | 2.87 |
| `write* / send* / req` | 1.93 | 1.93 | 2.87 |
| `futex` syscalls (`6s`) | 0 | 52 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 73 | 109 |
| `irq:softirq_entry / req` | 1.16 | 2.41 | 4.25 |

| Metric | Aurora Edge (`api_metering` ETP Redis `500 ms`) | APISIX `3.21.0` (`limit-count` Redis `sync_interval: 0.5`) | APISIX `3.21.0` (`limit-count` Redis sync default) |
|---|---:|---:|---:|
| **Real Redis `7.0.15` Telemetry (`velda-obs:6379`, `INFO commandstats`, `HGETALL`, & `/proc` Delta over `3 x 8s`)** |  |  |  |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,197,154 | 599,470 | 340,702 |
| Total Redis Data Commands (`3 x 8s`) | 12,800 | 4,416 | 1,026,678 |
| Redis Command Breakdown (`INFO commandstats`) | `HINCRBY`: `12,800` (`1.62 us/call`) | `EVALSHA`: `1,472`, `INCRBY`: `1,408`, `PTTL`: `1,472`, `SET`: `64` | `EVALSHA`: `342,226`, `INCRBY`: `342,162`, `PTTL`: `342,226`, `SET`: `64` |
| Flushed `aurora:metering:consumed` Fields / Micro-Credits | `64` tenants / `119,862,600` micro-credits | N/A (per-key integer rate counters) | N/A (per-key integer rate counters) |
| Redis Band `netem 40:` (`:6379`) Egress Pkts / Bytes | 1,003 pkts / 1.10 MiB (`0` drops) | 1,582 pkts / 0.32 MiB (`0` drops) | 381,897 pkts / 76.91 MiB (`0` drops) |
| Redis Server Process CPU (`ms`, `3 x 8s`) | 70 | 190 | 18,440 |
| Redis Server Process RSS (`MiB`) | 7.8 | 7.9 | 10.8 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Decoupled Shadow ETP Batching vs Redis Request-Path I/O**: Aurora's `api_metering` kept frontline ingress non-blocking (`49,789.5 RPS`, `-5.2%` vs P1, `P99 = 17.19 ms`, `futex = 0`, `77,605.7 insns/req`, shadow CPU `280 ms` over `24s`). Across Pass 1 (`1,197,154` completed `wrk` requests), real Redis `7.0.15` executed `12,800` pipelined `HINCRBY` calls (`1.62 us/call`, `70 ms` Redis CPU, `1,003` packets on `netem 40:`), persisting `119,862,600` micro-credits across all `64` tenants in `aurora:metering:consumed`. The `1,472` request difference above `wrk` completed responses reflects in-flight requests from the `512` connections still completing ingress metering when each `8.0s` `wrk` window closed, which were flushed by the final `500 ms` drain tick.
- **APISIX `sync_interval: 0.5` vs Default Synchronous Redis**: With `sync_interval: 0.5` (`delayed-syncer.lua`), APISIX batched Redis I/O down to `4,416` commands (`190 ms` Redis CPU) and reached `24,750.9 RPS` (`-39.2%` vs P1, `P99 = 35.49 ms`, `futex = 52`, `230,060.4 insns/req` due to `ngx.shared` delta queue serialization). In default synchronous `policy: redis`, every request traversed the `3 ms +/- 0.5 ms` `netem 40:` band (`1,026,678` Redis commands, `18,440 ms` Redis CPU, `381,897` packets), reducing throughput to `14,016.9 RPS` (`-65.5%` vs P1, `P99 = 63.29 ms`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.72%` (Aurora), `10.00%` (APISIX delayed), and `9.58%` (APISIX sync).

---

## 6. Phase 4 — Exhausted Quota Flood (`402` & `429` Rejections, `0` Upstream Requests)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` exhausted tenants (`100%` rejected at ingress, `0` upstream `:8081` packets on `netem 30:`, `0` socket errors). Aurora is evaluated for both `402 Payment Required` (`initial_balance_micro_credits: 0`, `cost: 100`, `Cache-Control: no-store`) and `429 Too Many Requests` (`limit: 1`, `Cache-Control: no-store`); APISIX `limit-count` is evaluated for `429` (`policy: local`, `count: 1`).

| Metric | Aurora Edge (`402` Credit Exhausted) | Aurora Edge (`429` Window Exhausted) | Apache APISIX `3.21.0` (`limit-count` `429`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **76,219.2** (+45.0%) | **76,468.6** (+45.5%) | **49,640.9** (+22.0%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 34.31 MiB/s (0.288 Gbps) | 25.52 MiB/s (0.214 Gbps) | 23.48 MiB/s (0.197 Gbps) |
| Latency P50 (`ms`) | 6.60 (-30.5%) | 6.59 (-30.6%) | 10.01 (-19.3%) |
| Latency P90 (`ms`) | 8.80 (-29.5%) | 8.78 (-29.6%) | 12.98 (-16.3%) |
| Latency P99 (`ms`) | 11.04 (-29.9%) | 11.11 (-29.5%) | 18.29 (-4.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,837,898 | 1,840,479 | 1,186,548 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 70.6 (+4.4%) | 71.3 (+5.4%) | 225.0 (-3.6%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 58,490 / 210 | 57,770 / 190 | 96,000 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.3% / 21.7% / 18.5% | 12.5% / 22.1% / 18.0% | 52.3% / 20.5% / 13.2% |
| KVM Host CPU Steal (`%st`) | 11.78% | 11.84% | 9.64% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 | 0.00 / 1.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 63,356.2 (-51.9%) | 62,728.3 (-52.4%) | 209,886.6 (-11.4%) |
| `instructions / req` | 42,938.5 (-38.7%) | 41,851.2 (-40.3%) | 129,870.4 (+4.5%) |
| `user / kernel` insns/req | 17,195 / 25,919 | 16,394 / 25,666 | 90,361 / 29,762 |
| `IPC` (`insn / cycle`) | 0.678 | 0.667 | 0.619 |
| Kernel Cycles Share (`cycles:k %`) | 72.93% (-7.52 pp) | 74.14% (-6.31 pp) | 37.34% (-17.93 pp) |
| Branch Miss Rate (`%`) | 1.19% (-0.19 pp) | 1.17% (-0.21 pp) | 1.80% (+0.32 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.34% (-0.44 pp) | 10.44% (-0.34 pp) | 13.24% (-0.52 pp) |
| `dTLB-load-misses / req` | 17.87 | 19.14 | 230.54 |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 2.18 (-56.6%) | 2.25 (-55.1%) | 1.96 (-60.0%) |
| `epoll_wait / req` | 0.31 | 0.32 | 0.02 |
| `read / recv* / req` | 0.93 | 0.96 | 0.96 |
| `write* / send* / req` | 0.93 | 0.96 | 0.96 |
| `futex` syscalls (`6s`) | 0 | 0 | 28 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 1 |
| `irq:softirq_entry / req` | 0.64 | 0.65 | 1.15 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Early Ingress Short-Circuit & Syscall Reduction**: Because exhausted requests terminate locally without traversing `:8081` (`netem 30:` = `0` packets), throughput exceeded P1 across all three candidates: Aurora `402` reached `76,219.2 RPS` (`+45.0%` vs P1, `P99 = 11.04 ms`, `42,938.5 insns/req`, `futex = 0`), Aurora `429` reached `76,468.6 RPS` (`+45.5%` vs P1, `P99 = 11.11 ms`, `41,851.2 insns/req`, `futex = 0`), and APISIX `429` reached `49,640.9 RPS` (`+22.0%` vs P1, `P99 = 18.29 ms`, `129,870.4 insns/req`, `futex = 28`).
- **Non-2xx Counter Accounting & Guest CPU Steal**: In `wrk`, HTTP `402` and `429` responses increment `Non-2xx / 3xx Responses` (`100.00%` of completed requests across all three runs, `0` socket errors). Pass 1 guest `%st` measured `11.78%` (Aurora `402`), `11.84%` (Aurora `429`), and `9.64%` (APISIX `429`).
