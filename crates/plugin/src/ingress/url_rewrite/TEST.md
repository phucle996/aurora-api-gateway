# URL Rewrite Test & Verification Report (`url_rewrite`)

Verification coverage across unit tests, `aurora-control-worker` staging schema tests, and multi-target release build verification for `url_rewrite`.

---

## 1. Test Commands Executed

```bash
cargo test -p aurora-plugin -- url_rewrite --nocapture
cargo test -p aurora-control-worker -- url_rewrite
```

---

## 2. Verified Passing Test Cases (`8 passed / 0 failed / 0 ignored`)

### `crates/aurora-plugin` (`7 passed`)

| Module & Test Function | Verified Assertions | Result |
| :--- | :--- | :--- |
| `ingress::url_rewrite::validation::tests::test_valid_url_rewrite_configs` | Accepts multi-rule `path_rules` with `keep` + `remove_params` + `query_append`, and `replace` query mode with `path_rules: []`. | PASS |
| `ingress::url_rewrite::validation::tests::test_rejects_unknown_fields_and_noop_and_invalid_rules` | Rejects unknown keys (`#[serde(deny_unknown_fields)]`), no-op configs, duplicate `path_rules[].find`, forbidden `remove_params` under `drop`, and leading `?` in `query_replace`. | PASS |
| `ingress::url_rewrite::plugin::tests::test_aho_leftmost_longest_literal_path_and_no_magic` | Verifies `MatchKind::LeftmostLongest` prioritizes `/api/v1/legacy` over `/api/v1`, substitutes `/api/v1/old/users` literally to `/v2/new/users`, and bypasses unmatched `/healthz?a=1`. | PASS |
| `ingress::url_rewrite::plugin::tests::test_strip_literal_empty_result_rejects_cleanly` | Confirms literal prefix strip `/api/v1` -> `""` preserves `/api/v1/orders` -> `/orders` and fails closed with `InternalStatus::BadRequest` on `GET /api/v1` (empty result). | PASS |
| `ingress::url_rewrite::plugin::tests::test_query_modes_drop_replace_and_aho_remove_params_boundary` | Verifies `replace` overwrites query (`ver=2`), `drop` removes query, and `keep` + `remove_params: ["token", "utm_source"]` + `query_append: "edge=1"` preserves `my_token=ok` and omits leading `&` when all original keys are stripped. | PASS |
| `ingress::url_rewrite::plugin::tests::test_simd_find_byte_matches_scalar_all_lengths` | Exhaustively tests `find_byte_simd` across all buffer lengths `0..=96` (covering 0-tail, `<8` scalar, 8B SWAR, 16B SSE2/NEON, and 32B AVX2 boundaries) at positions `0`, `len/2`, and `len-1`. | PASS |
| `ingress::tests::test_ingress_url_rewrite` | End-to-end registry dispatch check through `PreUpstreamPlugin` trait object (`Action::Continue` + mutated `req.uri`). | PASS |

### `crates/aurora-control-worker` (`1 passed`)

| Module & Test Function | Verified Assertions | Result |
| :--- | :--- | :--- |
| `post_sync::plugin::tests::test_url_rewrite_validation` | Verifies Control Plane / sync plugin validator accepts valid `url_rewrite` JSON configs and rejects invalid schemas during staging before binary compilation. | PASS |
