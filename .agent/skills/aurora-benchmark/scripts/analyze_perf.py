#!/usr/bin/env python3
"""
analyze_perf.py — Linux perf report Analyzer for Aurora API Gateway.

Parses 'perf report --stdio' output and groups CPU overhead across:
  1. Linux Kernel Network Stack (tcp_, skb_, sock_, [kernel.kallsyms])
  2. Tokio / Async / TLS Runtime (tokio::, mio::, rustls::)
  3. NGINX Host Core (ngx_, nginx)
  4. Aurora Gateway Hot Path (aurora_, libaurora, ngx_http_gateway_)
  5. Heap Allocators (jemalloc, malloc, free, __rust_alloc)
  6. Mutex & Futex Contention (futex, pthread_mutex, parking_lot)

Usage:
  python3 analyze_perf.py <perf_report_output.txt> [--markdown] [--json]
"""

import argparse
import json
import os
import re
import sys

LAYER_PATTERNS = {
    "KERNEL_NETWORK": [
        re.compile(r"\b(tcp_|skb_|__netif_|ip_|dev_queue_|sock_|e1000|virtio_net|vhost)\w*", re.I),
        re.compile(r"\[kernel\.kallsyms\]", re.I),
    ],
    "TOKIO_RUNTIME_TLS": [
        re.compile(r"tokio::|mio::|epoll_|rustls::|webpki::", re.I),
    ],
    "AURORA_GATEWAY": [
        re.compile(r"aurora_|libaurora|ngx_http_gateway_", re.I),
    ],
    "NGINX_CORE": [
        re.compile(r"\bngx_|\bnginx\b", re.I),
    ],
    "HEAP_ALLOCATOR": [
        re.compile(r"jemalloc|\b(?:m|c|re)alloc\b|\bfree\b|__rust_alloc|exchange_malloc", re.I),
    ],
    "LOCK_CONTENTION": [
        re.compile(r"futex|pthread_mutex|sys_futex|parking_lot|mutex_lock", re.I),
    ],
}


def parse_perf_report(file_path):
    if not os.path.exists(file_path):
        print(f"Error: File '{file_path}' does not exist.", file=sys.stderr)
        sys.exit(1)

    with open(file_path, "r", encoding="utf-8", errors="ignore") as f:
        lines = f.readlines()

    entries = []
    row_pattern = re.compile(r"^\s*([0-9]+\.[0-9]+)%\s+([^\s]+)\s+([^\s]+)\s+\[(.)\]\s+(.*)$")

    for raw_line in lines:
        match = row_pattern.match(raw_line)
        if match:
            entries.append({
                "overhead_pct": float(match.group(1)),
                "comm": match.group(2),
                "dso": match.group(3),
                "type": match.group(4),
                "symbol": match.group(5).strip(),
            })

    layer_totals = {
        "KERNEL_NETWORK": 0.0,
        "NGINX_CORE": 0.0,
        "TOKIO_RUNTIME_TLS": 0.0,
        "AURORA_GATEWAY": 0.0,
        "HEAP_ALLOCATOR": 0.0,
        "LOCK_CONTENTION": 0.0,
        "OTHER": 0.0,
    }

    priority = [
        "HEAP_ALLOCATOR",
        "LOCK_CONTENTION",
        "AURORA_GATEWAY",
        "TOKIO_RUNTIME_TLS",
        "NGINX_CORE",
        "KERNEL_NETWORK",
    ]

    for item in entries:
        sym = item["symbol"]
        dso = item["dso"]
        pct = item["overhead_pct"]
        matched = False
        for layer in priority:
            if any(pat.search(sym) or pat.search(dso) for pat in LAYER_PATTERNS[layer]):
                layer_totals[layer] += pct
                matched = True
                break
        if not matched:
            layer_totals["OTHER"] += pct

    return {
        "file": file_path,
        "total_symbols_parsed": len(entries),
        "layers": layer_totals,
        "entries": entries[:20],
    }


def render_bars(results):
    layers = results["layers"]
    print(f"Source: {results['file']} ({results['total_symbols_parsed']} symbols)\n")
    rows = [
        ("Kernel / Net", layers["KERNEL_NETWORK"]),
        ("NGINX Core", layers["NGINX_CORE"]),
        ("Aurora / FFI", layers["AURORA_GATEWAY"]),
        ("Tokio / TLS", layers["TOKIO_RUNTIME_TLS"]),
        ("Heap Alloc", layers["HEAP_ALLOCATOR"]),
        ("Locks / Futex", layers["LOCK_CONTENTION"]),
        ("Other", layers["OTHER"]),
    ]
    for label, pct in rows:
        bar = "#" * max(0, int(round(pct / 2.5)))
        print(f"  {label:<15s} {pct:6.2f}%  {bar}")


def render_markdown(results):
    layers = results["layers"]
    print("### Linux perf CPU Symbol Distribution Table\n")
    print("| Architectural Layer | CPU Overhead (%) | Design Target | Health Verdict |")
    print("| :--- | :---: | :---: | :--- |")
    print(f"| **Linux Kernel Network Stack** | {layers['KERNEL_NETWORK']:.2f}% | Dominant on proxy I/O | OS Socket / TCP |")
    print(f"| **NGINX Host Core** | {layers['NGINX_CORE']:.2f}% | Parser / Filter Chain | HTTP Transport |")
    print(f"| **Aurora Dataplane & C Adapter** | {layers['AURORA_GATEWAY']:.2f}% | Compact hot path | FFI + Plugins |")
    print(f"| **Tokio Runtime & TLS** | {layers['TOKIO_RUNTIME_TLS']:.2f}% | Shadow background | Async I/O |")

    alloc_verdict = "**PASS (Zero-Alloc)**" if layers["HEAP_ALLOCATOR"] == 0.0 else "**REGRESSION**"
    print(f"| **Heap Allocator Overhead** | {layers['HEAP_ALLOCATOR']:.2f}% | Strictly 0.00% | {alloc_verdict} |")

    lock_verdict = "**PASS (Lock-Free)**" if layers["LOCK_CONTENTION"] == 0.0 else "**CONTENTION**"
    print(f"| **Mutex & Futex Contention** | {layers['LOCK_CONTENTION']:.2f}% | Strictly 0.00% | {lock_verdict} |")


def main():
    parser = argparse.ArgumentParser(description="Analyze Linux perf report output for Aurora API Gateway.")
    parser.add_argument("file", help="Path to perf report output file (perf report --stdio > perf.txt)")
    parser.add_argument("--markdown", action="store_true", help="Output as Markdown table")
    parser.add_argument("--json", action="store_true", help="Output raw JSON")

    args = parser.parse_args()
    results = parse_perf_report(args.file)

    if args.json:
        print(json.dumps(results, indent=2))
    elif args.markdown:
        render_markdown(results)
    else:
        render_bars(results)


if __name__ == "__main__":
    main()
