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

## 1. Environment & Measurement Scope

- **CPU Model / Topology**: *[Pending Setup]*
- **Worker Isolation (`taskset` / `worker_cpu_affinity`)**: *[Pending Setup]*
- **Zero-Alloc Invariant**: Request serving hot path avoids glibc `malloc`/`free` and Rust heap escapes (`audit_asm.py`).

---

## 2. Benchmark Matrix

| Scenario | Workload | Purpose | Status |
|---|---|---|---|
| **BM-01: Fast-Path Bypass** | `gateway off;` / empty plugin slices | Verify `0` stack probe & dispatch floor | *[TBD]* |
| **BM-02: Ingress + Header Marshal** | `N ∈ {{8, 32, 64}}` headers, `SET` mutations | Verify $O(K \\cdot N)$ scan & `r->pool` allocation | *[TBD]* |
| **BM-03: Egress Body Buffering** | Compressed JSON (`<= 2 MiB`) vs streaming `> 2 MiB` | Verify bounded buffering & fail-open switch | *[TBD]* |
| **BM-04: Pinned-Core HTTP Delta** | `vanilla NGINX` vs `gateway off` vs `gateway on` (`oha`/`wrk`) | Measure marginal HTTP req/s & P99 delta | *[TBD]* |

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
