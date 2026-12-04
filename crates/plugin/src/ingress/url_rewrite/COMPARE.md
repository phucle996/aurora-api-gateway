# Ingress URL Rewrite Comparison (`url_rewrite`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's zero-regex $O(N)$ `url_rewrite` plugin (ABI v10) against Apache APISIX `3.21.0` (`proxy-rewrite`), Kong `3.16.0.4` Free Mode (`request-transformer` + route `strip_path`), and HAProxy `3.4.9` (native `http-request` URI/query actions) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a 4-worker in-memory `nginx/1.24.0` origin (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`url_rewrite`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `23fd35e`, ABI v10, sha256 `2c0130f55109`) and `aurora-control-worker` (sha256 `5d068b53322f`).
  - **Peers**: Apache APISIX `3.21.0` (pre-installed on `bench-clean`), Kong Enterprise `3.16.0.4` Free Mode (`sha256 8d4ffa47d285`), and static HAProxy `3.4.9` (`USE_PCRE2_JIT=1`, `sha256 1686fd87858c`).
- **Origin Headroom (`127.0.0.1:8081`)**: Standalone `wrk -t4 -c256` against the fast-load `:8081` origin returned `250,064.7 RPS` (`GET /api/v1/items?page=1`) and `231,676.3 RPS` (32-route Phase 3 ring) with `0` socket errors and `0` non-2xx responses. Origin `X-Origin-Uri` echo headers were enabled strictly during Pass 0 probes and disabled for all load passes.
- **VM Snapshot Isolation**: Every gateway suite started from a fresh `virsh snapshot-revert velda-gw bench-clean` with deterministic `tc prio + netem` re-applied on `enp1s0`; all `16` benchmark entries recorded `0` socket errors and `0` non-2xx/3xx responses.

---

## 0. Native URL Rewrite Capability Audit

Each candidate's native URL rewrite primitives were audited directly on `velda-gw` (inspecting `/usr/local/apisix/apisix/plugins/proxy-rewrite.lua`, testing Kong `request-transformer` live in Free Mode, and validating HAProxy `3.4.9` directives via `haproxy -c`):

| Candidate Gateway | Native Path Rewrite Engine | Native Query Rewrite & Security Guards |
|---|---|---|
| Aurora Edge (`url_rewrite`) | **4-tier zero-regex $O(N)$**: `path_exact` (`FxHashMap` $O(1)$), `path_prefix` (longest-first segment-safe strip/replace), `path_template` ($O(N)$ `:param` / trailing `*rest`, max `16` stack captures), `path_rules` (`AhoCorasickKind::DFA` `LeftmostLongest` literal replace). | `query_mode` (`keep`/`drop`/`replace`), `remove_params` + `set_params` (anchored DFA + `memchr` deduplicating upsert). ABI v10 passes separated `[path][query]` + `rewrite_path_len`; post-rewrite `is_safe_path` blocks synthesized `..`, `//`, control bytes, `\`, and `#` with `400`. |
| Apache APISIX `3.21.0` (`proxy-rewrite`) | `uri` (exact/variable substitution) and `regex_uri` (linear PCRE array via `ngx.re.match` + `ngx.re.sub` with `"jo"`). Multi-route dispatch via `radixtree_uri` (`O(k)` prefix/exact tree). | **Query param remove/upsert: `N/S` natively** (verified in `/usr/local/apisix/apisix/plugins/proxy-rewrite.lua`: schema contains only `uri`, `regex_uri`, `host`, `method`, `headers`, `use_real_request_uri_unsafe`). Encodes `%3F` in path via `uri_safe_encode`; no post-rewrite `..` traversal block. |
| Kong `3.16.0.4` Free Mode (`request-transformer` + route `strip_path`) | Route-level `strip_path: true` (character-prefix strip under `traditional_compatible` router) and `request-transformer` `replace.uri` supporting `$(uri_captures['name'])` regex captures natively in Free Mode (verified live on `velda-gw`). | `request-transformer` natively supports `remove.querystring`, `replace.querystring`, `add.querystring`, `append.querystring`, and `rename.querystring` (Lua table manipulation). Preserves `%3F` path encoding; no post-rewrite `..` traversal block. |
| HAProxy `3.4.9` (Native `http-request`) | `http-request set-path`, `replace-path`, `replace-pathq`, `replace-uri`, `set-uri` backed by PCRE2 `10.42` with `USE_PCRE2_JIT=1`, plus `O(1)` `map` / `O(k)` `map_beg` table lookups. | **`del-query`: `N/S`** (verified via `haproxy -c`). Native query mutation uses `http-request set-query` with PCRE2-JIT `regsub` converters (`regsub(..., '', g)`) and conditional append. Preserves `%3F` path encoding; no automatic post-rewrite `..` traversal block unless `normalize-uri` / custom ACL is added. |

