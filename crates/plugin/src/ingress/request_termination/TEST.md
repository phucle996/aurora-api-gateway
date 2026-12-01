# Verification & Test Report: `request_termination`

---

## 1. Verified Automated Unit Tests (`aurora-plugin`)

### Command Run
```bash
cargo test -p aurora-plugin --lib ingress::request_termination
```

### Observed Results (8 passed; 0 failed)
- `ingress::request_termination::plugin::tests::test_exact_body_and_no_dummy_request_id`
  - Verifies `503` synthetic JSON body (`23` bytes), `Retry-After: 300`, exact `Content-Type`/`Content-Length`, and zero dummy `x-request-id` stamped at compile time.
- `ingress::request_termination::plugin::tests::test_empty_body_200_and_301_redirect_emit_zero_length_without_content_type`
  - Verifies `301` redirect emits `Body::Empty`, `Location` header, `Content-Length: 0`, and omits `Content-Type`.
- `ingress::request_termination::plugin::tests::test_204_and_304_omit_content_length_and_reject_body`
  - Verifies RFC 9112 §6.2 compliance (`204` and `304` omit `Content-Length` and reject non-empty bodies).
- `ingress::request_termination::plugin::tests::test_from_config_json`
  - Verifies JSON deserialization and custom header preservation (`418`, `x-tea-type: EarlGrey`).
- `ingress::request_termination::validation::tests::{test_valid_request_termination, test_unknown_and_missing_fields_rejected, test_invalid_status_and_bodyless_rules, test_body_content_type_parity_and_header_hygiene}`
  - Verifies `#[serde(deny_unknown_fields)]`, `200..=599` status range, `204`/`205`/`304` bodyless parity, rejection of forbidden headers (`content-length`, `Content-Type`, `transfer-encoding`, `connection`, `x-request-id`), case-insensitive duplicate header rejection, and leading/trailing whitespace rejection.
