# Ingress `url_rewrite` Plugin

Zero-regex, $O(N)$ URI path and query rewriter with separated path/query FFI marshaling (ABI v10) and post-rewrite traversal/HPP guards.

## Execution Order

1. **Path Rewrite** (first matching tier wins):
   - `path_exact`: $O(1)$ exact path replacement.
   - `path_prefix`: Longest-prefix-first segment-boundary strip or replace (`/api/v1` strips `/api/v1` to `/`, `/api/v1/x` to `/x`, and leaves `/api/v10/x` untouched).
   - `path_template`: Zero-regex $O(N)$ parameterized segment matching (`:param` single segment, trailing `*rest` wildcard, max 16 stack captures).
   - `path_rules`: Single-pass `AhoCorasickKind::DFA` (`LeftmostLongest`) literal substring replace.
2. **Query Rewrite**:
   - `drop`: Strips query completely.
   - `replace`: Replaces query with literal `query_replace`.
   - `keep` (default): Strips `remove_params` and any existing duplicates of `set_params` keys via anchored DFA + `memchr`, then appends `set_params` (prevents HTTP Parameter Pollution).
3. **Post-Rewrite Security Guard & FFI Marshaling**:
   - Rejects (`400`) paths that do not start with `/`, start with `//`, contain control bytes / `\` / `#`, or synthesize a `..` traversal segment after rewrite.
   - Preserves decoded spaces (`0x20`) and UTF-8 bytes from NGINX `r->uri`, rejects `%` escapes in static replacement targets (preventing NGINX `%25` double-encoding), and passes `[path][query]` + `rewrite_path_len` across FFI so decoded `?` (`%3F`) in paths never truncates into `r->args`.

## Configuration

All fields are optional (`#[serde(default)]`); at least one path or query transformation must be declared.

| Field | Default | Description |
|---|---:|---|
| `path_exact` | `[]` | `[{ match_path, replace }]` — exact path match |
| `path_prefix` | `[]` | `[{ match_prefix, replace }]` — segment-safe prefix strip (`""`) or replace |
| `path_template` | `[]` | `[{ match_template, target }]` — $O(N)$ `:param` / trailing `*rest` template |
| `path_rules` | `[]` | `[{ find, replace }]` — literal DFA substring replacement |
| `query_mode` | `"keep"` | `"keep"`, `"drop"`, or `"replace"` |
| `query_replace` | `null` | Literal query string (required when `query_mode == "replace"`) |
| `remove_params` | `[]` | Exact query parameter keys to strip (`query_mode == "keep"`) |
| `set_params` | `[]` | `[{ key, value }]` — deduplicating upsert (`query_mode == "keep"`) |

## Module Layout

- [mod.rs](mod.rs) — Config types, fail-fast validation, `UrlRewritePlugin`, `PreUpstreamPlugin`.
- [engine.rs](engine.rs) — Compiled path/query DFA + template engine and post-rewrite safety validator.
- [COMPARE.md](COMPARE.md) — Dual-KVM Linux-native benchmark & capability comparison against APISIX, Kong, and HAProxy.
