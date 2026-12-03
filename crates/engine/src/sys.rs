use std::sync::OnceLock;

static AVAILABLE_CORES: OnceLock<usize> = OnceLock::new();
static MEMORY_LIMIT_BYTES: OnceLock<usize> = OnceLock::new();

fn probe_available_cores() -> usize {
    if let Ok(content) = std::fs::read_to_string("/sys/fs/cgroup/cpu.max") {
        let mut parts = content.split_whitespace();
        if let (Some(quota_str), Some(period_str)) = (parts.next(), parts.next())
            && quota_str != "max"
            && let (Ok(quota), Ok(period)) =
                (quota_str.parse::<usize>(), period_str.parse::<usize>())
            && period > 0
        {
            return (quota / period).max(1);
        }
    }

    if let (Ok(quota_str), Ok(period_str)) = (
        std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_quota_us"),
        std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_period_us"),
    ) && let (Ok(quota), Ok(period)) = (
        quota_str.trim().parse::<i64>(),
        period_str.trim().parse::<i64>(),
    ) && quota > 0
        && period > 0
    {
        return (quota as usize / period as usize).max(1);
    }

    allowed_core_count()
}

pub fn allowed_core_count() -> usize {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `cpu_set_t` is POD and `sched_getaffinity(0, ...)` queries the calling process.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) == 0 {
                let n = libc::CPU_COUNT(&set) as usize;
                if n > 0 {
                    return n;
                }
            }
        }
    }

    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

fn parse_cgroup_memory_max(path: &str) -> Option<usize> {
    let content = std::fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    if trimmed == "max" {
        return None;
    }
    let bytes = trimmed.parse::<usize>().ok()?;
    (bytes > 0).then_some(bytes)
}

fn probe_memory_limit_bytes() -> usize {
    if let Ok(cgroup_content) = std::fs::read_to_string("/proc/self/cgroup") {
        for line in cgroup_content.lines() {
            let mut parts = line.splitn(3, ':');
            if let (Some(_), Some(_), Some(path)) = (parts.next(), parts.next(), parts.next()) {
                let sub = path.trim_start_matches('/');
                if !sub.is_empty()
                    && let Some(bytes) =
                        parse_cgroup_memory_max(&format!("/sys/fs/cgroup/{sub}/memory.max"))
                {
                    return bytes;
                }
            }
        }
    }

    if let Some(bytes) = parse_cgroup_memory_max("/sys/fs/cgroup/memory.max") {
        return bytes;
    }

    if let Ok(content) = std::fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes")
        && let Ok(bytes) = content.trim().parse::<usize>()
        && bytes > 0
        && bytes < 0x7FFF_FFFF_FFFF_0000
    {
        return bytes;
    }

    if let Ok(content) = std::fs::read_to_string("/proc/meminfo") {
        for line in content.lines() {
            if line.starts_with("MemTotal:") {
                let mut parts = line.split_whitespace();
                let _ = parts.next();
                if let Some(kb_str) = parts.next()
                    && let Ok(kb) = kb_str.parse::<usize>()
                {
                    return kb.saturating_mul(1024);
                }
            }
        }
    }

    1024 * 1024 * 1024
}

#[inline]
pub fn available_cores() -> usize {
    *AVAILABLE_CORES.get_or_init(probe_available_cores)
}

#[inline]
pub fn memory_limit_bytes() -> usize {
    *MEMORY_LIMIT_BYTES.get_or_init(probe_memory_limit_bytes)
}

pub fn set_thread_idle_priority() -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `sched_setscheduler(0, ...)` and `nice(19)` operate on the calling thread with valid params.
        unsafe {
            let param = libc::sched_param { sched_priority: 0 };
            if libc::sched_setscheduler(0, libc::SCHED_IDLE, &param) == 0 {
                return true;
            }
            libc::nice(19);
            true
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_probes() {
        assert!(available_cores() >= 1);
        assert!(memory_limit_bytes() >= 1024 * 1024);
    }
}
