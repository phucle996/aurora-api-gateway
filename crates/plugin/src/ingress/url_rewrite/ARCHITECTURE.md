# URL Rewrite Deep Architecture (`url_rewrite`)

This document specifies the compiled automaton layout, multi-target SIMD scanner, zero-allocation fast-bypass invariants, and fail-closed safety guarantees of [`UrlRewritePlugin`](./plugin.rs).

```text
+-----------------------------------------------------------------------------------+
|                URL REWRITE COMPILED STATE & SINGLE-ALLOC PIPELINE                 |
+-----------------------------------------------------------------------------------+
|                                                                                   |
|  UrlRewritePlugin (#[repr(C, align(64))])                                         |
|    ├── path_engine  : Option<CompiledPathEngine>                                  |
|    │     ├── ac           : AhoCorasick (LeftmostLongest, single-pass DFA/NFA)    |
|    │     └── replacements : Box<[Box<str>]>                                       |
|    └── query_engine : CompiledQueryEngine                                         |
|          ├── Drop                                                                 |
|          ├── Replace(Box<str>)                                                    |
|          └── Keep {                                                               |
|                remove_ac  : Option<AhoCorasick> (DFA, StartKind::Both),           |
|                remove_lens: Box<[usize]>,                                         |
|                append     : Option<Box<str>>                                      |
|              }                                                                    |
|                                                                                   |
|  on_upstream_request(&self, req: &mut L7Request, _targets: &mut u32) -> Action   |
|    │                                                                              |
|    ├── PASS 1 [Path Scan]                                                         |
|    │     └─ pe.ac.find_iter(path_bytes) -> stack [PathMatchSpan; 8] (spills >8)   |
|    │        computes delta -> exact new_path_len + path_changed                   |
|    │                                                                              |
|    ├── PASS 2 [Query Scan]                                                        |
|    │     ├─ Drop    -> query_changed = query_str.is_some()                        |
|    │     ├─ Replace -> query_changed = (query_str != Some(rep))                   |
|    │     └─ Keep    -> remove_ac.is_match(query_bytes) [unanchored fast bypass!]  |
|    │                     └─ if hit: loop SIMD find_byte_simd('&' / '=')            |
|    │                                + Anchored::Yes match + len parity check      |
|    │                                + stack [(usize, usize); 8] kept spans        |
|    │                                                                              |
|    ├── PASS 3 [Zero-Alloc Bypass]                                                 |
|    │     └─ (!path_changed && !query_changed) ──► return Action::Continue         |
|    │                                                                              |
|    └── PASS 4 [Single Allocation + SIMD Copy + Guardrail]                         |
|          └─ BytesMut::with_capacity(exact_total_len)                              |
|             + simd_copy_nonoverlapping(..) per chunk                              |
|             + PathAndQuery::from_maybe_shared(buf.freeze())                       |
|             + assert!(pq.path().starts_with('/')) else InternalStatus::BadRequest |
+-----------------------------------------------------------------------------------+
```

---

## 1. Memory Layout & Cache Residency

### 1.1 Struct Layout (`#[repr(C, align(64))]`)
`UrlRewritePlugin` is annotated with `#[repr(C, align(64))]` so compiled engine headers reside on a dedicated L1D cache line boundary when indexed from route hook slices. Hot-path execution accesses `self.path_engine` and `self.query_engine` exclusively through read-only shared references (`&self`), producing **0 cross-core RFO invalidations** and **0 atomic writes** across Frontline Worker cores.

### 1.2 Stack-First Plan Buffers (`STACK_SPAN_CAP = 8`)
Rather than constructing intermediate `String` chunks or `Vec<String>` allocations while scanning paths or filtering query parameters:
- Path match metadata is recorded into a stack-resident `[PathMatchSpan; 8]` array (`start: usize`, `end: usize`, `rule_idx: usize`).
- Kept query parameter spans are recorded into a stack-resident `[(usize, usize); 8]` array.
- Both heap `Vec` fallbacks (`overflow_spans`, `kept_overflow`) remain empty (`RawVec` capacity `0`, zero allocator call executed) whenever a URI has `<= 8` path substitutions and `<= 8` kept query segments.

---

## 2. Automaton & Multi-Target SIMD Mechanics

### 2.1 Linear-Time Multi-Literal Path Matching (`O(N)` Independent of Rule Count $K$)
In `UrlRewritePlugin::new`, `path_rules[].find` strings are compiled once into a single `AhoCorasick` automaton configured with `MatchKind::LeftmostLongest`:
- Instead of iterating $K$ sequential regex engines (like Nginx `rewrite` chains or HAProxy `http-request replace-path` directives), `pe.ac.find_iter(path_bytes)` streams each input byte once through compiled state transitions.
- Every match increments `delta += rep.len() as isize - (end - start) as isize` and only flips `path_changed = true` when `rep != &path_bytes[start..end]` (identity rewrites stay no-ops).
- Because `new_path_len` is exact before a single byte is copied, the URI assembler allocates the exact `total_len` byte buffer once.

