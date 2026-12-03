---
name: plugin-docs-writer
description: >-
  Lean, first-principles documentation writer for Aurora API Gateway components
  and plugins. Defaults to a concise README.md and splits extra markdown files
  only when context genuinely requires them, choosing natural filenames over a
  fixed taxonomy. Forbids TEST.md ledgers and doc rot.
---

# Aurora Documentation Writer (`plugin-docs-writer`)

Write factual, anti-rot documentation for **Aurora API Gateway** modules (`crates/plugin/`, `crates/ffi/`, `crates/engine/`, `crates/observability/`, `crates/etp/`, `adapters/nginx/`).

**Core Rule: Read actual source files before writing any doc.** Never invent enum variants, config fields, file paths, symbol names, or measurements.

---

## 1. Context-Driven Files & Filenames (No Fixed Taxonomy)

Do **not** stamp out a fixed 5-file tree per module. Match file count and filenames to actual complexity:

- **Default: a single concise `README.md`** covering:
  - What the module owns and where it runs (NGINX phase / FFI / worker thread).
  - Public config/API contract and failure/operational semantics.
  - Non-obvious integration or live test commands (2–3 lines if needed).
- **Split extra `.md` files only when a topic would otherwise bloat `README.md` or has an independent audience**, naming files after their actual topic in context—for example:
  - `ARCHITECTURE.md` / `MEMORY_LAYOUT.md` / `WIRE_FORMAT.md` — deep C↔Rust ABI, SHM/lock-free invariants, cacheline geometry, or protocol framing.
  - `RUNBOOK.md` — heavy operational components (`adapters/nginx`, control plane, multi-sink clusters) needing detailed recipes and triage.
  - `BENCHMARK.md` — recorded local microbenchmark, `perf`, or `.s`/`.o` ASM audits (never empty or `*[TBD]*` scaffolds).
  - `COMPARE.md` — empirical cross-gateway comparison data per [COMPARE_BENCHMARK_STANDARD.md](../benchmark/references/COMPARE_BENCHMARK_STANDARD.md).
- **Forbidden**:
  - `TEST.md` ledgers listing unit-test counts or test function names (`cargo test` is the single source of truth).
  - Empty or `*[TBD]*` placeholder files created in advance of real data.

---

## 2. Anti-Rot & Signal-Only Content

Focus on durable boundaries rather than implementation trivia that breaks on the next refactor:

- **Document**: public contracts, dataflow, ownership/lifetimes, concurrency & memory invariants, security/fail-open bounds, failure behavior, and *why* a design trade-off exists.
- **Omit**: private helper names, internal buffer capacities, line-by-line code narration, and speculative future promises ("will support later", "guaranteed zero latency").
- **Zero duplication**: Never repeat the same architecture overview or ASCII diagram across sibling `.md` files; explain once and link relative paths.

---

## 3. Aurora Execution-Context Reference

Verify which phase(s) the module touches and reflect exact invariants:

- **Phase 1 (`ingress`)**: Runs inline on NGINX worker (`NGX_HTTP_ACCESS_PHASE` -> `aurora_phase_ingress`). Outcomes map via `aurora_engine::Action` (`Continue`, `Respond(L7Response)`, `Status(InternalStatus)`). Track stack footprint, `r->pool` zero-free ownership, and `ingress_len == 0` bypass.
- **Phase 2 (`egress`)**: Runs inline in NGINX output filters (`header_filter` `STAGE_HEAD`, optional `body_filter` `STAGE_BODY`). Note delayed headers, `max_compress_body_bytes` fail-open streaming, and `egress_len == 0` pass-through.
- **Phase 3 (`log` / Telemetry)**: Runs in `NGX_HTTP_LOG_PHASE` (`aurora_phase_log`), propagating `request_id` + `ingress_time_nanos` into `GlobalMetrics` and `TelemetryStore` SPSC rings.
- **Background (`background`)**: Runs on companion thread `aurora-shadow-{worker_id}` (`SCHED_IDLE`), flushing telemetry asynchronously without blocking frontline workers.
- **Worker Sync (`50 ms` timer)**: Polls `/dev/shm/aurora_bundle.shm` A/B seqlock (`aurora_policy_sync()`).

---

## 4. Style & Benchmark Delegation

- Write terse, direct engineering prose—no marketing tone.
- Use lightweight ASCII flow lines (`-->`, `|--`, `'->`) or compact tables only when they clarify dataflow faster than prose; avoid giant outer box art.
- Cite only verified symbol names, checked offsets (`_Static_assert` / unit tests), and directly observed measurements.
- Delegate microbenchmarks, ASM audits (`--emit=asm` / `cc -S`), Linux `perf` analysis, and `COMPARE.md` table rules to [benchmark](../benchmark/SKILL.md).
