# API Key Authentication (`api_key_auth`)

High-throughput ingress API key authenticator supporting both zero-dependency static keys (`local`) and a unified 12-provider External Third-Party architecture (`external`), backed by 256-bit integer hashing and a share-nothing per-core Two-Tier SIMD cache.

```text
+-----------------------------------------------------------------------------------+
|                        api_key_auth EXECUTION OVERVIEW                            |
+-----------------------------------------------------------------------------------+
|  L7Request (HTTP/1.1, HTTP/2, HTTP/3, gRPC)                                       |
|     │                                                                             |
|     ├─► Extract raw secret (`header_name` [+ `strip_prefix`] | `query_param`)     |
|     ├─► Length guard (`1..=4096` bytes)                                           |
|     ├─► Hash to integer: `SHA-256(boot_salt || key)` -> `(fp: u128, tag7: u8)`    |
|     │                                                                             |
|     ▼  Fast Sync Hot Path (`try_on_upstream_request`, <10 ns cache hit)           |
|     ├── [Cache Hit]    ──► Inject `SharedInjectedHeaders` (+ hide_credentials)    |
|     ├── [Cache Stale]  ──► Inject + 1-shot Shadow revalidation (`external` only)  |
|     ├── [Cache Reject] ──► 401 Unauthorized (negative cache hit)                  |
|     └── [Cache Miss]                                                              |
|           ├── mode = "local"    ──► `[u64; 4]` `ContiguousKeyStore` (`ct_eq_u256`) |
|           └── mode = "external" ──► 64x64 `InFlightCoordinator` -> 12 ETP Backends|
+-----------------------------------------------------------------------------------+
```

## 1. What This Plugin Does

- Authenticates incoming HTTP (`1.1`, `2`, `3`) and gRPC requests on `HeaderStore` (and optional query string fallback) without performing hot-path string comparisons.
- Converts API keys to salted 128-bit integer fingerprints (`u128`) for L3/DRAM SIMD cache lookups, 256-bit integer words (`[u64; 4]`) for constant-time local verification (`ct_eq_u256`), and 64-byte lowercase SHA-256 hex digests for external storage lookups.
- Supports **two explicit modes**:
  - **`local`**: Compiles static keys at config sync/startup into a `k * 4096`-byte page-aligned open-addressed SHA-256 integer table with pre-hashed `SharedInjectedHeaders`.
  - **`external`**: Unifies 12 ETP storage backends behind a per-core cache (`Hot L3 + Cold DRAM`), `Stale-While-Revalidate` background refresh on Shadow workers, and `64 x 64` sharded single-flight coalescing (`InFlightCoordinator`).
- Enforces per-key `expires_at`, overwrites any client-spoofed tenant/plan headers using `insert_prehashed`, and optionally strips inbound credentials via `hide_credentials`.

## 2. Where It Sits in Aurora Edge

- **Execution Phase**: `ingress` (runs after routing, strictly on routes where `api_key_auth` is attached).
- **Frontline Serving Workers (`aurora-worker-{id}`)**: Execute `try_on_upstream_request` cleanly with zero `.await` and zero string comparisons on cache hits; escalate only uncached `external` misses to `on_upstream_request_async`.
- **Shadow Logistics Workers (`aurora-shadow-{id}`)**: Execute asynchronous one-shot `api_key_revalidate` tasks via `try_dispatch_shadow` when cached positive entries enter their pre-expiry stale window.
- **Pipeline Ordering**: Place CORS/IP filtering (`ingress`) before authentication, and place `api_key_auth` before downstream plugins consuming injected identity headers (such as `api_metering` or `rate_limit`).

## 3. Requirements & Prerequisites

- `local` mode:
  - At least 1 valid key entry (`1..=4096` bytes) in `plugins.json`. Must **not** specify `etp_id`.
- `external` mode:
  - `etp_id` referencing an instance configured in `etp.json` using one of the **12 supported storage ETP kinds**:
    - **RESP / In-Memory KV**: `redis`, `valkey`, `dragonfly`, `aws_elasticache`, `gcp_memorystore`
    - **Serverless / Managed KV**: `upstash`, `dynamodb`
    - **Relational SQL**: `postgres`, `mysql`
    - **Secret & Object Stores**: `vault`, `aws_secrets_manager`, `s3`
  - External records must store a JSON object keyed by lowercase `SHA-256(api_key)` hex (`64` chars).

## 4. Quick Start Configuration

### Local Static Mode
```json
{
  "id": "api_key_auth",
  "config": {
    "mode": "local",
    "header_name": "authorization",
    "strip_prefix": "Bearer ",
    "query_param": "api_key",
    "hide_credentials": true,
    "cache_ttl_secs": 300,
    "negative_ttl_secs": 30,
    "keys": [
      {
        "key": "sk-live-acme-991823",
        "expires_at": 0,
        "inject_headers": {
          "x-tenant-id": "acme",
          "x-plan": "enterprise"
        }
      }
    ]
  }
}
```

### External Single-Flight Mode (`redis`, `vault`, `postgres`, etc.)
```json
{
  "id": "api_key_auth",
  "config": {
    "mode": "external",
    "etp_id": "redis-auth",
    "header_name": "x-api-key",
    "hide_credentials": true,
    "cache_ttl_secs": 300,
    "negative_ttl_secs": 30,
    "key_prefix": "velda:api_keys",
    "request_timeout_ms": 2000,
    "fallback_behavior": "reject"
  }
}
```

## 5. Documentation Directory

- [RUNBOOK.md](./RUNBOOK.md): Configuration parameter table, external backend schema contracts, observability signals, and incident triage.
- [ARCHITECTURE.md](./ARCHITECTURE.md): Integer key layout, two-tier SIMD cache geometry, mathematical collision/anti-spray proofs, and single-flight mechanics.
- [BENCHMARK.md](./BENCHMARK.md): Release `x86-64-v3` assembly audit and empirical dual-VM KVM latency/throughput measurements.
- [TEST.md](./TEST.md): Verified Rust test suite covering `aurora-plugin::ingress::api_key_auth` and `aurora-control-worker` ETP validation.
