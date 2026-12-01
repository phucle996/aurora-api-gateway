---
trigger: always_on
---

# Code Architecture & Engineering Rules: ASCII Diagrams, Backward Compatibility, Comments & Multi-Target Invariants

These invariants apply across Aurora API Gateway: Rust Dataplane (`crates/`), NGINX C Adapter (`adapters/nginx/`), Go Control Plane (`control-plane/`), and React Console (`ui/`):

## 1. ASCII Mechanism Diagrams at File Headers
- Every core logic implementation file, pipeline strategy module, and workflow owner (`.rs`, `.c`, `.h`, `.go`, `.ts`) MUST include a concise, scannable ASCII flow or structural diagram at the top (`//!` in Rust, `/* ... */` in C, `//` in Go/TypeScript).
- Prefer lightweight arrows (`-->`, `|--`, `'->`), state transitions, and byte-offset layouts over large text-heavy outer frames so control flow can be scanned at a glance.
- Diagrams should capture:
  - Inbound data/frame flow and phase transitions.
  - Core memory layout / cacheline geometry / state machine mechanics.
  - Boundary interactions and fail-open / short-circuit paths.

## 2. Backward Compatibility & Aliases Invariant (Strict Pre-Approval)
- **Zero Silent Backward-Compatibility / Aliases**:
  - Never proactively create compatibility shims, re-exports, deprecated aliases, or legacy fallback wrappers (e.g., `pub use old_type as NewType`, compatibility function shims, or deprecated facades) without explicit user approval.
  - If a refactor alters public APIs or struct/file naming and legacy compatibility might be desired, ask the user before introducing aliases or shims.
  - Clean breaks over accidental coupling.

## 3. Strict Factual Comments (Intent / Why, Never Future Promises)
- Comments in code, docstrings, commit messages, and design documents must remain strictly factual, technical, and focused on **why / architectural invariants** rather than narrating obvious line-by-line behavior ("what").
- **Forbidden**:
  - Unverified promises, forward-looking commitments, or promotional claims (e.g., "Will be implemented next release", "Guaranteed zero failure under any load", "Promises O(1) later").
  - State exact current limitations or return explicit typed errors without speculating about unimplemented work.

## 4. Multi-Target Compilation Matrix Invariants (OS, Arch & CPU Features)

```text
  target_os
    |-- "linux"      --> kernel optimizations (sched_setaffinity, epoll/io_uring, SO_REUSEPORT)
    '-- not("linux") --> macOS/BSD workstation fallbacks (Tokio/POSIX, zero compile break)

  target_arch & target_feature  (strictly decoupled from target_os)
    |-- x86_64 (v3 AVX2 / v1 SSE2) --> compile-time #[cfg(target_feature = "...")]
    |-- aarch64 (NEON / SWAR)      --> compile-time branch, zero runtime CPUID on hot path
    '-- portable                   --> universal 64-bit SWAR/scalar fallback
```

### 4.1 Target OS Invariants (`target_os`)
- Linux-specific syscalls (`epoll`, `io_uring`, `splice`, `SO_REUSEPORT`, `TCP_FASTOPEN`, `sched_setaffinity`, `SCHED_IDLE`, `/dev/shm` semantics) MUST be guarded by `#[cfg(target_os = "linux")]` with a compiling fallback under `#[cfg(not(target_os = "linux"))]` so macOS/BSD workstations compile and run workspace tests cleanly.
- Never assume `target_os = "linux"` implies `x86_64`, or `target_arch = "x86_64"` implies Linux.

### 4.2 Target CPU Architecture Invariants (`target_arch` & `target_feature`)
- Prioritize compile-time evaluation (`#[cfg(target_feature = "...")]` and `-C target-cpu=...`) over runtime `is_x86_feature_detected!` sniffing on request hot paths.
- Every subsystem using x86 SIMD intrinsics MUST provide an exhaustive portable SWAR/scalar branch for non-x86 architectures (`aarch64` AWS Graviton / Apple Silicon).
