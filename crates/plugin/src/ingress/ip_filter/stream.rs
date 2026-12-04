use aurora_engine::lut::ip::{encode_ipv4_u128, parse_ipv4_bytes, parse_ipv6_u128};
use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse};

use super::config::{ClientIpSource, IpFilterMode, extract_embedded_ipv4};
use super::engine::IpFilterEngine;

pub const X_FORWARDED_FOR: HeaderKey = HeaderKey::from_static("x-forwarded-for");
pub const X_REAL_IP: HeaderKey = HeaderKey::from_static("x-real-ip");

pub const MAX_XFF_HOPS: usize = 16;
pub const MAX_XFF_HEADERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedIp {
    V4(u32),
    V6(u128),
}

impl ParsedIp {
    #[inline(always)]
    pub const fn to_u128(self) -> u128 {
        match self {
            Self::V4(bits) => encode_ipv4_u128(bits),
            Self::V6(bits) => bits,
        }
    }

    #[inline(always)]
    pub const fn from_state_u128(bits: u128) -> Option<Self> {
        if bits == 0 {
            return None;
        }
        if let Some(v4) = extract_embedded_ipv4(bits, false) {
            Some(Self::V4(v4))
        } else {
            Some(Self::V6(bits))
        }
    }
}

pub(crate) struct IpPolicy<'a> {
    pub(crate) mode: IpFilterMode,
    pub(crate) source: ClientIpSource,
    pub(crate) allow: &'a IpFilterEngine,
    pub(crate) deny: &'a IpFilterEngine,
    pub(crate) trusted: &'a IpFilterEngine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderStatus {
    Continue,
    Reject,
    Missing,
}

#[inline]
fn is_valid_port_bytes(port: &[u8]) -> bool {
    if port.is_empty() || port.len() > 5 || port[0] == b'0' {
        return false;
    }
    let mut val: u32 = 0;
    for &b in port {
        if !b.is_ascii_digit() {
            return false;
        }
        val = val * 10 + (b - b'0') as u32;
    }
    (1..=65535).contains(&val)
}

#[inline]
fn parse_ipv6_canonical(bytes: &[u8], has_dots: bool) -> Option<ParsedIp> {
    if bytes.is_empty() || bytes.len() > 45 {
        return None;
    }
    let bits = parse_ipv6_u128(bytes)?;
    if let Some(v4) = extract_embedded_ipv4(bits, has_dots) {
        Some(ParsedIp::V4(v4))
    } else {
        Some(ParsedIp::V6(bits))
    }
}

#[inline]
pub fn parse_ip_bytes(mut bytes: &[u8]) -> Option<ParsedIp> {
    while let Some((&first, rest)) = bytes.split_first() {
        if first == b' ' || first == b'\t' {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last == b' ' || last == b'\t' {
            bytes = rest;
        } else {
            break;
        }
    }
    if bytes.is_empty() {
        return None;
    }

    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        bytes = &bytes[1..bytes.len() - 1];
        if bytes.is_empty() {
            return None;
        }
    }

    if bytes[0] == b'[' {
        let mut close_pos = None;
        let mut has_dots = false;
        for (i, &b) in bytes.iter().enumerate().skip(1) {
            if b == b']' {
                close_pos = Some(i);
                break;
            }
            if b == b'"' {
                return None;
            }
            has_dots |= b == b'.';
        }
        let close = close_pos?;
        let ip_slice = &bytes[1..close];
        let rem = &bytes[close + 1..];
        if !rem.is_empty() && (rem[0] != b':' || !is_valid_port_bytes(&rem[1..])) {
            return None;
        }
        return parse_ipv6_canonical(ip_slice, has_dots);
    }

    let mut first_colon: usize = 0;
    let mut colon_count: u8 = 0;
    let mut has_dots = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b':' {
            if colon_count == 0 {
                first_colon = i;
            }
            colon_count = colon_count.saturating_add(1);
        } else if b == b'.' {
            has_dots = true;
        } else if b == b'"' {
            return None;
        }
    }

    if colon_count == 0 {
        return if has_dots {
            parse_ipv4_bytes(bytes).map(ParsedIp::V4)
        } else {
            None
        };
    }

    if colon_count == 1 && has_dots {
        let ip_slice = &bytes[..first_colon];
        let port_slice = &bytes[first_colon + 1..];
        if !is_valid_port_bytes(port_slice) {
            return None;
        }
        return parse_ipv4_bytes(ip_slice).map(ParsedIp::V4);
    }

    parse_ipv6_canonical(bytes, has_dots)
}

