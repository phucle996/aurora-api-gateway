# Ingress `api_metering` Plugin

Phase 1 ingress plugin (`PreUpstreamPlugin`, `NGX_HTTP_ACCESS_PHASE`) for multi-tenant hierarchical API metering, quota enforcement, and prepaid micro-credit accounting.

## Execution Model

```text
Request -> resolve_account_keys (SWAR, up to 3 levels: L0 -> L1 -> L2)
        -> resolve_tier (ASCII case-insensitive scan)
        -> ShardedMeteringState (2-phase check-then-commit)
             |-- Per-core LaneArena (64 lanes x 3 levels, local micro-leases)
             |-- Node-global ShardArena (64 shards, CLOCK eviction, per-account reconcile)
             '-> Background sync task (optional ETP SoT flush + final shutdown drain)
```

- **2-phase hierarchy**: Evaluates all present account hierarchy levels before committing any deduction so a rejected child never drains parent quotas.
- **Per-account reconciliation**: Sync updates refresh only reconciled accounts without invalidating unrelated cached leases across cores.
- **Eviction & shutdown safety**: Evicting a local lane record flushes uncommitted credit deltas into its node shard; graceful shutdown executes a final SoT drain pass before exit.
- **Double-charge protection**: Pre-write transport failures revert in-flight deltas for retry; post-write network/timeout failures clear in-flight deltas as ambiguous instead of replaying mutations that may already be committed.
- **Time source**: Reads `req.state.ingress_time_nanos` for `fixed_window`, `sliding_window`, and `token_bucket` without per-request `Instant::now()` syscalls.
- **Headers**:
  - Allowed: injects `x-metering-tier`, `x-metering-remaining`, `x-metering-window`, `x-metering-balance` (and `x-metering-overage: true` in `passthrough` overage).
  - Rejected (`400`, `402`, `429`): returns JSON with `Cache-Control: no-store`, `Content-Type: application/json; charset=utf-8`, `Content-Length`, and `Retry-After` / `x-metering-*` metadata where applicable.

## Configuration

Validated strictly via `validate_api_metering_config` (`#[serde(deny_unknown_fields)]`).

| Field | Default | Description |
|---|---:|---|
| `account_headers` | `["x-tenant-id", "x-org-id", "x-account-id"]` | Non-empty ordered hierarchy headers (`account_header` singular string also accepted, mutually exclusive) |
| `tier_header` | `"x-plan-tier"` | Request header selecting tier |
| `default_tier` | `"free"` | Fallback tier when `tier_header` is absent or unmatched |
| `initial_balance_micro_credits` | `0` | Initial prepaid credit balance per account ($1 = 10^6$ micro-credits) |
| `tiers` | `free`, `pro`, `enterprise` | Map of tier configs (`windows` up to 4, `cost_per_req_micro_credits`, `exhausted_action`, `grace_enabled`, `grace_requests`) |
| `etp_id` | `null` | Attached SoT ETP ID (`null` = node-local only, `task_weight = 0`) |
| `sync_interval_ms` | `1000` | Background flush interval (`1..=60000`) |
| `key_prefix` | `"aurora"` | Key namespace prefix (non-empty, no ASCII control bytes) |
| `task_weight` | `35` (when `etp_id` set) | Scheduler weight (`1..=100` when `etp_id` is set, forced `0` otherwise) |

- **Window `algorithm`**: `sliding_window` (`sliding`), `fixed_window` (`fixed`), `token_bucket` (`token`); `window_seconds >= 1`.
- **Tier `exhausted_action`**: `reject_402` (`402`, `payment_required`), `reject_429` (`429`, `too_many_requests`), `passthrough` (`allow`, `overage`).

### Supported SoT ETP Providers

- **RESP2** (`redis`, `valkey`, `dragonfly`, `aws_elasticache`, `gcp_memorystore`): chunked pipelined `HINCRBY` on `{prefix}:metering:consumed` (standalone + cluster CRC16 with `-MOVED`/`-ASK`).
- **Upstash** (`upstash`): HTTP/1.1 `POST /pipeline` (`HINCRBY`, bounded 512 KiB reader supporting `Content-Length` and `Transfer-Encoding: chunked`).
- **PostgreSQL** (`postgres`): single-RTT batched `UNNEST` CTE upsert into `aurora.aurora_api_metering`.
- **MySQL** (`mysql`): batched multi-row `INSERT ... ON DUPLICATE KEY UPDATE` + `WHERE k IN (...)` on `aurora.aurora_api_metering`.
- **DynamoDB** (`dynamodb`): `UpdateItem` (`ADD`) on table `aurora_api_metering` with persistent daily SigV4 `kSigning` cache.

## Layout

- [mod.rs](mod.rs) — Public exports.
- [config.rs](config.rs) — Strict serde schema, validation, and tier compilation.
- [store.rs](store.rs) — Contiguous `ShardArena` / `LevelArena`, quota window math, lease escrow, and `ShardedMeteringState`.
- [plugin.rs](plugin.rs) — SWAR key hashing, `ApiMeteringPlugin`, and ingress hot path.
- [sync.rs](sync.rs) — Unified background flush/reconcile/shutdown-drain loop.
- [providers/mod.rs](providers/mod.rs) — ETP validation, dispatch, bounded HTTP/1.1 reader, and per-backend clients (`resp.rs`, `upstash.rs`, `postgres.rs`, `mysql.rs`, `dynamodb.rs`).
- Benchmark report: [COMPARE.md](COMPARE.md)

## Verification

```bash
cargo test -p aurora-plugin api_metering
```
