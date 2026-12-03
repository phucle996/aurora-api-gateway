# `waf_lite` Ingress Guard Plugin

Zero-regex, SIMD Aho-Corasick pre-route WAF guard running inline in NGINX `NGX_HTTP_ACCESS_PHASE` (`aurora_phase_ingress`).

```text
L7Request --> [empty patterns?] --YES--> Action::Continue
                |-- path         (backslash -> '/', %XX decode, NUL strip)
                |-- query        ('+' -> ' ', query-bounded SQL comments)
                |-- headers      (pre-hashed inspect_headers allowlist)
                '-- body[..cap]  (form-urlencoded '+' decode when Content-Type matches)
                       |
                       '--> match --> Action::Respond(403 {"error":"waf_blocked"})
```

## Configuration

| Field | Type | Default | Semantics |
|---|---|---|---|
| `patterns` | `Vec<String>` | `[]` | Exact attack signatures (trimmed, lowercased, deduplicated; empty entries rejected). Empty list is a zero-cost pass-through. |
| `inspect_headers` | `Vec<String>` | `["user-agent", "cookie", "referer", "x-forwarded-for"]` | Request headers inspected via pre-hashed `HeaderKey` lookup. Set `[]` to disable header scanning. |
| `max_body_bytes` | `usize` | `32768` | Leading body prefix scanned (`<= 32768`). Setting `0` reports `AccessLevel::None` for body so NGINX skips reading request bodies. |

Unknown fields are rejected at load time (`#[serde(deny_unknown_fields)]`). Both `validate_waf_lite_config` and `WafLitePlugin::from_config` share the same validation path.

## Scanner Invariants ([engine.rs](./engine.rs))

- **Zero-copy fast path**: `AhoCorasick` compiles with `ascii_case_insensitive(true)`, so uppercase ASCII in clean JSON/REST payloads never triggers normalization or copying.
- **Zero per-request heap allocation**: Inputs `<= 1024 B` normalize on stack; inputs up to `32 KiB` reuse a per-worker `thread_local!` scratch buffer.
- **Two-stage anti-evasion**:
  1. Up to 3 percent-decode passes (tracking any remaining `%` + byte change, catching `%%32%65` smuggling) with `NUL` (`0x00`) stripping, followed by **Stage A** scan before comment stripping (catches `/*<script>*/`, `/*${jndi:...}*/`).
  2. **Stage B** unwraps MySQL versioned comments (`/*!50000...*/`), collapses standard SQL comments (`/*...*/`, `--...\n`, `#...\n`, bounded at `&` for query/form contexts), folds ASCII whitespace including `\v`/`\f`, and maps `\` to `/` on paths.

## Benchmarks

- Dual-KVM Linux-native comparison against Apache APISIX `3.21.0` (`uri-blocker`), Kong `3.16.0.4` Free Mode (`injection-protection`), and HAProxy `3.4.9` (native ACLs): [COMPARE.md](./COMPARE.md)