All four candidates perform native path rewriting and are evaluated across Pass 0 and Phases 1–3. Because Apache APISIX `3.21.0` `proxy-rewrite` has no native query parameter removal/upsert fields (without attaching a custom `serverless-pre-function` Lua script), its Phase 2A and Phase 3 configurations perform path rewriting only; this scope difference is noted in each table's variance section.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`), WAN Client `:8080` (`1:2`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Origin `:8081` (`1:3`, `1.5 ms +/- 0.3 ms` normal).
- **Concurrency & Telemetry Isolation**: All four load phases run `wrk -t4 -c512` with isolated `Pass 1` (`3 x 8s` median + `/proc`), `Pass 2` (`8s` hardware PMU `:u/:k`), and `Pass 3` (`6s` syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`url_rewrite`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `23fd35e`, ABI v10, sha256 `2c0130f55109`) + `aurora-control-worker` (`5d068b53322f`) | `openresty` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`) | `kong-enterprise-edition` `3.16.0.4` (Free Mode, `KONG_DATABASE=off`, sha256 `8d4ffa47d285`) | Static `HAProxy 3.4.9` (`USE_PCRE2_JIT=1`, sha256 `1686fd87858c`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `multi_accept on`, `access_log off`, `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, `keepalive: 512` | `KONG_NGINX_WORKER_PROCESSES=4`, `WORKER_CPU_AFFINITY=auto`, `reuseport`, `WORKER_CONNECTIONS=16384`, `PROXY_ACCESS_LOG=off`, `LOG_LEVEL=error`, `KEEPALIVE_POOL_SIZE=512` | `nbthread 4`, `cpu-map auto:1/1-4 0-3`, `bind :8080 shards by-thread`, `maxconn 65536`, `no log`, `http-reuse always`, `server maxconn 512 pool-max-conn 512` |
| Phase 2A Config (Prefix + Query) | `url_rewrite`: `path_prefix: [{"/api/v1": ""}]`, `remove_params: ["token", "utm_source"]`, `set_params: [{"edge": "1"}]` | `proxy-rewrite`: `regex_uri: ["^/api/v1/(.*)$", "/$1", "^/api/v1$", "/"]` (path-only; query unchanged) | Route `paths: ["/api/v1"]`, `strip_path: true` + `request-transformer` (`remove.querystring: [token, utm_source, edge]`, `add.querystring: [edge:1]`) | `set-path /` / `replace-path ^/api/v1(/.*)$ \1` + single PCRE2-JIT `set-query` `regsub` removing `token`, `utm_source`, `edge` + append `edge=1` |
| Phase 2B Config (Template) | `path_template`: `/users/:id/orders/:oid` -> `/v2/orders/:oid/user/:id` | `proxy-rewrite`: `regex_uri: ["^/users/([^/]+)/orders/([^/]+)$", "/v2/orders/$2/user/$1"]` | Regex route `~/users/(?<id>[^/]+)/orders/(?<oid>[^/]+)$` + `request-transformer` `replace.uri: /v2/orders/$(uri_captures['oid'])/user/$(uri_captures['id'])` | `http-request replace-path ^/users/([^/]+)/orders/([^/]+)$ /v2/orders/\2/user/\1 if { path_beg /users/ }` |
| Phase 3 Config (32 Path + 20 Query) | Single `url_rewrite` instance: `16` `path_prefix`, `8` `path_exact`, `8` `path_template`, `16` `remove_params`, `4` `set_params` | `32` distinct `radixtree_uri` routes (`16` prefix `regex_uri`, `8` exact `uri`, `8` template `regex_uri`); path-only (no native query filtering) | `32` routes (`16` `strip_path: true`, `8` exact `replace.uri`, `8` regex `replace.uri` with `uri_captures`), each with `request-transformer` removing `20` keys and adding `4` keys | `O(1)` `map` (`8` exacts) + `O(k)` `map_beg` (`16` prefixes -> `replace-path`) + `8` `path_beg`-guarded `replace-path` templates + single `20`-key PCRE2-JIT `set-query` `regsub` + `4`-key append |
| Origin (`velda-obs:8081`) | `nginx/1.24.0 (Ubuntu)` (4 workers, `reuseport`, `return 200 "ok"`): `250,064.7 RPS` P1 GET, `231,676.3 RPS` P3 32-route ring (`0` errs); echo headers enabled strictly during Pass 0 only | Identical `:8081` origin on `192.168.122.20` | Identical `:8081` origin on `192.168.122.20` | Identical `:8081` origin on `192.168.122.20` |

