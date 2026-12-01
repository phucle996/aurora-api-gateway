# URL Rewrite Plugin (`url_rewrite`)

High-speed literal HTTP URI (`path` + `query`) transformation plugin executing in the `ingress` phase on Frontline Traffic Workers (`aurora-worker-{i}`) via compiled Aho-Corasick automata and multi-target SIMD byte scanning.

```text
  Control / Sync Compile Path (`aurora-control-worker` / `UrlRewritePlugin::new`)
    UrlRewriteConfig (#[serde(deny_unknown_fields)])
      ├─► path_rules[]  ──► AhoCorasick (MatchKind::LeftmostLongest) + literal replacements[]
      └─► remove_params ──► AhoCorasick (DFA, StartKind::Both, LeftmostLongest) + key lens[]

  Frontline Worker Hot Path (`PreUpstreamPlugin`, SupportedProtocols::ALL_HTTP)
    on_upstream_request(req, _targets)
      ├─► 1. Path Pass  : pe.ac.find_iter(path_bytes) -> stack [PathMatchSpan; 8] -> exact new_path_len
      ├─► 2. Query Pass : Keep (unanchored is_match bypass -> SIMD '&'/'=' scan -> Anchored::Yes key check)
      │                 | Drop
      │                 | Replace(literal)
      ├─► 3. Fast Bypass: (!path_changed && !query_changed) -> Action::Continue  [0 B heap alloc]
      └─► 4. URI Rebuild: BytesMut::with_capacity(exact_len) + simd_copy_nonoverlapping
                          -> PathAndQuery -> starts_with('/') check -> Uri::from_parts
                          (invalid URI or empty path -> Action::Status(InternalStatus::BadRequest))
```

---

## 1. What This Plugin Does

- **Literal Multi-Rule Path Rewriting**: Matches and substitutes literal substrings inside `req.uri.path()` in a single `LeftmostLongest` Aho-Corasick pass with zero regex backtracking (`O(N)` worst-case linear time regardless of rule count).
- **Three-Policy Query Transformation**:
  - `keep`: Preserves incoming query parameters while optionally stripping exact keys (`remove_params`) and/or appending a static suffix (`query_append`).
  - `drop`: Strips the entire query string (`? ...`) from the URI.
  - `replace`: Replaces the entire query string verbatim with a configured literal (`query_replace`).
- **Zero-Allocation Fast Bypass**: Requests whose path matches no changing rule and whose query requires no mutation return `Action::Continue` immediately without allocating `BytesMut` or cloning `Uri`.
- **No-Magic Strict Literal Semantics**: Replacements never implicitly inject or strip `/` characters. If rewriting strips a path down to an empty string (`""`) or a value without a leading `/`, `url_rewrite` fails closed with HTTP `400 Bad Request` (`InternalStatus::BadRequest`).

---

## 2. Where It Sits in Aurora Edge

| Property | Value |
| :--- | :--- |
| **Plugin ID** | `url_rewrite` |
| **Execution Phase** | `PreUpstreamPlugin` (`pbww() == 0`), inline on Frontline Workers (`aurora-worker-{i}`) |
| **Timing Relative to Routing** | Evaluates **after** route matching (`aurora-router`) and **before** upstream header encoding (`ingress`) |
| **Supported Protocols** | `SupportedProtocols::ALL_HTTP` (`http/1.1`, `http/2`, `http/3`; HTTP routes only) |
| **Capability Declaration** | `PluginCapability::new(AccessLevel::Write, AccessLevel::None)` |
| **Boundary Separation** | Mutates `req.uri` (`PathAndQuery`) only. `Host` / `:authority` rewrites belong to `header_mutation`; path traversal dot-segment normalization belongs to Ingress (`normalize_path`) and `waf_lite`. |

---

## 3. Requirements & Prerequisites

- **Explicit Complete Config**: `UrlRewriteConfig` enforces `#[serde(deny_unknown_fields)]` and validates at least one effective transformation (`path_rules`, `query_mode: "drop" | "replace"`, `remove_params`, or `query_append`). All five schema fields must be supplied explicitly in `plugins.json`.
- **Target Attachment**: Referenced by ID (e.g. `"url_rewrite"`) inside `route.plugins.ingress[]` on an `http` listener route.

---

## 4. Quick Start Configuration

```json
{
  "id": "url_rewrite",
  "config": {
    "path_rules": [
      { "find": "/api/v1/legacy", "replace": "/modern" },
      { "find": "/api/v1", "replace": "/v2" }
    ],
    "query_mode": "keep",
    "query_replace": null,
    "remove_params": ["utm_source", "token"],
    "query_append": "edge=velda"
  }
}
```

---

## 5. Documentation Directory

- [**RUNBOOK.md**](./RUNBOOK.md) — Parameter constraints, production presets, wire vs internal signals, and troubleshooting playbook.
- [**ARCHITECTURE.md**](./ARCHITECTURE.md) — Memory layout, multi-target SIMD (`AVX2` / `SSE2` / `NEON` / 64-bit `SWAR`), stack span planning, and fail-closed proofs.
- [**BENCHMARK.md**](./BENCHMARK.md) — Isolated KVM native-proxy benchmarks, formal mathematical models, and `x86-64-v3` release ASM audit.
- [**TEST.md**](./TEST.md) — Verified unit and integration test suite coverage.
