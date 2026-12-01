#!/usr/bin/env python3
"""
scaffold_benchmark.py — Benchmark Specification Scaffolder for Aurora API Gateway.

Usage:
  python3 scaffold_benchmark.py --name "C ABI Adapter" --id "nginx" --phase "c-adapter" --output adapters/nginx/BENCHMARK.md
"""

import argparse
import os

TEMPLATE = """# Performance Benchmark Specification: {name} (`{id}`)

Specification and verified compiler/microbenchmark ledger for [`{id}`]({source_rel_path}) in **Aurora API Gateway**.

> [!NOTE]
> Unrun multi-node or kernel-PMU cells remain explicitly marked `*[TBD]*` until executed on an isolated benchmark host.

---

## 1. Environment & Shaped KVM Baseline Floor

- **CPU Model / vCPU Pinning (`vcpupin` 1:1, SMT off)**: *[Pending Setup]*
- **Active `tc netem` Profile (Mandatory)**: *[TBD]* (e.g. `4ms ± 0.5ms` one-way, `0.02%` loss, `1gbit`)
- **Guest CPU Steal (`%st`)**: *[TBD]* (Target `< 0.10%`)
- **Shaped Fabric RTT (`ping` P50 / P99)**: *[TBD]* | **Shaped `iperf3` Ceiling**: *[TBD]*
- **vPMU Accessible (`perf_event_paranoid <= 2`)**: *[TBD]*
- **Snapshot Anchor**: `virsh snapshot-revert <vm2> clean-baseline` + `tc qdisc replace` before each proxy candidate and clean revert on exit.
- **Zero-Alloc Invariant**: Request serving hot path avoids glibc `malloc`/`free` and Rust heap escapes (`audit_asm.py`).

---

## 2. Benchmark & Comparative A/B Matrix

| Scenario / Candidate | Workload | Throughput (req/s) | P50 / P99 (ms) | `%st` / RSS Delta | Status |
|---|---|---:|---:|---:|---|
| **BM-00: KVM Fabric + Vanilla NGINX Baseline** | `gateway off;` / direct passthrough | *[TBD]* | *[TBD]* | *[TBD]* | *[TBD]* |
| **BM-01: Aurora (Fast-Path / 0-Plugin)** | `gateway on;` empty slices | *[TBD]* | *[TBD]* | *[TBD]* | *[TBD]* |
| **BM-02: Aurora (Ingress + Egress Pipeline)** | `N ∈ {{8, 32, 64}}` headers, plugins active | *[TBD]* | *[TBD]* | *[TBD]* | *[TBD]* |
| **BM-03: Proxy B Comparison (Envoy / Kong / APISIX)** | Identical traffic after snapshot revert | *[TBD]* | *[TBD]* | *[TBD]* | *[TBD]* |

---

## 3. Verified Assembly & Symbol Audit (`audit_asm.py`)

Emit assembly cleanly (`cc -S -O2` or `cargo rustc --release -- --emit=asm`) and record exact measured findings without extrapolation:

| Symbol | Heap Escapes | Multi-Page Stack Probes | Register Spills (`%rsp` W/R) | Notes |
|---|---:|---:|---:|---|
| *[target_symbol]* | *[TBD]* | *[TBD]* | *[TBD]* | — |
"""


def resolve_source_rel_path(component_id, phase):
    if phase == "c-adapter":
        return "adapters/nginx/"
    if phase == "core":
        return f"crates/{component_id}/"
    return f"crates/plugin/src/{phase}/{component_id}/"


def scaffold(name, component_id, phase, output_path):
    content = TEMPLATE.format(
        name=name,
        id=component_id,
        source_rel_path=resolve_source_rel_path(component_id, phase),
    )
    os.makedirs(os.path.dirname(os.path.abspath(output_path)), exist_ok=True)
    with open(output_path, "w", encoding="utf-8") as f:
        f.write(content)
    print(f"Scaffolded Aurora BENCHMARK.md at: {output_path}")


def main():
    parser = argparse.ArgumentParser(description="Scaffold BENCHMARK.md for Aurora API Gateway.")
    parser.add_argument("--name", required=True, help="Display Name (e.g. 'JWT Auth')")
    parser.add_argument("--id", required=True, help="Component ID (e.g. 'jwt_auth' or 'nginx')")
    parser.add_argument(
        "--phase",
        required=True,
        choices=["ingress", "egress", "background", "core", "c-adapter"],
        help="Aurora component phase or layer",
    )
    parser.add_argument("--output", required=True, help="Destination path for BENCHMARK.md")

    args = parser.parse_args()
    scaffold(args.name, args.id, args.phase, args.output)


if __name__ == "__main__":
    main()
