use aurora_engine::lut::ip::{
    format_ipv4_bytes, format_ipv6_bytes, parse_ipv4_bytes, parse_ipv6_u128,
};

use super::stream::ParsedIp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpFilterMode {
    AllowList,
    DenyList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClientIpSource {
    PeerIp,
    #[default]
    XForwardedFor,
    XRealIp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpNetwork {
    V4 { net: u32, mask: u32 },
    V6 { net: u128, mask: u128 },
}

impl IpNetwork {
    pub fn from_cidr(s: &str) -> Result<Self, String> {
        let mut s = s.trim();
        if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
            s = s[1..s.len() - 1].trim();
        }
        if s.is_empty() {
            return Err("CIDR expression cannot be empty".to_string());
        }

        if let Some((ip_str, prefix_str)) = s.split_once('/') {
            let ip_str = ip_str.trim();
            let prefix_str = prefix_str.trim();
            if prefix_str.len() > 1 && prefix_str.starts_with('0') {
                return Err(format!(
                    "Invalid CIDR prefix length '{prefix_str}': leading zeros are not permitted"
                ));
            }
            let prefix: u8 = prefix_str
                .parse()
                .map_err(|e| format!("Invalid CIDR prefix length '{prefix_str}': {e}"))?;

            if let Some(v4_bits) = parse_ipv4_bytes(ip_str.as_bytes()) {
                if prefix > 32 {
                    return Err(format!("IPv4 prefix cannot exceed 32, got {prefix}"));
                }
                let mask = if prefix == 0 {
                    0u32
                } else {
                    !0u32 << (32 - prefix)
                };
                return Ok(Self::V4 {
                    net: v4_bits & mask,
                    mask,
                });
            }

            if let Some(v6_bits) = parse_ipv6_u128(ip_str.as_bytes()) {
                if let Some(v4_bits) = extract_embedded_ipv4(v6_bits, ip_str.contains('.')) {
                    if !(96..=128).contains(&prefix) {
                        return Err(format!(
                            "IPv4-embedded IPv6 prefix must be 96..=128, got {prefix}"
                        ));
                    }
                    let v4_prefix = prefix - 96;
                    let mask = if v4_prefix == 0 {
                        0u32
                    } else {
                        !0u32 << (32 - v4_prefix)
                    };
                    return Ok(Self::V4 {
                        net: v4_bits & mask,
                        mask,
                    });
                }
                if prefix > 128 {
                    return Err(format!("IPv6 prefix cannot exceed 128, got {prefix}"));
                }
                let mask = if prefix == 0 {
                    0u128
                } else {
                    !0u128 << (128 - prefix)
                };
                return Ok(Self::V6 {
                    net: v6_bits & mask,
                    mask,
                });
            }

            return Err(format!("Invalid IP address '{ip_str}'"));
        }

        if let Some(v4_bits) = parse_ipv4_bytes(s.as_bytes()) {
            return Ok(Self::V4 {
                net: v4_bits,
                mask: !0u32,
            });
        }
        if let Some(v6_bits) = parse_ipv6_u128(s.as_bytes()) {
            if let Some(v4_bits) = extract_embedded_ipv4(v6_bits, s.contains('.')) {
                return Ok(Self::V4 {
                    net: v4_bits,
                    mask: !0u32,
                });
            }
            return Ok(Self::V6 {
                net: v6_bits,
                mask: !0u128,
            });
        }
        Err(format!("Invalid IP address '{s}'"))
    }

    #[inline(always)]
    pub fn contains(&self, ip: u128) -> bool {
        if let Some(v4_bits) = extract_embedded_ipv4(ip, false) {
            matches!(*self, Self::V4 { net, mask } if (v4_bits & mask) == net)
        } else {
            matches!(*self, Self::V6 { net, mask } if (ip & mask) == net)
        }
    }

    #[inline(always)]
    pub fn contains_parsed(&self, ip: ParsedIp) -> bool {
        match (*self, ip) {
            (Self::V4 { net, mask }, ParsedIp::V4(bits)) => (bits & mask) == net,
            (Self::V6 { net, mask }, ParsedIp::V6(bits)) => (bits & mask) == net,
            _ => false,
        }
    }

    #[inline]
    pub fn prefix_len(&self) -> u8 {
        match *self {
            Self::V4 { mask, .. } => mask.count_ones() as u8,
            Self::V6 { mask, .. } => mask.count_ones() as u8,
        }
    }

    #[inline]
    pub fn is_exact_ip(&self) -> bool {
        match *self {
            Self::V4 { mask, .. } => mask == !0u32,
            Self::V6 { mask, .. } => mask == !0u128,
        }
    }

    pub fn to_canonical_string(&self) -> String {
        match *self {
            Self::V4 { net, mask } => {
                let (buf, len) = format_ipv4_bytes(net);
                let ip = std::str::from_utf8(&buf[..len]).unwrap_or("0.0.0.0");
                format!("{ip}/{}", mask.count_ones())
            }
            Self::V6 { net, mask } => {
                let (buf, len) = format_ipv6_bytes(net);
                let ip = std::str::from_utf8(&buf[..len]).unwrap_or("::");
                format!("{ip}/{}", mask.count_ones())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpFilterConfig {
    pub mode: IpFilterMode,
    pub allow_cidrs: Vec<IpNetwork>,
    pub deny_cidrs: Vec<IpNetwork>,
    pub client_ip_source: ClientIpSource,
    pub trusted_proxies: Vec<IpNetwork>,
}

impl Default for IpFilterConfig {
    fn default() -> Self {
        Self {
            mode: IpFilterMode::DenyList,
            allow_cidrs: Vec::new(),
            deny_cidrs: Vec::new(),
            client_ip_source: ClientIpSource::default(),
            trusted_proxies: Vec::new(),
        }
    }
}

#[inline]
pub const fn extract_embedded_ipv4(bits: u128, raw_str_has_dots: bool) -> Option<u32> {
    let upper_96 = bits >> 32;
    let lower_32 = bits as u32;
    if upper_96 == 0x0000_FFFF
        || upper_96 == 0xFFFF_0000
        || upper_96 == 0x0064_FF9B_0000_0000_0000_0000
    {
        return Some(lower_32);
    }
    // QUIRK: RFC 4291 §2.5.5.1 deprecated IPv4-compatible `::a.b.c.d` overlaps `::` and `::1`;
    // only treat `0` or `1` as embedded IPv4 when written in dotted-quad syntax.
    if upper_96 == 0 && (raw_str_has_dots || lower_32 > 1) {
        return Some(lower_32);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_parse_and_contains() {
        let v4 = IpNetwork::from_cidr("192.168.1.0/24").unwrap();
        assert!(v4.contains(aurora_engine::lut::ip::parse_ip_u128(b"192.168.1.1").unwrap()));
        assert!(v4.contains(aurora_engine::lut::ip::parse_ip_u128(b"::ffff:192.168.1.50").unwrap()));
        assert!(v4.contains(aurora_engine::lut::ip::parse_ip_u128(b"::ffff:0:192.168.1.50").unwrap()));
        assert!(v4.contains(aurora_engine::lut::ip::parse_ip_u128(b"64:ff9b::192.168.1.50").unwrap()));
        assert!(!v4.contains(aurora_engine::lut::ip::parse_ip_u128(b"192.168.2.1").unwrap()));
        assert_eq!(IpNetwork::from_cidr("::ffff:192.168.1.0/120").unwrap(), v4);

        let v6 = IpNetwork::from_cidr("2001:db8::/32").unwrap();
        assert!(v6.contains(aurora_engine::lut::ip::parse_ip_u128(b"2001:db8:1234::1").unwrap()));
        assert!(!v6.contains(1));
        assert!(IpNetwork::from_cidr("10.0.0.1/33").is_err());
        assert!(IpNetwork::from_cidr("none").is_err());
    }
}
