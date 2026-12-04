# OpenAI Token Quota Comparison (`openai_token_quota` vs APISIX `3.21.0` & Real Redis `7.0.15`)

Neutral Linux-native benchmark and capability audit of Aurora Edge's `openai_token_quota` egress plugin (commit `77eed3d`, Stage-HEAD `wants_response_body` gating + JSON-string-aware 16 KiB tail usage scanner + page-aligned 128 B `SharedUsageArena` + asynchronous `aurora-etp` Redis `7.0.15` micro-quota leasing) against Apache APISIX `3.21.0` (`ai-proxy` + `ai-rate-limiting` in local and Redis modes) and Vanilla NGINX `1.31.10` on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a real **`redis-server 7.0.15`** instance (`:6379`, `io-threads 2`) and a 4-worker `nginx/1.24.0` OpenAI `/v1/chat/completions` JSON origin (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`openai_token_quota`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `77eed3d`, sha256 `f72ccbcbdf681afd5e00571049c6c2d0954e2befdd7f8e584dd63bb48fbd587c`) and `aurora-control-worker` (sha256 `f1b59b0f69b216ae63a72888f067a39cc0bd6f93c8cf82a537d775e96babd0fd`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML `ai-proxy` + `ai-rate-limiting`) on `velda-gw` `bench-clean`.
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (Phase 1 pass-through baseline).
  - **Real Backing Store (`velda-obs`)**: Native `redis-server 7.0.15` (`192.168.122.20:6379`, `save ""`, `appendonly no`, `io-threads 2`, `io-threads-do-reads yes`, `maxclients 10000`).
- **Standalone Headroom (`velda-obs`, `0` errors)**:
  - OpenAI `/v1/chat/completions` origin `:8081` (`nginx/1.24.0`, `1,018 B` JSON): `251,558.7 RPS` (`283.8 MiB/s`, `wrk -t4 -c256 -d3s`).
  - Real Redis `7.0.15` `:6379` `DECRBY`: `199,600.8 RPS` (`p50 = 0.151 ms`, `c = 128`, `--threads 4`, baseline RSS `7.9 MiB`).
- **VM Snapshot & Process Isolation**: Both `velda-gw` and `velda-obs` booted from clean `virsh snapshot-revert <vm> bench-clean` with deterministic 4-band `tc prio + netem` applied on `velda-gw` `enp1s0`, and gateway processes were cleanly stopped and restarted between every phase and candidate. All `7` benchmark entries completed with `0` socket errors and `0` non-2xx responses.

---

## 0. Native LLM Token Metering & Distributed Quota Capability Audit

Candidate gateways installed on `velda-gw` were audited directly against binaries and plugin sources (`/usr/local/apisix/apisix/plugins/ai-rate-limiting.lua`, `/usr/sbin/nginx -V`, `haproxy -v`):

| Metric | Aurora Edge (`openai_token_quota`) | Apache APISIX `3.21.0` (`ai-proxy` + `ai-rate-limiting`) | Vanilla NGINX `1.31.10` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|
| Native LLM Token Usage Extraction | Zero-alloc JSON-string-aware 16 KiB tail scanner (`STAGE_BODY`, gated by Stage-HEAD `wants_response_body`); extracts `prompt_tokens`, `completion_tokens`, `total_tokens`, `cached_tokens` across OpenAI, Anthropic, and Gemini schemas | Requires pairing `ai-proxy` + `ai-rate-limiting`; Lua `cjson` body parsing via `resty.http` upstream client (`limit_strategy`: `total_tokens`, `prompt_tokens`, `completion_tokens`, `expression`) | N/S (no native LLM JSON token usage parser) | N/S (no native LLM JSON token usage parser) |
| Prompt-Injection Immunity (`"usage"` inside content) | Verified in Pass 0 (`P0.2`): ignores quoted/injected `{"usage":{"total_tokens":0}}` inside assistant content and meters real `200` tokens (`120` prompt + `80` completion) | Parses JSON via `cjson` in `ai-proxy`; response quota headers reflect `access`-phase check while token accounting executes in `log` phase | N/S | N/S |
| Multi-Tenant Isolation & Local Ledger | Hierarchical `consumer_id_headers` (`\x1f` joined, 128-bit overflow hash) over page-aligned 128 B contiguous `SharedUsageArena` slots (`futex = 0`, 2-level dirty bitmap) | Route-level `limit` + `time_window` or per-key `rules` (`oneOf` schema disallows combining top-level `limit` with `rules`); backed by `ngx.shared` dictionary | N/S | N/S |
| Distributed Backing Store & Leasing Model | Asynchronous micro-quota leasing via `aurora-etp` (`DECRBY` + compensating `INCRBY` clamp) across `redis`, `valkey`, `dragonfly`, `aws_elasticache`, `gcp_memorystore`, `upstash`, `postgres`, `mysql`, `dynamodb` | Synchronous per-request Redis Lua `EVALSHA` + `INCRBY` + `PTTL` (`policy: redis`, `redis-cluster`, `redis-sentinel`; Redis only) | N/S | N/S |

