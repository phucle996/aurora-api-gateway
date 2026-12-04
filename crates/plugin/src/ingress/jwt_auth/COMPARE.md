# JWT Authentication Comparison (`jwt_auth` vs APISIX `3.21.0` & Real Keycloak `26.0.7` JWKS)

Neutral Linux-native benchmark and multi-gateway capability audit of Aurora Edge's `jwt_auth` ingress plugin (commit `b3958ac`, `internal` HS256 + `external` `keycloak` ETP JWKS) against Apache APISIX `3.21.0` (`jwt-auth` and `openid-connect` `bearer_only` JWKS) and Vanilla NGINX `1.31.10` on an isolated dual-KVM `tc netem` testbed (`velda-gw` <-> `velda-obs`) backed by a real **`quay.io/keycloak/keycloak:26.0.7`** identity provider (`:8090`, Prometheus `:9000/metrics`) and a 4-worker `nginx/1.24.0` primary upstream (`:8081`).

- **Binary & Build Provenance**:
  - **Aurora Edge (`jwt_auth`)**: Static `aurora-gateway` (`nginx/1.30.4`, commit `b3958ac`, sha256 `62bc26874885`) and `aurora-control-worker` (sha256 `bbd0880c1690`).
  - **Apache APISIX**: Pre-installed native APISIX `3.21.0` (`openresty/1.31.9.1`, `jwt-auth` + `openid-connect` / `lua-resty-openidc`) on `velda-gw` `bench-clean`.
  - **Vanilla NGINX**: Pre-installed native `nginx/1.31.10` on `velda-gw` `bench-clean` (Phase 1 raw pass-through baseline).
  - **Real Identity Provider (`velda-obs`)**: `quay.io/keycloak/keycloak:26.0.7` (`sha256:4388e2379b7e`, `--network host`, `KC_HOSTNAME=http://192.168.122.20:8090`, `KC_HOSTNAME_STRICT=false`, realm `master`, confidential client `velda-bench`, `tenant` protocol mapper with `access.token.claim = true`).
- **Real Token Corpus & Standalone Headroom (`velda-obs`)**:
  - `64` distinct HS256 JWTs (`229 B` each, `sub`, `tenant`, `key`, `iss`, `exp`) for Phase 2; `64` distinct real Keycloak `26.0.7` RS256 access tokens (`1,285 B` each, `sub`, `tenant: "acme"`, `iss: http://192.168.122.20:8090/realms/master`) minted via `/realms/master/protocol/openid-connect/token` for Phases 3 and 4; `64` tampered-signature RS256 tokens preserving the active Keycloak `kid` for Phase 5; plus dedicated `alice` (no `tenant` claim), Cookie/Query, `crit` header, and `"nbf": null` tokens for Pass 0.
  - Standalone `velda-obs` headroom (`0` errors): Primary `:8081` `282,094.2 RPS` (`wrk -t4 -c256 -d3s`); Keycloak `26.0.7` JWKS endpoint `/realms/master/protocol/openid-connect/certs` active (`2` keys, baseline JVM RSS `709.9 MiB`).
- **VM Snapshot Isolation**: Each gateway suite on `velda-gw` started from a fresh `virsh snapshot-revert velda-gw bench-clean` with deterministic 4-band `tc prio + netem` re-applied on `enp1s0`. All `11` benchmark entries recorded `0` socket errors and `0` steady-state Keycloak JWKS fetches.

---

## 0. Native JWT Authentication Capability Audit

Five candidate gateways installed on `velda-gw` were audited directly against installed binaries and plugin source files (`/usr/local/apisix/apisix/plugins/jwt-auth.lua`, `/usr/local/apisix/apisix/plugins/openid-connect.lua`, `/usr/lib/nginx/modules`, `/opt/bench/envoy-1.40`, `haproxy -vv`):

