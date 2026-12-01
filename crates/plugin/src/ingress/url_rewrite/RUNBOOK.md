# URL Rewrite Operations Runbook (`url_rewrite`)

Operational configuration reference, validated recipes, observability contract, and incident triage guide for `url_rewrite`.

---

## 1. Configuration Parameter Reference (`UrlRewriteConfig`)

`UrlRewriteConfig` enforces `#[serde(deny_unknown_fields)]`. Unknown keys or a no-op configuration (empty `path_rules`, `"keep"` mode, empty `remove_params`, and `null` `query_append`) are rejected at both `aurora-control-worker` staging and `UrlRewritePlugin::new` compilation.

| Field | Rust Type | Wire JSON | Constraints & Validation Rules (from `validation.rs`) |
| :--- | :--- | :--- | :--- |
| `path_rules` | `Vec<PathRewriteRule>` | `array<{find, replace}>` | Must declare at least 1 rule if query policy is a no-op. `find` must be non-empty and unique across `path_rules`. Neither `find` nor `replace` may contain `?`, `#`, `\`, control bytes (`<= 0x20`), or `0x7F`, and `format!("/{s}")` must parse as a valid HTTP `PathAndQuery`. |
| `query_mode` | `QueryRewriteMode` | `"keep"` \| `"drop"` \| `"replace"` | Selects post-path query transformation policy. |
| `query_replace` | `Option<String>` | `string` \| `null` | **Required non-empty** when `query_mode == "replace"`. **Forbidden** (`null`) for `"keep"` and `"drop"`. Must not begin with `?`, contain `#`, whitespace, or control bytes (`<= 0x20`, `0x7F`), and `format!("/?{q}")` must parse as `PathAndQuery`. |
| `remove_params` | `Vec<String>` | `array<string>` | **Allowed only** in `"keep"` mode (`[]` otherwise). Parameter keys must be non-empty, unique, and free of `&`, `=`, `?`, `#`, whitespace, or control bytes (`<= 0x20`, `0x7F`). Matched strictly on exact parameter key boundaries (`token` does not match `my_token`). |
| `query_append` | `Option<String>` | `string` \| `null` | **Allowed only** in `"keep"` mode (`null` otherwise). Must be non-empty when set, must not start or end with `&`, `?`, `#`, or control bytes, and must parse in `/?{append}`. Automatically omits leading `&` if incoming/remaining query is empty. |

### Rule Precedence (`LeftmostLongest`)

When multiple `path_rules` share a common prefix (e.g., `/api/v1` and `/api/v1/legacy`), matching uses `aho_corasick::MatchKind::LeftmostLongest`:
- On `/api/v1/legacy/orders`, `/api/v1/legacy` always wins over `/api/v1` regardless of array ordering in `path_rules`.
- Matching is non-overlapping left-to-right across the original path slice (replacements are not re-scanned recursively).

---

## 2. Production Configuration Recipes

### 2.1 Prefix Version Migration (Zero Query Touch)

Rewrites legacy versioned prefixes to modern upstream routes while keeping client query parameters intact:

```json
{
  "id": "url_rewrite",
  "config": {
    "path_rules": [
      { "find": "/api/v1/legacy", "replace": "/modern" },
      { "find": "/api/v1", "replace": "/v2" },
      { "find": "/old/", "replace": "/new/" }
    ],
    "query_mode": "keep",
    "query_replace": null,
    "remove_params": [],
    "query_append": null
  }
}
```

### 2.2 PII / Tracking Sanitizer + Edge Tagging (`keep` + `remove_params` + `query_append`)

Strips sensitive query tokens and ad-tech tracking keys before forwarding to multi-tenant origin backends, while tagging downstream analytics with `edge=velda`:

```json
{
  "id": "url_rewrite",
  "config": {
    "path_rules": [
      { "find": "/v1/", "replace": "/v2/" }
    ],
    "query_mode": "keep",
    "query_replace": null,
    "remove_params": [
      "token",
      "access_token",
      "utm_source",
      "utm_medium",
      "fbclid",
      "gclid"
    ],
    "query_append": "edge=velda"
  }
}
```

### 2.3 Static / CDN Normalized Origin Lookup (`drop`)

Eliminates cache-busting query strings entirely when forwarding to immutable asset origins:

```json
{
  "id": "url_rewrite",
  "config": {
    "path_rules": [
      { "find": "/cdn/v1/", "replace": "/assets/" }
    ],
    "query_mode": "drop",
    "query_replace": null,
    "remove_params": [],
    "query_append": null
  }
}
```

### 2.4 Forced Upstream Query Override (`replace`)

Overrides all client query arguments with a fixed canonical query string:

```json
{
  "id": "url_rewrite",
  "config": {
    "path_rules": [],
    "query_mode": "replace",
    "query_replace": "api_version=2026-11&format=json",
    "remove_params": [],
    "query_append": null
  }
}
```

---

## 3. Observability Signals

| Outcome | External Wire Behavior | Internal Plugin Return | Notes |
| :--- | :--- | :--- | :--- |
| Rewrite applied | Request forwarded with mutated `req.uri` | `Action::Continue` | Original `Host` / headers preserved unless modified by `header_mutation`. |
| Unchanged URI | Request forwarded with untouched `req.uri` | `Action::Continue` | Zero heap allocation bypass when neither path nor query changed. |
| Rewritten path empty or lacks leading `/` | `HTTP/1.1 400 Bad Request` | `Action::Status(InternalStatus::BadRequest)` | Zero requests leaked to upstream origin. |
| Invalid JSON / rule parity violation | N/A (rejected prior to hot-path swap) | `PluginError::Config` | Existing Last-Known-Good (LKG) snapshot remains active on `aurora-gateway`. |

---

## 4. Incident Triage Playbook

| Symptom | Root Cause | Diagnosis & Fix |
| :--- | :--- | :--- |
| Config reload rejected with `query_mode 'drop' forbids ...` or `'replace' forbids ...` | Mutually exclusive query fields left populated alongside `drop`/`replace`. | Set `"remove_params": []` and `"query_append": null` when using `"drop"` or `"replace"`, and `"query_replace": null` when using `"keep"` or `"drop"`. |
| Config rejected with `duplicate path_rules.find` | Two `path_rules` entries declare identical `find` strings. | Deduplicate `find` keys; use distinct prefixes (e.g., `/api/v1/a` and `/api/v1/b`). |
| Clients receive unexpected `400 Bad Request` after deployment | Literal `replace: ""` stripped the entire request path (e.g. `GET /api/v1` -> `""`), failing the `!pq.path().starts_with('/')` invariant. | Include trailing `/` on both sides (`find: "/api/v1/"`, `replace: "/"`) or add an explicit normalized landing path (`replace: "/"`). |
| Query key still forwarded to upstream despite `remove_params` | Exact-match policy preserves superstrings (e.g., `remove_params: ["token"]` intentionally leaves `my_token=...` untouched), or parameter key casing differs. | Add the exact case-sensitive key string to `remove_params`. |
| Upstream sees `?` doubled or malformed `query_append` | Should never occur through valid config (`validation.rs` blocks leading `?` and leading/trailing `&`). | Check if upstream backend URL path/prefix or downstream client already URL-encoded `&` (`%26`), which `url_rewrite` preserves literally without decoding. |
