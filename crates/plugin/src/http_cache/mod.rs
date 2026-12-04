pub mod cache_control;
pub mod key;
pub mod storage;

pub use cache_control::{
    CC_FLAG_MAX_AGE, CC_FLAG_NO_CACHE, CC_FLAG_NO_STORE, CC_FLAG_PRIVATE, CC_FLAG_PUBLIC,
    CC_FLAG_S_MAXAGE, CacheControlFast, parse_cache_control_fast, request_disallows_cache,
    upstream_age_secs,
};
pub use key::{
    CacheKeyInput, CompiledKeyHeader, compile_key_headers, extract_egress_uri_parts,
    hash_route_request,
};
pub use storage::{
    CacheLookupHit, CacheStoreInput, HttpCacheRegistry, HttpCacheStorage, NUM_SHARDS,
};

pub const CACHE_MEMORY_CEILING_PERCENT: usize = 50;
pub const X_CACHE: &str = "x-cache";

const TCHAR_LUT: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            );
        i += 1;
    }
    t
};

#[inline]
pub fn is_valid_header_name(s: &str) -> bool {
    let b = s.trim().as_bytes();
    !b.is_empty() && b.len() <= 255 && b.iter().all(|&c| TCHAR_LUT[c as usize])
}

pub fn max_cache_memory_bytes_for(total_ram_bytes: usize) -> usize {
    (total_ram_bytes / 100).saturating_mul(CACHE_MEMORY_CEILING_PERCENT)
}

pub fn max_cache_memory_mb_for(total_ram_bytes: usize) -> usize {
    (max_cache_memory_bytes_for(total_ram_bytes) / (1024 * 1024)).max(1)
}

fn system_total_ram_bytes() -> usize {
    // SAFETY: `sysconf(_SC_PHYS_PAGES)` and `sysconf(_SC_PAGESIZE)` are read-only POSIX queries.
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if pages > 0 && page_size > 0 {
        (pages as usize).saturating_mul(page_size as usize)
    } else {
        4 * 1024 * 1024 * 1024
    }
}

pub fn max_cache_memory_bytes() -> usize {
    max_cache_memory_bytes_for(system_total_ram_bytes())
}

pub fn max_cache_memory_mb() -> usize {
    max_cache_memory_mb_for(system_total_ram_bytes())
}