---

## 2. Pass 0 — Functional & Security Correctness Probes (Origin `$request_uri` Echo)

Executed from `velda-obs` against `velda-gw:8080` using a raw TCP HTTP/1.1 client (`/tmp/ur_probe.py`) so client libraries never pre-normalize `%20`, `%C3%A9`, `%3F`, or `.X.` segments. During Pass 0 only, the `:8081` origin emitted `X-Origin-Uri: $request_uri` and `X-Origin-Norm-Uri: $uri` to verify the exact wire target received upstream.

| Metric | Aurora Edge (`url_rewrite`) | Apache APISIX `3.21.0` (`proxy-rewrite`) | Kong `3.16.0.4` (`request-transformer`) | HAProxy `3.4.9` (Native) |
|---|---:|---:|---:|---:|
| **1. Prefix Stripping & Segment Boundary Safety (`/api/v1` -> `""`)** | | | | |
| **P0.1a** Prefix strip: `GET /api/v1/orders?a=1` | `200` -> `/orders?a=1` | `200` -> `/orders?a=1` | `200` -> `/orders?a=1` | `200` -> `/orders?a=1` |
| **P0.1b** Exact prefix root: `GET /api/v1` | `200` -> `/` | `200` -> `/` | `200` -> `/` | `200` -> `/` |
| **P0.1c** Segment boundary: `GET /api/v10/orders` | `200` -> `/api/v10/orders` | `200` -> `/api/v10/orders` | `200` -> `/0/orders` | `200` -> `/api/v10/orders` |
| **2. Percent-Encoding, UTF-8 & Path-to-Query Smuggling** | | | | |
| **P0.2a** Decoded space: `GET /api/v1/my%20file.txt?k=v` | `400` (blocked at gateway; no upstream dispatch) | `200` -> `/my%20file.txt?k=v` | `200` -> `/my%20file.txt?k=v` | `200` -> `/my%20file.txt?k=v` |
| **P0.2b** UTF-8 bytes: `GET /api/v1/caf%C3%A9` | `200` -> `/caf%C3%A9` | `200` -> `/caf%C3%A9` | `200` -> `/caf%C3%A9` | `200` -> `/caf%C3%A9` |
| **P0.3** `%3F` smuggling: `GET /api/v1/what%3Fadmin=1?role=user` | `200` -> `/what%3Fadmin=1?role=user` | `200` -> `/what%3Fadmin=1?role=user` | `200` -> `/what%3Fadmin=1?role=user` | `200` -> `/what%3Fadmin=1?role=user` |
| **3. Templates, Post-Rewrite Traversal & Query HPP Deduplication** | | | | |
| **P0.4** Template: `GET /users/42/orders/99?page=1` | `200` -> `/v2/orders/99/user/42?page=1` | `200` -> `/v2/orders/99/user/42?page=1` | `200` -> `/v2/orders/99/user/42?page=1` | `200` -> `/v2/orders/99/user/42?page=1` |
| **P0.5** Synthesized traversal (delete `X`): `GET /public/.X./secret` | `400` (blocked at gateway; no upstream dispatch) | `200` -> `/public/../secret` (origin `$uri`: `/secret`) | `200` -> `/public/../secret` (origin `$uri`: `/secret`) | `200` -> `/public/../secret` (origin `$uri`: `/secret`) |
| **P0.6** Query HPP dedup: `GET /ok?edge=0&token=secret&keep=1&edge=fake` | `200` -> `/ok?keep=1&edge=1` | N/S (no native query param remove/upsert) | `200` -> `/ok?edge=1&keep=1` | `200` -> `/ok?keep=1&edge=1` |

