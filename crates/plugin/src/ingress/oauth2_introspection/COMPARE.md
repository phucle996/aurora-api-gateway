# OAuth 2.0 Token Introspection Comparison (`oauth2_introspection` vs Real Keycloak `26.0.7`)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `oauth2_introspection` plugin (commit `3e99939`, ABI v12, `keycloak` ETP) against Apache APISIX `3.21.0` (`openid-connect` + `lua-resty-openidc`) on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a real **`quay.io/keycloak/keycloak:26.0.7`** identity provider (`:8090`, Prometheus `:9000/metrics`) and a 4-worker `nginx/1.24.0` primary upstream (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`oauth2_introspection`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `3e99939`, ABI v12, sha256 `2819db8b24d3`) and `aurora-control-worker` (sha256 `be1ffc168d8b`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, `lua-resty-openidc`) on `velda-gw` `bench-clean`.
  - **Real Identity Provider (`velda-obs`)**: `quay.io/keycloak/keycloak:26.0.7` (`sha256:4388e2379b7e`, `--network host`, realm `master`, confidential client `velda-bench` with `client_secret_basic`, optional client scope `read`, `tenant` user-attribute protocol mapper with `introspection.token.claim = true`).
- **Real Token Corpus & Standalone Headroom (`velda-obs`)**:
  - Real RS256 OAuth2 access tokens minted via Keycloak's `/realms/master/protocol/openid-connect/token` endpoint: `64` active HIT tokens (`1,291 B` each, `sub`, `tenant: "acme"`, `scope: "profile read email"`), `1,024` distinct active cold-miss tokens (`1,291 B` each), `64` RFC 7009 revoked tokens (`1,313 B` each, returning `{"active":false}`), plus dedicated `alice` (no `tenant` attribute) and `bob` (no `read` scope) tokens for Pass 0. Real Keycloak RFC 7662 response size: `685 B`.
  - Standalone `velda-obs` headroom (post JVM C2 warmup, `0` errors): Primary `:8081` `260,464.1 RPS` (`c=256`); Keycloak `26.0.7` `:8090` active RS256 introspect `2,905.0 RPS` (`c=256`) and revoked-token introspect `4,544.3 RPS` (`c=512`), baseline JVM RSS `1576.7 MiB`.
- **VM Snapshot Isolation**: Both `velda-obs` and each gateway suite on `velda-gw` started from a fresh `virsh snapshot-revert <vm> bench-clean` with deterministic 4-band `tc prio + netem` re-applied on `enp1s0`. All `8` benchmark entries recorded `0` socket errors and `0` Keycloak server errors.

---

## 0. Native RFC 7662 Token Introspection Capability Audit

