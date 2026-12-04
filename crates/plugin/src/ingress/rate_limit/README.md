# Ingress `rate_limit` Plugin

Hierarchical, 3-tier ingress rate limiter designed for multi-worker NGINX deployments (`aurora-gateway`) and multi-node clusters.

## Architecture

```text
  Request (NGINX worker)
    │
    ▼
  [Tier 1] Per-Core L1 Micro-Quota Cache (TLS, 64 slots, 0 atomics, 0 locks)
    │  miss / exhausted
    ▼
  [Tier 2] Node-Global SHM Arena (MAP_SHARED | MAP_ANON, 16-way CLOCK sets, per-set spin-bit)
    │  NodeSingleton background sync (1 task/node when etp_id is set)
    ▼
  [Tier 3] Distributed SoT Provider (14 pluggable ETP backends)
```

- **Tier 1 (L1 Micro-Quota)**: Thread-local per-worker cache; hot hits decrement a plain integer with zero atomics or cross-core cache-line bouncing. Unused leased tokens are refunded to SHM on L1 eviction, and `dirty_delta` tracks actual consumed tokens without lease inflation.
- **Tier 2 (Node SHM)**: Allocated once in `aurora_master_init` (`MAP_SHARED | MAP_ANON`, Linux demand-paged — `0` RSS when unused) and inherited across `fork()`. All workers share one quota ceiling and one `sot_health` + `invalidate_gen` control word per plugin.
- **Tier 3 (Distributed SoT)**: A single `NodeSingleton` background task drains `dirty_delta`, upserts into the configured ETP, reconciles peer counts, and probes health for automatic recovery from `FAIL_OPEN` / `FAIL_CLOSED`.

## Linear Formulas

Given `burst_capacity` $C \ge 1$, `overdraft_percent` $p \in [0, 100]$, and worker count $W \ge 1$:

- **Linear Overdraft**:
  $$O = \left\lfloor \frac{C \cdot p}{100} \right\rfloor, \qquad C_{\text{eff}} = C + O$$
- **Linear Micro-Quota Batch**:
  $$B_{\max}(C, W) = \operatorname{clamp}\!\left(\left\lfloor \frac{C}{8 \cdot W} \right\rfloor,\; 1,\; 64\right)$$
  Given remaining SHM quota $A = C_{\text{eff}} - U_{\text{node}} - U_{\text{peer}}$:
  $$b = \begin{cases} 0 & A = 0 \\ \min\!\left(B_{\max},\; \max\!\left(1,\; \left\lfloor \dfrac{A}{2 \cdot W} \right\rfloor\right)\right) & A > 0 \end{cases}$$

Small quotas ($C < 8W$) stay exact ($b = 1$). Large quotas batch per core and shrink linearly back to `1` near exhaustion so total node consumption never exceeds $C_{\text{eff}}$.

## Keying & Security Invariants

- **`client_ip`**: Hashes the kernel socket peer IP (`req.state.client_ip: u128`, ABI v9) directly—never trusts spoofable `X-Forwarded-For` / `X-Real-Ip` unless explicitly listed in `key_headers`.
- **Cross-Node Consistency**: Local mode uses the master SHM CSPRNG `boot_salt` (HashDoS-safe and shared across all workers); distributed mode (`etp_id: Some(_)`) derives a deterministic salt from `key_prefix` so every worker and cluster node hits the exact same SoT key.
- **Hierarchical Anti-Drain**: Multi-tier keys (`[tenant, tenant|api_key, ...]`) fast-check L1 exhaustion across all tiers and evaluate narrowest-to-broadest so a rate-limited IP cannot drain a tenant's outer quota.
- **Response Headers**: On `429`, sets `Retry-After`, `X-RateLimit-Limit`, and `X-RateLimit-Remaining: 0` via bypass headers. Clean passing requests (`Action::Continue`) do not pollute upstream request headers.

## Configuration

| Field | Default | Description |
|---|---:|---|
| `algorithm` | `token_bucket` | `token_bucket`, `sliding_window`, or `fixed_window` |
| `rate_per_second` | `1000` | Sustained refill rate ($\ge 1$) |
| `burst_capacity` | `1000` | Hard per-key burst capacity ($\ge 1$) |
| `overdraft_percent` | `5` | Linear overdraft grace percentage (`0..=100`) |
| `key_strategy` | `priority` | `client_ip`, `header`, `route`, `priority`, `composite`, `hierarchical` |
| `key_headers` | `[]` | Ordered sources (`client_ip`, `route`, or HTTP header names; up to 4 tiers in `hierarchical`) |
| `etp_id` | `null` | Attached SoT ETP ID (`null` = local SHM only, `task_weight = 0`) |
| `fallback_behavior` | `memory` | On SoT failure: `memory`, `allow`, or `deny` (auto-recovers via health probe) |
| `key_prefix` | `"velda:rl:"` | Key namespace in SoT storage |
| `sync_interval_ms` | `200` | Background SoT sync interval (`10..=60000`) |
| `max_entries` | `65536` | Local fallback arena capacity (`64..=4194304`) |
| `task_weight` | `20` | Coordinator scheduling weight (`0..=100`, forced `0` when `etp_id` is `null`) |

### Supported Distributed SoT Providers (`etp_id`)

`redis`, `valkey`, `dragonfly`, `aws_elasticache`, `gcp_memorystore`, `upstash`, `memcached`, `nats`, `postgres`, `mysql`, `dynamodb`, `clickhouse`, `elasticsearch`, `s3`.

## Module Layout

- [mod.rs](mod.rs) — `RateLimitConfig`, validation, `RateLimitPlugin`, `PreUpstreamPlugin` hot path.
- [key.rs](key.rs) — Pre-hashed `HeaderKey` / binary `client_ip` extractor and SWAR keyed hash.
- [quota.rs](quota.rs) — Pure fixed-point `TokenBucket`, `SlidingWindow`, `FixedWindow`, linear overdraft, and dynamic micro-lease formulas.
- [store.rs](store.rs) — Tier 1 TLS L1 cache and Tier 2 `MAP_SHARED` `SharedRateLimitPool`.
- [sync.rs](sync.rs) — Unified `NodeSingleton` SoT sync loop and health-recovery probe.
- [providers/](providers/mod.rs) — ETP validation, shared HTTP/1.1 & SigV4 primitives, unified RESP2 engine (`resp.rs`), and per-backend wire clients.

## Benchmarks

- [COMPARE.md](COMPARE.md) — Dual-KVM `tc netem` empirical comparison against Apache APISIX `3.21.0`, Kong `3.16.0.4`, and HAProxy `3.4.9` (local hot-key, 10k high-cardinality, flood fast-reject, and distributed Redis SoT).