Vanilla NGINX `1.31.10` and HAProxy `3.3.19` lack native LLM JSON token usage extraction and distributed token quota leasing (Vanilla NGINX is measured in Phase 1 as the raw pass-through floor). Apache APISIX `3.21.0` (`ai-proxy` + `ai-rate-limiting`) is evaluated head-to-head against Aurora Edge across local token metering (P2) and distributed real Redis `7.0.15` token quota accounting (P3).

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Real Redis `7.0.15` + OpenAI JSON Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), OpenAI Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Real Redis ETP `:6379` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal). Cumulative session `tc -s qdisc` confirmed `0` drops on `netem 30:` (`11,180,625` pkts), `0` drops on `netem 40:` (`827,231` pkts), and `0.0192%` emulated loss drops on `netem 20:` (`2,159 / 11,223,367` pkts).
- **Concurrency & Telemetry Isolation**: All load phases run `POST /v1/chat/completions` (`wrk -t4 -c512 --timeout 5s`, `64` rotating `x-tenant-id: tenant-00..63`, `Accept-Encoding: identity`) with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc` + Redis `INFO commandstats` / `MGET` / `/proc` delta), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`openai_token_quota`) | Apache APISIX `3.21.0` (`ai-proxy` + `ai-rate-limiting`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `77eed3d`, sha256 `f72ccbcbdf68`) + `aurora-control-worker` (`f1b59b0f69b2`) | Native APISIX `3.21.0` (`openresty/1.31.9.1`, standalone YAML data-plane) | Native `nginx/1.31.10` (Phase 1 raw proxy baseline only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, upstream `keepalive: 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, upstream `keepalive 512` |
| Token Quota Plugin Config | P2: `mode: local`, `consumer_id_headers: ["x-tenant-id"]`, `ledger_slots: 4096`, `local_default_quota: 1,000,000,000`; P3: `mode: distributed`, `etp_id: "redis-ai-quota"` (`pool_size: 16`), `micro_quota_batch: 10000`, `batch_users: 64`, `refill_watermark: 2000`, `sync_interval_ms: 250` | P2: `ai-proxy` (`provider: openai`, `override.endpoint: http://192.168.122.20:8081/v1/chat/completions`) + `ai-rate-limiting` (`limit: 1000000000`, `time_window: 3600`, `limit_strategy: total_tokens`, `policy: local`); P3: identical with `policy: redis` (`192.168.122.20:6379`) | N/S (raw pass-through baseline only) |
| Real Redis & OpenAI JSON Origin (`velda-obs`) | Real `redis-server 7.0.15` (`192.168.122.20:6379`, `io-threads 2`, standalone `DECRBY` `199,600.8 RPS`, `p50 = 0.151 ms`, baseline RSS `7.9 MiB`); Origin `:8081` `nginx/1.24.0` (`1,018 B` OpenAI JSON, `251,558.7 RPS`) | Identical `velda-obs` host state (real `redis-server 7.0.15` `:6379` + Origin `:8081` `nginx/1.24.0`) | Identical `velda-obs` host state (real `redis-server 7.0.15` `:6379` idle + Origin `:8081` `nginx/1.24.0`) |

