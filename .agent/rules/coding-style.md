---
trigger: always_on
---

# Kernel & Systems Coding Style

Apply Linux kernel and NGINX systems engineering discipline across all compiled and runtime code:

## 1. Data-Oriented, Contiguous Memory & Low Multi-Core Contention
- Design flat, minimal data structures; eliminate redundant or constant runtime fields.
- Prioritize contiguous memory layouts (flat arrays, slices, ring buffers, slabs, index-addressed arenas, or SoA) over heap-hopping, pointer-chasing structures (linked lists, nested boxed graphs, per-node heap allocations) to maximize CPU cache locality and hardware prefetching.
- Strive to minimize multi-core CPU contention (recognizing shared coordination cannot always be eliminated completely): prefer per-core, thread-local, or sharded mutable state and read-mostly snapshots over globally contended locks or shared atomic counters, and isolate independently mutated hot fields onto separate cache lines to prevent false sharing.
- Never nest a top-level orchestrator recursively inside itself; separate leaf resource structs from the orchestrator that indexes them.
- Never use synchronization primitives or atomics on state mutated exclusively under single-owner mutable access or pinned-thread execution.
- Make invalid runtime states unrepresentable in types instead of preserving unreachable error branches after initialization.

## 2. No OOP — Procedural & Static-Dispatch Design
- Strictly forbid object-oriented design: no inheritance hierarchies, polymorphic object graphs, abstract factory/manager layers, or boilerplate getter/setter wrappers.
- Model systems as plain data structs operated on by direct functions, tagged unions/enums, and static dispatch; avoid dynamic dispatch / vtable indirection unless a genuine runtime extension boundary strictly requires it.

## 3. Private by Default
- Keep struct fields, scratch buffers, cursors, and internal helpers private (or file-static) by default.
- Expose only the minimal public surface strictly required by external callers.

## 4. Flat Control Flow Without Gratuitous Function Splitting
- Keep control flow flat using guard clauses and early returns rather than deeply nested conditional pyramids.
- Do not fragment cohesive straight-line logic into trivial single-caller helper functions. Only extract a function when it genuinely flattens complex nesting, isolates a distinct phase/ownership boundary, or preserves a non-trivial invariant across call sites.

## 5. Zero-Alloc Hot Paths & Cold/Hot Separation
- Preallocate and reuse scratch buffers across hot loops; avoid returning freshly allocated collections or strings inside per-request or per-batch paths when a reusable buffer fits.
- Separate hot execution paths from cold initialization, configuration parsing, authentication setup, and large test harnesses.

## 6. Single-Source Pure Primitives (Respecting Workflow Isolation)
- Stateless, deterministic primitives (checksums, escaping, time/encoding lookup tables, low-level transport dialers) must live in one audited implementation instead of being copy-pasted across modules where bug fixes diverge.
- Keep domain workflows, retries, and business policies strictly isolated at their owning module.

## 7. Root-Cause Native Fixes & Mandatory `HOTFIX:` Tag
- When fixing a bug, trace upstream to the owning data structure, contract, or design decision and fix it natively at the root cause rather than stacking downstream workarounds or special-case guards.
- If an emergency or external-constraint workaround cannot be fixed natively immediately, it MUST be explicitly marked with a `HOTFIX:` comment explaining why a native fix is deferred and the exact condition to remove it.

## 8. Fail-Fast Validation & Explicit Bounds
- Reject unsupported options, invalid configurations, or missing invariants at compile/load time instead of deferring failure to runtime execution.
- Prefer bounds-checked slice/buffer operations over raw pointer writes with fixed assumptions unless proven by compile-time assertions.

## 9. Hidden-Trap-Only Comments & Strict Tag Set (Default: None)
- Default to **no inline comments**; clean, self-evident code requires zero commentary.
- Strictly forbid narrative comments explaining what code does, numbered steps, restating types/signatures, decorative divider banners, and unactionable tags (`TODO:`, `FIXME:`, `HACK:`, `XXX:`, `NOTE:`).
- Add a comment **only** for a genuine hidden gotcha or non-obvious trap—using strictly these tags (or a single terse line for lock/memory-ordering assumptions):
  - `SAFETY:` — mandatory on unsafe operations, proving the exact preconditions preventing undefined behavior.
  - `HOTFIX:` — mandatory on deferred non-native workarounds, stating why a native fix is deferred and the exact condition to remove it.
  - `QUIRK:` — external protocol, kernel, library, or hardware oddities where seemingly redundant or unusual code must not be removed or reordered.

## 10. Lean Function-Proof Tests & Zero Test Bloat
- Unit tests exist strictly to prove the core contract of a function; write concise tests focused on the function itself rather than proliferating per-edge-case or per-scenario tests.
- Keep test function names short and direct (e.g., `format_json`, `encode_proto`, `sign_put`, `validate_config`), never long sentence-style descriptions.
- Tests written to reproduce or verify a bug fix are temporary: write them to confirm the fix, then delete them afterward instead of letting regression tests accumulate and bloat the codebase.
