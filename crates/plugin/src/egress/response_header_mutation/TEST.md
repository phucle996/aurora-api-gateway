# Response Header Mutation Plugin (`response_header_mutation`) — Test Specification

This document details the test architecture, automated unit test catalog, adversarial security validation, and live verification reproduction for the **`response_header_mutation`** egress plugin.

---

## 1. Test Architecture & Scope

The `response_header_mutation` test suite covers four essential functional, hardware-acceleration, and security dimensions:

```mermaid
flowchart TD
    subgraph EngineUnit["Unit Test Suite (aurora-plugin)"]
        T1["test_remove_sensitive_headers\n(Sensitive Header Stripping)"]
        T2["test_remove_with_simd_probe_optimization\n(SIMD Fingerprint Fast Probe)"]
        T3["test_set_and_dynamic_variables\n(Dynamic $vars, $status fast-path, $timestamp)"]
        T4["test_set_if_missing\n(Conditional insertion without clobbering)"]
        T5["test_add_multi_value_headers\n(Preserve existing & append multi-value)"]
        T6["test_from_config_strict_validation\n(JSON config compilation & partition)"]
        T7["test_status_blob_integrity\n(Compile-time 1500B status table)"]
        T8["test_validate_header_value_correctness\n(SIMD RFC 9110 character scanner)"]
        T9["test_fingerprint_matching_all_backends\n(AVX2 / SSE2 / Scalar vector probe)"]
    end

    subgraph SyncUnit["Validation Suite (aurora-control-worker)"]
        S1["test_valid_response_header_mutation\n(Schema normalization & compilation)"]
        S2["test_crlf_injection_rejected\n(CRLF / Control char smuggling prevention)"]
        S3["test_missing_required_fields_rejected\n(100% explicit configuration contract)"]
        S4["test_forbidden_response_headers_rejected\n(Transfer-Encoding, Content-Length protection)"]
        S5["test_unknown_response_dynamic_variable_rejected\n(Strict dynamic variable typing)"]
        S6["test_response_noop_rejected\n(No-op empty configuration rejection)"]
    end

    subgraph SecurityScenarios["Security & Robustness Scenarios"]
        SEC1["Information Disclosure Mitigation (Server, X-Powered-By)"]
        SEC2["HTTP Response Splitting / CRLF Defense"]
        SEC3["Conditional Security Header Injection (X-Content-Type-Options)"]
        SEC4["Framing & Length Corruption Defense"]
    end
```

---

## 2. Automated Test Catalog

### 2.1 Plugin Engine Suite (`crates/aurora-plugin/src/egress/response_header_mutation/`)

| Test Function | Source Module | Purpose | Key Assertions |
| :--- | :--- | :--- | :--- |
| `test_remove_sensitive_headers` | `tests/response_header_mutation_test.rs` | Sensitive header stripping | Removes `x-powered-by` and `server`; preserves unrelated response headers. |
| `test_remove_with_simd_probe_optimization_and_over_32_fallback` | `tests/response_header_mutation_test.rs` | SIMD fingerprint filter & >32 fallback | Skips linear removal scan on 5..=32 removals; still removes 33rd+ header when `> 32`. |
| `test_set_and_dynamic_variables` | `tests/response_header_mutation_test.rs` | Static set and dynamic variable resolution | Resolves `$request_id`, `$status` (`"201"`), and `$timestamp_epoch`. |
| `test_set_if_missing` | `tests/response_header_mutation_test.rs` | Conditional insertion | Injects `x-content-type-options: nosniff` when missing; retains upstream value when present. |
| `test_add_multi_value_headers` | `tests/response_header_mutation_test.rs` | Multi-value header appending | Appends `vary: Accept-Encoding` without overwriting existing `vary` entries. |
| `test_from_config_strict_validation` | `tests/response_header_mutation_test.rs` | Configuration loading and partitioning | Pre-partitions static vs dynamic sets, adds, and set-if-missing rules. |
| `test_status_blob_integrity` | `var.rs` | Compile-time status table | Verifies `resolve_u64_header_value` resolves standard status codes 100..=599. |
| `test_validate_header_value_correctness` | `fingerprint.rs` | RFC 9110 character validation | Validates acceptable chars; rejects CRLF, null, DEL, and control characters. |
| `test_fingerprint_matching_all_backends` | `fingerprint.rs` | SIMD fingerprint matching | Validates fingerprint matching across 32-byte array slices. |

### 2.2 Sync Validation Suite (`crates/aurora-control-worker/src/post_sync/plugin/egress/response_header_mutation.rs`)

| Test Function | Purpose | Key Assertions |
| :--- | :--- | :--- |
| `test_valid_response_header_mutation` | Configuration normalization | Successfully validates and parses full response mutation manifest. |
| `test_crlf_injection_rejected` | HTTP Response Splitting defense | Rejects values containing `\r\n` or unprintable characters. |
| `test_missing_required_fields_rejected` | 100% explicit configuration invariant | Rejects configurations missing mandatory fields (`remove_headers`, `set_headers`, etc.). |
| `test_forbidden_response_headers_rejected` | Framing header protection | Rejects stripping or overriding `content-length` or `transfer-encoding`. |
| `test_unknown_response_dynamic_variable_rejected` | Dynamic variable validation | Rejects unsupported variables like `$unknown_var`. |
| `test_response_noop_rejected` | No-op configuration prevention | Rejects configurations where all transformation lists are empty. |

---

## 3. Security & Anti-Evasion Scenarios

### Scenario 1: Information Disclosure Defense
- **Threat**: Upstream backends often emit server version headers (`Server: Apache/2.4.41`, `X-Powered-By: PHP/7.4.3`) that reveal internal software stacks to attackers.
- **Mitigation**: `remove_headers` strips these tokens in $O(1)$ amortized time before the response leaves the edge.

### Scenario 2: HTTP Response Splitting & CRLF Defense
- **Threat**: An attacker attempts to inject newline characters (`\r\nSet-Cookie: admin=1`) into response headers via configuration or reflection.
- **Mitigation**: `aurora-control-worker` and `simd.rs` validate every header string against RFC 9110 printable ASCII requirements (`0x20..=0x7E`), rejecting control characters at compile time and runtime.

### Scenario 3: Conditional Security Header Injection
- **Threat**: Forcing hard overwrite of security headers can break upstream applications that supply specialized `Content-Security-Policy` or `Cache-Control` headers.
- **Mitigation**: `set_if_missing` injects standard baseline policies only when the upstream has omitted them, preserving application-level overrides.

---

## 4. Running Test Suites

Execute test suites via Cargo:

```bash
# Run unit tests for response_header_mutation plugin
cargo test -p aurora-plugin --lib egress::response_header_mutation

# Run sync validator tests for response_header_mutation
cargo test -p aurora-control-worker --lib post_sync::plugin::egress::response_header_mutation
```