### 2.2 Two-Stage Query Parameter Filtering (`remove_params`)
Naive query parsers split every `&` token into heap vectors and allocate `HashMap` / URL-decoded strings per request. `url_rewrite` avoids both via two fast paths:
1. **Unanchored Prefilter (`remove_ac.is_match(query_bytes)`)**: Uses a compiled DFA (`AhoCorasickKind::DFA`, `StartKind::Both`) to scan `query_bytes` in a single vector/DFA sweep. If no configured key appears anywhere in the query string, the segment-splitting loop is skipped completely (`kept_query_spans[0] = (0, query_bytes.len())`).
2. **SIMD Delimiter Splitting + Anchored Boundary Verification**: Only when `is_match` triggers does the worker advance `pos` through `query_bytes`:
   - `find_byte_simd(rest, b'&')` locates segment boundaries.
   - `find_byte_simd(seg, b'=')` isolates `key = &seg[..eq]`.
   - `ac.find(Input::new(key).anchored(Anchored::Yes))` verifies exact start AND exact full-key length equality (`remove_lens[m.pattern().as_usize()] == key.len() && m.end() == key.len()`).
   - This guarantees `remove_params: ["token"]` removes `token=secret` without false-matching `my_token=keep` or `token2=foo`.

### 2.3 Multi-Target Matrix Implementation of `find_byte_simd`

`find_byte_simd` uses compile-time feature gating (`#[cfg(...)]`, zero runtime CPUID calls) matching Aurora's 3D target matrix:

| Target Matrix Tier | Compile Gate | Lane Width | Mechanics |
| :--- | :--- | :--- | :--- |
| **`x86-64-v3`** | `all(target_arch = "x86_64", target_feature = "avx2")` | **32 bytes / iter** | `_mm256_set1_epi8` + `_mm256_loadu_si256` + `_mm256_cmpeq_epi8` + `_mm256_movemask_epi8` + `trailing_zeros` (`tzcnt`) |
| **`x86-64-v1`** | `all(target_arch = "x86_64", not(target_feature = "avx2"))` | **16 bytes / iter** | `_mm_set1_epi8` + `_mm_loadu_si128` + `_mm_cmpeq_epi8` + `_mm_movemask_epi8` + `trailing_zeros` |
| **`aarch64`** | `target_arch = "aarch64"` | **16 bytes / iter** | NEON `vdupq_n_u8` + `vld1q_u8` + `vceqq_u8` collapsed into two `u64` lanes via `vgetq_lane_u64` + `to_le().trailing_zeros() >> 3` |
| **Portable / Tail** | All targets (tail `< width` or RISC-V/portable) | **8 bytes / iter** | 64-bit SWAR zero-byte trick `(xored.wrapping_sub(0x0101..)) & !xored & 0x8080..`, then scalar tail |

---

## 3. Single-Allocation Zero-Copy Reassembly (`BytesMut` -> `Uri`)

When `path_changed || query_changed` is true:
1. Exact output size is computed upfront: `total_len = new_path_len + (has_output_query ? 1 + total_query_len : 0)`.
2. `BytesMut::with_capacity(total_len)` performs a single slab allocation.
3. Unmatched path slices, replacement strings, kept query segments, and `query_append` are appended via `append_simd`, which invokes `wire_baked::simd_copy_nonoverlapping` (`u16`/`u32`/`u64`/vector unaligned chunk copies) with `debug_assert!` verifying spare capacity.
4. `PathAndQuery::from_maybe_shared(buf.freeze())` validates the frozen shared buffer in place without re-copying bytes into a new `Bytes` buffer.

---

## 4. Security & Fail-Closed Invariants

- **Strict No-Magic Path Integrity**: After rebuilding `pq: PathAndQuery`, `if !pq.path().starts_with('/') { return Action::Status(InternalStatus::BadRequest); }`. If a literal strip rule empties the path (e.g., `/api/v1` with `replace: ""` on `GET /api/v1`), the plugin rejects the request with `400 Bad Request` rather than synthesizing `/` or forwarding a relative path.
- **Scheme / Authority Preservation**: `let mut parts = req.uri.clone().into_parts(); parts.path_and_query = Some(pq);` leaves `scheme` and `authority` intact, enforcing schema-level separation from `Host` / `:authority` mutations.
- **No Percentage Decoding / Normalization Confusion**: Rules run on raw encoded bytes of `req.uri.path()` and `req.uri.query()`, preserving encoded sequences so upstream routing cannot be desynchronized via double-decoding tricks.
- **Algorithmic Complexity Guarantee**: All automata operate on finite deterministic/Aho-Corasick state machines with **zero backtracking**. Adversarial repetitive paths (`/(v1)^N`) are bounded strictly linearly (`O(N)`) with zero catastrophic ReDoS risk.
