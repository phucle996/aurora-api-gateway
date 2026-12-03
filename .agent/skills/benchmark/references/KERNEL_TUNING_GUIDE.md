# Low-Jitter Linux Datacenter Kernel Tuning Guide

This document specifies kernel parameters, networking flags, and CPU isolation settings for reproducible **Aurora API Gateway** benchmarks.

---

## 1. CPU Isolation & Power Management

### 1.1 CPU Governor: Fixed Performance
```bash
cpupower frequency-set -g performance
cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor | sort -u
```

### 1.2 Hyperthreading / SMT Sibling Isolation
Disable SMT (or pin NGINX workers, upstream mock, and load generator onto disjoint physical cores checked via `/sys/devices/system/cpu/cpu*/topology/thread_siblings_list`):
```bash
echo off > /sys/devices/system/cpu/smt/control
```

### 1.3 IRQ Affinity & SoftIRQ Isolation
Route NIC IRQs away from worker serving cores:
```bash
systemctl stop irqbalance
echo 1 > /proc/irq/<NIC_IRQ_NUM>/smp_affinity
```

---

## 2. Kernel Network Stack (`sysctl`) Tuning

Apply to `/etc/sysctl.d/99-aurora-benchmark.conf`:

```ini
net.core.rmem_max = 67108864
net.core.wmem_max = 67108864
net.core.rmem_default = 33554432
net.core.wmem_default = 33554432

net.ipv4.tcp_rmem = 4096 87380 67108864
net.ipv4.tcp_wmem = 4096 65536 67108864

net.core.somaxconn = 65535
net.ipv4.tcp_max_syn_backlog = 65535
net.core.netdev_max_backlog = 100000

net.ipv4.ip_local_port_range = 1024 65535
net.ipv4.tcp_fin_timeout = 15
net.ipv4.tcp_tw_reuse = 1
net.ipv4.tcp_slow_start_after_idle = 0
net.ipv4.tcp_congestion_control = bbr
```

---

## 3. Process File Descriptor Limits

```ini
# /etc/security/limits.d/99-nofile.conf
* soft nofile 1048576
* hard nofile 1048576
```
