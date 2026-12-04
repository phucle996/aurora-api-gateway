# API Key Authentication Comparison (`api_key_auth` vs APISIX `3.21.0` & Real Redis `7.0.15`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `api_key_auth` ingress plugin (commit `6eb5ce4`, ABI v12, local constant-time SHA-256 + `redis` ETP) against Apache APISIX `3.21.0` (`key-auth` + per-consumer `proxy-rewrite`) and Vanilla NGINX `1.31.10` on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a real **`redis-server 7.0.15`** instance (`:6379`, `io-threads 2`) and a 4-worker `nginx/1.24.0` primary upstream (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`api_key_auth`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `6eb5ce4`, ABI v12, sha256 `2b50e556466b`) and `aurora-control-worker` (sha256 `13a923857477`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, `key-auth` + `proxy-rewrite`) on `velda-gw` `bench-clean`.
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (Phase 1 pass-through baseline).
  - **Real Backing Store (`velda-obs`)**: Native `redis-server 7.0.15` (`192.168.122.20:6379`, `save ""`, `appendonly no`, `io-threads 2`, `io-threads-do-reads yes`, `maxclients 10000`).
- **Real Key Corpus & Standalone Headroom (`velda-obs`)**:
  - `4,179` real records seeded in Redis `7.0.15` under `aurora:api_keys:<sha256_hex>`: `64` warm active keys (`ak_live_warm_00..63` -> `{"active":true,"inject_headers":{"x-tenant-id":"acme-XX"}}`), `4,096` distinct cold-miss active keys (`ak_live_cold_0000..4095`), `16` uncached isolation probe keys, plus `1` Pass 0 probe key, `1` revoked record (`{"active":false}`), and `1` expired record (`expires_at: 1000000`). `64` unseeded invalid keys (`ak_live_invalid_00..63`) exercise Redis `$-1` nil lookups and negative caching in Phase 5.
  - Standalone `velda-obs` headroom (`0` errors): Primary `:8081` `241,531.0 RPS` (`wrk -t4 -c256 -d5s`); Real Redis `7.0.15` `:6379` `GET aurora:api_keys:<sha256>` `198,807.2 RPS` (`p50 = 0.159 ms`, `c = 128`, `--threads 4`, baseline RSS `9.8 MiB`).
- **VM Snapshot Isolation**: Each gateway suite on `velda-gw` started from a fresh `virsh snapshot-revert velda-gw bench-clean` with deterministic 4-band `tc prio + netem` re-applied on `enp1s0`. All `10` benchmark entries recorded `0` socket errors.

---

## 0. Native API Key Authentication Capability Audit

Five candidate gateways installed on `velda-gw` were audited directly against binaries and source files (`/usr/local/apisix/apisix/plugins/key-auth.lua`, `/usr/lib/nginx/modules`, `/opt/bench/envoy-1.40`, `haproxy -vv`):

| Metric | Aurora Edge (`api_key_auth`) | Apache APISIX `3.21.0` (`key-auth`) | Vanilla NGINX `1.31.10` | Envoy `1.40.2` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|---:|
| Static Local Key Auth & Constant-Time Digest | Native (`mode: "local"`, load-time SHA-256 + `ring::constant_time`, plaintext stripped) | Native (`key-auth` plugin against in-memory YAML/etcd consumer table) | N/S (no native API key auth module in `/usr/lib/nginx/modules`; `map` lacks constant-time digest & credential hiding) | Native (`envoy.filters.http.api_key_auth` static credential list) | N/S (`haproxy -vv` confirms no native API key auth plugin; requires custom `map`/ACL rules) |
| External Backing Store (Redis / Valkey / Vault / SQL) | Native (`mode: "external"` via `aurora-etp`: Redis/Valkey/Dragonfly/ElastiCache/Memorystore RESP2, Upstash, Vault, DynamoDB, Postgres, MySQL, S3, Secrets Manager; non-blocking `NGX_AGAIN` + `eventfd`) | N/S (`key-auth.lua` calls `consumer_mod.find_consumer` only; no native external Redis/Vault/SQL lookup) | N/S | N/S (`envoy.filters.http.api_key_auth` is static local credentials only; external lookups require `ext_authz` service) | N/S (requires external `SPOE` daemon or custom Lua) |
| In-Proxy Positive & Negative Caching | Per-worker lock-free 4-way set-associative seqlock cache (`256..=65,536` slots, salted SipHash-2-4-128, inline prehashed headers up to `232 B`, positive TTL + `negative_ttl_secs`, SWR at 80% TTL, singleflight coalescing) | In-memory consumer table lookup only (no external store cache or negative cache) | N/S | In-memory static config map only (no external cache) | N/S |
| Per-Key Header Injection & Anti-Spoof Stripping | Native (`inject_headers` per key; local mode tracks managed header union and strips client-supplied unwritten managed headers) | Via per-consumer `proxy-rewrite` (`headers.set`); does not strip unwritten client-supplied headers from other consumers | N/S | Partial (forwards single configured `client` header only; no arbitrary multi-header map or anti-spoof union) | N/S |
| Credential Sources, `hide_credentials` & `401` Hygiene | Header (`header_name` + optional `strip_prefix`) + Query (`query_param`); `hide_credentials: true` removes matched header or query param preserving remaining order; `401` emits `Cache-Control: no-store` + `WWW-Authenticate: ApiKey realm="aurora"` | Header (`header`) + Query (`query`); `hide_credentials: true` strips header or query param (Lua table reorders remaining query params); `401` emits `WWW-Authenticate: apikey realm="aurora"`, omits `Cache-Control: no-store` | N/S | Header, query, or cookie (`hide_credentials` supported; no `Cache-Control: no-store`) | N/S |