In addition to `P0.1a–P0.6`, Pass 0 echoed live sample requests for Phase 2A and Phase 3 (`prefix`, `exact`, and `template` routes) on every gateway before switching `:8081` to zero-header load mode: Aurora, Kong, and HAProxy produced the expected rewritten paths and sanitized query strings (`edge=1` in P2A; `page=2&sort=asc&limit=50&edge=1&gw_ver=v10&region=us-east&tier=prod` — sorted alphabetically by Kong — in P3), while APISIX rewrote all paths accurately and forwarded the original query string unmodified.

**Sources of Measurement Variance / Error (Pass 0):**
- **Decoded Space Rejection in Aurora FFI Ingress (`P0.2a`)**: Although `crates/plugin/src/ingress/url_rewrite/engine.rs` (`is_safe_path`, line 718) permits `0x20` (`b < 0x20 || b == 0x7F`), Aurora commit `23fd35e` returned `400` on `GET /api/v1/my%20file.txt?k=v` because `crates/ffi/src/ingress.rs` (line 354, `run_ingress_plugins`) rejects `b <= 0x20` on NGINX's already-decoded `r->uri` prior to invoking ingress plugins. APISIX, Kong, and HAProxy returned `200` and forwarded `/my%20file.txt?k=v`.
- **Segment-Boundary Stripping (`P0.1c`)**: Under Kong's default `traditional_compatible` router with `paths: ["/api/v1"]` and `strip_path: true`, `GET /api/v10/orders` matched the character prefix `/api/v1` and forwarded `/0/orders` upstream. Aurora (`path_prefix`), APISIX (explicit `^/api/v1/(.*)$` + `^/api/v1$`), and HAProxy (explicit `path /api/v1` + `path_beg /api/v1/`) left `/api/v10/orders` untouched.
- **Post-Rewrite Synthesized Path Traversal (`P0.5`)**: On `GET /public/.X./secret` with a rule deleting literal `X`, Aurora's post-rewrite `is_safe_path` rejected the synthesized `/public/../secret` with `400` before upstream dispatch. APISIX, Kong, and HAProxy forwarded `/public/../secret` upstream, where the origin NGINX normalized `$uri` to `/secret` and returned `200`.
- **Query HPP Deduplication Scope (`P0.6`)**: Aurora (`remove_params` + `set_params`), Kong (`remove.querystring` + `add.querystring`), and HAProxy (`set-query` `regsub` + append) removed `token` and collapsed `edge=0` + `edge=fake` into a single `edge=1` (Kong re-serialized keys alphabetically as `edge=1&keep=1`, while Aurora and HAProxy preserved `keep=1&edge=1`). APISIX `proxy-rewrite` does not natively support query parameter filtering/upsert.

---

## 3. Phase 1 — Baseline Raw Proxy (`url_rewrite` Disabled, Clean GET)

Workload: `GET /api/v1/items?page=1` (`wrk -t4 -c512`), URL rewriting disabled (`0` non-2xx/3xx responses and `0` socket errors across all four gateways).