#[inline(always)]
fn is_ip_allowed(
    ip: ParsedIp,
    mode: IpFilterMode,
    allow: &IpFilterEngine,
    deny: &IpFilterEngine,
) -> bool {
    match mode {
        IpFilterMode::AllowList => {
            if !deny.is_empty() && deny.matches_ip(ip) {
                return false;
            }
            allow.matches_ip(ip)
        }
        IpFilterMode::DenyList => {
            if !allow.is_empty() && allow.matches_ip(ip) {
                return true;
            }
            !deny.matches_ip(ip)
        }
    }
}

#[cold]
#[inline(never)]
fn reject_ip(req: &mut L7Request<'_>) -> Action {
    req.headers
        .insert_bypass_static(b"cache-control", b"no-store");
    Action::Respond(LocalResponse::from_static(
        403,
        br#"{"error":"ip_blocked"}"#,
    ))
}

#[inline(always)]
fn eval_single_ip(req: &mut L7Request<'_>, ip: ParsedIp, policy: &IpPolicy<'_>) -> Action {
    if is_ip_allowed(ip, policy.mode, policy.allow, policy.deny) {
        Action::Continue
    } else {
        reject_ip(req)
    }
}

#[inline(always)]
fn eval_missing(req: &mut L7Request<'_>, mode: IpFilterMode) -> Action {
    match mode {
        IpFilterMode::AllowList => reject_ip(req),
        IpFilterMode::DenyList => Action::Continue,
    }
}

#[inline]
fn parse_real_ip_header(req: &L7Request<'_>) -> Result<Option<ParsedIp>, ()> {
    let mut iter = req.headers.get_all(&X_REAL_IP);
    let Some(bytes) = iter.next() else {
        return Ok(None);
    };
    if iter.next().is_some() || bytes.is_empty() || bytes.contains(&b',') {
        return Err(());
    }
    parse_ip_bytes(bytes).map(Some).ok_or(())
}

#[inline]
fn resolve_trusted_xff(req: &L7Request<'_>, trusted: &IpFilterEngine) -> Result<Option<ParsedIp>, ()> {
    let mut hdrs: [&[u8]; MAX_XFF_HEADERS] = [&[]; MAX_XFF_HEADERS];
    let mut hdr_count = 0usize;
    for bytes in req.headers.get_all(&X_FORWARDED_FOR) {
        if hdr_count >= MAX_XFF_HEADERS || bytes.is_empty() {
            return Err(());
        }
        hdrs[hdr_count] = bytes;
        hdr_count += 1;
    }
    if hdr_count == 0 {
        return Ok(None);
    }

    let mut hop_count = 0usize;
    let mut leftmost: Option<ParsedIp> = None;
    for &hdr in hdrs[..hdr_count].iter().rev() {
        for token in hdr.rsplit(|&b| b == b',') {
            if hop_count >= MAX_XFF_HOPS {
                return Err(());
            }
            let ip = parse_ip_bytes(token).ok_or(())?;
            hop_count += 1;
            if !trusted.matches_ip(ip) {
                return Ok(Some(ip));
            }
            leftmost = Some(ip);
        }
    }
    Ok(leftmost)
}

#[inline]
fn eval_xff_all_hops(
    req: &L7Request<'_>,
    mode: IpFilterMode,
    allow: &IpFilterEngine,
    deny: &IpFilterEngine,
) -> HeaderStatus {
    let mut iter = req.headers.get_all(&X_FORWARDED_FOR);
    let Some(first_hdr) = iter.next() else {
        return HeaderStatus::Missing;
    };

    let mut hop_count = 0usize;
    let mut hdr_count = 0usize;
    let mut unallowed = false;
    let has_deny = !deny.is_empty();
    let has_allow = !allow.is_empty();

    let mut current = Some(first_hdr);
    while let Some(bytes) = current {
        hdr_count += 1;
        if hdr_count > MAX_XFF_HEADERS || bytes.is_empty() {
            return HeaderStatus::Reject;
        }
        for token in bytes.split(|&b| b == b',') {
            if hop_count >= MAX_XFF_HOPS {
                return HeaderStatus::Reject;
            }
            let Some(hop_ip) = parse_ip_bytes(token) else {
                return HeaderStatus::Reject;
            };
            hop_count += 1;

            match mode {
                IpFilterMode::AllowList => {
                    if has_deny && deny.matches_ip(hop_ip) {
                        return HeaderStatus::Reject;
                    }
                    unallowed |= !allow.matches_ip(hop_ip);
                }
                IpFilterMode::DenyList => {
                    let excused = has_allow && allow.matches_ip(hop_ip);
                    if !excused && deny.matches_ip(hop_ip) {
                        return HeaderStatus::Reject;
                    }
                }
            }
        }
        current = iter.next();
    }

    if hop_count == 0 || (mode == IpFilterMode::AllowList && unallowed) {
        return HeaderStatus::Reject;
    }
    HeaderStatus::Continue
}

