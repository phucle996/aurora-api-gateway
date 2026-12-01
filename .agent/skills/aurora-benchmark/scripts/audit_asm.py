#!/usr/bin/env python3
"""
audit_asm.py — Machine Code (ASM) Auditor for Aurora API Gateway.

Scans emitted x86-64 release assembly (.s) to verify zero-heap invariants and
detect compiler/micro-architectural pitfalls:
  1. True Heap Allocation Escapes (__rust_alloc, exchange_malloc, RawVec, libc malloc/calloc/realloc)
     (Tracked separately from NGINX r->pool monotonic bumps: ngx_p*alloc, ngx_alloc_chain_link)
  2. Multi-Page Stack Guard Probes (subq $4096, %rsp / orq $0, (%rsp))
  3. Register Spills to Stack Frame (movq %reg, offset(%rsp))
  4. Vector Alignment (vmovaps/vmovdqa vs unaligned vmovups/vmovdqu)
  5. Atomic Bus Fences (lock cmpxchgq, lock decq, ...)
  6. Indirect Jump Table Traps (jmpq *%reg, callq *%reg)
  7. Explicit Syscall Instructions

Usage:
  python3 audit_asm.py <path_to_asm_file> [--symbol <symbol_name>] [--markdown] [--json]
"""

import argparse
import json
import os
import re
import sys

NGINX_POOL_PATTERN = re.compile(
    r"(call|jmp)q?\s+.*(?:ngx_p(?:n|c)?alloc|ngx_alloc_chain_link)",
    re.IGNORECASE,
)

HEAP_ALLOC_PATTERNS = [
    re.compile(r"(call|jmp)q?\s+.*__rust_(?:alloc|realloc)", re.IGNORECASE),
    re.compile(r"(call|jmp)q?\s+.*exchange_malloc", re.IGNORECASE),
    re.compile(r"(call|jmp)q?\s+.*RawVec.*reserve", re.IGNORECASE),
    re.compile(r"(call|jmp)q?\s+.*fmt.*write", re.IGNORECASE),
    re.compile(r"(call|jmp)q?\s+.*to_string", re.IGNORECASE),
    re.compile(r"(call|jmp)q?\s+.*String.*from", re.IGNORECASE),
    re.compile(r"(call|jmp)q?\s+(?:_?m|c|re)alloc(?:@PLT)?\b"),
]

STACK_PROBE_PATTERN = re.compile(r"(subq\s+\$4096,\s*%rsp|orq\s+\$0,\s*\(%rsp\))")
INDIRECT_JUMP_PATTERN = re.compile(r"jmpq?\s+\*%(r[a-z0-9]+|[a-z]{3})")
INDIRECT_CALL_PATTERN = re.compile(r"callq?\s+\*(?:0x[0-9a-f]+\(|[0-9]*\(?)?%(r[a-z0-9]+|[a-z]{3})")
STACK_SPILL_WRITE = re.compile(r"movq?\s+%(r[a-z0-9]+|[a-z]{3}),\s+-?\d*\(%rsp\)")
STACK_SPILL_READ = re.compile(r"movq?\s+-?\d*\(%rsp\),\s+%(r[a-z0-9]+|[a-z]{3})")
UNALIGNED_VECTOR = re.compile(r"(vmovups|vmovdqu)\s+")
ALIGNED_VECTOR = re.compile(r"(vmovaps|vmovdqa)\s+")
ATOMIC_INSN = re.compile(r"lock\s+(cmpxchgq?|decq?|incq?|xaddq?|xchgq?)")
SYSCALL_INSN = re.compile(r"\bsyscall\b")


def audit_assembly_file(file_path, target_symbol=None):
    if not os.path.exists(file_path):
        print(f"Error: File '{file_path}' does not exist.", file=sys.stderr)
        sys.exit(1)

    with open(file_path, "r", encoding="utf-8", errors="ignore") as f:
        lines = f.readlines()

    results = {
        "file": file_path,
        "target_symbol": target_symbol,
        "total_lines": len(lines),
        "heap_escapes": [],
        "nginx_pool_allocs": [],
        "stack_probes": [],
        "indirect_jumps": [],
        "indirect_calls": [],
        "stack_spill_writes": [],
        "stack_spill_reads": [],
        "unaligned_vectors": [],
        "aligned_vectors": [],
        "atomic_operations": [],
        "syscalls": [],
        "functions_scanned": set(),
    }

    current_fn = "global"
    in_target = target_symbol is None

    for idx, raw_line in enumerate(lines, 1):
        line = raw_line.strip()

        if line.endswith(":") and not line.startswith(".L"):
            current_fn = line[:-1]
            results["functions_scanned"].add(current_fn)
            if target_symbol:
                in_target = target_symbol.lower() in current_fn.lower()

        if not in_target or not line or line.startswith("#") or line.startswith("."):
            continue

        if NGINX_POOL_PATTERN.search(line):
            results["nginx_pool_allocs"].append({"line": idx, "func": current_fn, "code": line})
        else:
            for pat in HEAP_ALLOC_PATTERNS:
                if pat.search(line):
                    results["heap_escapes"].append({"line": idx, "func": current_fn, "code": line})
                    break

        if STACK_PROBE_PATTERN.search(line):
            results["stack_probes"].append({"line": idx, "func": current_fn, "code": line})
        if INDIRECT_JUMP_PATTERN.search(line):
            results["indirect_jumps"].append({"line": idx, "func": current_fn, "code": line})
        if INDIRECT_CALL_PATTERN.search(line):
            results["indirect_calls"].append({"line": idx, "func": current_fn, "code": line})
        if STACK_SPILL_WRITE.search(line):
            results["stack_spill_writes"].append({"line": idx, "func": current_fn, "code": line})
        if STACK_SPILL_READ.search(line):
            results["stack_spill_reads"].append({"line": idx, "func": current_fn, "code": line})
        if UNALIGNED_VECTOR.search(line):
            results["unaligned_vectors"].append({"line": idx, "func": current_fn, "code": line})
        if ALIGNED_VECTOR.search(line):
            results["aligned_vectors"].append({"line": idx, "func": current_fn, "code": line})
        if ATOMIC_INSN.search(line):
            results["atomic_operations"].append({"line": idx, "func": current_fn, "code": line})
        if SYSCALL_INSN.search(line):
            results["syscalls"].append({"line": idx, "func": current_fn, "code": line})

    results["functions_scanned"] = len(results["functions_scanned"])
    return results


