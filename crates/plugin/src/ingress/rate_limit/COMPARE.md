# Ingress Rate Limiter Comparison (`rate_limit`)

Neutral Linux-native benchmark and multi-gateway audit of Aurora Edge's 3-tier `rate_limit` plugin (`L1 Micro-Quota -> Node SHM -> Distributed SoT`) against Apache APISIX `3.21.0`, Kong `3.16.0.4` (Free Mode), and HAProxy `3.4.9` on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) with an in-memory multi-worker `nginx/1.24.0` origin (`:8081`) and in-memory Redis `7.0.15` (`:6379`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`rate_limit`)**: Built from commit `be9d801` with a 14-line `crates/plugin/src/bundle.rs` wiring fix discovered during Pass 0 Probe D (`compile_space_from_parts` now forwards weighted `ingress`/`egress` plugins into `CompiledGatewaySpace.background` so `reconcile_plugin_tasks_for_worker` spawns `RateLimitPlugin`'s `NodeSingleton` Redis sync loop). Evaluated binaries: `aurora-gateway` (sha256 `474efcd886ab`) and `aurora-control-worker` (sha256 `bf66c40dc2b0`).
  - **Peers**: Apache APISIX `3.21.0` (pre-installed on `bench-clean`), Kong Enterprise `Kong Enterprise 3.16.0.4` Free Mode (`sha256 8d4ffa47d285`), and HAProxy `3.4.9` (`sha256 1686fd87858c`).
- **Origin & Redis Headroom (`127.0.0.1:8081`, `:6379`)**: Standalone `wrk -t4 -c256` against the `:8081` origin returned `253,355.2 RPS` (clean GET), `275,667.3 RPS` (10,000 rotating `X-Api-Key` headers), and `263,408.1 RPS` (1,000 rotating `X-Api-Key` headers) with `0` socket errors and `0` non-2xx responses.
- **VM Snapshot Isolation**: Every gateway suite started from a fresh `virsh snapshot-revert velda-gw bench-clean` with deterministic `tc prio + netem` re-applied on `enp1s0`; all `21` benchmark entries recorded `0` client socket errors.

---

## 0. Native Rate-Limiting Capability Audit

| Candidate Gateway | Native Local & Distributed Rate-Limit Capability | State Layout, Sync Model & Keying Semantics |
|---|---|---|
| Aurora Edge (`rate_limit`) | **Supported (3-tier local + 14 distributed SoT ETPs)** | Tier 1 per-worker TLS L1 micro-quota cache (`64` slots, `0` atomics, `0` locks) -> Tier 2 node-global `MAP_SHARED` slab (`16`-way CLOCK sets, per-set spin-bit, demand-paged) -> Tier 3 `NodeSingleton` background sync (`sync_interval_ms`, pipelined RESP2 `SET NX EX 15` + `INCRBY` for Redis/Valkey/Dragonfly/ElastiCache/Memorystore, plus Upstash, Memcached, NATS, Postgres, MySQL, DynamoDB, ClickHouse, Elasticsearch, S3). Supports `token_bucket`, `sliding_window`, `fixed_window`, linear `overdraft_percent`, and `client_ip` hashed directly from kernel peer socket IP (`req.state.client_ip`). |
| Apache APISIX `3.21.0` (`limit-count`) | **Supported (`local`, `redis`, `redis-cluster`, `redis-sentinel`)** | `policy: local` uses `resty.limit.count` over OpenResty `lua_shared_dict plugin-limit-count` (process-shared slab guarded by NGINX shared-dict mutex). `policy: redis` defaults to synchronous per-request Redis Lua script (`sync_interval: -1`, `~3 cmds/req`) and optionally supports `sync_interval >= 0.1` (`delayed-syncer.lua`, per-key `resty.lock` + JSON shared-dict state + bounded queue flushed by `ngx.timer`). Supports `fixed` and `sliding` windows; default `key: remote_addr` uses `$remote_addr`. |
| Kong `3.16.0.4` Free Mode (`rate-limiting`) | **Supported (`local`, `redis` in Free Mode)** | `policy: local` stores per-window counters in `lua_shared_dict kong_rate_limiting_counters` (`12m`) using Lua read-check-increment across workers. `policy: redis` defaults to synchronous per-request Redis commands (`sync_rate: -1`) and supports periodic sync (`sync_rate > 0.02`, e.g., `0.1` = `100 ms`). Fixed-window buckets (`second`/`minute`/`hour`/`day`/`month`/`year`); `limit_by: ip` uses `$remote_addr` when `trusted_ips` is unset. |
| HAProxy `3.4.9` (Native Stick-Tables) | **Local + Native `peers` only (`N/S` for external Redis SoT)** | In-process multi-threaded `stick-table` (`type string`/`ip`, `store http_req_rate(1s)`) using sliding 1-second rate counters with fine-grained thread locks inside a single multi-threaded process (`nbthread 4`). Supports active-active TCP `peers` replication between HAProxy nodes, but does not provide a native Redis or external database SoT backend. |

