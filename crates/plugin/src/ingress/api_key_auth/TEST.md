# API Key Authentication (`api_key_auth`) — Test Matrix & Verification Report

## 1. Execution Commands

Unit tests covering `api_key_auth` inside `aurora-plugin`:
```bash
cargo test -p aurora-plugin api_key_auth -- --nocapture
```

Config-sync ETP allowlist validation tests inside `aurora-control-worker`:
```bash
cargo test -p aurora-control-worker post_sync::etp -- --nocapture
```

Workspace static analysis & formatting:
```bash
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

---

## 2. Test Coverage Matrix

### 2.1 `api_key_auth` Unit & Integration Tests (`aurora-plugin`)

| Module | Test Name | Covered Invariants |
| :--- | :--- | :--- |
| `arena.rs` | `test_ct_eq_u256_and_contiguous_key_store_lookup` | Constant-time `[u64; 4]` SHA-256 integer equality (`ct_eq_u256`), 4096-byte static key compilation, expiration boundary (`expires_at`), unknown key rejection. |
| `arena.rs` | `test_simd_hash_key_salted_avalanche_and_no_collisions` | Keyed SIMD hash bit avalanche (`>= 32/128` flipped bits on 1-bit delta across lengths `1..=4096`), salt isolation, `0` collisions over `100,000` sequential keys. |
| `cache.rs` | `test_cache_hit_negative_anti_spray_and_stale` | Per-core Two-Tier SIMD cache lookup (`Hit`, `Stale`, `Miss`, `Unauthorized`), atomic `mark_revalidating` claim deduplication, negative caching (`FLAG_UNAUTHORIZED`), TTL expiry purge. |
| `providers/record.rs` | `test_eval_record_bytes_cases` | JSON record decoding: `null` -> `Unauthorized`, `revoked: true` -> `Unauthorized`, expired `expires_at` -> `Unauthorized`, active key `expires_at` + header projection. |
| `validation.rs` | `test_valid_local_config_normalizes_header_and_slots` | Header lowercase normalization, `cache_slots_per_core` rounding, `strip_prefix` / `query_param` acceptance, defaults verification. |
| `validation.rs` | `test_valid_external_config` | External mode acceptance with `etp_id`, SQL identifier `table_name`, timeout & `fallback_behavior` validation. |
| `validation.rs` | `test_rejects_mode_cross_field_conflicts_and_dups` | Rejects `etp_id` in `local` mode, `keys` in `external` mode, empty `keys` in `local`, missing `etp_id` in `external`, duplicate keys, invalid `table_name` / SQL injection chars, bad `fallback_behavior`. |
| `validation.rs` | `test_rejects_oversized_key_over_4096_bytes` | Enforces `MAX_API_KEY_LEN = 4096` byte upper bound. |
| `plugin.rs` | `test_local_mode_overwrites_headers_caches_and_supports_long_keys` | Case-insensitive `strip_prefix` (`"bearer "`), anti-spoof header overwrite, `hide_credentials`, 4096B query parameter key fallback, `> 4096B` rejection, expiry enforcement. |
| `plugin.rs` | `test_external_redis_single_flight_and_warm_sync_hit` | Live TCP RESP2 mock: 16 concurrent cold requests coalesce into **1** Redis `GET`; subsequent request hits sync fast path (`0` Redis calls); missing key negative cached as `401`. |
| `plugin.rs` | `test_external_http_etp_and_fail_open_unavailable` | Upstash HTTP REST JSON envelope parsing (`"result"` string) and `"allow"` vs `"reject"` fallback behavior when ETP is unwired/unavailable. |
| `plugin.rs` | `test_external_vault_s3_dynamodb_and_postgres_wire` | End-to-end wire protocol verification against live local TCP mocks for HashiCorp Vault KV v2 (`data.data`), S3 SigV4 `GetObject`, and PostgreSQL Wire v3 1-RTT (`Parse`+`Bind`+`Execute`+`Sync`). |

### 2.2 Config Reconciliation Tests (`aurora-control-worker`)

| Module | Test Name | Covered Invariants |
| :--- | :--- | :--- |
| `post_sync::etp` | `test_api_key_auth_accepts_storage_etps_and_rejects_kafka` | Verifies `validate_plugin_etp_references` accepts storage ETPs (`redis`, `vault`, etc.) for `api_key_auth` external mode and rejects incompatible kinds (`kafka`). |

### 2.3 End-to-End Dual-VM KVM Verification

Executed over isolated virtual network between `aurora-obs` (`192.168.122.20`) and `aurora-gateway` (`192.168.122.10`):
- **`local` Mode**: Valid key (`200`, spoofed `x-tenant-id` overwritten, `Authorization` removed), `?api_key=` fallback (`200`), wrong/expired/missing (`401`), `wrk` sustained `69,059.05 req/s` (`0` errors).
- **`external` Mode (HashiCorp Vault `1.18.5`)**: Valid SHA-256-keyed KV v2 secret (`200`, `"x-tenant-id": "vault-acme"`, `"x-tier": "diamond"`, `x-api-key` removed), revoked/404 (`401`), `wrk` sustained `68,763.13 req/s` (`0` errors).
- **`external` Mode (RESP2 Single-Flight + SWR)**: 40 concurrent cold requests -> `40/40` `200`, `1` Redis `GET`; stale window hit -> `0.63 ms` stale response + background Shadow revalidation delivering rotated `redis-v2`.