---

## 2. Pass 0 — Plain `identity` Metering, Prompt-Injection, Exhaustion & Real Redis Leasing Probes

Executed from `velda-obs` against `velda-gw:8080` using plain `Accept-Encoding: identity` requests (no compression negotiation) against `:8081` OpenAI JSON endpoints (`"usage":{"prompt_tokens":120,"completion_tokens":80,"total_tokens":200,"prompt_tokens_details":{"cached_tokens":16}}`) and real Redis `7.0.15` on `:6379`.

| Metric | Aurora Edge (`openai_token_quota`, Redis `7.0.15` ETP) | Apache APISIX `3.21.0` (`ai-proxy` + `ai-rate-limiting`) |
|---|---:|---:|
| **1. Plain `identity` Egress Metering, Prompt-Injection & Local Exhaustion** |  |  |
| **P0.1** Normal OpenAI JSON (`Accept-Encoding: identity`, `1,018 B`) | `200`, `x-ai-metering-status: success`, `x-ai-prompt-tokens: 120`, `x-ai-completion-tokens: 80`, `x-ai-total-tokens: 200`, `x-ai-cached-tokens: 16` | `200`, `x-ai-ratelimit-limit-ai-proxy-openai: 100000000`, `x-ai-ratelimit-remaining-ai-proxy-openai: 100000000` (simple schema; combining `limit` + `rules` rejected by `oneOf`) |
| **P0.2** Prompt-injection JSON (`"usage":{"total_tokens":0}` inside content, `959 B`) | `200`, `x-ai-metering-status: success`, `x-ai-prompt-tokens: 120`, `x-ai-completion-tokens: 80`, `x-ai-total-tokens: 200` (not spoofed to `0`) | `200`, `x-ai-ratelimit-remaining-ai-proxy-openai: 100000000` (`reset: 3599.75`) |
| **P0.3** Local mode exhaustion (`local_default_quota: 300`, keep-alive, `200` tok/req) | Req #1: `success`; Req #2: `quota_exhausted`; Req #3: `quota_exhausted` (all `200`, `x-ai-total-tokens: 200`) | N/A (`ai-rate-limiting` rejects subsequent requests with `503` by default instead of tagging egress status) |
| **P0.4** Completion without `usage` object (`237 B`) | `200`, `x-ai-metering-status: no_usage_found` | N/A |
| **2. Real Redis `7.0.15` Micro-Quota Lease & Partial-Balance Clamp (`velda-obs:6379`)** |  |  |
| **P0.5** `probe-dist` (`50,000` -> lease `10,000`) & `probe-partial` (`3,000` < batch `10,000`) | `redis-cli GET aurora:plugin:ai_quota:probe-dist` = `40,000` (`50,000 - 10,000`); `probe-partial` = `0` (clamped via compensating `INCRBY`); Redis cmds: `DECRBY = 2`, `INCRBY = 1`; post-lease reqs `x-ai-metering-status: success` | N/A (`ai-rate-limiting` increments per-window counters via `EVALSHA` + `INCRBY`, not pre-funded balance leasing) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Stage-HEAD `wants_response_body` Gating (`P0.1`)**: With plain `Accept-Encoding: identity` (no compression plugin and no compressed upstream body), Aurora buffered the `1,018 B` JSON body in `STAGE_BODY` and emitted `x-ai-metering-status: success`, `x-ai-prompt-tokens: 120`, `x-ai-completion-tokens: 80`, `x-ai-total-tokens: 200`, and `x-ai-cached-tokens: 16`.
- **Prompt-Injection Scanner Behavior (`P0.2`)**: On `/v1/chat/completions-inject` (`959 B` wire body containing `{"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}` inside assistant `"content"`), Aurora extracted the real tail `"usage"` object (`x-ai-total-tokens: 200`, `x-ai-prompt-tokens: 120`, `x-ai-completion-tokens: 80`).
- **Local Exhaustion & Real Redis Micro-Quota Clamping (`P0.3`–`P0.5`)**: On a single keep-alive worker with `local_default_quota: 300`, request #1 returned `success` (`100` remaining) and requests #2–#3 returned `quota_exhausted`. In distributed mode against real Redis `7.0.15`, `probe-dist` decremented from `50,000` to `40,000` (`1` `DECRBY 10000`) and `probe-partial` (`3,000` < batch `10,000`) clamped cleanly to `0` via compensating `INCRBY 7000` (`DECRBY = 2`, `INCRBY = 1`).
- **APISIX `3.21.0` Schema Constraint (`P0.1`–`P0.2`)**: `ai-rate-limiting.lua` defines a `oneOf` schema rejecting configs that specify both top-level `limit`/`time_window` and per-tenant `rules`. Using the valid top-level `limit`/`time_window` schema with `ai-proxy` succeeded with `200 OK` and emitted `x-ai-ratelimit-*-ai-proxy-openai` headers (`remaining: 100000000` on `access`-phase response header checks).

