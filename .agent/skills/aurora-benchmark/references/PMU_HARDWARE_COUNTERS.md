# Hardware Performance Monitoring Unit (PMU) Counters Guide

CPU hardware counters and micro-architectural metrics for profiling **Aurora API Gateway** on x86_64 Linux platforms.

---

## 1. Core Instruction & Cycle Metrics

- **Instructions Retired (`instructions`)**: Normalized as `insn / req`.
- **Unhalted Core Cycles (`cycles`)**: Normalized as `cycles / req`.
- **Instructions Per Cycle ($\text{IPC} = \text{instructions} / \text{cycles}$)**:
  - $\text{IPC} > 2.0$: Unblocked pipeline utilization.
  - $\text{IPC} < 1.0$: Memory stalls, cache misses, or branch mispredictions.

---

## 2. Memory Subsystem & Cache Hierarchy

- **L1D Miss Rate**: $\frac{\text{L1-dcache-load-misses}}{\text{L1-dcache-loads}} \times 100\%$ (target $< 2.0\%$ on hot path).
- **LLC Miss Rate**: $\frac{\text{LLC-load-misses}}{\text{LLC-loads}} \times 100\%$ (target $< 0.5\%$).
- **Split Loads/Stores (`MEM_INST_RETIRED.SPLIT_LOADS` / `SPLIT_STORES`)**: Target `0` across 64-byte cachelines (`CompiledRoutePlan` / SIMD loads).

---

## 3. Branch & Instruction Cache

- **Branch Misprediction Rate**: $\frac{\text{branch-misses}}{\text{branches}} \times 100\%$ (target $< 1.5\%$).
- **L1I Misses (`L1-icache-load-misses`)**: Watch for code bloat exceeding 32 KiB L1I cache.

---

## 4. Standard `perf stat` Command

Requires `kernel.perf_event_paranoid <= 2` (or `CAP_PERFMON`):

```bash
perf stat -e \
  cycles,instructions,branches,branch-misses,\
  L1-dcache-loads,L1-dcache-load-misses,\
  L1-icache-load-misses,\
  LLC-loads,LLC-load-misses,\
  context-switches,cpu-migrations \
  -p $(pgrep -n nginx) -- sleep 30
```