| Metric | Aurora Edge (`jwt_auth`) | Apache APISIX `3.21.0` (`jwt-auth` / `openid-connect`) | Vanilla NGINX `1.31.10` | Envoy `1.40.2` | HAProxy `3.3.19` |
|---|---:|---:|---:|---:|---:|
| Local HS256 / Static Key Verification | Native (`mode: "internal"`, `HS256`/`HS384`/`HS512`, `RS*`, `ES*`, `EdDSA`, stack-decoded JOSE + `ring`) | Native (`jwt-auth` plugin against YAML/etcd consumers; `HS*`/`RS*`/`ES*`/`PS*`/`EdDSA`) | N/S (NGINX Plus `ngx_http_auth_jwt_module` is commercial; zero JWT modules in `/usr/lib/nginx/modules`) | Native (`envoy.filters.http.jwt_authn` with `local_jwks` inline JWK) | Native (`jwt_verify()` converter; requires manual ACL wiring for claims/header hygiene) |
| External Real JWKS Sync (`Keycloak` / OIDC) | Native (`mode: "external"` via `aurora-etp` `keycloak` kind -> `ArcSwap<JwksKeyTable>`, up to 32 slots, background refresh + 2s cooldown on unknown `kid`) | Native (`openid-connect` plugin with `bearer_only: true`, `use_jwks: true`, `discovery`, `lua_shared_dict jwks`) | N/S | Native (`remote_jwks` async cluster fetch) | N/S (no built-in HTTP JWKS refresher; requires external cron/Lua updater) |
| Per-Worker Positive & Negative Token Cache | Per-worker lock-free 4-way set-associative seqlock cache (`4,096` slots, keyed SipHash-2-4-128, inline 256B claim storage, positive + negative TTL) | `jwt-auth`: uncached per request; `openid-connect`: `lua_shared_dict jwt_verification` (valid tokens only; no negative cache for invalid signatures) | N/S | Optional `jwt_cache_config` LRU cache (positive verdicts only) | N/S |
| Claims-to-Headers & Anti-Spoof Stripping | Native (`claims_to_headers` injects present claims and strips client-supplied target headers when absent on both cold verify & cache hit) | `jwt-auth`: N/S (no built-in claim-to-header projection); `openid-connect`: `upstream_headers` injects present claims and strips absent target headers | N/S | Native (`claim_to_headers` with `override`) | Manual `http-request set-header` / `del-header` rules |
| Credential Hiding & RFC 7515/7519 Hardening | Native (`hide_credentials` strips Header, Cookie entry, or Query param; rejects unsupported `crit` header & `"nbf": null`; emits `Cache-Control: no-store` + `WWW-Authenticate`) | `jwt-auth`: `hide_credentials` strips header/cookie/query, accepted `crit` & `"nbf": null` in P0.4; `openid-connect`: forwards `Authorization`, omits `Cache-Control: no-store` | N/S | Header/query/cookie extraction; omits `Cache-Control: no-store` by default | Manual header/query rewrite |

Vanilla NGINX `1.31.10` lacks an open-source native JWT verification module and is measured in Phase 1 as the raw pass-through floor. Aurora Edge (`jwt_auth`) and Apache APISIX `3.21.0` (`jwt-auth` for Phase 2 HS256; `openid-connect` `bearer_only` JWKS for Phases 3–5 against real Keycloak `26.0.7`) are evaluated head-to-head across Pass 0 and Phases 1–5.

---

## 1. Environment & Native Gateway Configuration Matrix

- **Host & Guest Compute**: Linux `6.8.0-147-generic` `x86_64`, `11th Gen Intel(R) Core(TM) i5-11400H @ 2.70GHz`, `4` vCPUs per VM (`velda-gw` SUT at `192.168.122.10`, `velda-obs` Load + Real Keycloak `26.0.7` + Origin at `192.168.122.20`), `wrk debian/4.1.0-4build2 [epoll] Copyright (C) 2012 Will Glozer`.
- **virtio-net Offloads (`velda-gw` `enp1s0`)**: `tcp-segmentation-offload: on`, `generic-segmentation-offload: on`, `generic-receive-offload: on`.
- **`tc netem` Shaping (`velda-gw` `enp1s0`)**: SSH `:22` unshaped (`1:1`, `pfifo`), WAN Client `:8080` (`1:2`, `netem 20:`, `6 ms +/- 1.5 ms` normal, `0.02%` loss), Primary Origin `:8081` (`1:3`, `netem 30:`, `1.5 ms +/- 0.3 ms` normal), Real Keycloak JWKS `:8090` (`1:4`, `netem 40:`, `3 ms +/- 0.5 ms` normal).
- **Concurrency & Telemetry Isolation**: All five load phases run `wrk -t4 -c512 --timeout 5s` with isolated `Pass 1` (`3 x 8s` median + `/proc` + `tc -s qdisc` + Keycloak `:9000/metrics` & JVM `/proc` delta), `Pass 2` (`8s` isolated hardware PMU `:u/:k`), and `Pass 3` (`6s` isolated syscall + `irq:softirq_entry` tracepoints).