All six candidate gateways were audited directly against installed binaries, plugin source files (`/usr/local/apisix/apisix/plugins/openid-connect.lua`, `/usr/local/apisix/deps/share/lua/5.1/resty/openidc.lua`), module directories (`/usr/lib/nginx/modules`), and packages (`dpkg-deb -c kong-enterprise-edition_3.16.0.4_amd64.deb`, `kong_3.9.5_amd64.deb`, `haproxy -vv`) for native RFC 7662 introspection against real Keycloak `26.0.7`:

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) | Vanilla NGINX `1.31.10` | Envoy `1.40.2` | Kong `3.16.0.4` Free / `3.9.5` OSS | HAProxy `3.3.19` / `3.4.9` |
|---|---:|---:|---:|---:|---:|---:|
| Native RFC 7662 POST & JSON `{"active":...}` Parser | Native (`oauth2_introspection` + `keycloak` ETP, prebaked `client_secret_basic`, non-blocking `NGX_AGAIN` + `eventfd`) | Native (`openid-connect` plugin via `lua-resty-openidc`, `bearer_only: true`, `introspection_endpoint`) | N/S (`ngx_http_auth_request_module` checks HTTP status codes only; zero `njs`/Lua modules in `/usr/lib/nginx/modules`) | N/S (`oauth2` filter is browser Authorization Code flow; `jwt_authn` is local JWKS only; `ext_authz` expects HTTP/gRPC status adapter) | N/S (OSS `3.9.5` lacks `openid-connect`/`oauth2-introspection`; Enterprise `3.16.0.4` ships both as compiled `.ljbc` licensed plugins blocked in Free Mode) | N/S (`haproxy -vv` confirms no native RFC 7662 introspection or HTTP subrequest auth directive; requires custom Lua or external `SPOE` daemon) |
| In-Proxy Introspection Response Cache | Per-worker lock-free 4-way set-associative flat seqlock cache (`4,096` slots, keyed SipHash-2-4-128, `60s` positive TTL) | Cross-worker `lua_shared_dict introspection` (`64m`, `introspection_interval: 60`, `cjson.decode` per hit, cross-worker spinlock) | N/S (no RFC 7662 parser) | N/S (`ext_authz` has no built-in token cache) | N/S | N/S |
| Negative Caching (`{"active":false}` without `exp`) | Native (`negative_cache_ttl_seconds: 10`, independent of `exp` claim) | Uncached across windows (`lua-resty-openidc` skips `set_cached_introspection` when RFC 7662 `{"active":false}` omits `exp`; shares only concurrent in-flight lock results) | N/S | N/S | N/S | N/S |
| Scope Enforcement (`required_scopes`) | Native (`required_scopes: ["read"]` -> `403` + `WWW-Authenticate` + `Cache-Control: no-store`) | Native (`required_scopes: ["read"]` -> `403` JSON body; no `WWW-Authenticate` or `Cache-Control: no-store`) | N/S | N/S | N/S | N/S |
| Claims-to-Headers & Anti-Spoof Stripping | Native (`claims_to_headers` injects present claims and strips client-supplied target headers when absent) | Native (`upstream_headers` injects present claims and clears client-supplied target headers in `rewrite()`) | N/S | N/S | N/S | N/S |
| Credential Hiding (`hide_credentials`) & Sources | Native (strips matched `Authorization`, Cookie entry, or Query param before proxying upstream) | Partial (`bearer_only` reads `Authorization`/`X-Access-Token` only; does not strip `Authorization` natively; no Cookie/Query extraction) | N/S | N/S | N/S | N/S |

Vanilla NGINX `1.31.10`, Envoy `1.40.2`, Kong `3.16.0.4` Free / `3.9.5` OSS, and HAProxy `3.3.19` / `3.4.9` are excluded from Phases 0–4 because none can natively execute RFC 7662 `POST /token/introspect` JSON introspection with `active`/scope evaluation and claim-to-header projection against real Keycloak `26.0.7` without external HTTP/gRPC adapters, custom Lua/`njs`, `SPOE`, or a paid Enterprise license. Aurora Edge and Apache APISIX `3.21.0` are evaluated head-to-head across Pass 0 and Phases 1–4 against the identical real Keycloak `26.0.7` instance.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Real Keycloak `26.0.7` + Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Real Keycloak IdP `:8090` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal; temporarily set to `150 ms` during `P0.7` only).
- **Concurrency & Telemetry Isolation**: All four load phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc` + Keycloak `:9000/metrics` & JVM `/proc` delta), `Pass 2` (`8s` hardware PMU `:u/:k`), and `Pass 3` (`6s` syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `3e99939`, ABI v12, sha256 `2819db8b24d3`) + `aurora-control-worker` (`be1ffc168d8b`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`, `lua-resty-openidc`) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, primary `keepalive: 512` |
| IdP Connection Pool & Cache Config | `keycloak` ETP (`plain`, `pool_size: 127` / worker = `508` total keep-alive), `cache_ttl_seconds: 60` (`0` in P3), `negative_cache_ttl_seconds: 10`, `request_timeout_ms: 5000` | `lua_socket_pool_size 128` / worker (`512` total keep-alive), `lua_shared_dict introspection 64m`, `introspection_interval: 60` (`introspection_cache_ignore: true` in P3), `timeout: 5` |
| Real IdP & Origin (`velda-obs`) | Real `quay.io/keycloak/keycloak:26.0.7` (`--network host :8090`, `:9000/metrics`, `KC_HOSTNAME=http://192.168.122.20:8090`, active `2,905.0 RPS`, revoked `4,544.3 RPS`, baseline RSS `1576.7 MiB`); Primary `:8081` `nginx/1.24.0 (Ubuntu)` (`260,464.1 RPS`) | Identical real Keycloak `26.0.7` (`192.168.122.20:8090`) and Primary `:8081` on `velda-obs` |