#[inline]
pub(crate) fn evaluate_request(req: &mut L7Request<'_>, policy: &IpPolicy<'_>) -> Action {
    let peer = ParsedIp::from_state_u128(req.state.client_ip);

    if policy.source == ClientIpSource::PeerIp {
        return match peer {
            Some(ip) => eval_single_ip(req, ip, policy),
            None => eval_missing(req, policy.mode),
        };
    }

    if !policy.trusted.is_empty() {
        let Some(peer_ip) = peer else {
            return eval_missing(req, policy.mode);
        };
        if !policy.trusted.matches_ip(peer_ip) {
            return eval_single_ip(req, peer_ip, policy);
        }
        let resolved = match policy.source {
            ClientIpSource::XForwardedFor => resolve_trusted_xff(req, policy.trusted),
            ClientIpSource::XRealIp => parse_real_ip_header(req),
            ClientIpSource::PeerIp => unreachable!(),
        };
        return match resolved {
            Ok(Some(client_ip)) => eval_single_ip(req, client_ip, policy),
            Ok(None) => eval_single_ip(req, peer_ip, policy),
            Err(()) => reject_ip(req),
        };
    }

    let status = match policy.source {
        ClientIpSource::XForwardedFor => {
            eval_xff_all_hops(req, policy.mode, policy.allow, policy.deny)
        }
        ClientIpSource::XRealIp => match parse_real_ip_header(req) {
            Ok(Some(ip)) => {
                if is_ip_allowed(ip, policy.mode, policy.allow, policy.deny) {
                    HeaderStatus::Continue
                } else {
                    HeaderStatus::Reject
                }
            }
            Ok(None) => HeaderStatus::Missing,
            Err(()) => HeaderStatus::Reject,
        },
        ClientIpSource::PeerIp => unreachable!(),
    };

    match status {
        HeaderStatus::Continue => Action::Continue,
        HeaderStatus::Reject => reject_ip(req),
        HeaderStatus::Missing => match peer {
            Some(ip) => eval_single_ip(req, ip, policy),
            None => eval_missing(req, policy.mode),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ip() {
        assert_eq!(parse_ip_bytes(b"192.168.1.1"), Some(ParsedIp::V4(0xC0A8_0101)));
        assert_eq!(parse_ip_bytes(b"192.168.1.1:8080"), Some(ParsedIp::V4(0xC0A8_0101)));
        assert_eq!(parse_ip_bytes(b"\"192.168.1.1\""), Some(ParsedIp::V4(0xC0A8_0101)));
        assert_eq!(
            parse_ip_bytes(b"[2001:db8::1]:8080"),
            Some(ParsedIp::V6(0x2001_0DB8_0000_0000_0000_0000_0000_0001))
        );
        assert_eq!(parse_ip_bytes(b"::ffff:10.0.0.1"), Some(ParsedIp::V4(0x0A00_0001)));
        assert_eq!(parse_ip_bytes(b"64:ff9b::10.0.0.1"), Some(ParsedIp::V4(0x0A00_0001)));
        assert_eq!(parse_ip_bytes(b"::10.0.0.1"), Some(ParsedIp::V4(0x0A00_0001)));
        assert_eq!(parse_ip_bytes(b"::1"), Some(ParsedIp::V6(1)));

        for bad in [
            &b"010.0.0.1"[..],
            b"::ffff:010.0.0.1",
            b"10.0.0.1:0",
            b"10.0.0.1:65536",
            b"10.0.0.1:080",
            b"10.0.0.1:80@evil",
            b"[2001:db8::1]garbage",
            b"\r\n10.0.0.1",
            b"\"\"10.0.0.1\"\"",
            b"not-an-ip",
        ] {
            assert!(parse_ip_bytes(bad).is_none(), "expected None for {bad:?}");
        }
    }
}
