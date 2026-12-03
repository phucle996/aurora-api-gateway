---
name: plugin-docs-writer
description: >-
  First-principles, reasoning-driven documentation writer for Aurora API Gateway
  components and plugins (README.md, RUNBOOK.md, ARCHITECTURE.md, BENCHMARK.md, TEST.md).
  Use when authoring, refactoring, or auditing docs across ingress, egress, background,
  FFI/engine crates, or the NGINX C adapter. Adapts depth dynamically based on actual
  execution paths, memory layout, hardware mechanics, and verified tests.
---

# Aurora Documentation Writer (`plugin-docs-writer`)

This skill guides authoring cohesive, factual, first-principles documentation for **Aurora API Gateway** modules (`crates/plugin/src/<phase>/<plugin_id>/`, `crates/ffi/`, `crates/engine/`, `crates/observability/`, `adapters/nginx/`).

**Core Rule: Read actual source files before writing any doc.** Never invent enum variants, config fields, file paths, or benchmark numbers.

---

## 1. 5-File Documentation Taxonomy

1. **`README.md`** — Concise overview: scannable ASCII flow diagram, what it does, where it sits (NGINX hook / FFI / worker phase), prerequisites, quick start/build snippet, links to the remaining 4 docs.
2. **`RUNBOOK.md`** — Operations & config: exact directives/schema fields, canonical config recipes, observable logs/metrics/signals, incident triage playbook.
3. **`ARCHITECTURE.md`** — Deep internals: C↔Rust ABI / cacheline / struct layouts, mathematical proofs of bounds & invariants, anti-smuggling / fail-open mechanics, and proven hazard/trap analyses.
4. **`BENCHMARK.md`** — Performance & ASM verification (use `.agent/skills/aurora-benchmark/SKILL.md`): real C/Rust microbenchmark metrics or pinned-core delta tests, verified `.s` / `.o` ASM audit via `audit_asm.py`, pending multi-node specs marked `*[TBD]*`.
5. **`TEST.md`** — Verification ledger: exact commands (`cargo test`, `cargo clippy`, `bash scripts/test-nginx-live.sh`, `ffi_smoke`) actually executed and observed passing after the final edit.
6. **`COMPARE.md` (component or provider-scoped)**: Neutral cross-gateway empirical comparison generated deterministically from isolated Linux-native KVM JSON using transposed metric-row tables, primary-dataplane vs domain-workload separation, Phase 1 baseline `(±%)` deltas, and explicit measurement-variance notes with zero commentary; tailor Phase 2/3 workloads and domain metrics dynamically per component/provider (follow `aurora-benchmark` [COMPARE_BENCHMARK_STANDARD.md](../aurora-benchmark/references/COMPARE_BENCHMARK_STANDARD.md)).

---

## 2. First-Principles Code Audit Checklist

Before drafting documentation, inspect the module source and verify:

### 2.1 Execution Context & Phase
- **Phase 1 (`ingress`)**: Runs inline on NGINX worker (`NGX_HTTP_ACCESS_PHASE` -> `aurora_phase_ingress`). Outcomes map via `aurora_engine::Action`: `Action::Continue`, `Action::Respond(L7Response)`, `Action::Status(InternalStatus)`. Track stack footprint, `r->pool` zero-free return ownership, and `CompiledRoutePlan` fast paths (`ingress_len == 0`).
- **Phase 2 (`egress`)**: Runs inline in NGINX output filters (`header_filter` `STAGE_HEAD`, optional `body_filter` `STAGE_BODY`). Document delayed headers, `max_compress_body_bytes` (default `2 MiB`) fail-open streaming, and `egress_len == 0` zero-alloc pass-through.
- **Phase 3 (`log` / Telemetry)**: Runs unconditionally in `NGX_HTTP_LOG_PHASE` (`aurora_phase_log`), propagating `request_id` + `ingress_time_nanos` into `GlobalMetrics` and `TelemetryStore` SPSC rings.
- **Background (`background`)**: Runs on per-worker companion thread `aurora-shadow-{worker_id}` (`SCHED_IDLE`), flushing telemetry lanes and running exporters/probes asynchronously without stealing frontline worker CPU.
- **Worker Sync (`50 ms` timer)**: Polls `/dev/shm/aurora_bundle.shm` A/B seqlock (`aurora_policy_sync()`).

### 2.2 Formatting & Factual Rules
- Use clean visual ASCII flowcharts (`-->`, `|--`, `'->`), byte rulers, or state graphs rather than cramming paragraphs into giant outer boxes.
- Cite only verified symbol names, offsets (`_Static_assert` / unit tests), and directly observed command outputs.
- Zero forward-looking promises ("will support later", "guaranteed zero latency").
- Delegate benchmark specs, ASM checks (`cargo rustc ... -- --emit asm` / `cc -S`), and `perf` analysis to [aurora-benchmark](../aurora-benchmark/SKILL.md).
