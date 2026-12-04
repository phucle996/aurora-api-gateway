#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginPattern {
    Any,
    Exact(Box<[u8]>),
    Subdomain {
        prefix: Box<[u8]>,
        suffix: Box<[u8]>,
    },
}

const CHAR_INVALID: u8 = 0;
const CHAR_ALNUM: u8 = 1;
const CHAR_HYPHEN: u8 = 2;
const CHAR_DOT: u8 = 4;

const SUBDOMAIN_LUT: [u8; 256] = {
    let mut t = [CHAR_INVALID; 256];
    let mut i = b'0';
    while i <= b'9' {
        t[i as usize] = CHAR_ALNUM;
        i += 1;
    }
    let mut i = b'a';
    while i <= b'z' {
        t[i as usize] = CHAR_ALNUM;
        i += 1;
    }
    let mut i = b'A';
    while i <= b'Z' {
        t[i as usize] = CHAR_ALNUM;
        i += 1;
    }
    t[b'-' as usize] = CHAR_HYPHEN;
    t[b'.' as usize] = CHAR_DOT;
    t
};

#[inline]
fn is_valid_subdomain_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if (SUBDOMAIN_LUT[bytes[0] as usize] & CHAR_ALNUM) == 0
        || (SUBDOMAIN_LUT[bytes[bytes.len() - 1] as usize] & CHAR_ALNUM) == 0
    {
        return false;
    }
    let mut prev_dot = false;
    let mut prev_hyphen = false;
    for &b in bytes {
        let f = SUBDOMAIN_LUT[b as usize];
        if f == CHAR_INVALID {
            return false;
        }
        let is_dot = (f & CHAR_DOT) != 0;
        let is_hyphen = (f & CHAR_HYPHEN) != 0;
        if (is_dot && prev_dot) || (is_dot && prev_hyphen) || (is_hyphen && prev_dot) {
            return false;
        }
        prev_dot = is_dot;
        prev_hyphen = is_hyphen;
    }
    true
}

pub(crate) fn validate_origin_pattern(
    raw: &str,
    allow_wildcard_any: bool,
    allow_null: bool,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(format!("invalid origin '{raw}'"));
    }
    if trimmed == "*" {
        if allow_wildcard_any {
            return Ok("*".to_string());
        }
        return Err("wildcard '*' origin is not permitted here".to_string());
    }
    if trimmed == "null" {
        if allow_null {
            return Ok("null".to_string());
        }
        return Err("'null' origin is not permitted here".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or_else(|| format!("origin '{raw}' must start with http:// or https://"))?;

    if rest.is_empty() || rest.bytes().any(|b| matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#')) {
        return Err(format!("origin '{raw}' must not include path, userinfo, query, or fragment"));
    }

    let host_part = if let Some(rest_br) = rest.strip_prefix('[') {
        let close = rest_br
            .find(']')
            .ok_or_else(|| format!("unclosed IPv6 bracket in origin '{raw}'"))?;
        let after = &rest_br[close + 1..];
        if let Some(port_str) = after.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| format!("invalid port in origin '{raw}'"))?;
        } else if !after.is_empty() {
            return Err(format!("invalid suffix after IPv6 host in origin '{raw}'"));
        }
        &rest[..=close + 1]
    } else if let Some((h, port_str)) = rest.split_once(':') {
        port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| format!("invalid port in origin '{raw}'"))?;
        h
    } else {
        rest
    };

    if let Some(sub_suffix) = host_part.strip_prefix("*.") {
        if sub_suffix.contains('*') || !sub_suffix.contains('.') || !is_valid_subdomain_bytes(sub_suffix.as_bytes()) {
            return Err(format!(
                "invalid wildcard origin '{raw}': expected '*.domain.tld'"
            ));
        }
        return Ok(lower);
    }

    if host_part.contains('*') {
        return Err(format!("invalid wildcard placement in origin '{raw}'"));
    }
    if !host_part.starts_with('[') && !is_valid_subdomain_bytes(host_part.as_bytes()) {
        return Err(format!("invalid hostname in origin '{raw}'"));
    }
    Ok(lower)
}

impl OriginPattern {
    pub fn parse(s: &str) -> Self {
        let s = s.trim();
        if s == "*" {
            Self::Any
        } else if let Some((prefix, suffix)) = s.split_once('*') {
            Self::Subdomain {
                prefix: prefix.to_ascii_lowercase().into_bytes().into_boxed_slice(),
                suffix: suffix.to_ascii_lowercase().into_bytes().into_boxed_slice(),
            }
        } else {
            Self::Exact(s.to_ascii_lowercase().into_bytes().into_boxed_slice())
        }
    }

    #[inline]
    pub fn matches_bytes(&self, origin: &[u8]) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(expected) => {
                origin.len() == expected.len() && origin.eq_ignore_ascii_case(expected)
            }
            Self::Subdomain { prefix, suffix } => {
                if origin.len() <= prefix.len() + suffix.len() {
                    return false;
                }
                let (o_prefix, rest) = origin.split_at(prefix.len());
                if !o_prefix.eq_ignore_ascii_case(prefix) {
                    return false;
                }
                let wlen = origin.len() - prefix.len() - suffix.len();
                let (wild, o_suffix) = rest.split_at(wlen);
                if !o_suffix.eq_ignore_ascii_case(suffix) {
                    return false;
                }
                is_valid_subdomain_bytes(wild)
            }
        }
    }

    #[inline]
    pub fn matches(&self, origin: &str) -> bool {
        self.matches_bytes(origin.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_exact_and_subdomain() {
        let p = OriginPattern::parse("https://*.example.com");
        assert!(p.matches("https://api.example.com"));
        assert!(p.matches("HTTPS://A.B.EXAMPLE.COM"));
        assert!(!p.matches("https://.example.com"));
        assert!(!p.matches("https://evil.com/x.example.com"));
        assert!(!p.matches("https://evil@a.example.com"));
        assert!(validate_origin_pattern("https://*.com", false, false).is_err());
        assert!(validate_origin_pattern("https://*.example.com:8443", false, false).is_ok());
    }
}