| Metric | Aurora Edge (`jwt_auth`) | Apache APISIX `3.21.0` (`jwt-auth` / `openid-connect`) | Vanilla NGINX `1.31.10` |
|---|---:|---:|---:|
| Binary / Runtime | Static `aurora-gateway` (`nginx/1.30.4`, commit `b3958ac`, sha256 `62bc26874885`) + `aurora-control-worker` (`bbd0880c1690`) | `openresty/1.31.9.1` / APISIX `3.21.0` standalone YAML data-plane (`radixtree_uri`) | Native `nginx/1.31.10` (P1 pass-through baseline only) |
| Worker / Concurrency Tuning | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` | `worker_processes 4`, `enable_cpu_affinity: true`, `enable_reuseport: true`, `worker_connections 16384`, `enable_access_log: false`, primary `keepalive: 512` | `worker_processes 4`, `worker_cpu_affinity auto`, `use epoll`, `reuseport`, `worker_connections 16384`, `access_log off`, primary `keepalive 512` |
| JWT / JWKS & Cache Config | P2: `mode: "internal"`, `HS256`, `cache_ttl_secs: 300`, `hide_credentials: true`, `claims_to_headers: {sub, tenant}`; P3/P5: `mode: "external"`, `keycloak` ETP (`plain`), `RS256`, `cache_ttl_secs: 300`; P4: `cache_ttl_secs: 0` | P2: `jwt-auth` (`HS256`, `hide_credentials: true`, `claims_to_verify: [exp]`); P3/P5: `openid-connect` (`bearer_only: true`, `use_jwks: true`, `RS256`, `jwks: 4m`, `jwt_verification: 64m`, `upstream_headers: [sub, tenant]`); P4: `jwt_verification_cache_ignore: true` | N/S (raw proxy baseline only) |
| Real Keycloak & Origin (`velda-obs`) | Real `quay.io/keycloak/keycloak:26.0.7` (`--network host :8090`, `:9000/metrics`, `KC_HOSTNAME=http://192.168.122.20:8090`, `2` JWK keys, baseline RSS `709.9 MiB`); Primary `:8081` `nginx/1.24.0 (Ubuntu)` (`282,094.2 RPS`) | Identical real Keycloak `26.0.7` (`192.168.122.20:8090`) and Primary `:8081` on `velda-obs` | Identical real Keycloak `26.0.7` (idle) and Primary `:8081` on `velda-obs` |

---

## 2. Pass 0 — Real Keycloak `26.0.7` Correctness, Security Hardening & Hygiene Probes

Executed from `velda-obs` against `velda-gw:8080` backed by an HTTP/1.1 header/URI echo upstream on `:8081` and real Keycloak `26.0.7` JWKS on `:8090` (`:9000/metrics` exact `/certs` hit deltas).

| Metric | Aurora Edge (`jwt_auth`) | Apache APISIX `3.21.0` (`openid-connect` / `jwt-auth`) |
|---|---:|---:|
| **1. Authentication, Anti-Spoofing, Credential Hiding & RFC 7515/7519 Hardening** | | |
| **P0.1** Missing token (`GET /api/v1/items`, no credentials) | `401`, `WWW-Authenticate: Bearer realm="aurora"`, `Cache-Control: no-store`, JWKS hits `0` | `401`, `WWW-Authenticate: Bearer realm="aurora"`, no `Cache-Control`, JWKS hits `0` |
| **P0.2** Real Keycloak RS256 `alice` token + spoofed `X-Tenant: evil-admin` (2 reqs keep-alive) | `200/200`, `X-User-Id` = exact `alice` `sub`, spoofed `X-Tenant` stripped, `Authorization` stripped (`hide_credentials`), JWKS hits `0` | `200/200`, `X-User-Id` = exact `alice` `sub`, spoofed `X-Tenant` stripped, `Authorization` forwarded (`Authorization` not stripped), JWKS hits `0` |
| **P0.3** Cookie (`sid=<tok>`) & Query (`?foo=1&access_token=<tok>&bar=2`) `hide_credentials` | Cookie `200` (upstream `Cookie: other=1`, `X-Tenant: acme`); Query `200` (upstream URI `/api/v1/alt?foo=1&bar=2`, `X-Tenant: acme`) | N/S (`openid-connect` `bearer_only` reads `Authorization`/`X-Access-Token` headers only) |
| **P0.4** HS256 hardening (`crit` header extension & `"nbf": null` on valid-signature JWTs) | Valid HS256 `200` (`Authorization` stripped); `crit` header -> `401`; `"nbf": null` -> `401` (`Cache-Control: no-store`) | Valid HS256 `200` (`Authorization` stripped); `crit` header -> `200`; `"nbf": null` -> `200` (no `Cache-Control`) |
| **P0.5** Invalid RS256 signature (`GET /api/v1/items`) | `401`, `WWW-Authenticate: Bearer error="invalid_token"`, `Cache-Control: no-store`, JWKS hits `0` | `401`, `WWW-Authenticate` with `error="invalid_token"`, no `Cache-Control`, JWKS hits `0` |

