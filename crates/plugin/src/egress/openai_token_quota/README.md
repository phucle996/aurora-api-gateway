# Egress `openai_token_quota` Plugin

Zero-allocation, shared-arena egress plugin that meters LLM prompt, completion, total, and cached tokens from OpenAI-compatible, Anthropic, and Gemini responses and leases micro-quotas asynchronously in distributed mode.

## Architecture

```text
  Upstream L7Response (STAGE_BODY)
    │
    ▼
  [1] JSON-String-Aware Tail Scanner (last <= 16 KiB, ignores quoted content)
    │  None -> x-ai-metering-status: no_usage_found
    ▼
  [2] Hierarchical Consumer Key (\x1f separator, 128-bit overflow hash tag)
    │
    ▼
  [3] SharedUsageArena (4096B-aligned contiguous 128B slots, 2-level dirty bitmap)
    │  Distributed mode (rem <= watermark & cooldown elapsed) -> Notify
    ▼
  [4] Unified Shadow Sync (9 SoT ETP backends, exhausted cooldown)
```

- **Hot Path (`on_response`)**: Skips empty-body `STAGE_HEAD` invocations cleanly, scans at most the last 16 KiB with full JSON string/escape tracking (immune to prompt-injected `"usage"` text inside assistant content), deducts clamped `total_tokens` in `SharedUsageArena`, and emits `x-ai-{prompt,completion,total,cached}-tokens` plus `x-ai-metering-status`.
- **Contiguous Arena**: Page-aligned 128-byte slots (`2` cache lines) with lock-free init-before-publish (`HASH_LOCKED` + seqlock `slot_gen`) and a 2-level dirty bitmap so background sync visits only dirty slots instead of scanning up to 1M slots.
- **Distributed SoT Sync**: Single cooperative sync loop over `aurora:plugin:<plugin_id>:<consumer_key>` (or `<key_prefix>:plugin:<plugin_id>:<consumer_key>`) with exhausted-slot cooldown so depleted accounts do not hammer the backing store.

## Configuration

| Field | Default | Description |
|---|---:|---|
| `mode` | `"local"` | `"local"` (RAM-only) or `"distributed"` (background micro-quota leasing via ETP) |
| `consumer_id_headers` | *(required)* | Ordered request header names joined by `\x1f` to identify consumers |
| `ledger_slots` | `4096` | Power-of-2 slot count (`64..=1048576`, `128 B` per slot) |
| `local_default_quota` | `0` | Initial token quota per slot in `"local"` mode (`0` = pure counter) |
| `etp_id` | `null` | Attached SoT ETP ID (required when `mode == "distributed"`) |
| `micro_quota_batch` | `5000` | Tokens leased per refill batch (`>= 1`) |
| `batch_users` | `64` | Maximum consumers per backend batch (`1..=512`) |
| `refill_watermark` | `1000` | Local remaining threshold triggering background refill |
| `sync_interval_ms` | `500` | Background sweep interval in milliseconds (`>= 50`) |
| `shadow_weight` | `25` | Background task scheduling weight (`1..=100`) |

### Supported Distributed SoT ETPs (`etp_id`)

- **RESP2 (`DECRBY` + compensating `INCRBY`)**: `redis`, `valkey`, `dragonfly`, `aws_elasticache`, `gcp_memorystore`
- **HTTP REST**: `upstash` (`/pipeline`), `dynamodb` (SigV4 `UpdateItem` on table `aurora_openai_token_quota`)
- **SQL**: `postgres` (pipelined Extended Query CTE on `aurora.aurora_openai_token_quota`), `mysql` (batched `FOR UPDATE` + `CASE` update on `aurora.aurora_openai_token_quota`)

## Emitted Response Headers

| Header | Condition | Value |
|---|---|---|
| `x-ai-prompt-tokens` | Usage found | Prompt/input token count |
| `x-ai-completion-tokens` | Usage found | Completion/output token count |
| `x-ai-total-tokens` | Usage found | Total token count |
| `x-ai-cached-tokens` | Usage found | Cached prompt token count (`"0"` when zero) |
| `x-ai-metering-status` | Non-empty body | `"success"`, `"quota_exhausted"`, or `"no_usage_found"` |

## Module Layout

- [mod.rs](mod.rs) — `OpenAiTokenQuotaConfig`, `QuotaMode`, config validation, public re-exports.
- [plugin.rs](plugin.rs) — `OpenAiTokenQuotaPlugin`, `PostResponsePlugin` hot path, non-aliasing consumer key extraction.
- [arena.rs](arena.rs) — Page-aligned `SharedUsageArena`, seqlock-protected slots, 2-level dirty bitmap.
- [scanner.rs](scanner.rs) — JSON-string-aware 16 KiB tail usage scanner (`TokenUsage`).
- [sync.rs](sync.rs) — Unified background sync loop (`QuotaSyncCtx`) with exhausted-slot cooldown.
- [providers/](providers/mod.rs) — ETP dispatch, bounded HTTP/1.1 reader, and per-protocol adapters (`resp.rs`, `upstash.rs`, `postgres.rs`, `mysql.rs`, `dynamodb.rs`).

- Benchmark report: [COMPARE.md](COMPARE.md)