All four candidates implement native local rate limiting without custom Lua scripts or external sidecars and are evaluated across Pass 0 and Phases 1–2C. Because HAProxy `3.4.9` does not support an external Redis SoT backend natively, Phase 3 benchmarks the three Redis-capable gateways (Aurora Edge, APISIX `3.21.0`, and Kong `3.16.0.4`).

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Origin + Redis at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`, Redis `7.0.15` (`--save "" --appendonly no --protected-mode no --maxclients 10000`).
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`), WAN Client `:8080` (`1:2`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin `:8081` + Redis SoT `:6379` (`1:3`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: Phases 1, 2A, 2B, and 2C run `wrk -t4 -c512`; Phases 3A and 3B run `wrk -t4 -c256`. Each phase runs isolated `Pass 1` (`3 x 8s` median + `/proc`, plus per-run `redis-cli INFO stats` and `DBSIZE` in Phase 3), `Pass 2` (`8s` hardware PMU `:u/:k`), and `Pass 3` (`6s` syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`rate_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `be9d801` + `bundle.rs` background-task fix, sha256 `474efcd886ab`) + `aurora-control-worker` (`bf66c40dc2b0`) | `openresty` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`) | `kong-enterprise-edition` `Kong Enterprise 3.16.0.4` (Free Mode, `KONG_DATABASE=off`, sha256 `8d4ffa47d285`) | Static `HAProxy version 3.4.9-ab5581f 2026/11/26 - https://haproxy.org/` (`sha256 1686fd87858c`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `multi_accept on`, `access_log off`, `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, `keepalive: 512` | `KONG_NGINX_WORKER_PROCESSES=4`, `WORKER_CPU_AFFINITY=auto`, `reuseport`, `WORKER_CONNECTIONS=16384`, `PROXY_ACCESS_LOG=off`, `LOG_LEVEL=error`, `KEEPALIVE_POOL_SIZE=512` | `nbthread 4`, `cpu-map auto:1/1-4 0-3`, `bind :8080 shards by-thread`, `maxconn 65536`, `no log`, `http-reuse always`, `server maxconn 512 pool-max-conn 512` |
| Local Rate-Limit Config (Phases 2A–2C) | `rate_limit`: `algorithm: fixed_window`, `key_strategy: header`, `key_headers: ["x-api-key"]`, `etp_id: null`, `max_entries: 65536`, `overdraft_percent: 5` (`0` in P2C) | `limit-count`: `policy: local`, `window_type: fixed`, `time_window: 1`, `key_type: var`, `key: http_x_api_key`, `rejected_code: 429`, `plugin-limit-count: 64m` | `rate-limiting`: `policy: local`, `limit_by: header`, `header_name: X-Api-Key`, `second: <limit>`, `kong_rate_limiting_counters: 12m` | `stick-table type string len 64 size 100k expire 10s store http_req_rate(1s)`, `http-request track-sc0 req.hdr(X-Api-Key)`, `deny_status 429 if { sc_http_req_rate(0) gt <limit> }` |
| Distributed Redis Config (Phase 3) | `etp_id: "redis-rl"` (`192.168.122.20:6379`, `pool_size: 4`), `sync_interval_ms: 100`, `overdraft_percent: 5`, `fallback_behavior: memory`, `task_weight: 20` | `policy: redis`, `redis_host: 192.168.122.20`, `redis_port: 6379`, `redis_keepalive_pool: 512`, `redis_keepalive_timeout: 60000` (P3A: `sync_interval: -1`; P3B: `sync_interval: 0.1`) | `policy: redis`, `redis.host: 192.168.122.20`, `redis.port: 6379`, `redis.timeout: 2000` (P3A: `sync_rate: -1`; P3B: `sync_rate: 0.1`) | N/S (no native Redis SoT backend) |
| Origin & Redis SoT (`velda-obs`) | `nginx/1.24.0` (`:8081`, 4 workers, `reuseport`, `return 200 "ok"`): `253,355.2 RPS` GET, `275,667.3 RPS` 10k-key, `263,408.1 RPS` 1k-key (`0` errs); `v=7.0.15` (`:6379`, in-memory `--save "" --appendonly no`) | Identical `:8081` origin & `:6379` Redis server on `192.168.122.20` | Identical `:8081` origin & `:6379` Redis server on `192.168.122.20` | Identical `:8081` origin on `192.168.122.20` |

---

## 2. Pass 0 — Functional & Security Domain Probes

Executed from `velda-obs` against `velda-gw:8080` using pre-opened raw HTTP/1.1 sockets aligned to the start of a Unix second (`+30 ms` offset) so each 200-request burst completes inside a single 1-second fixed window (`< 70 ms` elapsed across all 4 gateways).

| Metric | Aurora Edge (`rate_limit`) | Apache APISIX `3.21.0` (`limit-count`) | Kong `3.16.0.4` (`rate-limiting`) | HAProxy `3.4.9` (Stick-Table) |
|---|---:|---:|---:|---:|
| **1. Local Quota Accuracy & Overdraft Probes (`200` Concurrent Reqs, `40` Keep-Alive Sockets)** | | | | |
| **Probe A**: Exact Multi-Worker Quota (`limit = 100`, `1s`, `overdraft = 0%`) | `100` `200` / `100` `429` (`45.6 ms`) | `100` `200` / `100` `429` (`49.3 ms`) | `106` `200` / `94` `429` (`66.2 ms`) | `100` `200` / `100` `429` (`64.1 ms`) |
| **Probe B**: Linear Overdraft Grace (`limit = 100`, `overdraft = 5%`, expect `105/95`) | **`105` `200` / `95` `429`** (`45.0 ms`) | N/S (no overdraft parameter) | N/S (no overdraft parameter) | N/S (no overdraft parameter) |
| **2. Spoofing & Security Invariant Probe (`10` Sequential Reqs, `10` Distinct `X-Forwarded-For`)** | | | | |
| **Probe C**: Default `client_ip` Keying Immunity (`limit = 5`, expect `5/5`) | `5` `200` / `5` `429` (`146.2 ms`) | `5` `200` / `5` `429` (`152.4 ms`) | `5` `200` / `5` `429` (`146.8 ms`) | `5` `200` / `5` `429` (`133.5 ms`) |
| **3. Distributed Redis SoT Verification (`192.168.122.20:6379`)** | | | | |
| **Probe D.1**: Live Redis Key Format & Initial Counter | `velda:rl:0:b1b6a840e726fcde:1796348486` (val `1`) | `plugin-limit-count:v1:/routes/1:3897787872:probe-dist` (val `1`) | `ratelimit:00000000-0000-0000-0000-000000000000:00000000-0000-0000-0000-000000000000:probe-dist:1796347458000:second` (val `1`) | N/S (no native Redis SoT) |
| **Probe D.2**: Distributed Quota Enforcement via Redis SoT | Pre-seed `500` -> sync val `501` -> immediate `3` consecutive `429`s in seeded epoch (`[429, 429, 429, 200, 200]`) | 120-req burst at limit `100`: `100` `200` / `20` `429` (`59.0 ms`) | 120-req burst at limit `100`: `104` `200` / `16` `429` (`126.9 ms`) | N/S |

**Sources of Measurement Variance / Error (Pass 0):**
- **Multi-Worker Atomicity (`Probe A`)**: Under `40` concurrent keep-alive connections across `4` workers, Aurora (`overdraft_percent: 0`), APISIX (`resty.limit.count` mutex-locked shared dict), and HAProxy (`stick-table` thread-locked counter) enforced exact `100` allowed / `100` blocked (`0` overshoot). Kong `rate-limiting` (`policy: local`) admitted `106` allowed / `94` blocked (`+6` overshoot) and `104` / `16` (`+4` overshoot in `Probe D` Redis burst) because its Lua check-then-increment sequence across workers is non-atomic.
- **Linear Overdraft (`Probe B`)**: With `burst_capacity: 100` and `overdraft_percent: 5`, Aurora's linear formula (`C_eff = 100 + floor(100 * 5 / 100) = 105`) admitted exactly `105` requests and rejected `95` in `45.0 ms`.
- **`client_ip` Spoofing Immunity (`Probe C`)**: All four gateways ignored the 10 distinct spoofed `X-Forwarded-For: 198.51.100.<1..10>` headers under their default IP-keyed rate limits and enforced `5` `200` / `5` `429` against the kernel socket peer IP (`192.168.122.20`).
- **Async Reconciliation Window Boundary (`Probe D`, Aurora)**: After pre-seeding `velda:rl:0:b1b6a840e726fcde:1796348487` to `500` (`EX 15`) and sending 1 trigger request (`200`) at the start of that epoch, Aurora's `100 ms` `NodeSingleton` sync tick pipelined `INCRBY` (Redis counter became `501`), reconciled `cluster_milli`, invalidated L1 caches, and returned `429` for the next 3 sequential probe requests within that epoch (`[429, 429, 429, 200, 200]`; requests 4 and 5 crossed into the subsequent 1-second epoch before its first `100 ms` sync tick reconciled that new epoch).

---

## 3. Phase 1 — Baseline Raw Proxy (`rate_limit` Disabled, Clean GET)

Workload: `GET /api/v1/items` (`wrk -t4 -c512`), rate-limiting completely disabled (`0` non-2xx responses and `0` socket errors across all four gateways).

| Metric | Aurora Edge (`rate_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | |
| Throughput (`req/s`) | **50,411.0** | **35,314.3** | **35,077.7** | **48,640.2** |
| Latency P50 (`ms`) | 9.84 | 14.25 | 14.30 | 10.16 |
| Latency P90 (`ms`) | 13.11 | 17.80 | 18.98 | 13.66 |
| Latency P99 (`ms`) | 17.46 | 22.72 | 25.66 | 18.33 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 65.4 | 236.5 | 1,457.2 | 43.1 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 12.3% / 28.5% / 18.5% | 31.6% / 31.3% / 16.0% | 38.5% / 25.8% / 16.6% | 18.7% / 26.9% / 17.9% |
| KVM Host CPU Steal (`%st`) | 13.63% | 13.01% | 11.57% | 12.90% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 132,606.4 | 236,648.9 | 285,446.1 | 161,432.1 |
| `instructions / req` | 67,256.8 | 118,479.0 | 142,069.3 | 90,205.8 |
| `user / kernel` insns/req | 18,081 / 50,993 | 60,026 / 54,599 | 79,699 / 56,664 | 38,045 / 51,667 |
| `IPC` (`insn / cycle`) | 0.507 | 0.501 | 0.498 | 0.559 |
| Kernel Cycles Share (`cycles:k %`) | 80.02% | 56.06% | 50.29% | 67.53% |
| Branch Miss Rate (`%`) | 1.40% | 1.42% | 1.83% | 1.05% |
| L1-dcache Load Miss Rate (`%`) | 10.82% | 13.59% | 13.63% | 8.87% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.95 | 4.71 | 4.56 | 4.45 |
| `epoll_wait / req` | 0.28 | 0.04 | 0.04 | 0.23 |
| `read / recv* / req` | 1.86 | 1.86 | 1.79 | 1.87 |
| `write* / send* / req` | 1.87 | 1.86 | 1.79 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 103 | 14 | 0 |
| `irq:softirq_entry / req` | 1.20 | 1.67 | 1.84 | 1.29 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Host CPU Steal & Syscall Accounting**: Guest KVM steal during Pass 1 measured `13.63%` (Aurora, `50,411.0 RPS`), `13.01%` (APISIX, `35,314.3 RPS`), `11.57%` (Kong, `35,077.7 RPS`), and `12.90%` (HAProxy, `48,640.2 RPS`). Under `/proc/<pid>/io`, HAProxy reports `0.00 / 0.00` `syscr/syscw` per request because its event loop uses `recvfrom`/`sendto` (captured in Pass 3 tracepoints at `1.87` read/recv and `1.87` write/send per req), while NGINX-based gateways combine `recvfrom` with `writev` (which increments `syscw`).

---

## 4. Phase 2 — Local Node Rate Limiting (`-t4 -c512`)

### 4.1 Phase 2A — Local Hot-Key Contention (`1` Shared Key, `1,000,000 req/s`, `0%` Reject)

Workload: `GET /api/v1/items` with a single shared header `X-Api-Key: hot-tenant-0` (`wrk -t4 -c512`), limit `1,000,000 req/s` (`1s` fixed window, `overdraft_percent: 5` on Aurora, `0` non-2xx responses across all four gateways).

| Metric | Aurora Edge (`rate_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **49,194.6** (-2.4%) | **26,264.1** (-25.6%) | **17,011.5** (-51.5%) | **48,164.4** (-1.0%) |
| Latency P50 (`ms`) | 10.06 (+2.2%) | 19.06 (+33.8%) | 27.26 (+90.6%) | 10.25 (+0.9%) |
| Latency P90 (`ms`) | 13.41 (+2.3%) | 23.60 (+32.6%) | 41.37 (+118.0%) | 13.77 (+0.8%) |
| Latency P99 (`ms`) | 17.98 (+3.0%) | 31.46 (+38.5%) | 108.91 (+324.4%) | 18.43 (+0.5%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 68.2 (+4.3%) | 234.1 (-1.0%) | 1,520.3 (+4.3%) | 43.4 (+0.7%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.7% / 29.5% / 18.2% | 44.9% / 23.1% / 14.6% | 66.1% / 10.7% / 10.2% | 20.1% / 27.5% / 17.8% |
| KVM Host CPU Steal (`%st`) | 13.92% | 10.86% | 6.50% | 13.43% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.01 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 135,597.1 (+2.3%) | 337,519.7 (+42.6%) | 641,821.2 (+124.8%) | 164,119.0 (+1.7%) |
| `instructions / req` | 67,712.5 (+0.7%) | 173,782.9 (+46.7%) | 357,399.0 (+151.6%) | 92,065.5 (+2.1%) |
| `user / kernel` insns/req | 19,261 / 50,073 | 108,312 / 56,479 | 261,085 / 67,017 | 39,992 / 51,316 |
| `IPC` (`insn / cycle`) | 0.499 | 0.515 | 0.557 | 0.561 |
| Kernel Cycles Share (`cycles:k %`) | 77.63% (-2.39 pp) | 44.50% (-11.56 pp) | 31.54% (-18.75 pp) | 66.09% (-1.44 pp) |
| Branch Miss Rate (`%`) | 1.40% (+0.00 pp) | 1.71% (+0.29 pp) | 1.59% (-0.23 pp) | 1.04% (-0.01 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.94% (+0.12 pp) | 13.47% (-0.12 pp) | 11.33% (-2.30 pp) | 8.90% (+0.03 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.87 (-1.6%) | 4.72 (+0.3%) | 4.69 (+2.9%) | 4.24 (-4.7%) |
| `epoll_wait / req` | 0.22 | 0.03 | 0.02 | 0.22 |
| `read / recv* / req` | 1.85 | 1.87 | 1.85 | 1.79 |
| `write* / send* / req` | 1.86 | 1.87 | 1.85 | 1.79 |
| `futex` syscalls (`6s`) | 0 | 22 | 10 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 15 | 0 | 0 |
| `irq:softirq_entry / req` | 1.14 | 2.16 | 2.71 | 1.27 |

**Sources of Measurement Variance / Error (Phase 2A):**
- **Zero-Atomic L1 Micro-Quota vs Shared-Dict Mutex Contention**: Under a single hot key hammered by `4` cores, Aurora shifted by `-2.4%` vs P1 (`49,194.6 RPS`, `67,712.5 insns/req` vs `67,256.8` in P1, `futex = 0`), because each worker serves `64`-token micro-leases directly from thread-local L1 without cross-core atomic bouncing. HAProxy shifted by `-1.0%` (`48,164.4 RPS`, `92,065.5 insns/req`, `futex = 0`). APISIX dropped `-25.6%` (`26,264.1 RPS`, `173,782.9 insns/req`, `futex = 22`) and Kong dropped `-51.5%` (`17,011.5 RPS`, `P99 108.91 ms`, `357,399.0 insns/req`, `futex = 10`) due to per-request Lua execution and `lua_shared_dict` mutex contention.
- **Response Header Asymmetry**: On passing requests (`200`), Aurora emits zero extra `X-RateLimit-*` headers (emitting `Retry-After`, `X-RateLimit-Limit`, and `X-RateLimit-Remaining: 0` on `429`), whereas APISIX (`show_limit_quota_header: true`) and Kong (`hide_client_headers: false`) emit quota headers on passing responses, and HAProxy emits no quota headers.

### 4.2 Phase 2B — Local High-Cardinality (`10,000` Rotating Keys, `100,000 req/s`, `0%` Reject)

Workload: `GET /api/v1/items` rotating deterministically across `10,000` unique `X-Api-Key: tenant-0000..tenant-9999` values (`wrk -t4 -c512`), limit `100,000 req/s` per key (`0` non-2xx responses and `0` OOM/eviction errors across all four gateways).

| Metric | Aurora Edge (`rate_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **46,824.2** (-7.1%) | **25,688.0** (-27.3%) | **16,392.3** (-53.3%) | **48,529.3** (-0.2%) |
| Latency P50 (`ms`) | 10.52 (+6.9%) | 19.26 (+35.2%) | 28.07 (+96.3%) | 10.22 (+0.6%) |
| Latency P90 (`ms`) | 14.31 (+9.2%) | 25.49 (+43.2%) | 47.22 (+148.8%) | 13.70 (+0.3%) |
| Latency P99 (`ms`) | 20.27 (+16.1%) | 36.19 (+59.3%) | 111.87 (+336.0%) | 17.93 (-2.2%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 134.8 (+106.2%) | 246.2 (+4.1%) | 1,524.9 (+4.6%) | 43.9 (+1.7%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.4% / 30.2% / 18.0% | 44.7% / 22.8% / 14.6% | 67.0% / 10.3% / 10.3% | 21.2% / 27.7% / 17.4% |
| KVM Host CPU Steal (`%st`) | 14.09% | 10.54% | 6.08% | 12.83% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.01 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 125,709.3 (-5.2%) | 347,111.2 (+46.7%) | 690,055.0 (+141.7%) | 165,227.2 (+2.4%) |
| `instructions / req` | 63,411.5 (-5.7%) | 172,258.2 (+45.4%) | 381,976.7 (+168.9%) | 90,195.0 (+0.0%) |
| `user / kernel` insns/req | 17,843 / 46,817 | 105,083 / 57,172 | 284,359 / 66,820 | 38,810 / 50,269 |
| `IPC` (`insn / cycle`) | 0.504 | 0.496 | 0.554 | 0.546 |
| Kernel Cycles Share (`cycles:k %`) | 77.15% (-2.87 pp) | 44.34% (-11.72 pp) | 29.69% (-20.60 pp) | 65.16% (-2.37 pp) |
| Branch Miss Rate (`%`) | 1.44% (+0.04 pp) | 1.66% (+0.24 pp) | 1.64% (-0.19 pp) | 1.02% (-0.02 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.85% (+0.03 pp) | 13.43% (-0.16 pp) | 11.27% (-2.36 pp) | 9.12% (+0.25 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.85 (-2.0%) | 4.42 (-6.2%) | 4.65 (+2.1%) | 4.34 (-2.6%) |
| `epoll_wait / req` | 0.23 | 0.03 | 0.02 | 0.22 |
| `read / recv* / req` | 1.84 | 1.75 | 1.84 | 1.84 |
| `write* / send* / req` | 1.85 | 1.75 | 1.84 | 1.84 |
| `futex` syscalls (`6s`) | 0 | 121 | 40 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 101 | 0 | 1 |
| `irq:softirq_entry / req` | 1.15 | 2.01 | 2.76 | 1.31 |

**Sources of Measurement Variance / Error (Phase 2B):**
- **Multi-Process Summed `VmRSS` Double-Counting of `MAP_SHARED` Pages**: Across `10,000` active keys, Aurora's `SharedRateLimitPool` (`16,384` sets x `16` ways x `64 B` + header `~19 MiB`) faults in its demand-paged `MAP_SHARED | MAP_ANON` pages across all `4` forked worker processes. Because Pass 1 sums `/proc/<pid>/status` `VmRSS` across the master and all `4` worker PIDs, the same `~19 MiB` physical shared slab is counted once per worker process (`~76 MiB` total summed delta: `134.8 MiB` vs `65.4 MiB` in P1), whereas HAProxy's single multi-threaded process counts its stick-table physical RAM once (`43.9 MiB`).
- **L1 Cache Eviction & Tier-2 SHM Access**: With `10,000` rotating keys exceeding Aurora's `64`-slot L1 TLS cache, every request exercises the Tier-2 `MAP_SHARED` 16-way CLOCK slab (with unused micro-lease refunds on eviction), sustaining `46,824.2 RPS` (`-7.1%` vs P1, `futex = 0`, `mm = 0`), compared to HAProxy `48,529.3 RPS` (`-0.2%`), APISIX `25,688.0 RPS` (`-27.3%`, `futex = 121`), and Kong `16,392.3 RPS` (`-53.3%`, `futex = 40`).

### 4.3 Phase 2C — Local Flood Fast-Reject (`1` Hot Attacker Key, `limit = 100 req/s`, `>99%` `429`)

Workload: `GET /api/v1/items` with `X-Api-Key: flood-attacker` (`wrk -t4 -c512`), `limit = 100 req/s` (`overdraft_percent: 0` on Aurora). Blocked `429` responses short-circuit at the gateway without traversing the `1.5 ms` `:8081` origin hop.

| Metric | Aurora Edge (`rate_limit`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **74,452.0** (+47.7%) | **43,866.9** (+24.2%) | **40,785.2** (+16.3%) | **76,474.2** (+57.2%) |
| Latency P50 (`ms`) | 6.73 (-31.6%) | 11.15 (-21.8%) | 11.81 (-17.4%) | 6.58 (-35.2%) |
| Latency P90 (`ms`) | 9.03 (-31.1%) | 15.68 (-11.9%) | 15.77 (-16.9%) | 8.77 (-35.8%) |
| Latency P99 (`ms`) | 11.60 (-33.6%) | 21.84 (-3.9%) | 33.51 (+30.6%) | 11.06 (-39.7%) |
| Blocked `429` Share (`%` of `3 x 8s` reqs) | **99.85%** (1,790,142 / 1,792,742) | **99.78%** (1,069,857 / 1,072,257) | **99.30%** (976,378 / 983,307) | **100.00%** (1,842,619 / 1,842,619) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 65.2 (-0.3%) | 230.9 (-2.4%) | 1,507.3 (+3.4%) | 38.4 (-11.0%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 10.4% / 22.0% / 17.7% | 47.9% / 20.4% / 13.7% | 59.1% / 14.3% / 11.8% | 15.5% / 20.4% / 17.5% |
| KVM Host CPU Steal (`%st`) | 12.38% | 9.80% | 7.35% | 11.08% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.01 | 0.00 / 1.00 | 0.00 / 1.01 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 58,015.7 (-56.2%) | 198,753.3 (-16.0%) | 307,394.9 (+7.7%) | 73,959.6 (-54.2%) |
| `instructions / req` | 35,053.4 (-47.9%) | 122,423.5 (+3.3%) | 183,672.4 (+29.3%) | 45,374.1 (-49.7%) |
| `user / kernel` insns/req | 10,981 / 24,783 | 85,101 / 28,814 | 137,511 / 30,770 | 19,745 / 25,443 |
| `IPC` (`insn / cycle`) | 0.604 | 0.616 | 0.598 | 0.613 |
| Kernel Cycles Share (`cycles:k %`) | 79.72% (-0.30 pp) | 39.17% (-16.89 pp) | 30.15% (-20.14 pp) | 65.14% (-2.39 pp) |
| Branch Miss Rate (`%`) | 1.38% (-0.02 pp) | 1.63% (+0.21 pp) | 2.27% (+0.44 pp) | 0.94% (-0.10 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.67% (-0.14 pp) | 13.29% (-0.31 pp) | 12.75% (-0.88 pp) | 18.03% (+9.16 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 2.09 (-57.7%) | 1.86 (-60.5%) | 1.99 (-56.4%) | 2.71 (-39.0%) |
| `epoll_wait / req` | 0.29 | 0.02 | 0.02 | 0.28 |
| `read / recv* / req` | 0.90 | 0.91 | 0.94 | 0.93 |
| `write* / send* / req` | 0.90 | 0.91 | 0.94 | 0.93 |
| `futex` syscalls (`6s`) | 0 | 22 | 8 | 0 |
| `mmap/munmap/brk` (`6s`) | 3 | 19 | 1 | 0 |
| `irq:softirq_entry / req` | 0.59 | 1.05 | 1.26 | 0.69 |

**Sources of Measurement Variance / Error (Phase 2C):**
- **Fixed-Window Rollover vs Sliding-Rate `100.00%` Reject**: Aurora (`99.85%` `429`, `74,452.0 RPS`, `35,053.4 insns/req`), APISIX (`99.78%` `429`, `43,866.9 RPS`, `122,423.5 insns/req`), and Kong (`99.30%` `429`, `40,785.2 RPS`, `183,672.4 insns/req`) use `1s` fixed windows that reset every second and admit `~100` requests/s (`~0.15%–0.70%` of total traffic). HAProxy (`100.00%` `429`, `76,474.2 RPS`, `45,374.1 insns/req`) uses a sliding `http_req_rate(1s)` counter; because the `2s` warmup already saturates the rolling 1-second rate far above `100/s`, Pass 1 rejects `100.00%` of requests without forwarding any window-boundary `200`s to `:8081`.
- **WAN RTT Ceiling on Local `429` Fast-Reject**: With the `1.5 ms` origin leg bypassed, Aurora (`P50 6.73 ms`, `sys/req 2.09`) and HAProxy (`P50 6.58 ms`, `sys/req 2.71`) approach Little's Law on the `6 ms` shaped WAN link (`512 / 0.0066s ~= 77.5k RPS`), whereas APISIX (`P50 11.15 ms`) and Kong (`P50 11.81 ms`) remain CPU-bound in Lua (`~96 s` frontline CPU across 4 vCPUs over 24s).

---

## 5. Phase 3 — Distributed Cluster Mode (`Redis` SoT on `192.168.122.20:6379`)

Workload: `GET /api/v1/items` rotating across `1,000` keys (`X-Api-Key: dist-000..dist-999`), limit `100,000 req/s`, `wrk -t4 -c256`. Traffic to both Origin `:8081` and Redis SoT `:6379` traverses `tc netem` band `1:3` (`1.5 ms +/- 0.3 ms` normal, modeling an in-region VPC Redis hop). HAProxy `3.4.9` is excluded from Phase 3 tables because it has no native Redis SoT backend.

### 5.1 Phase 3A — Default Redis Mode (Aurora `100 ms` Tier-3 Batched Sync vs APISIX & Kong Synchronous Redis)

Compares Aurora Edge (`etp_id: "redis-rl"`, `sync_interval_ms: 100`, `overdraft_percent: 5`, `fallback_behavior: memory`, `task_weight: 20`) against APISIX `3.21.0` (`policy: redis`, default `sync_interval: -1`, `redis_keepalive_pool: 512`) and Kong `3.16.0.4` (`policy: redis`, default `sync_rate: -1`).

| Metric | Aurora Edge (`sync_interval_ms: 100`) | Apache APISIX `3.21.0` (`sync_interval: -1`) | Kong `3.16.0.4` (`sync_rate: -1`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | |
| Throughput (`req/s`) | **30,316.5** (-39.9%) | **13,879.7** (-60.7%) | **6,844.1** (-80.5%) |
| Latency P50 (`ms`) | 8.34 (-15.2%) | 17.05 (+19.6%) | 34.52 (+141.4%) |
| Latency P90 (`ms`) | 10.59 (-19.2%) | 25.13 (+41.2%) | 46.14 (+143.1%) |
| Latency P99 (`ms`) | 13.01 (-25.5%) | 38.73 (+70.5%) | 100.17 (+290.4%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 82.5 (+26.2%) | 238.3 (+0.7%) | 1,506.7 (+3.4%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 9.3% / 16.7% / 16.2% | 49.0% / 15.5% / 12.4% | 61.4% / 9.1% / 9.5% |
| KVM Host CPU Steal (`%st`) | 9.55% | 8.00% | 5.37% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.01 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 136,078.0 (+2.6%) | 714,844.5 (+202.1%) | 1,653,678.9 (+479.3%) |
| `instructions / req` | 70,180.2 (+4.3%) | 377,745.9 (+218.8%) | 744,253.7 (+423.9%) |
| `user / kernel` insns/req | 20,270 / 51,583 | 262,193 / 89,376 | 534,152 / 155,319 |
| `IPC` (`insn / cycle`) | 0.516 | 0.528 | 0.450 |
| Kernel Cycles Share (`cycles:k %`) | 79.67% (-0.35 pp) | 36.15% (-19.91 pp) | 28.37% (-21.92 pp) |
| Branch Miss Rate (`%`) | 1.67% (+0.27 pp) | 2.23% (+0.81 pp) | 2.61% (+0.78 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.01% (+0.19 pp) | 10.43% (-3.16 pp) | 11.09% (-2.54 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.49 (+10.9%) | 6.63 (+40.7%) | 10.28 (+125.5%) |
| `epoll_wait / req` | 0.87 | 0.15 | 0.13 |
| `read / recv* / req` | 1.84 | 2.77 | 4.59 |
| `write* / send* / req` | 1.85 | 2.77 | 4.59 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 11 | 89 | 1 |
| `irq:softirq_entry / req` | 1.27 | 3.58 | 6.37 |
| **5. Redis SoT Server Telemetry (`velda-obs:6379`, `Pass 1` `3 x 8s`)** | | | |
| Redis Commands / sec (`redis_cmds/s`, 8s median) | **18,584.0** | **41,727.0** | **28,529.9** |
| Redis Commands / Dataplane Req (`redis_cmds/req`) | **0.6212** | **3.0067** | **4.1731** |
| Total Redis Commands (`3 x 8s`) | 458,024 | 1,017,528 | 704,252 |
| Live Redis Active Keys (`DBSIZE`, end-of-run median) | 16,026 | 461 | 1,000 |

**Sources of Measurement Variance / Error (Phase 3A):**
- **Concurrency Shift (`-c256` vs P1 `-c512`) & Wire-RTT Floor**: Deltas against `P1` compare `-c256` against P1's `-c512` concurrency. Over the `6 ms` WAN + `1.5 ms` Origin shaped path (`~7.5 ms` RTT floor), `256` connections cap any zero-overhead proxy near `256 / 0.0080s ~= 32k RPS`. Aurora's Phase 3A run (`30,316.5 RPS`, `P50 8.34 ms`, `P99 13.01 ms`, `frontline CPU 49240 ms` vs `96,000 ms` budget, `shadow CPU 400 ms` over `24s`) is wire-RTT-limited rather than CPU-bound.
- **Synchronous Per-Request Redis RTT vs Pipelined Async Sync**: Under default synchronous `policy: redis`, APISIX (`13,879.7 RPS`, `P50 17.05 ms`, `41,727.0 redis_cmds/s`, `3.0067 cmds/req`) and Kong (`6,844.1 RPS`, `P50 34.52 ms`, `28,529.9 redis_cmds/s`, `4.1731 cmds/req`) incur inline Redis round-trips and Lua/RESP parsing on every request, saturating all 4 vCPUs (`96020 ms` and `97390 ms` over `24s`).
- **Redis `DBSIZE` & Key TTL Semantics**: Aurora writes epoch-bucketed keys (`velda:rl:0:<16hex>:<epoch>`) with `EX 15` (`15 s` TTL) via pipelined `SET ... 0 EX 15 NX` + `INCRBY`, producing `18,584.0 cmds/s` (`~10 ticks/s x 1,000 dirty keys x 2 pipelined cmds`, `0.6212 cmds/req`) and `DBSIZE = 16,026` (`~16` seconds of active + recently-expired 1s buckets retained in Redis). APISIX (`DBSIZE = 461`) and Kong (`DBSIZE = 1,000`) expire keys after `1 s` (`time_window: 1` / `second`).

### 5.2 Phase 3B — Async `100 ms` Sync Cadence Parity (`sync_interval_ms: 100` vs `sync_interval: 0.1` vs `sync_rate: 0.1`)

Both APISIX `3.21.0` (`sync_interval: 0.1`) and Kong `3.16.0.4` Free Mode (`sync_rate: 0.1`) also provide native `100 ms` periodic Redis synchronization. To evaluate equal sync cadence alongside Section 5.1's default synchronous mode, Phase 3B re-runs APISIX and Kong with `0.1 s` sync intervals under the identical `1,000`-key workload and Redis server (`Aurora Edge` column reproduces its `100 ms` Phase 3A run for direct reference).

| Metric | Aurora Edge (`sync_interval_ms: 100`) | Apache APISIX `3.21.0` (`sync_interval: 0.1`) | Kong `3.16.0.4` (`sync_rate: 0.1`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P3A-Sync & P1 Raw)** | | | |
| Throughput (`req/s`) | **30,316.5** (-39.9%) | **20,160.5** (P3A-Sync: +45.3%, P1: -42.9%) | **16,904.9** (P3A-Sync: +147.0%, P1: -51.8%) |
| Latency P50 (`ms`) | 8.34 (-15.2%) | 12.16 (P3A-Sync: -28.7%, P1: -14.7%) | 12.33 (P3A-Sync: -64.3%, P1: -13.8%) |
| Latency P90 (`ms`) | 10.59 (-19.2%) | 16.82 (P3A-Sync: -33.1%, P1: -5.5%) | 24.81 (P3A-Sync: -46.2%, P1: +30.7%) |
| Latency P99 (`ms`) | 13.01 (-25.5%) | 23.99 (P3A-Sync: -38.1%, P1: +5.6%) | 49.26 (P3A-Sync: -50.8%, P1: +92.0%) |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 82.5 (+26.2%) | 243.3 (P3A-Sync: +2.1%, P1: +2.9%) | 1,540.0 (P3A-Sync: +2.2%, P1: +5.7%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 9.3% / 16.7% / 16.2% | 46.4% / 15.9% / 12.5% | 46.3% / 16.2% / 12.4% |
| KVM Host CPU Steal (`%st`) | 9.55% | 8.39% | 8.38% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 136,078.0 (+2.6%) | 480,933.4 (P3A-Sync: -32.7%, P1: +103.2%) | 801,961.5 (P3A-Sync: -51.5%, P1: +181.0%) |
| `instructions / req` | 70,180.2 (+4.3%) | 225,418.1 (P3A-Sync: -40.3%, P1: +90.3%) | 382,218.0 (P3A-Sync: -48.6%, P1: +169.0%) |
| `user / kernel` insns/req | 20,270 / 51,583 | 150,154 / 60,876 | 254,102 / 106,000 |
| `IPC` (`insn / cycle`) | 0.516 | 0.469 | 0.477 |
| Kernel Cycles Share (`cycles:k %`) | 79.67% (-0.35 pp) | 36.90% (P3A-Sync: +0.75 pp, P1: -19.16 pp) | 36.82% (P3A-Sync: +8.44 pp, P1: -13.47 pp) |
| Branch Miss Rate (`%`) | 1.67% (+0.27 pp) | 2.66% (P3A-Sync: +0.43 pp, P1: +1.24 pp) | 2.89% (P3A-Sync: +0.28 pp, P1: +1.07 pp) |
| L1-dcache Load Miss Rate (`%`) | 11.01% (+0.19 pp) | 13.20% (P3A-Sync: +2.77 pp, P1: -0.39 pp) | 12.18% (P3A-Sync: +1.09 pp, P1: -1.45 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 5.49 (+10.9%) | 4.95 (P3A-Sync: -25.2%, P1: +5.2%) | 6.71 (P3A-Sync: -34.7%, P1: +47.2%) |
| `epoll_wait / req` | 0.87 | 0.17 | 0.22 |
| `read / recv* / req` | 1.84 | 1.92 | 2.77 |
| `write* / send* / req` | 1.85 | 1.92 | 2.77 |
| `futex` syscalls (`6s`) | 0 | 110 | 0 |
| `mmap/munmap/brk` (`6s`) | 11 | 152 | 40 |
| `irq:softirq_entry / req` | 1.27 | 2.46 | 3.43 |
| **5. Redis SoT Server Telemetry (`velda-obs:6379`, `Pass 1` `3 x 8s`)** | | | |
| Redis Commands / sec (`redis_cmds/s`, 8s median) | **18,584.0** | **3,683.6** | **24,449.1** |
| Redis Commands / Dataplane Req (`redis_cmds/req`) | **0.6212** | **0.1803** | **1.4653** |
| Total Redis Commands (`3 x 8s`) | 458,024 | 89,377 | 596,633 |
| Live Redis Active Keys (`DBSIZE`, end-of-run median) | 16,026 | 992 | 513 |

**Sources of Measurement Variance / Error (Phase 3B):**
- **Async Sync Internal Overhead & Redis Command Volume**: Enabling `100 ms` async sync raised APISIX by `+45.3%` to `20,160.5 RPS` (`3,683.6 redis_cmds/s`, `0.1803 cmds/req`, `DBSIZE = 992`, `futex = 110`), remaining CPU-saturated (`95440 ms` over `24s`) due to per-key `resty.lock` and JSON shared-dict serialization in `delayed-syncer.lua`. Kong increased `+147.0%` to `16,904.9 RPS` (`24,449.1 redis_cmds/s`, `1.4653 cmds/req`, `DBSIZE = 513`), also CPU-saturated (`95050 ms` over `24s`).
- **KVM Steal & Shared `velda-obs` Compute**: Guest CPU steal on `velda-gw` across Phases 3A–3B ranged from `5.37%` to `9.55%`. On `velda-obs`, `wrk`, `:8081` origin NGINX, and `:6379` Redis share `4` vCPUs; Redis single-threaded command load peaked at `41,727.0 cmds/s` (well below single-core Redis 7.0 in-memory capacity).
