# Multi-Gateway Empirical Comparison Standard (`COMPARE.md`)

Universal reference for producing neutral, reproducible `COMPARE.md` benchmarks across Linux-native candidate gateways on an isolated dual-KVM testbed (`VM_SUT` + `VM_AUX` for Load/Origin/Auxiliary Collectors or Services).

---

## 1. Isolation & Native-Peak Invariants

- **One capability/provider per `COMPARE.md`**: Isolate the exact component or provider under test. Disable all unrelated plugins, background workers, exporters, and auxiliary collectors on both VMs so secondary mechanisms never distort baseline or stress numbers.
- **100% Linux-native SUT (`VM_SUT`)**: Run every candidate gateway natively as a bare Linux process at its newest verified upstream release with peak-tuned settings (matching worker/thread count, `nofile`, logging off, `reuseport`/`shards by-thread`, CPU pinning, non-starving upstream pools, fast routing structures — never crippled defaults).
- **Uniform `tc` shaping**: Re-apply deterministic `tc prio + netem` shaping across distinct traffic classes (SSH unshaped, frontline dataplane, upstream origin, auxiliary/control/external ports) after every VM snapshot revert.

---

## 2. Domain-Parameterized 3-Phase Escalation Pattern

Never hardcode another domain's workload script, route count, or domain metrics. Design the 3 phases dynamically around the specific component/provider being evaluated:

1. **Phase 1 — Baseline Raw Proxy**: Minimal pass-through route with the target feature disabled. Establishes each gateway's own `P1` baseline across throughput, latency, PMU, syscall, and OS counters.
2. **Phase 2 — Normal Production**: Realistic steady-state configuration and request/status mix for the feature under test. Confirm the Phase 2 workload and feature-specific metrics before running.
3. **Phase 3 — Stress / Boundary**: Worst-case domain stress targeting the feature's actual physical or algorithmic bottleneck (e.g., high cardinality, state/shared-memory growth, CPU-bound codecs, lock/atomic contention, oversized payloads, or concurrent auxiliary control/export load — chosen per domain).

---

## 3. Universal 4-Pass Isolated Telemetry Protocol

```text
  Warmup (cover working set)
    |--> Pass 1: Macro load + zero-overhead /proc kernel snapshots (stat, softirqs, io, schedstat, snmp, netstat)
    |--> Domain Probe: feature-specific functional & domain telemetry (defined per component/provider)
    |--> Pass 2: Isolated Hardware PMU with :u / :k user-kernel split (cycles, instructions, :k, :u, branches, L1d, dTLB)
    '--> Pass 3: Isolated Kernel Syscall & SoftIRQ tracepoints (raw_syscalls:sys_enter, epoll*, read/recv*, write/send*, futex, mmap/munmap/brk, irq:softirq_entry)
```

- **Isolate measurement passes**: Never run Pass 3 tracepoints inside Pass 1 (skews macro RPS/latency) or Pass 2 (hardware PMU already multiplexes events across limited KVM vPMCs; `LLC-*` typically returns `<not supported>`).
- **Separate `/proc/<pid>/io` vs tracepoint semantics**: `/proc/<pid>/io` (`syscr`/`syscw`) counts VFS `read`/`readv`/`write`/`writev` syscalls, whereas socket `recvfrom`/`sendto`/`splice` increment tracepoints cleanly without incrementing `syscr`/`syscw`, and `readv` increments `syscr` without matching `read`/`recvfrom`/`recvmsg`. Capture both and document any proxy-specific syscall split.
- **Concurrent secondary workloads**: Whenever Phase 3 includes a competing secondary/auxiliary workload (background flush, control API poll, endpoint export, cache churn, etc.), measure it cleanly and keep **primary dataplane traffic** strictly separated from **secondary workload requests** in distinct tables.

---

## 4. Generic Native Proxy & KVM Guardrails

- Wrap every harness run in `try...finally` (or shell `trap`) calling `virsh destroy` + `virsh snapshot-revert <vm> <clean_snap>` on all VMs, and verify `virsh list --all` ends `shut off`.
- Never use `pkill -f` over inline SSH (`bash -c` matches itself and exits `255`); use `pkill -x <comm>` or PID files.
- Write large multi-route configs locally in `scratch/` and `scp` them over instead of passing inline CLI strings (avoids `E2BIG`); stop pre-installed origin services on `VM_AUX` before binding custom upstreams.
- Generic runtime mechanics when assembling native configs:
  - Static Aurora binaries: ensure configured temp directories (e.g., `/var/lib/aurora`) exist and include `comm in ("nginx", "aurora-gateway")` when separating frontline threads from companion worker threads (`schedstat`).
  - Multi-route HAProxy: use `shards by-thread` and map lookups (`map_beg`) instead of linear ACL lists.
  - Native APISIX + Kong packages on the same base snapshot: install Kong with `dpkg -i --force-overwrite` (shared OpenResty file overlaps) and set explicit HTTP `protocols` (`["http", "https"]`) on Kong 3.10+ routes to prevent `426` responses.

---

## 5. `COMPARE.md` Format & Validation Contract

- **1 transposed table per domain**: columns = candidate proxies, rows = metrics grouped with bold section dividers.
- **Separate tables**: Never mix primary dataplane throughput/latency (`RPS` / kernel impact) with secondary/domain endpoint metrics in the same table.
- **Baseline deltas**: Show `(±X.X%)` and `(±X.XX pp)` against each gateway's own Phase 1 baseline (and multi-baseline `(P1: ..., P3A: ...)` deltas when layering an extra stress pass). Omit `%` when baseline is `0` or comparison windows have unequal duration.
- **Strictly factual**: Zero evaluations, rankings, opinions, forward promises, or math proofs; place **Sources of Measurement Variance / Error** immediately after every section.
- **Deterministic generation**: Render `COMPARE.md` directly from raw checkpoint JSON via script, assert consistent table column counts across every row, verify zero `NaN`/`inf`/`None` tokens, and verify cited prose values match table cells.
