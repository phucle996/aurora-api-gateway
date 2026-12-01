# API Key Authentication (`api_key_auth`) — Operations Runbook

## 1. Configuration Parameter Reference

`ApiKeyAuthConfig` enforces `#[serde(deny_unknown_fields)]` and strict mode isolation (`local` vs `external`).

| Parameter | Type | Default | Constraints / Behavior |
| :--- | :--- | :--- | :--- |
| `mode` | `string` | `"local"` | `"local"` or `"external"`. |
| `header_name` | `string` | **Required** | HTTP/gRPC header name trimmed & validated via `HeaderName` (no CRLF/nul). |
| `strip_prefix` | `string \| null` | `null` | Case-insensitive scheme prefix (e.g. `"Bearer "` or `"ApiKey "`). Non-empty without `\r`/`\n`/`\0`. |
| `query_param` | `string \| null` | `null` | Optional fallback URI query parameter name when `header_name` is absent. No whitespace or `=`. |
| `hide_credentials` | `bool` | `false` | Removes `header_name` before forwarding upstream when authenticated via header. |
| `cache_ttl_secs` | `u64` | `300` | Positive L3/DRAM cache TTL (`1..=86400` s), evaluated with `coarse_sec()`. |
| `negative_ttl_secs` | `u64` | `30` | Negative cache TTL for `401 Unauthorized` keys (`0..=3600` s; `0` disables negative caching). |
| `cache_slots_per_core` | `usize` | `256` | Requested L3 slots per worker core (`256..=65536`), bounded globally by `4 MiB` aggregate LLC cap. |
| `keys` | `array` | `[]` | Required & non-empty in `"local"`; **must be empty** in `"external"`. Entries have `key` (`1..=4096` B, unique), `expires_at` (`u64`, `0` = never), `inject_headers` (`map<string,string>`). |
| `etp_id` | `string \| null` | `null` | Required & non-empty in `"external"`; **must be null/absent** in `"local"`. Must reference a valid ETP in `etp.json`. |
| `key_prefix` | `string` | `"velda:api_keys"` | Prefix for KV (`:`-joined), DynamoDB (`:`-joined), Vault KV, AWS SM, and S3 (`/`-joined). |
| `table_name` | `string` | `"velda_api_keys"` | SQL/DynamoDB table identifier (`[A-Za-z_][A-Za-z0-9_.]*`, `<= 128` chars). |
| `request_timeout_ms` | `u64` | `2000` | Per-lookup timeout across acquire + wire RTT (`100..=30000` ms). |
| `fallback_behavior` | `string` | `"reject"` | Action when external ETP is unreachable (`ColdOutcome::Unavailable`): `"reject"` (`502 Bad Gateway`) or `"allow"` (`Action::Continue`). |

---

## 2. External Storage Schemas Across the 12 Supported Providers

In `"external"` mode, `api_key_auth` hashes incoming credentials into a 64-byte lowercase SHA-256 hex digest (`key_hex = sha256_hex(raw_key)`) so raw API keys never traverse SQL logs or sit unhashed in storage.

Canonical JSON payload schema stored per key:
```json
{
  "active": true,
  "revoked": false,
  "expires_at": 0,
  "inject_headers": {
    "x-tenant-id": "acme-prod",
    "x-plan": "enterprise"
  }
}
```
- `active` (optional, default `true`): Setting `false` returns `401 Unauthorized`.
- `revoked` (optional, default `false`): Setting `true` returns `401 Unauthorized`.
- `expires_at` (optional, default `0`): Unix epoch seconds. When `> 0` and `now >= expires_at`, returns `401 Unauthorized`; otherwise clamps cache lifetime to `min(now + cache_ttl_secs, expires_at)`.

