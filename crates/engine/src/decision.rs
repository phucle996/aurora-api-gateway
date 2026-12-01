//! Common limits, error codes, and host helpers for Aurora Engine v5.

use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_BUNDLE_BYTES: usize = crate::shm::BUNDLE_BANK_BYTES;
pub const MAX_PATH_BYTES: usize = 8_192;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidPolicy,
    InvalidRequest,
}

#[inline]
pub fn current_unix_nano() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[inline]
pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn host_specificity(host: &str) -> u8 {
    if host == "*" {
        2
    } else if host.starts_with("*.") {
        1
    } else {
        0
    }
}

pub fn host_matches(scope_host: &[u8], req_host: &[u8]) -> bool {
    if scope_host == b"*" {
        return true;
    }
    let clean_req = match req_host.iter().position(|&b| b == b':') {
        Some(idx) => &req_host[..idx],
        None => req_host,
    };
    if scope_host.starts_with(b"*.") {
        let suffix = &scope_host[1..];
        clean_req.len() > suffix.len()
            && clean_req[clean_req.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    } else {
        scope_host.eq_ignore_ascii_case(clean_req)
    }
}