Vanilla NGINX `1.31.10` and HAProxy `3.3.19` lack native API key auth plugins with per-key header injection and credential hiding (Vanilla NGINX is measured in Phase 1 as the raw pass-through floor). Envoy `1.40.2`'s `envoy.filters.http.api_key_auth` supports static keys only without multi-header injection maps or external Redis/Vault/SQL stores. Apache APISIX `3.21.0` (`key-auth` + per-consumer `proxy-rewrite`) is evaluated head-to-head with Aurora Edge in Pass 0, Phase 1, Phase 2, and Phase 5; Phases 3 and 4 evaluate Aurora Edge's external Redis `7.0.15` ETP mode (`N/S` in APISIX `key-auth`).

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Real Redis `7.0.15` + Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll]`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Real Redis ETP `:6379` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal; temporarily set to `150 ms` during `P0.6` only). Cumulative `tc -s qdisc` on `velda-gw` confirmed `0` drops on `netem 30:` (`:8081`) and `netem 40:` (`:6379`), and `0.0196%` emulated drops (`2,559 / 13,078,442` pkts) on `netem 20:` (`:8080`).
- **Concurrency & Telemetry Isolation**: All five load phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + Redis `INFO commandstats` & `/proc` delta), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`api_key_auth`) | Apache APISIX `3.21.0` (`key-auth`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `6eb5ce4`, ABI v12, sha256 `2b50e556466b`) + `aurora-control-worker` (`13a923857477`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML data-plane (`key-auth` + per-consumer `proxy-rewrite`) | Native `nginx/1.31.10` (P1 pass-through baseline only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, `error_log /dev/null crit`, primary `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, `error_log_level: crit`, primary `keepalive: 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, `error_log /dev/null crit`, primary `keepalive 512` |
| Auth Store / ETP Pool & Cache Config | P2/P5 Local: `64` keys, `cache_slots_per_core: 1024`, `cache_ttl_secs: 300`, `negative_ttl_secs: 30`; P3/P4/P5 External: `redis` ETP (`plain`, `pool_size: 127` / worker = `508` total), `cache_slots_per_core: 1024` (`256` + `cache_ttl_secs: 1` in P4), `negative_ttl_secs: 30` | P2/P5: `64` static YAML consumers (`key-auth` + `proxy-rewrite` setting `x-tenant-id: acme-XX`), `hide_credentials: true`; P3/P4 external Redis: N/S | N/S (raw proxy baseline only) |
| Real Redis & Primary Origin (`velda-obs`) | Real `redis-server 7.0.15` (`192.168.122.20:6379`, `io-threads 2`, `4,179` seeded `aurora:api_keys:<sha256>` records, standalone `198,807.2 RPS` `p50=0.159 ms`, baseline RSS `9.8 MiB`); Primary `:8081` `nginx/1.24.0` (`241,531.0 RPS`) | Identical `velda-obs` host state (Redis `7.0.15` `:6379` idle + Primary `:8081` `nginx/1.24.0`) | Identical `velda-obs` host state (Redis `7.0.15` `:6379` idle + Primary `:8081` `nginx/1.24.0`) |

---

## 2. Pass 0 — Functional Correctness, Security Hygiene & Isolation Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 header/URI echo upstream on `:8081` and real Redis `7.0.15` on `:6379` (`INFO commandstats` exact `cmdstat_get:calls` deltas).

| Metric | Aurora Edge (`mode="local"`) | Aurora Edge (`mode="external"`, Redis `7.0.15`) | Apache APISIX `3.21.0` (`key-auth`) |
|---|---:|---:|---:|
| **1. Authentication, Credential Hiding, Anti-Spoofing & Negative Caching** |  |  |  |
| **P0.1** Missing API key (`GET /api/v1/items`, no credentials) | `401`, `WWW-Authenticate: ApiKey realm="aurora"`, `Cache-Control: no-store`, Redis `GET` `0` | `401`, `WWW-Authenticate: ApiKey realm="aurora"`, `Cache-Control: no-store`, Redis `GET` `0` | `401`, `WWW-Authenticate: apikey realm="aurora"`, no `Cache-Control`, Redis `GET` `0` |
| **P0.2** Valid key + `hide_credentials: true` + `inject_headers` + spoofed `x-role: superadmin` (`2` reqs keep-alive) | `200/200`, `x-api-key` stripped, `x-tenant-id: acme-probe`, spoofed `x-role` stripped, Redis `GET` `0/0` | `200/200`, `x-api-key` stripped, `x-tenant-id: acme-probe`, Redis `GET` `1` req #1 / `0` req #2 (cached) | `200/200`, `x-api-key` stripped, `x-tenant-id: acme-probe`, spoofed `x-role` forwarded upstream, Redis `GET` `0/0` |
| **P0.3** Query fallback + `hide_credentials` (`?foo=1&api_key=<key>&bar=2`) | `200`, upstream URI `/api/v1/items?foo=1&bar=2`, `x-tenant-id: acme-probe` | `200`, upstream URI `/api/v1/items?foo=1&bar=2`, `x-tenant-id: acme-probe` | `200`, upstream URI `/api/v1/items?bar=2&foo=1`, `x-tenant-id: acme-probe` |
| **P0.4** Invalid key + negative cache (`2` reqs keep-alive) | `401/401`, `WWW-Authenticate: ApiKey realm="aurora"`, `Cache-Control: no-store`, Redis `GET` `0/0` | `401/401`, `WWW-Authenticate: ApiKey realm="aurora"`, `Cache-Control: no-store`, Redis `GET` `1` req #1 / `0` req #2 (negative-cached) | `401/401`, `WWW-Authenticate: apikey realm="aurora"`, no `Cache-Control`, Redis `GET` `0/0` |
| **2. External Record States & Non-Blocking Isolation (`150 ms` Redis `netem`)** |  |  |  |
| **P0.5** Revoked (`{"active":false}`) & Expired (`expires_at: 1000000`) Redis records | N/A (local static keys) | Revoked `401`, Expired `401`, `Cache-Control: no-store`, `WWW-Authenticate: ApiKey realm="aurora"`, Redis `GET` `2` | N/S (no external store) |
| **P0.6** `16` concurrent uncached misses (`150 ms` Redis delay) vs `20` cached HITs | N/A (local static keys) | `16/16` misses `200 OK` (`P50 = 471.56 ms`, `P99 = 535.21 ms`); `20/20` concurrent HITs `200 OK` (`P50 = 25.60 ms`, `P99 = 66.05 ms`) | N/S (no external store) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Credential Stripping & Anti-Spoofing (`P0.2`, `P0.3`)**: Aurora Local, Aurora External, and APISIX `key-auth` all physically removed `x-api-key` upstream (`hide_credentials: true`) and injected `x-tenant-id: acme-probe`. In local mode, Aurora additionally stripped the client-spoofed `x-role: superadmin` header (because `x-role` belonged to the managed header union across configured keys), whereas APISIX `key-auth` + per-consumer `proxy-rewrite` forwarded `x-role: superadmin` unchanged. On query fallback (`?foo=1&api_key=<key>&bar=2`), Aurora preserved remaining query parameter order (`/api/v1/items?foo=1&bar=2`), while APISIX's Lua `ngx.req.set_uri_args` table serialization reordered them (`/api/v1/items?bar=2&foo=1`).
- **Rejection Headers & Negative Caching (`P0.1`, `P0.4`, `P0.5`)**: Aurora emitted `Cache-Control: no-store` and `WWW-Authenticate: ApiKey realm="aurora"` on all `401` rejections (missing, invalid, revoked, expired) and cached both positive (`1` Redis `GET` / `2` reqs) and negative (`1` Redis `GET` / `2` reqs) decisions in external mode. APISIX emitted `WWW-Authenticate: apikey realm="aurora"` and omitted `Cache-Control: no-store`.
- **Non-Blocking Isolation Under `150 ms` Redis RTT (`P0.6`)**: With Band `1:4` (`:6379`) shaped to `150 ms` egress delay (`~300 ms` TCP/RESP RTT plus initial cold-pool TCP handshake), `16/16` concurrent uncached misses completed `200 OK` (`P50 = 471.56 ms`, `P99 = 535.21 ms`) while `20/20` concurrent cached HITs completed without blocking (`P50 = 25.60 ms`, `P99 = 66.05 ms`).

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Auth Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to Primary `:8081` with API key authentication disabled (`0` Redis `GET` hits, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`api_key_auth` off) | Apache APISIX `3.21.0` (`key-auth` off) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **52,773.5** | **43,226.6** | **52,459.4** |
| Wire Transfer (`MiB/s` / `Gbps`) | 8.51 MiB/s (0.071 Gbps) | 7.01 MiB/s (0.059 Gbps) | 8.51 MiB/s (0.071 Gbps) |
| Latency P50 (`ms`) | 9.40 | 11.57 | 9.47 |
| Latency P90 (`ms`) | 12.46 | 14.74 | 12.51 |
| Latency P99 (`ms`) | 16.77 | 20.26 | 16.47 |
| Latency P99.9 (`ms`) | 166.17 | 170.15 | 155.12 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 67.1 | 241.9 | 54.4 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 68,040 / 230 | 93,090 / 0 | 65,480 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.8% / 27.6% / 19.6% | 31.8% / 30.5% / 15.9% | 9.9% / 27.4% / 19.2% |
| KVM Host CPU Steal (`%st`) | 13.05% | 12.82% | 13.52% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 124,426.8 | 238,736.7 | 106,145.6 |
| `instructions / req` | 70,626.3 | 126,440.9 | 60,249.1 |
| `user / kernel` insns/req | 18,840 / 45,785 | 63,417 / 48,597 | 13,939 / 40,596 |
| `IPC` (`insn / cycle`) | 0.568 | 0.530 | 0.568 |
| Kernel Cycles Share (`cycles:k %`) | 74.44% | 54.80% | 77.28% |
| `branches / req` | 15,189.8 | 26,437.6 | 12,481.6 |
| Branch Miss Rate (`%`) | 1.36% | 1.43% | 1.24% |
| `cache-misses / req` (`%` of refs) | 580.0 (32.54%) | 1,042.0 (28.57%) | 539.8 (34.56%) |
| L1-dcache Load Miss Rate (`%`) | 10.83% | 13.69% | 10.81% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.35 | 5.12 | 5.44 |
| `epoll_wait / req` | 0.33 | 0.08 | 0.42 |
| `read / recv* / req` | 2.01 | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.00 | 2.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 47 | 2 |
| `irq:softirq_entry / req` | 1.26 | 1.61 | 1.19 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU; Pass 1 guest `%st` measured `13.05%` on Aurora (`52,773.5 RPS`), `12.82%` on APISIX (`43,226.6 RPS`), and `13.52%` on Vanilla NGINX (`52,459.4 RPS`).
- **P99.9 Tail Latency & Emulated WAN Loss**: Because `netem 20:` injects `0.02%` packet loss (`1` in `5,000` packets), TCP retransmission governs the `P99.9` quantile (`166.17 ms` Aurora, `170.15 ms` APISIX, `155.12 ms` Vanilla NGINX) across all proxies.
- **Idle Redis Overhead**: Real Redis `7.0.15` remained running on `velda-obs` during P1 (`0` `GET` calls, `30`–`40 ms` idle CPU over `24s`, RSS `8.7`–`8.8 MiB`) to hold background VM conditions constant across Phases 1–5.

---

## 4. Phase 2 — Local Mode Static Keys (`64` Rotating Keys, Warm, `hide_credentials: true` + `inject_headers`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` valid `47 B` API keys in `x-api-key`, stripping `x-api-key` upstream (`hide_credentials: true`), and injecting per-key `x-tenant-id: acme-XX` (`0` Redis hits, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`mode="local"`) | Apache APISIX `3.21.0` (`key-auth`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **50,303.5** (-4.7%) | **32,967.1** (-23.7%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 8.11 MiB/s (0.068 Gbps) | 5.34 MiB/s (0.045 Gbps) |
| Latency P50 (`ms`) | 9.87 (+5.0%) | 15.24 (+31.7%) |
| Latency P90 (`ms`) | 13.06 (+4.9%) | 18.90 (+28.3%) |
| Latency P99 (`ms`) | 17.45 (+4.1%) | 24.11 (+19.0%) |
| Latency P99.9 (`ms`) | 173.10 (+4.2%) | 152.98 (-10.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |
| Process RSS (`MiB`) | 73.6 (+9.6%) | 251.0 (+3.7%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 72,250 / 230 | 96,180 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.0% / 29.3% / 18.7% | 43.8% / 25.0% / 15.1% |
| KVM Host CPU Steal (`%st`) | 13.57% | 11.39% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 131,454.6 (+5.6%) | 343,780.2 (+44.0%) |
| `instructions / req` | 75,186.6 (+6.5%) | 168,139.1 (+33.0%) |
| `user / kernel` insns/req | 22,205 / 45,512 | 94,635 / 50,592 |
| `IPC` (`insn / cycle`) | 0.572 | 0.489 |
| Kernel Cycles Share (`cycles:k %`) | 72.65% (-1.78 pp) | 45.40% (-9.41 pp) |
| `branches / req` | 16,080.6 (+5.9%) | 34,719.7 (+31.3%) |
| Branch Miss Rate (`%`) | 1.41% (+0.05 pp) | 1.72% (+0.29 pp) |
| `cache-misses / req` (`%` of refs) | 595.8 (32.42%) | 1,384.3 (24.34%) |
| L1-dcache Load Miss Rate (`%`) | 10.56% (-0.27 pp) | 15.72% (+2.03 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.33 (-0.4%) | 5.08 (-0.7%) |
| `epoll_wait / req` | 0.30 | 0.04 |
| `read / recv* / req` | 2.01 | 2.01 |
| `write* / send* / req` | 2.01 | 2.01 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 6 | 138 |
| `irq:softirq_entry / req` | 1.31 | 2.12 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Lock-Free Inline Seqlock Cache vs Lua Consumer + `proxy-rewrite`**: On warm hits across `64` keys, Aurora executed `75,186.6 insns/req` (`+6.5%` vs P1, `+4,560 insns/req` including `x-api-key` header parse, salted SipHash-2-4-128, seqlock read of prehashed `x-tenant-id`, and physical `x-api-key` removal) with `futex = 0` and RSS `73.6 MiB`, sustaining `50,303.5 RPS` (`-4.7%` vs P1, `P99 = 17.45 ms`). APISIX executed `168,139.1 insns/req` (`+33.0%` vs P1, `+41,698 insns/req`), saturating all `4` vCPUs (`96,180 ms` frontline CPU over `24s`) at `32,967.1 RPS` (`-23.7%` vs P1, `P99 = 24.11 ms`, RSS `251.0 MiB`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.57%` (Aurora) and `11.39%` (APISIX).

---

## 5. Phase 3 — External Mode Warm Cache Hit (`64` Rotating Keys Backed by Real Redis `7.0.15`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` valid keys resolved from real Redis `7.0.15` (`velda-obs:6379`, `aurora:api_keys:<sha256_hex>`, `cache_ttl_secs: 300`, `cache_slots_per_core: 1024`, `hide_credentials: true`, injecting `x-tenant-id: acme-XX`). Apache APISIX `3.21.0` (`key-auth`) is `N/S` for native external Redis key resolution.

| Metric | Aurora Edge (`mode="external"`, Redis `7.0.15`) |
|---|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |
| Throughput (`req/s`) | **49,507.6** (-6.2%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.98 MiB/s (0.067 Gbps) |
| Latency P50 (`ms`) | 9.99 (+6.3%) |
| Latency P90 (`ms`) | 13.37 (+7.3%) |
| Latency P99 (`ms`) | 18.13 (+8.1%) |
| Latency P99.9 (`ms`) | 172.50 (+3.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 |
| Socket Errors (`3 x 8s`) | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |
| Process RSS (`MiB`) | 79.1 (+17.9%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 74,670 / 250 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.3% / 30.4% / 18.7% |
| KVM Host CPU Steal (`%st`) | 13.80% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |
| `cycles / req` | 129,828.0 (+4.3%) |
| `instructions / req` | 74,575.7 (+5.6%) |
| `user / kernel` insns/req | 22,315 / 45,321 |
| `IPC` (`insn / cycle`) | 0.574 |
| Kernel Cycles Share (`cycles:k %`) | 72.24% (-2.20 pp) |
| `branches / req` | 16,008.2 (+5.4%) |
| Branch Miss Rate (`%`) | 1.41% (+0.05 pp) |
| `cache-misses / req` (`%` of refs) | 592.5 (32.46%) |
| L1-dcache Load Miss Rate (`%`) | 10.67% (-0.16 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |
| `raw_syscalls / req` | 5.32 (-0.6%) |
| `epoll_wait / req` | 0.30 |
| `read / recv* / req` | 2.00 |
| `write* / send* / req` | 2.01 |
| `futex` syscalls (`6s`) | 0 |
| `mmap/munmap/brk` (`6s`) | 0 |
| `irq:softirq_entry / req` | 1.21 |

| Metric | Aurora Edge (`mode="external"`, Redis `7.0.15`) |
|---|---:|
| **Real Redis `7.0.15` Telemetry (`velda-obs:6379`, `INFO commandstats` & `/proc` Delta over `3 x 8s`)** |  |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,187,247 |
| Warmup Redis `GET` Calls (Excluded Warmup) | 255 |
| Steady-State Redis `GET` Calls (`3 x 8s`) | 0 |
| Redis `keyspace_hits / keyspace_misses` (`3 x 8s`) | 0 / 0 |
| Effective Backend ETP Offload (`1 - gets / total_reqs`) | 100.00% |
| Redis Mean `GET` Server Time (`us`) | 0.00 us (`0` hits) |
| Redis Server Process CPU (`ms`, `3 x 8s`) | 30 |
| Redis Server Process RSS (`MiB`) | 9.0 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Warm-Hit Parity With Local Mode & Zero Steady-State ETP Traffic**: During the excluded `4s` warmup, Aurora's `4` workers populated all `64` keys via `255` real Redis `GET` calls (`~4` workers x `64` keys). Across the entire `3 x 8s` Pass 1 window (`1,187,247` requests), Redis `7.0.15` recorded `0` `GET` calls (`100.00%` backend ETP offload, `30 ms` idle CPU), and Aurora's warm external dataplane (`49,507.6 RPS`, `74,575.7 insns/req`, `futex = 0`, `P99 = 18.13 ms`) matched its local-mode warm hot path within `1.6%` (`50,303.5 RPS` in P2).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.80%`.

---

## 6. Phase 4 — External Mode Uncached Cold Misses (`4,096` Distinct Keys Against Real Redis `7.0.15`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) cycling `4,096` distinct active keys (`1,024` disjoint keys per `wrk` thread) with `cache_slots_per_core: 256` and `cache_ttl_secs: 1` (`16x` cache oversubscription per worker) so every request misses the local cache, suspends non-blockingly via `IngressEval::Suspend` (`eventfd` + shadow worker), executes a live RESP2 `GET aurora:api_keys:<sha256_hex>` against real Redis `7.0.15` over `netem 40:` (`3 ms +/- 0.5 ms`), parses the JSON payload, strips `x-api-key`, injects `x-tenant-id: cold-XXXX`, and proxies to `:8081`. Apache APISIX `3.21.0` (`key-auth`) is `N/S`.

| Metric | Aurora Edge (`mode="external"`, Redis `7.0.15`) |
|---|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |
| Throughput (`req/s`) | **30,748.9** (-41.7%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 4.96 MiB/s (0.042 Gbps) |
| Latency P50 (`ms`) | 16.17 (+72.0%) |
| Latency P90 (`ms`) | 20.81 (+67.1%) |
| Latency P99 (`ms`) | 27.18 (+62.1%) |
| Latency P99.9 (`ms`) | 159.65 (-3.9%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 |
| Socket Errors (`3 x 8s`) | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |
| Process RSS (`MiB`) | 80.4 (+19.8%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 52,210 / 27,460 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 19.1% / 30.6% / 18.5% |
| KVM Host CPU Steal (`%st`) | 13.06% |
| VFS `/proc/io` `syscr / syscw` per req | 0.28 / 4.01 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |
| `cycles / req` | 254,615.6 (+104.6%) |
| `instructions / req` | 130,812.2 (+85.2%) |
| `user / kernel` insns/req | 40,696 / 77,883 |
| `IPC` (`insn / cycle`) | 0.514 |
| Kernel Cycles Share (`cycles:k %`) | 68.28% (-6.15 pp) |
| `branches / req` | 27,900.5 (+83.7%) |
| Branch Miss Rate (`%`) | 1.58% (+0.22 pp) |
| `cache-misses / req` (`%` of refs) | 1,326.1 (32.75%) |
| L1-dcache Load Miss Rate (`%`) | 11.78% (+0.95 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |
| `raw_syscalls / req` | 10.18 (+90.2%) |
| `epoll_wait / req` | 0.87 |
| `read / recv* / req` | 3.26 |
| `write* / send* / req` | 5.02 |
| `futex` syscalls (`6s`) | 741 |
| `mmap/munmap/brk` (`6s`) | 14 |
| `irq:softirq_entry / req` | 2.00 |

| Metric | Aurora Edge (`mode="external"`, Redis `7.0.15`) |
|---|---:|
| **Real Redis `7.0.15` Telemetry (`velda-obs:6379`, `INFO commandstats` & `/proc` Delta over `3 x 8s`)** |  |
| Primary Dataplane Requests Completed (`3 x 8s`) | 743,175 |
| Warmup Redis `GET` Calls (Excluded Warmup) | 95,001 |
| Steady-State Redis `GET` Calls (`3 x 8s`) | 744,357 |
| Redis `keyspace_hits / keyspace_misses` (`3 x 8s`) | 744,357 / 0 |
| Effective Backend ETP Offload (`1 - gets / total_reqs`) | 0.00% |
| Redis Mean `GET` Server Time (`us`) | 0.90 us |
| Redis Server Process CPU (`ms`, `3 x 8s`) | 28,340 |
| Redis Server Process RSS (`MiB`) | 12.1 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Live Cold-Miss Verification & Non-Blocking Concurrency**: Across `3 x 8s`, Aurora completed `743,175` `200 OK` responses (`30,748.9 RPS`, `P50 = 16.17 ms`, `P99 = 27.18 ms`, `0` socket errors, `0` non-2xx) while real Redis `7.0.15` executed `744,357` `GET` calls (`744,357` hits, `0` misses, mean Redis server time `0.90 us`, Redis CPU `28,340 ms`). The `1,182` excess Redis `GET` calls above `wrk` completed responses correspond to in-flight requests (`<= 3 x 512 = 1,536`) that had already queried Redis when each `8.0s` `wrk` timer ended.
- **Async Shadow-Thread Handoff & Syscall Split**: Each cold miss adds `eventfd` wakeup and RESP2 pooled socket I/O on the shadow runtime (`52,210 ms` frontline + `27,460 ms` shadow CPU over `24s`, `10.18 syscalls/req`, `futex = 741` over `6s` for Tokio task/pool coordination, VFS `/proc/io` `syscr/syscw = 0.28 / 4.01` including `eventfd` `read`/`write`). Pass 1 guest `%st` measured `13.06%`.

---

## 7. Phase 5 — Negative-Cache Flood (`64` Rotating Invalid Keys -> `401 Unauthorized`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` unseeded invalid API keys (`100%` `401 Unauthorized`, `0` socket errors, `0` upstream `:8081` requests). Aurora External uses `negative_ttl_secs: 30` backed by real Redis `7.0.15`; Aurora Local and APISIX `3.21.0` (`key-auth`) evaluate against their `64`-key static stores.

| Metric | Aurora Edge (`mode="local"`) | Aurora Edge (`mode="external"`, Redis `7.0.15`) | Apache APISIX `3.21.0` (`key-auth`) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |  |
| Throughput (`req/s`) | **76,833.2** (+45.6%) | **76,353.9** (+44.7%) | **64,806.0** (+49.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 22.13 MiB/s (0.186 Gbps) | 21.99 MiB/s (0.184 Gbps) | 17.00 MiB/s (0.143 Gbps) |
| Latency P50 (`ms`) | 6.54 (-30.4%) | 6.57 (-30.1%) | 7.75 (-33.0%) |
| Latency P90 (`ms`) | 8.75 (-29.8%) | 8.79 (-29.4%) | 10.21 (-30.7%) |
| Latency P99 (`ms`) | 11.79 (-29.7%) | 12.13 (-27.7%) | 13.15 (-35.1%) |
| Latency P99.9 (`ms`) | 184.51 (+11.0%) | 184.17 (+10.8%) | 177.77 (+4.5%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,846,120 | 1,830,958 | 1,565,751 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `/proc` Kernel Counters (`Pass 1`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 74.2 (+10.5%) | 78.0 (+16.2%) | 243.3 (+0.6%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 54,560 / 200 | 55,690 / 200 | 92,240 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 10.8% / 20.9% / 18.0% | 10.8% / 21.9% / 18.2% | 39.5% / 25.7% / 15.3% |
| KVM Host CPU Steal (`%st`) | 11.41% | 11.73% | 11.69% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.00 | 0.00 / 1.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 55,793.4 (-55.2%) | 57,838.0 (-53.5%) | 137,361.3 (-42.5%) |
| `instructions / req` | 38,161.1 (-46.0%) | 38,288.8 (-45.8%) | 88,297.7 (-30.2%) |
| `user / kernel` insns/req | 12,743 / 22,219 | 12,760 / 22,251 | 52,475 / 23,428 |
| `IPC` (`insn / cycle`) | 0.684 | 0.662 | 0.643 |
| Kernel Cycles Share (`cycles:k %`) | 71.36% (-3.08 pp) | 71.67% (-2.77 pp) | 44.52% (-10.28 pp) |
| `branches / req` | 8,023.7 (-47.2%) | 8,015.2 (-47.2%) | 18,372.3 (-30.5%) |
| Branch Miss Rate (`%`) | 1.33% (-0.03 pp) | 1.32% (-0.04 pp) | 1.27% (-0.16 pp) |
| `cache-misses / req` (`%` of refs) | 168.4 (23.19%) | 195.1 (28.08%) | 301.1 (17.15%) |
| L1-dcache Load Miss Rate (`%`) | 10.63% (-0.21 pp) | 10.47% (-0.36 pp) | 14.79% (+1.11 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 2.39 (-55.3%) | 2.37 (-55.7%) | 2.13 (-58.4%) |
| `epoll_wait / req` | 0.38 | 0.36 | 0.08 |
| `read / recv* / req` | 1.00 | 1.00 | 1.00 |
| `write* / send* / req` | 1.00 | 1.00 | 1.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 0 | 0 |
| `irq:softirq_entry / req` | 0.64 | 0.65 | 0.94 |

| Metric | Aurora Edge (`mode="local"`) | Aurora Edge (`mode="external"`, Redis `7.0.15`) | Apache APISIX `3.21.0` (`key-auth`) |
|---|---:|---:|---:|
| **Real Redis `7.0.15` Telemetry (`velda-obs:6379`, `INFO commandstats` & `/proc` Delta over `3 x 8s`)** |  |  |  |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,846,120 | 1,830,958 | 1,565,751 |
| Warmup Redis `GET` Calls (Excluded Warmup) | 0 | 260 | 0 |
| Steady-State Redis `GET` Calls (`3 x 8s`) | 0 | 276 | 0 |
| Redis `keyspace_hits / keyspace_misses` (`3 x 8s`) | 0 / 0 | 0 / 276 | 0 / 0 |
| Effective Backend ETP Offload (`1 - gets / total_reqs`) | 100.00% | 99.98% | 100.00% |
| Redis Mean `GET` Server Time (`us`) | 0.00 us (`0` hits) | 0.71 us | 0.00 us (`0` hits) |
| Redis Server Process CPU (`ms`, `3 x 8s`) | 30 | 40 | 40 |
| Redis Server Process RSS (`MiB`) | 8.7 | 10.1 | 8.8 |

**Sources of Measurement Variance / Error (Phase 5):**
- **Early Ingress Short-Circuit & Negative-Cache ETP Offload**: Because `401` rejections terminate at the gateway without traversing `:8081` (`netem 30:`), throughput exceeded P1 across all three candidates: Aurora Local reached `76,833.2 RPS` (`+45.6%` vs P1, `P99 = 11.79 ms`, `38,161.1 insns/req`, `futex = 0`), Aurora External reached `76,353.9 RPS` (`+44.7%` vs P1, `P99 = 12.13 ms`, `38,288.8 insns/req`, `futex = 0`), and APISIX reached `64,806.0 RPS` (`+49.9%` vs P1, `P99 = 13.15 ms`, `88,297.7 insns/req`, `futex = 0`).
- **TTL Boundary Refresh in Aurora External**: After populating all `64` negative entries during the `4s` warmup (`260` Redis `GET` calls across `4` workers), Aurora External served `1,830,958` `401` rejections over `3 x 8s` with `276` Redis `GET` misses (`99.98%` backend ETP offload, Redis CPU `40 ms`), corresponding to a single `30s` `negative_ttl_secs` expiry refresh wave near the end of Pass 1 (`~4` workers x `64` keys).
- **Non-2xx Counter Accounting & Guest CPU Steal**: In `wrk`, HTTP `401 Unauthorized` responses are counted under `Non-2xx / 3xx Responses`; all three runs returned `100.00%` `401` (`1,846,120` Aurora Local, `1,830,958` Aurora External, `1,565,751` APISIX) with `0` socket errors. Pass 1 guest `%st` measured `11.41%` (Aurora Local), `11.73%` (Aurora External), and `11.69%` (APISIX).