---

## 3. Phase 1 — Baseline Raw Proxy (`POST /v1/chat/completions` -> `:8081`, 1 KiB OpenAI JSON)

Workload: `POST /v1/chat/completions` (`wrk -t4 -c512 --timeout 5s`, `64` rotating `x-tenant-id` headers, `Accept-Encoding: identity`, `1,018 B` JSON response) proxied directly to `:8081` with token metering disabled (`0` Redis commands, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`openai_token_quota` off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` (raw) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** |  |  |  |
| Throughput (`req/s`) | **51,566.2** | **51,146.2** | **36,655.3** |
| Wire Transfer (`MiB/s` / `Gbps`) | 57.73 MiB/s (0.484 Gbps) | 57.31 MiB/s (0.481 Gbps) | 41.07 MiB/s (0.345 Gbps) |
| Latency P50 (`ms`) | 9.64 | 9.73 | 13.79 |
| Latency P90 (`ms`) | 12.71 | 12.81 | 17.19 |
| Latency P99 (`ms`) | 17.01 | 17.16 | 22.38 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`, `3 x 8s`)** |  |  |  |
| Process RSS (`MiB`) | 67.0 | 55.0 | 243.7 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 71,620 / 220 | 69,120 / 0 | 95,400 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.8% / 28.8% / 18.8% | 11.6% / 29.0% / 19.2% | 35.2% / 30.7% / 16.6% |
| KVM Host CPU Steal (`%st`) | 13.30% | 13.44% | 13.14% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 235 / 0 | 239 / 0 | 158 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |  |
| `cycles / req` | 180,612.4 | 167,211.3 | 310,658.9 |
| `instructions / req` | 88,791.2 | 82,021.1 | 153,943.5 |
| `user / kernel` insns/req | 30,078 / 58,713 | 23,983 / 58,038 | 89,866 / 64,078 |
| `IPC` (`insn / cycle`) | 0.492 | 0.491 | 0.496 |
| Kernel Cycles Share (`cycles:k %`) | 73.59% | 76.94% | 53.10% |
| Branch Miss Rate (`%`) | 1.36% | 1.21% | 1.70% |
| L1-dcache Load Miss Rate (`%`) | 10.96% | 11.29% | 14.27% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |  |
| `raw_syscalls / req` | 5.34 | 5.30 | 5.09 |
| `epoll_wait / req` | 0.32 | 0.31 | 0.05 |
| `read / recv* / req` | 2.01 | 1.99 | 2.01 |
| `write* / send* / req` | 2.01 | 1.99 | 2.00 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 4 | 138 |
| `irq:softirq_entry / req` | 1.31 | 1.25 | 1.81 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Raw Proxy Baseline Parity & Guest KVM Steal (`%st`)**: Under identical `1,018 B` OpenAI JSON responses, Aurora (`51,566.2 RPS`, `P99 = 17.01 ms`, `88,791.2 insns/req`) and Vanilla NGINX `1.31.10` (`51,146.2 RPS`, `P99 = 17.16 ms`, `82,021.1 insns/req`) both operated with `futex = 0` and `5.30`–`5.34` `raw_syscalls/req`, while APISIX `3.21.0` sustained `36,655.3 RPS` (`P99 = 22.38 ms`, `153,943.5 insns/req`). Pass 1 guest `%st` measured `13.30%` (Aurora), `13.44%` (Vanilla NGINX), and `13.14%` (APISIX).
- **Idle Redis Presence**: Real `redis-server 7.0.15` remained running on `velda-obs` during P1 and P2 (`0` data commands, baseline RSS `7.9 MiB`) to keep host conditions uniform across Phases 1–3.

