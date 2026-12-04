use aurora_engine::{HeaderKey, HeaderView};

pub const CC_FLAG_NO_STORE: u8 = 1 << 0;
pub const CC_FLAG_NO_CACHE: u8 = 1 << 1;
pub const CC_FLAG_PRIVATE: u8 = 1 << 2;
pub const CC_FLAG_PUBLIC: u8 = 1 << 3;
pub const CC_FLAG_MAX_AGE: u8 = 1 << 4;
pub const CC_FLAG_S_MAXAGE: u8 = 1 << 5;

const KEY_CACHE_CONTROL: HeaderKey = HeaderKey::from_static("cache-control");
const KEY_PRAGMA: HeaderKey = HeaderKey::from_static("pragma");
const KEY_AGE: HeaderKey = HeaderKey::from_static("age");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheControlFast {
    pub flags: u8,
    pub max_age: u64,
    pub s_maxage: u64,
}

impl CacheControlFast {
    #[inline(always)]
    pub fn is_uncacheable(self) -> bool {
        (self.flags & (CC_FLAG_NO_STORE | CC_FLAG_PRIVATE | CC_FLAG_NO_CACHE)) != 0
    }

    #[inline(always)]
    pub fn effective_ttl(self, default_ttl: u64) -> Option<u64> {
        if self.is_uncacheable() {
            return None;
        }
        if (self.flags & CC_FLAG_S_MAXAGE) != 0 {
            return (self.s_maxage > 0).then_some(self.s_maxage);
        }
        if (self.flags & CC_FLAG_MAX_AGE) != 0 {
            return (self.max_age > 0).then_some(self.max_age);
        }
        Some(default_ttl)
    }
}

#[inline]
fn parse_u64_unquoted(raw: &[u8]) -> Option<u64> {
    let mut b = raw.trim_ascii();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        b = &b[1..b.len() - 1];
    }
    if b.is_empty() {
        return None;
    }
    let mut v = 0u64;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.saturating_mul(10).saturating_add((c - b'0') as u64);
    }
    Some(v)
}

#[inline]
pub fn parse_cache_control_fast(raw: &[u8]) -> CacheControlFast {
    let mut out = CacheControlFast::default();
    let mut pos = 0usize;
    let len = raw.len();

    while pos < len {
        let start = pos;
        let mut in_quotes = false;
        while pos < len {
            let b = raw[pos];
            if b == b'"' {
                in_quotes = !in_quotes;
            } else if b == b',' && !in_quotes {
                break;
            }
            pos += 1;
        }
        let token = raw[start..pos].trim_ascii();
        if pos < len && raw[pos] == b',' {
            pos += 1;
        }
        if token.is_empty() {
            continue;
        }

        let (name, val_opt) = match token.iter().position(|&b| b == b'=') {
            Some(eq) => (token[..eq].trim_ascii(), Some(token[eq + 1..].trim_ascii())),
            None => (token, None),
        };

        if name.eq_ignore_ascii_case(b"no-store") {
            out.flags |= CC_FLAG_NO_STORE;
        } else if name.eq_ignore_ascii_case(b"no-cache") {
            out.flags |= CC_FLAG_NO_CACHE;
        } else if name.eq_ignore_ascii_case(b"private") {
            out.flags |= CC_FLAG_PRIVATE;
        } else if name.eq_ignore_ascii_case(b"public") {
            out.flags |= CC_FLAG_PUBLIC;
        } else if name.eq_ignore_ascii_case(b"max-age") {
            if let Some(v) = val_opt.and_then(parse_u64_unquoted) {
                out.flags |= CC_FLAG_MAX_AGE;
                out.max_age = v;
            }
        } else if name.eq_ignore_ascii_case(b"s-maxage")
            && let Some(v) = val_opt.and_then(parse_u64_unquoted)
        {
            out.flags |= CC_FLAG_S_MAXAGE;
            out.s_maxage = v;
        }
    }
    out
}

#[inline]
pub fn request_disallows_cache(req_headers: &HeaderView<'_>) -> bool {
    for cc in req_headers.get_all(&KEY_CACHE_CONTROL) {
        let parsed = parse_cache_control_fast(cc);
        if (parsed.flags & (CC_FLAG_NO_STORE | CC_FLAG_NO_CACHE)) != 0
            || ((parsed.flags & CC_FLAG_MAX_AGE) != 0 && parsed.max_age == 0)
        {
            return true;
        }
    }
    if let Some(pragma) = req_headers.get(&KEY_PRAGMA)
        && pragma.trim_ascii().eq_ignore_ascii_case(b"no-cache")
    {
        return true;
    }
    false
}

#[inline]
pub fn upstream_age_secs(resp_headers: &HeaderView<'_>) -> u64 {
    resp_headers
        .get(&KEY_AGE)
        .and_then(parse_u64_unquoted)
        .unwrap_or(0)
}
