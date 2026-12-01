# Verification & Test Report: `request_mirror`

---

## 1. Verified Unit Tests (`aurora-plugin`)

### Command Run
```bash
cargo test -p aurora-plugin --lib ingress::request_mirror
```

### Observed Results (8 passed; 0 failed)
- `ingress::request_mirror::plugin::tests::test_mirror_sets_upper_u16_without_mutating_headers_or_primary`
  - Verifies bits `31..16` store `mirror_upstream_id = 4` while preserving `primary_id = 1`, `AccessLevel::Read`, and zero mutation to request headers (`x-velda-mirror` absent).
- `ingress::request_mirror::plugin::tests::test_mirror_ignores_methods_via_bitmask`
  - Verifies `DELETE`/`PUT` masked out via `MethodMask` leave mirror bits `None`, while unexcluded `POST` sets `target_mirror == Some(2)`.
- `ingress::request_mirror::plugin::tests::test_mirror_fractional_sampling_accuracy_on_request_id_entropy`
  - Streams 20,000 deterministic SplitMix64 `request_id` samples at `sample_percent = 5.0` and verifies observed mirror count falls tightly within statistical bounds `[850..=1150]` (`~1,000`).
- `ingress::request_mirror::plugin::tests::test_mirror_from_config_resolves_dense_upstream_id`
  - Verifies `"orders-staging"` resolves to dense `u16` index `1` and unknown upstream names return `PluginError::Config`.
- `ingress::request_mirror::validation::tests::{test_valid_request_mirror_config, test_empty_mirror_upstream_rejected, test_invalid_sample_percent_rejected, test_missing_required_fields_rejected}`
  - Enforces non-empty `mirror_upstream`, `sample_percent` bounds `[0.0, 100.0]`, RFC 9110 method tokens, and strict rejection of omitted required keys.

---

## 2. Verified Data Plane Mirror Dispatch Tests (`aurora-gateway`)

### Command Run
```bash
cargo test -p aurora-gateway mirror
```

### Observed Results (2 passed; 0 failed)
- `pipeline::mirror::tests::test_dispatch_http1_mirror_delivers_verbatim_body_without_mutating_source`
- `pipeline::mirror::tests::test_attach_h1_mirror_streams_verbatim_chunked_delivery`