| Metric | Aurora Edge (`url_rewrite`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | | |
| Throughput (`req/s`) | **51,858.9** | **39,368.0** | **33,686.7** | **47,513.8** |
| Latency P50 (`ms`) | 9.62 | 12.82 | 14.85 | 10.38 |
| Latency P90 (`ms`) | 12.64 | 16.27 | 18.83 | 13.94 |
| Latency P99 (`ms`) | 16.23 | 20.32 | 25.07 | 18.49 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 65.4 | 231.9 | 1,455.3 | 42.0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.9% / 27.2% / 18.0% | 32.0% / 30.6% / 15.8% | 38.3% / 27.6% / 15.2% | 19.4% / 29.2% / 17.8% |
| KVM Host CPU Steal (`%st`) | 13.01% | 12.64% | 11.79% | 13.13% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 126,852.1 | 230,566.4 | 265,938.4 | 153,843.4 |
| `instructions / req` | 67,381.5 | 120,912.2 | 140,517.9 | 89,896.1 |
| `user / kernel` insns/req | 18,092 / 50,779 | 61,959 / 54,967 | 78,575 / 55,886 | 38,002 / 51,044 |
| `IPC` (`insn / cycle`) | 0.531 | 0.524 | 0.528 | 0.584 |
| Kernel Cycles Share (`cycles:k %`) | 80.37% | 55.47% | 50.50% | 66.16% |
| Branch Miss Rate (`%`) | 1.38% | 1.44% | 1.71% | 1.04% |
| L1-dcache Load Miss Rate (`%`) | 10.69% | 13.55% | 13.43% | 8.89% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 5.02 | 4.74 | 4.56 | 4.40 |
| `epoll_wait / req` | 0.34 | 0.05 | 0.04 | 0.22 |
| `read / recv* / req` | 1.87 | 1.87 | 1.78 | 1.87 |
| `write* / send* / req` | 1.87 | 1.87 | 1.78 | 1.87 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 13 | 17 | 0 |
| `irq:softirq_entry / req` | 1.18 | 1.67 | 1.79 | 1.23 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, guest `%st` during Pass 1 measured `13.01%` (Aurora, `51,858.9 RPS`), `12.64%` (APISIX, `39,368.0 RPS`), `11.79%` (Kong, `33,686.7 RPS`), and `13.13%` (HAProxy, `47,513.8 RPS`). Absolute throughput reflects this shared hypervisor budget uniformly across all four suites.
- **Syscall Accounting & Process RSS**: Under `/proc/<pid>/io`, HAProxy reports `0.00 / 0.00` `syscr/syscw` per request because its event loop uses socket `recvfrom`/`sendto` (captured in Pass 3 tracepoints at `1.87` read/recv and `1.87` write/send per req), while NGINX-based gateways combine `recvfrom` with `writev` (incrementing `syscw` by `~2.00/req`). Summed multi-process `VmRSS` counts shared memory pages once per worker PID (Aurora `65.4 MiB`, APISIX `231.9 MiB`, Kong `1455.3 MiB`), whereas HAProxy runs a single multi-threaded process (`42.0 MiB`).

---

## 4. Phase 2 — Single-Tier Rewrite Workloads (`-t4 -c512`)

### 4.1 Phase 2A — Segment-Safe Prefix Strip + Query Sanitize

Workload: `GET /api/v1/orders/12345?token=secret&utm_source=ads&page=2&edge=0` (`wrk -t4 -c512`). Aurora, Kong, and HAProxy strip `/api/v1` to `/orders/12345`, remove `token` and `utm_source`, and deduplicate/upsert `edge=1`. APISIX `proxy-rewrite` strips `/api/v1` to `/orders/12345` only (query unmodified).

| Metric | Aurora Edge (`url_rewrite`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **51,233.2** (-1.2%) | **34,293.5** (-12.9%) | **26,422.0** (-21.6%) | **45,193.5** (-4.9%) |
| Latency P50 (`ms`) | 9.72 (+1.0%) | 14.75 (+15.1%) | 18.67 (+25.7%) | 10.94 (+5.4%) |
| Latency P90 (`ms`) | 12.83 (+1.5%) | 18.50 (+13.7%) | 23.21 (+23.3%) | 14.60 (+4.7%) |
| Latency P99 (`ms`) | 16.59 (+2.2%) | 22.55 (+11.0%) | 37.86 (+51.0%) | 18.83 (+1.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 70.3 (+7.5%) | 233.7 (+0.8%) | 1,493.0 (+2.6%) | 43.0 (+2.4%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.8% / 27.9% / 18.0% | 36.5% / 28.4% / 15.3% | 46.3% / 22.0% / 14.2% | 23.9% / 29.9% / 17.0% |
| KVM Host CPU Steal (`%st`) | 13.00% | 12.19% | 10.45% | 13.02% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 129,646.5 (+2.2%) | 253,225.4 (+9.8%) | 355,536.4 (+33.7%) | 170,040.4 (+10.5%) |
| `instructions / req` | 70,286.1 (+4.3%) | 130,707.4 (+8.1%) | 173,208.8 (+23.3%) | 101,903.3 (+13.4%) |
| `user / kernel` insns/req | 21,692 / 50,220 | 70,951 / 54,046 | 105,075 / 58,353 | 49,024 / 50,902 |
| `IPC` (`insn / cycle`) | 0.542 | 0.516 | 0.487 | 0.599 |
| Kernel Cycles Share (`cycles:k %`) | 77.27% (-3.10 pp) | 51.67% (-3.80 pp) | 43.07% (-7.43 pp) | 61.61% (-4.55 pp) |
| Branch Miss Rate (`%`) | 1.37% (+0.00 pp) | 1.52% (+0.08 pp) | 2.37% (+0.66 pp) | 1.01% (-0.03 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.89% (+0.19 pp) | 14.98% (+1.43 pp) | 14.16% (+0.73 pp) | 8.82% (-0.07 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.93 (-1.8%) | 4.68 (-1.3%) | 4.55 (-0.3%) | 4.18 (-5.1%) |
| `epoll_wait / req` | 0.29 | 0.04 | 0.03 | 0.16 |
| `read / recv* / req` | 1.85 | 1.85 | 1.79 | 1.85 |
| `write* / send* / req` | 1.86 | 1.85 | 1.79 | 1.85 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 21 | 2 | 0 |
| `irq:softirq_entry / req` | 1.17 | 1.77 | 2.11 | 1.29 |

**Sources of Measurement Variance / Error (Phase 2A):**
- **Asymmetric Query Scope on APISIX**: APISIX (`34,293.5 RPS`, `-12.9%` vs P1, `user insns/req = 70,951` vs `61,959` in P1) performed only PCRE path stripping without query parsing or re-serialization because `proxy-rewrite` lacks native query parameter manipulation.
- **Instruction & Latency Delta Across Full Path+Query Gateways**: Executing both segment-safe prefix stripping and deduplicating query sanitization added `3,600` user insns/req on Aurora (`51,233.2 RPS`, `-1.2%`, `P99 16.59 ms`), `11,023` user insns/req on HAProxy (`45,193.5 RPS`, `-4.9%`, `P99 18.83 ms`), and `26,500` user insns/req on Kong (`26,422.0 RPS`, `-21.6%`, `P99 37.86 ms`).

### 4.2 Phase 2B — Parameterized Path Template Rewrite

Workload: `GET /users/98765/orders/54321?page=1` rewritten to `/v2/orders/54321/user/98765?page=1` (`wrk -t4 -c512`). Compares Aurora's zero-regex $O(N)$ `path_template` against APISIX PCRE `regex_uri`, Kong regex route + `request-transformer` `$(uri_captures[...])`, and HAProxy PCRE2-JIT `replace-path`.

| Metric | Aurora Edge (`url_rewrite`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **49,944.6** (-3.7%) | **34,135.6** (-13.3%) | **27,620.1** (-18.0%) | **45,977.9** (-3.2%) |
| Latency P50 (`ms`) | 9.95 (+3.4%) | 14.82 (+15.6%) | 18.02 (+21.3%) | 10.78 (+3.9%) |
| Latency P90 (`ms`) | 13.18 (+4.3%) | 18.35 (+12.8%) | 22.12 (+17.5%) | 14.35 (+2.9%) |
| Latency P99 (`ms`) | 17.15 (+5.7%) | 22.44 (+10.4%) | 34.89 (+39.2%) | 18.62 (+0.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 68.8 (+5.1%) | 235.0 (+1.3%) | 1,494.9 (+2.7%) | 42.3 (+0.6%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 13.7% / 29.0% / 18.4% | 35.9% / 29.0% / 15.7% | 44.6% / 23.1% / 14.5% | 21.4% / 28.9% / 17.6% |
| KVM Host CPU Steal (`%st`) | 13.34% | 12.43% | 10.63% | 12.72% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 120,385.7 (-5.1%) | 243,999.8 (+5.8%) | 345,223.1 (+29.8%) | 152,819.8 (-0.7%) |
| `instructions / req` | 64,325.2 (-4.5%) | 127,020.7 (+5.1%) | 168,337.1 (+19.8%) | 89,202.1 (-0.8%) |
| `user / kernel` insns/req | 19,113 / 46,539 | 69,044 / 52,804 | 101,413 / 58,243 | 39,258 / 48,571 |
| `IPC` (`insn / cycle`) | 0.534 | 0.521 | 0.488 | 0.584 |
| Kernel Cycles Share (`cycles:k %`) | 77.74% (-2.63 pp) | 52.20% (-3.26 pp) | 43.80% (-6.71 pp) | 65.01% (-1.14 pp) |
| Branch Miss Rate (`%`) | 1.36% (-0.02 pp) | 1.42% (-0.02 pp) | 2.24% (+0.53 pp) | 1.05% (+0.01 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.76% (+0.06 pp) | 14.92% (+1.37 pp) | 14.15% (+0.73 pp) | 8.98% (+0.09 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.82 (-4.0%) | 4.60 (-2.9%) | 4.71 (+3.2%) | 4.19 (-4.9%) |
| `epoll_wait / req` | 0.27 | 0.04 | 0.03 | 0.18 |
| `read / recv* / req` | 1.81 | 1.82 | 1.84 | 1.82 |
| `write* / send* / req` | 1.82 | 1.82 | 1.84 | 1.82 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 26 | 0 | 0 |
| `irq:softirq_entry / req` | 1.15 | 1.76 | 2.15 | 1.23 |

**Sources of Measurement Variance / Error (Phase 2B):**
- **Pass 2 PMU Request-Rate Variance vs Pass 1**: Because Pass 2 (`8s` isolated `perf stat`) runs separately from Pass 1 (`3 x 8s` median), minor kernel SoftIRQ / epoll batching variations shift `kern_insns_per_req` slightly between phases (e.g., Aurora `kern_insns_per_req` measured `46,539` in P2B vs `50,779` in P1, while `user_insns_per_req` rose by `1,021` from `18,092` to `19,113`). Macro throughput shifted by `-3.7%` on Aurora (`49,944.6 RPS`), `-3.2%` on HAProxy (`45,977.9 RPS`), `-13.3%` on APISIX (`34,135.6 RPS`), and `-18.0%` on Kong (`27,620.1 RPS`).
- **Response Header Overhead on Kong**: In all phases, Kong appends `Via`, `X-Kong-Upstream-Latency`, `X-Kong-Proxy-Latency`, and `X-Kong-Request-Id` response headers by default (captured in Kong's `/proc/io` `wchar` volume), whereas Aurora, APISIX, and HAProxy forward the minimal origin response headers.

---

## 5. Phase 3 — High-Cardinality Multi-Rule Scaling (`32` Path Rules + `16` `remove_params` + `4` `set_params`)

Workload: `wrk -t4 -c512 -s /tmp/wrk_p3_32rules.lua` rotating uniformly across `32` microservice URLs (`16` prefix-strip routes `/svc/<name>/items/<id>`, `8` exact routes `/legacy/<name>`, and `8` parameterized template routes), each carrying `6` query parameters (`2` stripped tracking/secret keys rotating across the `16` `remove_params`, `1` overwritten `edge=0`, and `3` preserved keys `page=2&sort=asc&limit=50`). Every request matches an active path rule and undergoes path + query rewriting (path-only on APISIX).

| Metric | Aurora Edge (`url_rewrite`) | Apache APISIX `3.21.0` | Kong `3.16.0.4` (Free) | HAProxy `3.4.9` |
|---|---:|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | | | |
| Throughput (`req/s`) | **48,539.1** (-6.4%) | **32,304.7** (-17.9%) | **22,141.2** (-34.3%) | **43,616.2** (-8.2%) |
| Latency P50 (`ms`) | 10.23 (+6.3%) | 15.56 (+21.4%) | 21.83 (+47.0%) | 11.40 (+9.8%) |
| Latency P90 (`ms`) | 13.55 (+7.2%) | 19.62 (+20.6%) | 28.39 (+50.8%) | 15.01 (+7.7%) |
| Latency P99 (`ms`) | 17.41 (+7.3%) | 24.78 (+21.9%) | 54.27 (+116.5%) | 19.44 (+5.1%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 | 0 |
| **2. Memory Footprint & Host CPU (`Pass 1`, `/proc`)** | | | | |
| Process RSS (`MiB`) | 71.3 (+8.9%) | 243.7 (+5.1%) | 1,532.7 (+5.3%) | 42.6 (+1.3%) |
| Guest CPU User / Sys / SoftIRQ (`%`) | 15.0% / 28.9% / 18.0% | 38.7% / 27.0% / 15.1% | 53.1% / 18.0% / 12.2% | 26.3% / 29.6% / 17.0% |
| KVM Host CPU Steal (`%st`) | 13.27% | 11.94% | 8.92% | 12.98% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.01 | 0.00 / 0.00 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | | |
| `cycles / req` | 133,261.7 (+5.1%) | 272,773.8 (+18.3%) | 462,397.3 (+73.9%) | 169,430.4 (+10.1%) |
| `instructions / req` | 70,808.7 (+5.1%) | 130,562.0 (+8.0%) | 216,036.2 (+53.7%) | 103,613.9 (+15.3%) |
| `user / kernel` insns/req | 22,652 / 49,451 | 71,275 / 54,207 | 141,498 / 61,326 | 53,115 / 47,984 |
| `IPC` (`insn / cycle`) | 0.531 | 0.479 | 0.467 | 0.612 |
| Kernel Cycles Share (`cycles:k %`) | 75.29% (-5.08 pp) | 48.85% (-6.61 pp) | 37.42% (-13.08 pp) | 59.72% (-6.43 pp) |
| Branch Miss Rate (`%`) | 1.44% (+0.06 pp) | 1.55% (+0.10 pp) | 2.60% (+0.89 pp) | 1.10% (+0.06 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.91% (+0.22 pp) | 15.07% (+1.52 pp) | 12.88% (-0.55 pp) | 8.76% (-0.13 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | | |
| `raw_syscalls / req` | 4.62 (-7.9%) | 4.52 (-4.6%) | 4.61 (+1.0%) | 4.08 (-7.4%) |
| `epoll_wait / req` | 0.24 | 0.03 | 0.02 | 0.13 |
| `read / recv* / req` | 1.75 | 1.79 | 1.81 | 1.84 |
| `write* / send* / req` | 1.75 | 1.79 | 1.81 | 1.84 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 2 | 1 | 0 |
| `irq:softirq_entry / req` | 1.12 | 1.81 | 2.43 | 1.23 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Multi-Rule Dispatch Topology Differences**: Aurora evaluates all `32` path rules (`FxHashMap` exact + sorted `path_prefix` + $O(N)$ `path_template`) and all `20` query strip/upsert keys (single anchored `AhoCorasickKind::DFA` + pre-baked `set_tail`) inside a single route plugin (`48,539.1 RPS`, `-6.4%` vs P1, `+4,560` user insns/req, `futex = 0`, `mm = 0`). HAProxy uses an $O(1)$ exact `map`, $O(k)$ prefix `map_beg` + `replace-path`, `8` `path_beg`-guarded PCRE2-JIT `replace-path` rules, and a single `20`-key PCRE2-JIT `set-query` `regsub` (`43,616.2 RPS`, `-8.2%` vs P1, `+15,113` user insns/req). Kong splits the workload across `32` declarative routes (`16` prefix, `8` exact, `8` regex) each executing `request-transformer` across `20` removed and `4` added query keys (`22,141.2 RPS`, `-34.3%` vs P1, `+62,923` user insns/req, `P99 54.27 ms`).
- **APISIX Path-Only Scope**: APISIX dispatches across `32` `radixtree_uri` routes (`32,304.7 RPS`, `-17.9%` vs P1, `+9,316` user insns/req) but executes zero query parameter stripping or upserts because `proxy-rewrite` does not natively support query manipulation.
- **Guest CPU Steal & Memory Footprint**: Guest `%st` during Phase 3 Pass 1 ranged from `8.92%` (Kong, which spent `53.1%` in user-space Lua/PCRE) to `13.27%` (Aurora). Scaling from `0` rules (P1) to `32` path + `20` query rules (P3) changed summed process RSS by `+5.8 MiB` on Aurora (`71.3 MiB`), `+11.8 MiB` on APISIX (`243.7 MiB`), `+77.4 MiB` on Kong (`1532.7 MiB`), and `+0.6 MiB` on HAProxy (`42.6 MiB`).