**Sources of Measurement Variance / Error (Pass 0):**
- **Anti-Spoofing & Credential Stripping (`P0.2`, `P0.3`)**: Both Aurora Edge (`jwt_auth` external `keycloak` ETP) and APISIX `3.21.0` (`openid-connect` `use_jwks: true`) verified the real Keycloak `26.0.7` RS256 `alice` token with `0` steady-state JWKS HTTP fetches, injected `alice`'s exact `sub` UUID into `X-User-Id`, and stripped the client-spoofed `X-Tenant: evil-admin` header when `"tenant"` was absent from the JWT on both request #1 and keep-alive request #2. Aurora physically removed `Authorization` upstream (`hide_credentials: true`), and extracted/stripped real RS256 credentials from `Cookie: other=1; sid=<tok>` (`Cookie: other=1` forwarded) and `?foo=1&access_token=<tok>&bar=2` (`/api/v1/alt?foo=1&bar=2` forwarded). APISIX `openid-connect` forwarded `Authorization` unchanged upstream and does not support Cookie or Query extraction in `bearer_only` mode.
- **RFC 7515/7519 Hardening & Rejection Headers (`P0.1`, `P0.4`, `P0.5`)**: On valid-signature HS256 JWTs, Aurora rejected both unsupported `crit: ["x-unsupported-ext"]` headers (`401`) and `"nbf": null` claims (`401`), and emitted `Cache-Control: no-store` plus RFC 6750 `WWW-Authenticate` (`Bearer realm="aurora"` on missing token, `Bearer error="invalid_token"` on invalid signature/claims) across all `401` rejections. APISIX `jwt-auth` stripped `Authorization` on valid HS256 tokens, accepted both `crit: ["x-unsupported-ext"]` (`200`) and `"nbf": null` (`200`), and APISIX omitted `Cache-Control: no-store` on all `401` responses.

---

## 3. Phase 1 — Baseline Raw Proxy (`GET /api/v1/items` -> `:8081`, Auth Disabled)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) proxied directly to Primary `:8081` with JWT authentication disabled (`0` Keycloak JWKS hits, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`jwt_auth` off) | Vanilla NGINX `1.31.10` | Apache APISIX `3.21.0` (auth off) |
|---|---:|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median)** | | | |
| Throughput (`req/s`) | **53,135.5** | **52,144.5** | **42,589.9** |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.55 MiB/s (0.063 Gbps) | 7.46 MiB/s (0.063 Gbps) | 6.70 MiB/s (0.056 Gbps) |
| Latency P50 (`ms`) | 9.40 | 9.56 | 11.84 |
| Latency P90 (`ms`) | 12.30 | 12.56 | 15.03 |
| Latency P99 (`ms`) | 15.53 | 16.07 | 18.79 |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | | |
| Process RSS (`MiB`) | 66.2 | 54.8 | 235.3 |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 67,110 / 200 | 67,330 / 0 | 93,990 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 11.6% / 26.3% / 18.4% | 10.2% / 27.5% / 18.6% | 31.5% / 30.5% / 15.6% |
| KVM Host CPU Steal (`%st`) | 12.59% | 12.81% | 12.55% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.00 | 0.00 / 2.00 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | | |
| `cycles / req` | 123,649.0 | 117,679.2 | 223,463.0 |
| `instructions / req` | 66,500.7 | 63,362.7 | 117,638.6 |
| `user / kernel` insns/req | 18,020 / 50,233 | 14,964 / 50,308 | 60,687 / 54,073 |
| `IPC` (`insn / cycle`) | 0.538 | 0.538 | 0.526 |
| Kernel Cycles Share (`cycles:k %`) | 80.49% | 82.50% | 56.32% |
| Branch Miss Rate (`%`) | 1.40% | 1.24% | 1.41% |
| L1-dcache Load Miss Rate (`%`) | 10.73% | 10.72% | 13.75% |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | | |
| `raw_syscalls / req` | 4.83 | 5.00 | 4.57 |
| `epoll_wait / req` | 0.33 | 0.33 | 0.06 |
| `read / recv* / req` | 1.79 | 1.87 | 1.79 |
| `write* / send* / req` | 1.80 | 1.87 | 1.79 |
| `futex` syscalls (`6s`) | 0 | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 74 | 0 |
| `irq:softirq_entry / req` | 1.12 | 1.15 | 1.57 |

**Sources of Measurement Variance / Error (Phase 1):**
- **Guest KVM CPU Steal (`%st`)**: Because `velda-gw` (`4` vCPUs) and `velda-obs` (`4` vCPUs) share a 6-core/12-thread host CPU, Pass 1 guest `%st` measured `12.59%` on Aurora (`53,135.5 RPS`), `12.81%` on Vanilla NGINX (`52,144.5 RPS`), and `12.55%` on APISIX (`42,589.9 RPS`).
- **Idle Keycloak Background State**: Real Keycloak `26.0.7` remained running idle on `velda-obs` during P1 (`0` JWKS/discovery hits) so host memory and VM background conditions remained uniform across Phases 1–5.

---