---

## 2. Pass 0 — Real Keycloak `26.0.7` Correctness, Security & Isolation Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 header/URI echo upstream on `:8081` and real Keycloak `26.0.7` on `:8090` (`:9000/metrics` exact hit deltas).

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **1. Authentication, Anti-Spoofing, Scope Enforcement & Negative Caching** | | |
| **P0.1** Missing token (`GET /api/v1/items`, no credentials) | `401`, `WWW-Authenticate: Bearer realm="aurora"`, `Cache-Control: no-store`, Keycloak hits `0` | `401`, `WWW-Authenticate: Bearer realm="aurora"`, no `Cache-Control`, Keycloak hits `0` |
| **P0.2** Valid real `alice` token + spoofed `X-Tenant: evil-admin` (2 reqs on keep-alive) | `200/200`, `X-User-Id` = exact `alice` `sub` UUID, spoofed `X-Tenant` stripped, `Authorization` stripped (`hide_credentials`), Keycloak hits `1` / 2 reqs | `200/200`, `X-User-Id` = exact `alice` `sub` UUID, spoofed `X-Tenant` stripped, `Authorization` forwarded (`Authorization` not stripped), Keycloak hits `1` / 2 reqs |
| **P0.3** Insufficient scope (real `bob` token `scope: openid profile email`, required `read`) | `403`, `WWW-Authenticate: Bearer error="insufficient_scope"`, `Cache-Control: no-store`, Keycloak hits `1` | `403`, no `WWW-Authenticate`, no `Cache-Control`, Keycloak hits `1` |
| **P0.4** RFC 7009 revoked token (`{"active":false}`, 2 reqs on keep-alive) | `401/401`, `Cache-Control: no-store`, Keycloak hits `1` / 2 reqs (negative-cached) | `401/401`, no `Cache-Control`, Keycloak hits `2` / 2 reqs (uncached (`exp` absent per RFC 7662)) |
| **P0.5** Malformed `Authorization` (`Bearer ` empty & `Basic dGVzdDp0ZXN0`) | `Bearer ` -> `401`, `Basic ...` -> `401`, Keycloak hits `0` | `Bearer ` -> `400`, `Basic ...` -> `401`, Keycloak hits `0` |
| **2. Secondary Credential Hiding & Non-Blocking Isolation (`150 ms` Keycloak `netem`)** | | |
| **P0.6** Cookie (`sid=<tok>`) & Query (`?foo=1&access_token=<tok>&bar=2`) `hide_credentials` | Cookie `200` (upstream `Cookie: other=1`, `X-Tenant: acme`); Query `200` (upstream URI `/api/v1/alt?foo=1&bar=2`, `X-Tenant: acme`) | N/S (`bearer_only` inspects `Authorization`/`X-Access-Token` headers only) |
| **P0.7** `16` concurrent uncached misses (`150 ms` IdP delay) vs `20` cached HITs | `16/16` slow misses `200 OK` (`P50 = 322.60 ms`, `P99 = 328.87 ms`); `20/20` concurrent HITs `200 OK` (`P50 = 8.08 ms`, `P99 = 11.44 ms`) | `16/16` slow misses `200 OK` (`P50 = 337.00 ms`, `P99 = 348.13 ms`); `20/20` concurrent HITs `200 OK` (`P50 = 10.13 ms`, `P99 = 13.34 ms`) |

