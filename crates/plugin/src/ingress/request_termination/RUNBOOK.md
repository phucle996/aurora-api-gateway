# Operations & Configuration Runbook: `request_termination`

Operational reference for validating, deploying, and troubleshooting [`RequestTerminationPlugin`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_termination/plugin.rs).

---

## 1. Configuration Parameter Reference (`#[serde(deny_unknown_fields)]`)

Enforced strictly at load time by [`validate_config_fields`](file:///home/phucle/.gemini/antigravity/worktrees/aurora-gateway/background_plugin_development/crates/aurora-plugin/src/ingress/request_termination/validation.rs#L88-L145). **No silent defaults or unknown keys are permitted**:

| Field | Type | Required | Strict Validation Rules |
| :--- | :---: | :---: | :--- |
| `status_code` | `u16` | **Yes** | Valid HTTP status in `200..=599`. `204`, `205`, and `304` require `body == ""` and `content_type == ""`. |
| `body` | `String` | **Yes** | Literal UTF-8 response payload bytes. Use `""` for `Body::Empty`. Must be `""` when `status_code` is `204`, `205`, or `304`. |
| `content_type` | `String` | **Yes** | Non-empty valid RFC 9110 `HeaderValue` (`<= 8192` bytes, no `\r`/`\n`/control chars except `\t`) when `body` is non-empty; **must be `""`** whenever `body == ""`. |
| `headers` | `Map<String, String>` | **Yes** | Static response headers (`{}` if none). Key length `1..=256`, no leading/trailing spaces/tabs, no `:` pseudo-headers, no case-insensitive duplicate keys, value `<= 8192` bytes without `\r`/`\n`/CTL. |

### Forbidden Managed Headers (`is_forbidden_response_header`)
Declaring any of these keys in `headers` (case-insensitive) fails config validation because Aurora Edge manages framing, transport, and correlation automatically:
- `content-length`, `content-type`, `transfer-encoding`
- `connection`, `keep-alive`, `proxy-connection`, `upgrade`, `te`, `trailer`
- `x-request-id` *(populated dynamically per live request by `aurora-gateway` pipelines, never baked into `base_response`)*

---

## 2. RFC Framing Behavior Matrix

| `status_code` | `body` | `content_type` Allowed? | Emitted `Content-Length` Header? | Resulting `Body` |
| :---: | :---: | :---: | :---: | :---: |
| `204` / `304` | Must be `""` | Must be `""` (omitted) | **No** (RFC 9112 §6.2 / §15.4.5) | `Body::Empty` |
| `205` | Must be `""` | Must be `""` (omitted) | **Yes** (`Content-Length: 0`) | `Body::Empty` |
| Any other (`200..=599`) | `""` | Must be `""` (omitted) | **Yes** (`Content-Length: 0`) | `Body::Empty` |
| Any other (`200..=599`) | Non-empty | **Required** (non-whitespace) | **Yes** (`Content-Length: <body.len()>`) | `Body::Bytes` |

---

## 3. Configuration Recipes

### 3.1 Edge Redirect (`301` / `308`) with Empty Body
```json
{
  "id": "request_termination",
  "config": {
    "status_code": 301,
    "body": "",
    "content_type": "",
    "headers": {
      "Location": "https://example.com/v2/"
    }
  }
}
```

### 3.2 Scheduled Maintenance Gate (`503`)
```json
{
  "id": "request_termination",
  "config": {
    "status_code": 503,
    "body": "{\"status\":\"maintenance\",\"retry_after\":300}",
    "content_type": "application/json",
    "headers": {
      "Retry-After": "300",
      "Cache-Control": "no-store"
    }
  }
}
```

### 3.3 RFC 9112 Bodyless Empty Response (`204 No Content`)
```json
{
  "id": "request_termination",
  "config": {
    "status_code": 204,
    "body": "",
    "content_type": "",
    "headers": {
      "X-Mock-Endpoint": "true"
    }
  }
}
```

---

## 4. Incident Triage Playbook

| Validation Error / Symptom | Root Cause | Resolution |
| :--- | :--- | :--- |
| `content_type must be empty when body is empty` | `body` is `""` while `content_type` was supplied (e.g. `"application/json"` on a `301` or `204`). | Set `"content_type": ""` whenever `"body": ""`. |
| `status_code 204 cannot carry a response body` | Configured non-empty `body` on `204`, `205`, or `304`. | Clear `body` and `content_type` to `""`, or choose a status code that permits payloads (e.g., `200`, `410`, `503`). |
| `header '...' is managed by Aurora Edge or forbidden` | Put `Content-Type`, `Content-Length`, `Connection`, or `x-request-id` inside `headers`. | Move MIME type into `content_type`, remove `content-length`/`connection`/`x-request-id` (`aurora-gateway` emits them automatically). |
| `duplicate header '...' (case-insensitive)` | Same header listed in different casings (e.g., `"Retry-After"` and `"retry-after"`). | Consolidate to one canonical header entry. |
| Subsequent `ingress` plugins or `request_mirror` did not execute | Expected short-circuit behavior: `Action::Respond` halts the `ingress` loop and sets `targets = 0xFFFF_FFFF`. | Place plugins that *must* inspect traffic before `request_termination` in the route `ingress` array, or move response modifiers to `egress`. |
