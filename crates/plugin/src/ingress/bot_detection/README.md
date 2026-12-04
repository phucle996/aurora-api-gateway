# `bot_detection`

Phase 1 ingress `PreUpstreamPlugin` (HTTP only) scoring Layer 4/7 anomalies (`0..=100`) and applying non-blocking progressive tarpit delays or `403 Forbidden` blocks.

## Behavior

- **Packed Rule Evaluation**: compiles preset and custom rules at load time into a contiguous `Box<[CompiledRule]>` (`48 B` per rule), fusing identical predicate tuples and ordering descending by score.
- **Wire Observation Guard**: H2/H3 wire predicates (`wire_pseudo_order_*`, `wire_odd_settings`, `wire_no_rfc7540_priorities`, `wire_init_window_in`, `wire_conn_window_in`) are gated on `WIRE_FLAG_OBSERVED != 0` so HTTP/1.1 or unobserved connections do not false-positive.
- **User-Agent Classification**: case-insensitive single-pass classifier covering browsers (`chrome`, `firefox`, `safari`, `edge`, `opera`, `brave`, `samsung`, `mobile-safari`, `chrome-mobile`, `android-webview`), crawlers (`googlebot`), and CLI/SDK clients (`curl`, `wget`, `httpie`, `insomnia`, `python-aiohttp`, `java-http`, etc.). OS refinement (`Android`/`wv`, `iPhone`/`iPad`) runs only when the matched family is `Chrome` or `Safari`.
- **Lock-Free Escalation Arena**: optional per-worker salted SipHash-2-4-64 4-way set-associative strike table aligned to 64-byte cache lines (`AtomicU64` packed `tag32 | epoch16 | strikes16`). Clean requests perform read-only loads with zero atomic writes; repeat offenders escalate exponentially (`min_delay_ms << strike`) up to `max_delay_ms` or `strike_block_threshold`.
- **ABI v12 Async Tarpit**: `eval_ingress` returns `IngressEval::Suspend` with a non-blocking `tokio::time::sleep` for active delays; `on_upstream_request` returns `Action::Delay` for synchronous callers. All `403` blocks emit `{"error":"bot_blocked"}` with `Cache-Control: no-store`.

## Configuration

Every field inside `thresholds`, non-null `escalation`, and each rule's `when` object must be declared explicitly (`null` if unused).

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `mode` | `"enforce" \| "monitor"` | yes | `monitor` scores without delaying or blocking |
| `preset` | `"none" \| "balanced_browser" \| "strict_browser"` | yes | Built-in cross-layer browser consistency ruleset |
| `thresholds` | `object` | yes | `delay_score`, `min_delay_ms`, `max_delay_ms` (`<= 10000`), `block_score` |
| `escalation` | `object \| null` | yes | `window_secs` (`1..=3600`), `decay_secs`, `max_entries` (`256..=1048576`), `strike_block_threshold` (`1..=15`) |
| `rules` | `BotRuleConfig[]` | yes | Custom rules; matching `id` overrides preset rule |

- Benchmark report: [COMPARE.md](COMPARE.md)