**Sources of Measurement Variance / Error (Pass 0):**
- **Header Stripping & Anti-Spoofing (`P0.2`)**: Both Aurora Edge and APISIX `3.21.0` projected the exact Keycloak `alice` `sub` UUID (`b99279e4-2159-4f8d-970b-6f5d12ab1144`) into `X-User-Id`, stripped the spoofed client-supplied `X-Tenant: evil-admin` header when `"tenant"` was absent from Keycloak's RFC 7662 response, and served request #2 from cache (`1` Keycloak hit across `2` requests). Aurora stripped the incoming `Authorization` header (`hide_credentials: true`), whereas APISIX's `openid-connect` plugin forwarded `Authorization` unchanged upstream (no native `hide_credentials` option on `openid-connect`).
- **Rejection Headers & Negative Caching (`P0.1`, `P0.3`, `P0.4`, `P0.5`)**: Aurora emitted `Cache-Control: no-store` and RFC 6750 `WWW-Authenticate` on `401` and `403`, negative-cached the RFC 7009 revoked token (`1` Keycloak hit for `2` requests), and rejected both `"Bearer "` and `"Basic ..."` with `401` and `0` Keycloak hits. APISIX omitted `Cache-Control: no-store` on `401`/`403` and `WWW-Authenticate` on `403`, returned `400` on empty `"Bearer "` (and `401` on `"Basic ..."` with `0` Keycloak hits), and sent `2/2` Keycloak requests for the revoked token because `lua-resty-openidc` skips regular caching when RFC 7662 `{"active":false}` has no `exp` claim.
- **Secondary Credential Sources (`P0.6`)**: Aurora extracted real Keycloak tokens from `Cookie: other=1; sid=<tok>` and query `?foo=1&access_token=<tok>&bar=2` and stripped only the matched credential (`Cookie: other=1` and `/api/v1/alt?foo=1&bar=2` received upstream). APISIX `openid-connect` in `bearer_only` mode inspects only `Authorization` and `X-Access-Token` headers.
- **Non-Blocking Isolation Under `150 ms` Keycloak RTT (`P0.7`)**: With Band `1:4` (`:8090`) shaped to `150 ms` one-way egress delay (`~300 ms` RTT + Keycloak processing), all `16` concurrent uncached misses completed `200 OK` (`P99 = 328.87 ms` Aurora, `348.13 ms` APISIX) while `20/20` concurrent cached HITs stayed non-blocking (`P99 = 11.44 ms` Aurora, `13.34 ms` APISIX).

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, 0 OAuth2)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to Primary `:8081` with OAuth2 introspection disabled (`0` Keycloak hits, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | |
| Throughput (`req/s`) | **52,766.1** | **42,419.8** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.50 MiB/s (0.063 Gbps) | 6.68 MiB/s (0.056 Gbps) |
| Latency P50 (`ms`) | 9.47 | 11.79 |
| Latency P90 (`ms`) | 12.41 | 15.29 |
| Latency P99 (`ms`) | 15.73 | 18.73 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 66.6 | 233.8 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 67,780 / 210 | 94,340 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.8% / 26.9% / 18.3% | 31.2% / 29.9% / 15.4% |
| KVM Host CPU Steal (`%st`) | 12.79% | 12.50% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 121,853.2 | 222,769.8 |
| `instructions / req` | 66,781.2 | 119,750.1 |
| `user / kernel` insns/req | 18,095 / 50,606 | 61,392 / 54,726 |
| `IPC` (`insn / cycle`) | 0.548 | 0.538 |
| Kernel Cycles Share (`cycles:k %`) | 80.40% | 56.16% |
| Branch Miss Rate (`%`) | 1.40% | 1.39% |
| L1-dcache Load Miss Rate (`%`) | 10.76% | 13.78% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.00 | 4.72 |
| `epoll_wait / req` | 0.33 | 0.07 |
| `read / recv* / req` | 1.86 | 1.85 |
| `write* / send* / req` | 1.86 | 1.85 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 6 | 13 |
| `irq:softirq_entry / req` | 1.21 | 1.58 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, Pass 1 guest `%st` measured `12.79%` on Aurora (`52,766.1 RPS`) and `12.50%` on APISIX (`42,419.8 RPS`).
- **Idle Keycloak Overhead**: The real Keycloak `26.0.7` container remained running on `velda-obs` during P1 (`0` introspect hits, `70 ms` / `60 ms` background JVM CPU ticks over `24s`, RSS `1565.1`–`1610.8 MiB`) so host memory and VM background conditions stayed constant across Phases 1–4.

---

## 4. Phase 2 — Warm Cache HIT (`64` Rotating Real Keycloak `1,291 B` RS256 Tokens)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` distinct real Keycloak `26.0.7` RS256 access tokens (`1,291 B` each, `cache_ttl_seconds: 60` / `introspection_interval: 60`, `required_scopes: ["read"]`, `claims_to_headers` projecting `sub` -> `X-User-Id` and `tenant` -> `X-Tenant`, `hide_credentials: true` on Aurora). Both gateways warmed all `64` tokens during the excluded `2s` warmup, yielding `0` Keycloak hits (`100.00%` cache hit rate) across `3 x 8s`.

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **49,554.2** (-6.1%) | **19,049.6** (-55.1%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.04 MiB/s (0.059 Gbps) | 3.00 MiB/s (0.025 Gbps) |
| Latency P50 (`ms`) | 10.02 (+5.8%) | 26.38 (+123.7%) |
| Latency P90 (`ms`) | 13.33 (+7.4%) | 31.12 (+103.5%) |
| Latency P99 (`ms`) | 17.40 (+10.6%) | 45.56 (+143.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 132.7 (+99.2%) | 258.6 (+10.6%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 80,510 / 240 | 96,170 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 19.3% / 30.0% / 17.4% | 56.4% / 14.2% / 12.0% |
| KVM Host CPU Steal (`%st`) | 12.98% | 8.05% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.01 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 148,302.5 (+21.7%) | 548,642.9 (+146.3%) |
| `instructions / req` | 98,236.7 (+47.1%) | 500,948.5 (+318.3%) |
| `user / kernel` insns/req | 46,288 / 51,124 | 382,964 / 73,789 |
| `IPC` (`insn / cycle`) | 0.662 | 0.913 |
| Kernel Cycles Share (`cycles:k %`) | 69.58% (-10.82 pp) | 35.81% (-20.35 pp) |
| Branch Miss Rate (`%`) | 0.91% (-0.49 pp) | 0.78% (-0.61 pp) |
| L1-dcache Load Miss Rate (`%`) | 9.17% (-1.60 pp) | 5.98% (-7.80 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 5.91 (+18.3%) | 6.06 (+28.4%) |
| `epoll_wait / req` | 0.18 | 0.02 |
| `read / recv* / req` | 2.45 | 2.57 |
| `write* / send* / req` | 1.64 | 1.71 |
| `futex` syscalls (`6s`) | 0 | 4 |
| `mmap/munmap/brk` (`6s`) | 238 | 2 |
| `irq:softirq_entry / req` | 1.16 | 2.58 |

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **Real Keycloak `26.0.7` Telemetry (`velda-obs:8090`, `:9000/metrics` & `/proc` Delta over `3 x 8s`)** | | |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,191,583 | 461,804 |
| Keycloak RFC 7662 POST `200 OK` Hits | 0 | 0 |
| Keycloak RFC 7662 Server Errors (`non-200`) | 0 | 0 |
| Effective IdP Offload (`1 - kc_hits / total_reqs`) | 100.00% | 100.00% |
| Keycloak Mean Introspect Processing Time (`ms`) | 0.00 ms (`0` hits) | 0.00 ms (`0` hits) |
| Keycloak JVM Process CPU (`ms`, `3 x 8s`) | 120 | 90 |
| Keycloak JVM Process RSS (`MiB`) | 1,581.0 | 1,611.1 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Lock-Free Flat Seqlock Cache vs `lua_shared_dict` + `cjson.decode`**: With `0` Keycloak hits on both gateways (`kc_cpu = 120 ms` Aurora, `90 ms` APISIX), Aurora sustained `49,554.2 RPS` (`-6.1%` vs P1, `P99 = 17.40 ms`) at `98,236.7 insns/req` and `futex = 0`, hashing each `1,291 B` bearer token with keyed SipHash-2-4-128 and reading inline projected claims from its per-worker `4,096`-slot seqlock table. APISIX measured `19,049.6 RPS` (`-55.1%` vs P1, `P99 = 45.56 ms`) at `500,948.5 insns/req` (`+318.3%` vs P1), saturating all `4` vCPUs (`96,170 ms` frontline CPU over `24s`) on `lua_shared_dict` mutex lookup, SHA-256 key hashing, `cjson.decode` of the `685 B` cached JSON payload per request, and Lua scope/header processing.
- **Request Header Size Delta vs P1**: P2 requests carried an additional `~1,315 B` `Authorization: Bearer <JWT>` header compared to P1 (`0 B` auth header), accounting for part of Aurora's `+47.1%` instructions/req (`+31,456` insns/req including NGINX header parsing, SipHash-2-4-128 over `1,291 B`, claim header injection, and physical `Authorization` removal) and RSS increase (`66.6` -> `132.7 MiB` from per-worker `large_client_header_buffers` and cache slabs across `512` connections).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `12.98%` (Aurora) and `8.05%` (APISIX).

---

## 5. Phase 3 — Uncached Real Keycloak `26.0.7` Introspection (`1,024` Distinct Active RS256 Tokens)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) cycling `1,024` distinct real Keycloak `26.0.7` RS256 access tokens (`256` disjoint tokens per `wrk` thread) with positive caching disabled (`cache_ttl_seconds: 0` on Aurora, `introspection_cache_ignore: true` on APISIX) so `100%` of requests perform live RFC 7662 `POST /realms/master/protocol/openid-connect/token/introspect` verification against real Keycloak `26.0.7` over `netem 40:` (`3 ms +/- 0.5 ms` RTT).

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **2,292.9** (-95.7%) | **2,183.2** (-94.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 0.33 MiB/s (0.003 Gbps) | 0.34 MiB/s (0.003 Gbps) |
| Latency P50 (`ms`) | 204.16 (+2055.9%) | 217.44 (+1744.3%) |
| Latency P90 (`ms`) | 262.58 (+2015.9%) | 280.60 (+1735.2%) |
| Latency P99 (`ms`) | 304.29 (+1834.5%) | 307.58 (+1542.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 91.2 (+36.9%) | 262.5 (+12.3%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 4,810 / 3,650 | 21,180 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 4.4% / 2.8% / 5.1% | 13.7% / 2.4% / 5.7% |
| KVM Host CPU Steal (`%st`) | 0.69% | 1.37% |
| VFS `/proc/io` `syscr / syscw` per req | 1.83 / 4.14 | 0.00 / 2.02 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 397,118.9 (+225.9%) | 925,309.9 (+315.4%) |
| `instructions / req` | 247,957.9 (+271.3%) | 765,836.9 (+539.5%) |
| `user / kernel` insns/req | 135,821 / 121,098 | 612,248 / 117,791 |
| `IPC` (`insn / cycle`) | 0.624 | 0.828 |
| Kernel Cycles Share (`cycles:k %`) | 72.64% (-7.75 pp) | 33.14% (-23.02 pp) |
| Branch Miss Rate (`%`) | 2.91% (+1.52 pp) | 2.68% (+1.29 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.59% (-0.17 pp) | 7.39% (-6.39 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 16.78 (+235.9%) | 11.91 (+152.3%) |
| `epoll_wait / req` | 4.40 | 2.40 |
| `read / recv* / req` | 5.48 | 3.72 |
| `write* / send* / req` | 4.81 | 3.72 |
| `futex` syscalls (`6s`) | 9 | 0 |
| `mmap/munmap/brk` (`6s`) | 1 | 13 |
| `irq:softirq_entry / req` | 1.22 | 3.43 |

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **Real Keycloak `26.0.7` Telemetry (`velda-obs:8090`, `:9000/metrics` & `/proc` Delta over `3 x 8s`)** | | |
| Primary Dataplane Requests Completed (`3 x 8s`) | 55,684 | 52,600 |
| Keycloak RFC 7662 POST `200 OK` Hits | 57,214 | 54,127 |
| Keycloak RFC 7662 Server Errors (`non-200`) | 0 | 0 |
| Effective IdP Offload (`1 - kc_hits / total_reqs`) | 0.00% | 0.00% |
| Keycloak Mean Introspect Processing Time (`ms`) | 200.96 ms | 217.96 ms |
| Keycloak JVM Process CPU (`ms`, `3 x 8s`) | 83,910 | 84,350 |
| Keycloak JVM Process RSS (`MiB`) | 1,607.4 | 1,611.7 |

**Sources of Measurement Variance / Error (Phase 3):**
- **IdP-Bound Bottleneck vs Gateway CPU Efficiency**: Both gateways converged on real Keycloak `26.0.7`'s 4-vCPU RS256 introspection ceiling (`2,292.9 RPS` Aurora vs `2,183.2 RPS` APISIX; Keycloak JVM CPU `83,910 ms` vs `84,350 ms` over `24s`, mean Keycloak processing time `200.96 ms` vs `217.96 ms`). Because `velda-obs` became Keycloak-saturated (`~3.5+` vCPUs consumed by Keycloak's JVM), gateway CPU utilization separated sharply on `velda-gw`: Aurora used `4,810 ms` frontline + `3,650 ms` shadow (`8,460 ms` total, `247,957.9 insns/req`, RSS `91.2 MiB`), whereas APISIX used `21,180 ms` frontline (`765,836.9 insns/req`, RSS `262.5 MiB`).
- **Why Keycloak Hits Exceed `wrk` Completed Requests by `~1,530`**: Across `3` consecutive `8s` `wrk -c512` runs, up to `512` in-flight requests per run (`<= 1,536` total) had already been dispatched to Keycloak when each `8.0s` `wrk` timer stopped incrementing completed responses (`57,214 - 55,684 = 1,530` on Aurora; `54,127 - 52,600 = 1,527` on APISIX).
- **Syscalls per Request**: Aurora's `NGX_AGAIN` + `eventfd` shadow-thread handoff recorded `16.78` syscalls/req (including `eventfd` wakeup writes/reads alongside client, ETP Keycloak, and origin socket I/O) vs APISIX's `11.91` syscalls/req (in-worker cosocket I/O). Guest `%st` measured `0.69%` (Aurora) and `1.37%` (APISIX).

---

## 6. Phase 4 — Negative-Cache Invalid-Token Flood (`64` Rotating Real RFC 7009 Revoked Tokens -> `401`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` real Keycloak `26.0.7` tokens (`1,313 B` each) revoked via RFC 7009 `POST /realms/master/protocol/openid-connect/revoke` (`100%` `401 Unauthorized` responses, `0` socket errors, `0` upstream `:8081` requests).

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **74,969.1** (+42.1%) | **17,274.0** (-59.3%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 22.09 MiB/s (0.185 Gbps) | 8.63 MiB/s (0.072 Gbps) |
| Latency P50 (`ms`) | 6.69 (-29.4%) | 28.17 (+138.9%) |
| Latency P90 (`ms`) | 8.98 (-27.6%) | 37.05 (+142.3%) |
| Latency P99 (`ms`) | 11.94 (-24.1%) | 52.21 (+178.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,805,900 | 419,261 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 136.1 (+104.3%) | 301.1 (+28.8%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 65,700 / 290 | 96,210 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 17.2% / 22.1% / 16.6% | 69.2% / 8.1% / 8.8% |
| KVM Host CPU Steal (`%st`) | 11.13% | 5.36% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.01 | 0.00 / 1.00 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 73,933.1 (-39.3%) | 719,856.3 (+223.1%) |
| `instructions / req` | 65,717.5 (-1.6%) | 574,427.0 (+379.7%) |
| `user / kernel` insns/req | 37,286 / 26,838 | 460,303 / 58,643 |
| `IPC` (`insn / cycle`) | 0.889 | 0.798 |
| Kernel Cycles Share (`cycles:k %`) | 64.98% (-15.41 pp) | 25.10% (-31.07 pp) |
| Branch Miss Rate (`%`) | 0.65% (-0.75 pp) | 1.17% (-0.23 pp) |
| L1-dcache Load Miss Rate (`%`) | 7.89% (-2.87 pp) | 5.89% (-7.89 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 3.81 (-23.7%) | 5.34 (+13.2%) |
| `epoll_wait / req` | 0.26 | 0.03 |
| `read / recv* / req` | 1.77 | 2.07 |
| `write* / send* / req` | 0.89 | 1.34 |
| `futex` syscalls (`6s`) | 3 | 181 |
| `mmap/munmap/brk` (`6s`) | 2 | 60 |
| `irq:softirq_entry / req` | 0.72 | 2.23 |

| Metric | Aurora Edge (`oauth2_introspection`) | Apache APISIX `3.21.0` (`openid-connect`) |
|---|---:|---:|
| **Real Keycloak `26.0.7` Telemetry (`velda-obs:8090`, `:9000/metrics` & `/proc` Delta over `3 x 8s`)** | | |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,805,900 | 419,261 |
| Keycloak RFC 7662 POST `200 OK` Hits | 780 | 93,330 |
| Keycloak RFC 7662 Server Errors (`non-200`) | 0 | 0 |
| Effective IdP Offload (`1 - kc_hits / total_reqs`) | 99.96% | 77.74% |
| Keycloak Mean Introspect Processing Time (`ms`) | 23.76 ms | 1.82 ms |
| Keycloak JVM Process CPU (`ms`, `3 x 8s`) | 750 | 47,350 |
| Keycloak JVM Process RSS (`MiB`) | 1,614.2 | 1,611.7 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Persistent Negative Cache vs In-Flight Lock Coalescing**: Because real Keycloak `26.0.7` returns `{"active":false}` with no `exp` claim per RFC 7662 Section 2.2, Aurora's `negative_cache_ttl_seconds: 10` cached the negative verdict inside each worker's lock-free flat table, serving `74,969.1 RPS` (`1,805,900` `401` rejections over `24s`, `+42.1%` vs P1 because `401` responses terminate at the gateway without traversing `:8081`, `P99 = 11.94 ms`, `65,717.5 insns/req`) with only `780` Keycloak hits (`99.96%` IdP offload across `~3` `10s` TTL refreshes x `4` workers x `64` tokens, Keycloak JVM CPU `750 ms`). APISIX's `lua-resty-openidc` skipped persistent caching for `{"active":false}` (no `exp`), coalescing only concurrent in-flight waiters under its per-token `ngx.shared.introspection` lock (`93,330` Keycloak hits out of `419,261` rejections = `77.74%` in-flight coalescing), capping throughput at `17,274.0 RPS` (`P99 = 52.21 ms`, `574,427.0 insns/req`, `futex = 181`) while imposing `47,350 ms` of JVM CPU load on Keycloak `26.0.7`.
- **Non-2xx Counter Accounting & Guest CPU Steal**: In `wrk`, HTTP `401 Unauthorized` responses are reported under `Non-2xx or 3xx responses`; both gateways returned `100.00%` `401` (`1,805,900/1,805,900` Aurora, `419,261/419,261` APISIX) with `0` socket errors. Guest `%st` measured `11.13%` (Aurora) and `5.36%` (APISIX).