## 4. Phase 2 — Internal HS256 Warm Cache Hit (`64` Rotating `229 B` HS256 JWTs)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` valid HS256 JWTs (`229 B` each) with `hide_credentials: true` on both gateways and `claims_to_headers` (`sub` -> `x-user-id`, `tenant` -> `x-tenant`) active on Aurora (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`mode="internal"`, HS256) | Apache APISIX `3.21.0` (`jwt-auth`, HS256) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **51,410.8** (-3.2%) | **23,695.3** (-44.4%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.31 MiB/s (0.061 Gbps) | 3.73 MiB/s (0.031 Gbps) |
| Latency P50 (`ms`) | 9.67 (+2.9%) | 20.93 (+76.8%) |
| Latency P90 (`ms`) | 12.77 (+3.8%) | 26.71 (+77.7%) |
| Latency P99 (`ms`) | 16.61 (+7.0%) | 33.79 (+79.8%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 80.4 (+21.4%) | 242.9 (+3.2%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 71,960 / 220 | 96,090 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 14.3% / 26.9% / 18.2% | 53.3% / 17.1% / 12.8% |
| KVM Host CPU Steal (`%st`) | 12.69% | 8.61% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.01 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 128,621.7 (+4.0%) | 447,492.8 (+100.3%) |
| `instructions / req` | 74,742.7 (+12.4%) | 247,878.3 (+110.7%) |
| `user / kernel` insns/req | 26,865 / 48,660 | 171,036 / 59,223 |
| `IPC` (`insn / cycle`) | 0.581 | 0.554 |
| Kernel Cycles Share (`cycles:k %`) | 76.15% (-4.34 pp) | 37.17% (-19.15 pp) |
| Branch Miss Rate (`%`) | 1.20% (-0.20 pp) | 1.91% (+0.50 pp) |
| L1-dcache Load Miss Rate (`%`) | 10.19% (-0.54 pp) | 12.67% (-1.08 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 4.74 (-1.7%) | 4.50 (-1.6%) |
| `epoll_wait / req` | 0.28 | 0.03 |
| `read / recv* / req` | 1.78 | 1.74 |
| `write* / send* / req` | 1.78 | 1.74 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 0 | 237 |
| `irq:softirq_entry / req` | 1.14 | 2.26 |

**Sources of Measurement Variance / Error (Phase 2):**
- **Per-Worker Lock-Free Seqlock Cache vs Per-Request Lua HS256 Verification**: Aurora's `jwt_auth` (`mode: "internal"`, `cache_ttl_secs: 300`) verified each of the `64` HS256 tokens once per worker during warmup and served steady-state hits from its lock-free 4-way set-associative seqlock cache (`51,410.8 RPS`, `-3.2%` vs P1, `P99 = 16.61 ms`, `74,742.7 insns/req`, `futex = 0`, RSS `80.4 MiB`) while stripping `Authorization` and injecting `x-user-id` and `x-tenant`. APISIX's `jwt-auth` does not cache verified HS256 verdicts and executes Lua base64url decode, JSON parse, consumer lookup, and OpenSSL HMAC-SHA256 verification per request, saturating all `4` vCPUs (`96,090 ms` over `24s`) at `23,695.3 RPS` (`-44.4%` vs P1, `P99 = 33.79 ms`, `247,878.3 insns/req`, RSS `242.9 MiB`).
- **Config Parity Note & Guest Steal**: Aurora additionally performed `claims_to_headers` projection (`sub`, `tenant`) on every P2 request, which APISIX's `jwt-auth` does not support natively. Pass 1 guest `%st` measured `12.69%` (Aurora) and `8.61%` (APISIX).

---

## 5. Phase 3 — External Real Keycloak `26.0.7` RS256 JWKS Warm Cache Hit (`64` Real RS256 Tokens)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` distinct real Keycloak `26.0.7` RS256 access tokens (`1,285 B` each), projecting `sub` -> `X-User-Id` and `tenant` -> `X-Tenant` (`hide_credentials: true` on Aurora). Both gateways synced Keycloak's JWKS before steady-state measurement, recording **`0` steady-state JWKS HTTP fetches** across `3 x 8s` (`0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`mode="external"`, Keycloak JWKS) | Apache APISIX `3.21.0` (`openid-connect`, JWKS) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **49,254.5** (-7.3%) | **7,292.8** (-82.9%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 7.00 MiB/s (0.059 Gbps) | 1.15 MiB/s (0.010 Gbps) |
| Latency P50 (`ms`) | 10.08 (+7.2%) | 66.21 (+459.2%) |
| Latency P90 (`ms`) | 13.39 (+8.9%) | 89.61 (+496.2%) |
| Latency P99 (`ms`) | 17.54 (+12.9%) | 706.26 (+3658.7%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 131.6 (+98.8%) | 278.2 (+18.2%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 81,330 / 260 | 96,360 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 19.6% / 30.1% / 17.3% | 73.3% / 6.2% / 7.9% |
| KVM Host CPU Steal (`%st`) | 13.07% | 4.61% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.02 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 157,496.4 (+27.4%) | 1,572,765.4 (+603.8%) |
| `instructions / req` | 101,303.2 (+52.3%) | 1,723,225.0 (+1364.8%) |
| `user / kernel` insns/req | 47,396 / 53,344 | 1,439,256 / 93,955 |
| `IPC` (`insn / cycle`) | 0.643 | 1.096 |
| Kernel Cycles Share (`cycles:k %`) | 69.32% (-11.17 pp) | 17.15% (-39.18 pp) |
| Branch Miss Rate (`%`) | 0.92% (-0.48 pp) | 1.20% (-0.21 pp) |
| L1-dcache Load Miss Rate (`%`) | 9.26% (-1.47 pp) | 3.55% (-10.19 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 6.46 (+33.8%) | 6.41 (+40.2%) |
| `epoll_wait / req` | 0.19 | 0.03 |
| `read / recv* / req` | 2.68 | 2.65 |
| `write* / send* / req` | 1.79 | 1.76 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 8 | 9 |
| `irq:softirq_entry / req` | 1.16 | 4.66 |

| Metric | Aurora Edge (`mode="external"`, Keycloak JWKS) | Apache APISIX `3.21.0` (`openid-connect`, JWKS) |
|---|---:|---:|
| **Real Keycloak `26.0.7` JWKS Telemetry (`velda-obs:8090`, `:9000/metrics` & `/proc` Delta over `3 x 8s`)** | | |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,188,715 | 176,351 |
| Steady-State JWKS `GET /certs` `200 OK` Fetches | 0 | 0 |
| Steady-State OIDC Discovery `GET` Fetches | 0 | 0 |
| Keycloak JWKS Server Errors (`non-200`) | 0 | 0 |
| Keycloak JVM Process CPU (`ms`, `3 x 8s`) | 110 | 130 |
| Keycloak JVM Process RSS (`MiB`) | 740.8 | 585.9 |

**Sources of Measurement Variance / Error (Phase 3):**
- **Zero Steady-State JWKS Traffic & Cache Architecture**: Keycloak `:9000/metrics` confirmed `0` `/certs` JWKS fetches and `0` OIDC discovery fetches during Pass 1 for both Aurora (`1,188,715` requests) and APISIX (`176,351` requests). Aurora served warm RS256 hits from its lock-free per-worker seqlock cache (`49,254.5 RPS`, `-7.3%` vs P1, `P99 = 17.54 ms`, `101,303.2 insns/req`, `futex = 0`), adding `34,803` insns/req over P1 (including parsing the `1,285 B` Bearer header, keyed SipHash-2-4-128, seqlock claim read, claim injection, and physical `Authorization` removal).
- **APISIX `openid-connect` `use_jwks` Behavior**: Even with `jwks: 4m`, `discovery: 4m`, and `custom_lua_shared_dict: jwt_verification: 64m` configured and `jwt_verification_cache_ignore: false`, APISIX `openid-connect` measured `7,292.8 RPS` (`-82.9%` vs P1, `P99 = 706.26 ms`, `1,723,225.0 insns/req`, saturating all `4` vCPUs at `96,360 ms` over `24s`), matching its uncached P4 instruction profile (`1,726,944.8 insns/req`) because `openid-connect.lua` invokes `openidc.bearer_jwt_verify` with a fresh `opts` table and per-request Lua/OpenSSL verification overhead accounts for the majority of CPU time on `1,285 B` RS256 tokens.
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `13.07%` (Aurora) and `4.61%` (APISIX).

---

## 6. Phase 4 — External Real Keycloak `26.0.7` RS256 Cold / Uncached Verification

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating the same `64` real Keycloak `26.0.7` RS256 access tokens (`1,285 B` each, 2048-bit RSA) with positive token caching explicitly disabled (`cache_ttl_secs: 0` on Aurora; `jwt_verification_cache_ignore: true` on APISIX) so `100%` of requests execute full cryptographic RS256 signature verification, JOSE/claim parsing, issuer/exp validation, and `claims_to_headers` projection against the locally synced Keycloak JWKS (`0` steady-state JWKS fetches, `0` socket errors, `0` non-2xx/3xx).

| Metric | Aurora Edge (`cache_ttl_secs: 0`, `ring` RS256) | Apache APISIX `3.21.0` (`openid-connect`, uncached RS256) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **32,324.0** (-39.2%) | **7,154.8** (-83.2%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 4.59 MiB/s (0.039 Gbps) | 1.13 MiB/s (0.009 Gbps) |
| Latency P50 (`ms`) | 15.67 (+66.7%) | 67.61 (+471.0%) |
| Latency P90 (`ms`) | 18.93 (+53.9%) | 91.57 (+509.2%) |
| Latency P99 (`ms`) | 22.56 (+45.3%) | 787.91 (+4093.2%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 0 | 0 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 109.2 (+64.9%) | 273.7 (+16.3%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 95,900 / 220 | 96,400 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 43.8% / 23.1% / 15.0% | 74.3% / 6.2% / 8.3% |
| KVM Host CPU Steal (`%st`) | 10.84% | 4.61% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 2.01 | 0.00 / 2.02 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 309,989.6 (+150.7%) | 1,593,017.7 (+612.9%) |
| `instructions / req` | 325,102.2 (+388.9%) | 1,726,944.8 (+1368.0%) |
| `user / kernel` insns/req | 240,992 / 58,758 | 1,444,637 / 94,471 |
| `IPC` (`insn / cycle`) | 1.049 | 1.084 |
| Kernel Cycles Share (`cycles:k %`) | 43.99% (-36.49 pp) | 17.45% (-38.87 pp) |
| Branch Miss Rate (`%`) | 0.83% (-0.56 pp) | 1.24% (-0.17 pp) |
| L1-dcache Load Miss Rate (`%`) | 3.32% (-7.42 pp) | 3.61% (-10.14 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 6.40 (+32.5%) | 6.50 (+42.2%) |
| `epoll_wait / req` | 0.05 | 0.03 |
| `read / recv* / req` | 2.71 | 2.68 |
| `write* / send* / req` | 1.81 | 1.78 |
| `futex` syscalls (`6s`) | 0 | 0 |
| `mmap/munmap/brk` (`6s`) | 1 | 14 |
| `irq:softirq_entry / req` | 1.95 | 5.01 |

| Metric | Aurora Edge (`cache_ttl_secs: 0`, `ring` RS256) | Apache APISIX `3.21.0` (`openid-connect`, uncached RS256) |
|---|---:|---:|
| **Real Keycloak `26.0.7` JWKS Telemetry (`velda-obs:8090`, `:9000/metrics` & `/proc` Delta over `3 x 8s`)** | | |
| Primary Dataplane Requests Completed (`3 x 8s`) | 783,612 | 173,990 |
| Steady-State JWKS `GET /certs` `200 OK` Fetches | 0 | 0 |
| Steady-State OIDC Discovery `GET` Fetches | 0 | 0 |
| Keycloak JWKS Server Errors (`non-200`) | 0 | 0 |
| Keycloak JVM Process CPU (`ms`, `3 x 8s`) | 80 | 90 |
| Keycloak JVM Process RSS (`MiB`) | 745.1 | 615.3 |

**Sources of Measurement Variance / Error (Phase 4):**
- **Pure `ring` RS256 + Zero-DOM Claim Streaming vs LuaJIT/OpenSSL**: With caching disabled (`0` steady-state JWKS fetches on both), Aurora executed stack-decoded base64url, `ring` RSA-2048 PKCS#1 v1.5 SHA-256 verification, and single-pass streaming JSON claim extraction at `32,324.0 RPS` (`-39.2%` vs P1, `P50 = 15.67 ms`, `P99 = 22.56 ms`, `325,102.2 insns/req`, `futex = 0`, RSS `109.2 MiB`), saturating all `4` vCPUs (`95,900 ms` over `24s`). APISIX sustained `7,154.8 RPS` (`-83.2%` vs P1, `P50 = 67.61 ms`, `P99 = 787.91 ms`, `1,726,944.8 insns/req`, RSS `273.7 MiB`).
- **Per-Request Cryptographic Cost Delta**: Compared to Aurora's warm cache hit in P3 (`101,303.2 insns/req`), uncached RS256 verification in P4 added `223,799` instructions/req (predominantly user-space `ring` RSA-2048 modular exponentiation + SHA-256 + streaming JSON claim parse, raising user insns/req from `47,396` to `240,992`).
- **Guest KVM CPU Steal (`%st`)**: Pass 1 guest `%st` measured `10.84%` (Aurora) and `4.61%` (APISIX).

---

## 7. Phase 5 — Invalid RS256 Token Flood (`64` Tampered-Signature Tokens -> `401`)

Workload: `GET /api/v1/items` (`wrk -t4 -c512 --timeout 5s`) rotating `64` tampered-signature RS256 tokens carrying the real Keycloak `kid` (`100%` `401 Unauthorized` responses, `0` socket errors, `0` upstream `:8081` requests, `0` steady-state Keycloak JWKS fetches).

| Metric | Aurora Edge (negative cache, `401`) | Apache APISIX `3.21.0` (`openid-connect`, `401`) |
|---|---:|---:|
| **1. Primary Dataplane Throughput & Latency (`:8080`, 3 x `8s` Median, vs P1 Raw)** | | |
| Throughput (`req/s`) | **75,748.6** (+42.6%) | **9,140.3** (-78.5%) |
| Wire Transfer (`MiB/s` / `Gbps`) | 22.32 MiB/s (0.187 Gbps) | 4.93 MiB/s (0.041 Gbps) |
| Latency P50 (`ms`) | 6.65 (-29.3%) | 52.83 (+346.2%) |
| Latency P90 (`ms`) | 8.88 (-27.8%) | 76.17 (+406.8%) |
| Latency P99 (`ms`) | 11.20 (-27.9%) | 1530.00 (+8042.6%) |
| Non-2xx / 3xx Responses (`3 x 8s`) | 1,822,144 | 219,863 |
| Socket Errors (`3 x 8s`) | 0 | 0 |
| **2. Memory Footprint, Host CPU & `tc netem` (`Pass 1`, `/proc`)** | | |
| Process RSS (`MiB`) | 81.6 (+23.2%) | 265.1 (+12.6%) |
| Frontline / Shadow Thread CPU (`ms`, `3 x 8s`) | 66,100 / 240 | 96,780 / 0 |
| Guest CPU User / Sys / SoftIRQ (`%`) | 17.6% / 21.9% / 16.6% | 79.9% / 3.6% / 4.9% |
| KVM Host CPU Steal (`%st`) | 10.79% | 2.88% |
| VFS `/proc/io` `syscr / syscw` per req | 0.00 / 1.00 | 0.00 / 1.01 |
| `tc netem 20:` / `40:` Dropped Pkts (`3 x 8s`) | 0 / 0 | 0 / 0 |
| **3. Hardware PMU Microarchitecture (`Pass 2`, `8s` Isolated)** | | |
| `cycles / req` | 78,314.7 (-36.7%) | 1,317,450.8 (+489.6%) |
| `instructions / req` | 65,919.5 (-0.9%) | 1,682,877.3 (+1330.5%) |
| `user / kernel` insns/req | 36,517 / 27,696 | 1,446,508 / 47,818 |
| `IPC` (`insn / cycle`) | 0.842 | 1.277 |
| Kernel Cycles Share (`cycles:k %`) | 64.66% (-15.83 pp) | 10.46% (-45.86 pp) |
| Branch Miss Rate (`%`) | 0.66% (-0.74 pp) | 0.92% (-0.48 pp) |
| L1-dcache Load Miss Rate (`%`) | 8.10% (-2.63 pp) | 3.00% (-10.74 pp) |
| **4. Kernel Syscalls & SoftIRQ Tracepoints (`Pass 3`, `6s` Isolated)** | | |
| `raw_syscalls / req` | 3.78 (-21.7%) | 3.95 (-13.7%) |
| `epoll_wait / req` | 0.25 | 0.02 |
| `read / recv* / req` | 1.76 | 1.87 |
| `write* / send* / req` | 0.88 | 0.94 |
| `futex` syscalls (`6s`) | 0 | 2 |
| `mmap/munmap/brk` (`6s`) | 520 | 7 |
| `irq:softirq_entry / req` | 0.72 | 3.17 |

| Metric | Aurora Edge (negative cache, `401`) | Apache APISIX `3.21.0` (`openid-connect`, `401`) |
|---|---:|---:|
| **Real Keycloak `26.0.7` JWKS Telemetry (`velda-obs:8090`, `:9000/metrics` & `/proc` Delta over `3 x 8s`)** | | |
| Primary Dataplane Requests Completed (`3 x 8s`) | 1,822,144 | 219,863 |
| Steady-State JWKS `GET /certs` `200 OK` Fetches | 0 | 0 |
| Steady-State OIDC Discovery `GET` Fetches | 0 | 0 |
| Keycloak JWKS Server Errors (`non-200`) | 0 | 0 |
| Keycloak JVM Process CPU (`ms`, `3 x 8s`) | 90 | 60 |
| Keycloak JVM Process RSS (`MiB`) | 749.4 | 734.9 |

**Sources of Measurement Variance / Error (Phase 5):**
- **Negative-Cache Short-Circuit vs Repeated RS256 Rejection**: Aurora's per-worker negative cache (`10s` negative TTL bound to `table_version_tag`) absorbed repeated invalid tokens without re-running RSA-2048 verification, terminating `1,822,144` `401` rejections at the gateway at `75,748.6 RPS` (`+42.6%` vs P1 because `401` responses skip `:8081`, `P99 = 11.20 ms`, `65,919.5 insns/req`, `futex = 0`, `0` JWKS fetches). APISIX `openid-connect` does not negative-cache invalid RS256 signatures and re-executed full verification on every request, capping throughput at `9,140.3 RPS` (`-78.5%` vs P1, `P99 = 1530.00 ms`, `1,682,877.3 insns/req`, `futex = 2`).
- **Non-2xx Counter Accounting & Guest CPU Steal**: In `wrk`, HTTP `401 Unauthorized` responses are reported under `Non-2xx / 3xx Responses`; both gateways returned `100.00%` `401` (`1,822,144/1,822,144` Aurora, `219,863/219,863` APISIX) with `0` socket errors. Pass 1 guest `%st` measured `10.79%` (Aurora) and `2.88%` (APISIX).