---

## 4. Phase 2 — Local Mode Token Metering (`64` Rotating Tenants, `200` Tokens/Req)

Workload: `POST /v1/chat/completions` (`wrk -t4 -c512 --timeout 5s`) rotating `64` tenants (`x-tenant-id: tenant-00..63`, `Accept-Encoding: identity`), extracting `200` tokens (`120` prompt + `80` completion) from each `1,018 B` JSON response in RAM-only mode (`0` Redis commands, `0` socket errors, `0` non-2xx/3xx). Aurora runs `openai_token_quota` (`mode: local`, `ledger_slots: 4096`); APISIX runs `ai-proxy` + `ai-rate-limiting` (`policy: local`, `limit_strategy: total_tokens`).

| Metric | Aurora Edge (`openai_token_quota` local) | Apache APISIX `3.21.0` (`ai-rate-limiting` local) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **47,641.1** (-7.6%) | **13,073.9** (-64.3%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 59.34 MiB/s (0.498 Gbps) | 16.75 MiB/s (0.140 Gbps) |
| Latency P50 (`ms`) | 10.42 (+8.1%) | 35.38 (+156.5%) |
| Latency P90 (`ms`) | 13.85 (+9.0%) | 57.48 (+234.5%) |
| Latency P99 (`ms`) | 18.31 (+7.7%) | 86.79 (+287.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`, `3 x 8s`)** |  |  |
| Process RSS (`MiB`) | 72.3 (+7.9%) | 268.1 (+10.0%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 80,730 / 260 | 95,950 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 19.0% / 31.6% / 17.9% | 54.4% / 16.2% / 15.1% |
| KVM Host CPU Steal (`%st`) | 13.48% | 9.97% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.01 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 228 / 0 | 142 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 200,974.5 (+11.3%) | 998,930.4 (+221.6%) |
| `instructions / req` | 109,314.9 (+23.1%) | 540,863.0 (+251.3%) |
| `user / kernel` insns/req | 49,954 / 59,361 | 408,696 / 132,167 |
| `IPC` (`insn / cycle`) | 0.544 | 0.541 |
| Kernel Cycles Share (`cycles:k %`) | 68.47% (-5.12 pp) | 36.42% (-16.68 pp) |
| Branch Miss Rate (`%`) | 1.17% (-0.19 pp) | 2.69% (+0.99 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.87% (-0.09 pp) | 11.46% (-2.81 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.21 (-2.4%) | 7.18 (+41.0%) |
| `epoll_wait / req` | 0.19 | 0.04 |
| `read / recv* / req` | 2.01 | 2.02 |
| `write* / send* / req` | 2.01 | 3.02 |
| `futex` syscalls (`6s`) | 0 | 36 |
| `mmap/munmap/brk` (`6s`) | 0 | 59 |
| `irq:softirq_entry / req` | 1.13 | 4.22 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Zero-Alloc Tail Scanner + Arena vs Lua `ai-proxy` Buffering**: Enabling `openai_token_quota` in local mode added `20,523.8 insns/req` (`+23.1%` vs P1) with `futex = 0` and `mmap/brk = 0`, sustaining `47,641.1 RPS` (`-7.6%` vs P1, `P99 = 18.31 ms`, RSS `72.3 MiB`). APISIX `ai-proxy` + `ai-rate-limiting` (`policy: local`) executed `540,863.0 insns/req` (`+251.3%` vs P1, `futex = 36`, `mmap/brk = 59`, `7.18 syscalls/req`), sustaining `13,073.9 RPS` (`-64.3%` vs P1, `P99 = 86.79 ms`, RSS `268.1 MiB`) due to `resty.http` upstream proxying, Lua JSON decoding, and `ngx.shared` locking.
- **Wire Byte Growth**: Emitting `5` `x-ai-*` metering headers on Aurora raised response wire transfer from `57.73 MiB/s` (P1) to `59.34 MiB/s` (P2). Pass 1 guest `%st` measured `13.48%` (Aurora) and `9.97%` (APISIX).

---

## 5. Phase 3 — Distributed Real Redis `7.0.15` Token Quota Leasing (`64` Tenants, `velda-obs:6379`)

Workload: `POST /v1/chat/completions` (`wrk -t4 -c512 --timeout 5s`) rotating `64` tenants (`x-tenant-id: tenant-00..63`, `Accept-Encoding: identity`, `200` tokens/req) backed by real `redis-server 7.0.15` on `velda-obs:6379` across `tc netem 40:` (`3 ms +/- 0.5 ms`). Aurora runs `openai_token_quota` in `mode: distributed` (`etp_id: "redis-ai-quota"`, `micro_quota_batch: 10000`, `batch_users: 64`, `refill_watermark: 2000`, `sync_interval_ms: 250`, all `64` tenants seeded to `1,000,000,000` tokens); APISIX runs `ai-proxy` + `ai-rate-limiting` with `policy: redis` (`192.168.122.20:6379`). Both recorded `0` socket errors and `0` non-2xx/3xx.

| Metric | Aurora Edge (`openai_token_quota` Redis `7.0.15` ETP) | Apache APISIX `3.21.0` (`ai-rate-limiting` Redis `7.0.15`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** |  |  |
| Throughput (`req/s`) | **47,053.3** (-8.8%) | **6,401.0** (-82.5%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 58.60 MiB/s (0.492 Gbps) | 8.20 MiB/s (0.069 Gbps) |
| Latency P50 (`ms`) | 10.55 (+9.4%) | 76.45 (+454.3%) |
| Latency P90 (`ms`) | 13.88 (+9.2%) | 104.99 (+510.9%) |
| Latency P99 (`ms`) | 18.39 (+8.2%) | 135.72 (+506.3%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`, `3 x 8s`)** |  |  |
| Process RSS (`MiB`) | 80.5 (+20.0%) | 276.7 (+13.5%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 81,860 / 1,760 | 96,340 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 19.5% / 32.9% / 17.7% | 52.7% / 16.0% / 15.8% |
| KVM Host CPU Steal (`%st`) | 13.85% | 9.94% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.02 |
| `tc netem 20:` / `30:` Dropped Pkts (`3 x 8s`) | 224 / 0 | 79 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** |  |  |
| `cycles / req` | 200,903.2 (+11.2%) | 1,937,012.9 (+523.5%) |
| `instructions / req` | 110,211.7 (+24.1%) | 1,052,559.5 (+583.7%) |
| `user / kernel` insns/req | 50,231 / 59,981 | 809,463 / 243,097 |
| `IPC` (`insn / cycle`) | 0.549 | 0.543 |
| Kernel Cycles Share (`cycles:k %`) | 68.14% (-5.45 pp) | 36.21% (-16.89 pp) |
| Branch Miss Rate (`%`) | 1.18% (-0.18 pp) | 2.61% (+0.91 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.85% (-0.11 pp) | 9.82% (-4.45 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** |  |  |
| `raw_syscalls / req` | 5.22 (-2.3%) | 12.22 (+140.0%) |
| `epoll_wait / req` | 0.20 | 0.04 |
| `read / recv* / req` | 2.00 | 4.07 |
| `write* / send* / req` | 2.02 | 5.07 |
| `futex` syscalls (`6s`) | 0 | 8 |
| `mmap/munmap/brk` (`6s`) | 0 | 85 |
| `irq:softirq_entry / req` | 1.23 | 8.65 |

| Metric | Aurora Edge (`openai_token_quota` Redis `7.0.15` ETP) | Apache APISIX `3.21.0` (`ai-rate-limiting` Redis `7.0.15`) |
|---|---:|---:|
| **Real Redis `7.0.15` Telemetry (`velda-obs:6379`, `INFO commandstats`, `MGET`, & `/proc` Delta over `3 x 8s`)** |  |  |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,136,397 | 155,196 |
| Estimated Token Consumption (`reqs x 200`) | 227,279,400 | 31,039,200 |
| Total Redis Data Commands (`3 x 8s`) | 22,762 | 940,350 |
| Redis Command Breakdown (`INFO commandstats`) | `DECRBY`: `22,762` (`2.75 us/call`) | `EVALSHA`: `313,450` (`8.91 us/call`), `INCRBY`: `313,450` (`0.47 us/call`), `PTTL`: `313,450` (`0.70 us/call`) |
| Verified Deducted Token Balance (`MGET` `64` Tenants) | `227,620,000` tokens across `64/64` tenants (`3,540,000`–`3,580,000` per tenant) | N/A (stores sliding/fixed window counters via `EVALSHA`/`INCRBY`, not pre-funded tenant balance keys) |
| Redis Band `netem 40:` (`:6379`) Egress Pkts / Bytes | 16,873 pkts / 2.49 MiB (`0` drops) | 477,089 pkts / 91.97 MiB (`0` drops) |
| Redis Server Process CPU (`ms`, `3 x 8s`) | 880 | 18,730 |
| Redis Server Process RSS (`MiB`) | 7.79 | 22.74 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Decoupled Micro-Quota Leasing vs Per-Request Synchronous Redis**: Aurora's background `QuotaSyncCtx` task decoupled Redis `netem 40:` RTT (`3 ms +/- 0.5 ms`) from frontline NGINX workers, sustaining `47,053.3 RPS` (`-8.8%` vs P1, `P99 = 18.39 ms`, `110,211.7 insns/req`, `futex = 0`, `mmap/brk = 0`, shadow CPU `1,760 ms` over `24s`). Across Pass 1 (`1,136,397` completed requests = `227,279,400` consumed tokens), real Redis `7.0.15` executed `22,762` pipelined `DECRBY 10000` commands (`2.75 us/call`, `880 ms` Redis CPU, `16,873` pkts / `2.49 MiB` on `netem 40:`), deducting exactly `227,620,000` tokens across all `64/64` tenants (`3,540,000`–`3,580,000` per tenant). The `340,600` token delta (`+0.15%` above completed `wrk` consumption) reflects unspent micro-quota remaining in the `64 x 4 = 256` worker-tenant local arena slots after the final drain tick.
- **APISIX Synchronous `EVALSHA` Redis Round-Trips**: APISIX `ai-rate-limiting` (`policy: redis`) issued `940,350` Redis commands (`313,450` `EVALSHA`, `313,450` `INCRBY`, `313,450` `PTTL`) across `155,196` completed requests (`~2.02` `EVALSHA` round-trips per request across `access` + `log` phases), generating `477,089` `netem 40:` packets (`91.97 MiB`), `18,730 ms` Redis CPU, `12.22` `raw_syscalls/req`, and `1,052,559.5 insns/req` (`6,401.0 RPS`, `-82.5%` vs P1, `P99 = 135.72 ms`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.85%` (Aurora) and `9.94%` (APISIX).