def render_terminal(results):
    print("=" * 80)
    print(" AURORA API GATEWAY — RELEASE ASSEMBLY (ASM) AUDIT REPORT")
    print("=" * 80)
    print(f" Target File   : {results['file']}")
    print(f" Target Symbol : {results['target_symbol'] or 'ALL SYMBOLS'}")
    print(f" Scanned Lines : {results['total_lines']:,} lines across {results['functions_scanned']} functions")
    print("-" * 80)

    heap_count = len(results["heap_escapes"])
    status_heap = "PASS (0 Heap Escapes)" if heap_count == 0 else f"CRITICAL ({heap_count} Heap Escapes)"
    print(f" [*] Heap Allocation Escapes     : {status_heap}")
    for item in results["heap_escapes"][:5]:
        print(f"     -> L{item['line']}: [{item['func'][:30]}] {item['code']}")

    print(f" [*] NGINX r->pool Arena Calls   : {len(results['nginx_pool_allocs'])} calls")
    print(f" [*] Multi-Page Stack Probes     : {len(results['stack_probes'])} probes (>4 KiB frame)")
    print(
        f" [*] Stack Register Spills       : {len(results['stack_spill_writes'])} W, "
        f"{len(results['stack_spill_reads'])} R to %rsp"
    )
    print(
        f" [*] SIMD Vector Operations      : {len(results['aligned_vectors'])} aligned, "
        f"{len(results['unaligned_vectors'])} unaligned"
    )
    print(
        f" [*] Indirect Branches (BTB)     : {len(results['indirect_jumps'])} jmp*, "
        f"{len(results['indirect_calls'])} call*"
    )
    print(f" [*] Atomic Operations (lock *)  : {len(results['atomic_operations'])} instructions")
    print(f" [*] Explicit Syscalls           : {len(results['syscalls'])} syscalls")
    print("=" * 80)


def render_markdown(results):
    print("### Micro-Architectural Assembly (ASM) Audit Table\n")
    print("| Hardware / Compiler Criterion | Measured Value | Threshold / Target | Audit Verdict |")
    print("| :--- | :---: | :---: | :--- |")

    heap_count = len(results["heap_escapes"])
    heap_verdict = "**PASS**" if heap_count == 0 else "**CRITICAL FAIL**"
    print(f"| **Heap Allocation Escapes** | {heap_count} calls | Strictly 0 | {heap_verdict} |")

    pool_count = len(results["nginx_pool_allocs"])
    print(f"| **NGINX `r->pool` Calls** | {pool_count} calls | Bounded per-request | Monitored |")

    probe_count = len(results["stack_probes"])
    probe_verdict = "**PASS**" if probe_count == 0 else "**WARN (>4 KiB Frame)**"
    print(f"| **Multi-Page Stack Probes** | {probe_count} hits | 0 on fast path | {probe_verdict} |")

    spill_w = len(results["stack_spill_writes"])
    spill_r = len(results["stack_spill_reads"])
    print(f"| **Register Spills (`%rsp`)** | {spill_w} W / {spill_r} R | Low (< 5/hot loop) | Monitored |")

    unaligned = len(results["unaligned_vectors"])
    aligned = len(results["aligned_vectors"])
    vec_verdict = "**PASS**" if unaligned == 0 else "**WARN (Unaligned Split)**"
    print(f"| **Vector Ops (Aligned / Unaligned)** | {aligned} / {unaligned} | 0 Unaligned | {vec_verdict} |")

    ind_jumps = len(results["indirect_jumps"])
    btb_verdict = "**OPTIMAL**" if ind_jumps == 0 else "**WARN**"
    print(f"| **Indirect Jumps (`jmpq *%reg`)** | {ind_jumps} jumps | 0 on hot path | {btb_verdict} |")

    atomics = len(results["atomic_operations"])
    print(f"| **Atomic Bus Fences (`lock *`)** | {atomics} insns | Isolated | Measured |")


def main():
    parser = argparse.ArgumentParser(description="Audit x86_64 release assembly for Aurora API Gateway.")
    parser.add_argument("file", help="Path to the generated .s assembly file")
    parser.add_argument("--symbol", help="Target function symbol name to inspect exclusively")
    parser.add_argument("--markdown", action="store_true", help="Output results formatted as a Markdown table")
    parser.add_argument("--json", action="store_true", help="Output raw JSON results")

    args = parser.parse_args()
    results = audit_assembly_file(args.file, args.symbol)

    if args.json:
        print(json.dumps(results, indent=2))
    elif args.markdown:
        render_markdown(results)
    else:
        render_terminal(results)


if __name__ == "__main__":
    main()
