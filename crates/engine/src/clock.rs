#[cfg(target_os = "linux")]
#[inline(always)]
fn linux_clock_gettime(clock_id: libc::clockid_t) -> Option<libc::timespec> {
    let mut ts = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: `ts` points to valid writable stack memory for `clock_gettime`.
    if unsafe { libc::clock_gettime(clock_id, ts.as_mut_ptr()) } == 0 {
        // SAFETY: `clock_gettime == 0` guarantees `ts` was initialized by the kernel/vDSO.
        Some(unsafe { ts.assume_init() })
    } else {
        None
    }
}

#[inline(always)]
pub fn coarse_sec() -> u64 {
    #[cfg(target_os = "linux")]
    if let Some(ts) = linux_clock_gettime(libc::CLOCK_REALTIME_COARSE) {
        return u64::try_from(ts.tv_sec).unwrap_or(0);
    }

    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[inline(always)]
pub fn coarse_millis() -> u64 {
    #[cfg(target_os = "linux")]
    if let Some(ts) = linux_clock_gettime(libc::CLOCK_REALTIME_COARSE) {
        let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
        let nanos = u64::try_from(ts.tv_nsec).unwrap_or(0);
        return secs.saturating_mul(1_000).saturating_add(nanos / 1_000_000);
    }

    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[inline(always)]
pub fn now_unix_nanos() -> u64 {
    #[cfg(target_os = "linux")]
    if let Some(ts) = linux_clock_gettime(libc::CLOCK_REALTIME) {
        let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
        let nanos = u64::try_from(ts.tv_nsec).unwrap_or(0);
        return secs.saturating_mul(1_000_000_000).saturating_add(nanos);
    }

    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn clock_reads() {
        let sec = coarse_sec();
        assert!(sec > 1_700_000_000);
        assert!(coarse_millis() >= sec * 1_000);

        let n1 = now_unix_nanos();
        std::thread::sleep(Duration::from_millis(2));
        let n2 = now_unix_nanos();
        assert!(n1 > 1_700_000_000_000_000_000);
        assert!(n2 > n1);
        assert!(n2 - n1 >= 1_000_000);
        assert!((n2 / 1_000_000_000).abs_diff(coarse_sec()) <= 1);
    }
}