### Backend Lookup Mapping
| Backend Category | ETP Kinds | Lookup Format |
| :--- | :--- | :--- |
| **RESP KV** | `redis`, `valkey`, `dragonfly`, `aws_elasticache`, `gcp_memorystore` | RESP2 `GET [etp_prefix:]<key_prefix>:<key_hex>` (supports Cluster `crc16_slot`, `-MOVED`, `-ASK`). |
| **Upstash REST** | `upstash` | `GET <base_path>/get/<url_encoded([etp_prefix:]<key_prefix>:<key_hex>)>` reading JSON `"result"`. |
| **DynamoDB** | `dynamodb` | SigV4 `GetItem` on `table_name` with key `{"pk":{"S":"<key_prefix>:<key_hex>"}}` (JSON `"payload.S"` or native attributes). |
| **PostgreSQL** | `postgres` | 1-RTT Wire v3 `P+B+E+S`: `SELECT payload::text FROM <table_name> WHERE key_hash = $1 LIMIT 1`. |
| **MySQL** | `mysql` | `COM_QUERY`: `SELECT payload FROM <table_name> WHERE key_hash = '<key_hex>' LIMIT 1`. |
| **HashiCorp Vault** | `vault` | `GET /v1/<key_prefix>/<key_hex>` (automatically unwraps KV v2 `data.data` or KV v1 `data`). |
| **AWS Secrets Manager** | `aws_secrets_manager` | SigV4 `GetSecretValue` with `SecretId = "<key_prefix>/<key_hex>"` (`400 ResourceNotFoundException` -> `401`). |
| **S3 / MinIO / R2** | `s3` | SigV4 `GET /<bucket?>/<key_prefix>/<key_hex>` (`404` -> `401`). |

---

## 3. Recommended Deployment Presets

### 3.1 PostgreSQL DDL Template
```sql
CREATE TABLE IF NOT EXISTS velda_api_keys (
    key_hash   CHAR(64) PRIMARY KEY,
    payload    JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
```

### 3.2 High-Security Edge API Gateway (`external` Vault KV v2 + Anti-Spray)
- Set `cache_ttl_secs: 60`, `negative_ttl_secs: 15`, `fallback_behavior: "reject"`, `hide_credentials: true`, and `key_prefix: "secret/data/api_keys"`.
- Vault tokens are fetched & refreshed automatically via `VaultEtp::resolve_token()` (supports both static tokens and AppRole).

### 3.3 Ultra-Low Latency Static Keys (`local` Mode)
- Set `mode: "local"`, omit `etp_id`, populate `keys[]`, and ensure `cache_slots_per_core >= 2 * active_keys / workers` (clamped between `256` and `65536`).

---

## 4. Wire Contract & Observability Signals

- **Valid key**: `Action::Continue`; strips `header_name` when authenticated via header with `hide_credentials: true`; writes all `inject_headers` via `insert_prehashed` overwriting any client-supplied headers with identical names.
- **Missing, malformed, `> 4096 B`, expired, revoked, or unknown key**: Returns `InternalStatus::Unauthorized` (wire `401 Unauthorized`), without leaking distinction between expired vs missing keys.
- **External ETP timeout/network error/5xx**:
  - `fallback_behavior == "reject"` -> `InternalStatus::UpstreamError` (wire `502 Bad Gateway`).
  - `fallback_behavior == "allow"` -> `Action::Continue`.
- **Logs (`target = "aurora_plugin::api_key_auth"`)**: Structured `tracing::warn!` records exact `provider`, `etp_id`, status codes, or I/O errors when ETP lookups fail.

---

## 5. Incident Triage Playbook

| Symptom | Root Cause | Resolution |
| :--- | :--- | :--- |
| `aurora-control-worker` logs `Validation error in plugins: Plugin 'api_key_auth' ...` | Cross-mode field conflict (e.g., setting `keys` with `mode: "external"`, `etp_id` with `mode: "local"`, or non-storage `etp_id` like `kafka`). | Remove conflicting fields in `plugins.json` and reference one of the 12 supported storage ETP kinds. |
| Valid external keys return `401 Unauthorized` despite existing in DB/Vault/Redis | Mismatched `key_prefix` (e.g. missing `"secret/data/..."` for Vault KV v2), key stored unhashed instead of lowercase 64-char SHA-256 hex, or `"active": false` / past `expires_at`. | Re-check exact hash with `printf '%s' "$KEY" \| sha256sum` and verify payload path and JSON fields. |
| Client receives `502 Bad Gateway` on cold misses | External ETP pool unreachable, wrong port/TLS config in `etp.json`, or PostgreSQL/MySQL table/column schema missing. | Check `journalctl -u aurora-gateway` under `aurora_plugin::api_key_auth`; test ETP connectivity from gateway host. |
| Spoofed client identity headers observed at backend | Upstream header name in `inject_headers` differs in spelling or missing key entry for an unauthenticated route. | Confirm `api_key_auth` is attached in `routes.json` `ingress` for the matched route. |
