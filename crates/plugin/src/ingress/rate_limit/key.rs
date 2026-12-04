use aurora_engine::{HeaderKey, L7Request};

use crate::ingress::rate_limit::KeyStrategy;

pub const MAX_HIERARCHICAL_TIERS: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct ExtractedKey {
    pub hash: u64,
    pub tier: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct KeyDigestSet {
    pub items: [ExtractedKey; MAX_HIERARCHICAL_TIERS],
    pub len: usize,
}

impl KeyDigestSet {
    #[inline(always)]
    pub fn as_slice(&self) -> &[ExtractedKey] {
        &self.items[..self.len]
    }
}

#[derive(Clone, Debug)]
enum KeySource {
    ClientIp,
    Route,
    Header(HeaderKey),
}

#[derive(Clone, Debug)]
pub struct CompiledKeyExtractor {
    strategy: KeyStrategy,
    sources: Vec<KeySource>,
    salt: [u64; 2],
}

impl CompiledKeyExtractor {
    pub fn new(strategy: KeyStrategy, raw_headers: &[String], salt: [u64; 2]) -> Self {
        let sources = raw_headers
            .iter()
            .filter_map(|raw| {
                let s = raw.trim();
                if s.is_empty() {
                    return None;
                }
                if s.eq_ignore_ascii_case("client_ip") {
                    Some(KeySource::ClientIp)
                } else if s.eq_ignore_ascii_case("route") {
                    Some(KeySource::Route)
                } else {
                    Some(KeySource::Header(HeaderKey::from_bytes(s.as_bytes())))
                }
            })
            .collect();

        Self {
            strategy,
            sources,
            salt,
        }
    }

    #[inline]
    pub fn extract(&self, req: &L7Request<'_>) -> KeyDigestSet {
        let mut out = KeyDigestSet {
            items: [ExtractedKey { hash: 0, tier: 0 }; MAX_HIERARCHICAL_TIERS],
            len: 0,
        };

        match self.strategy {
            KeyStrategy::ClientIp => {
                out.items[0] = ExtractedKey {
                    hash: hash_client_ip(self.salt, 0, b"ip", req.state.client_ip),
                    tier: 0,
                };
                out.len = 1;
            }
            KeyStrategy::Route => {
                out.items[0] = ExtractedKey {
                    hash: swar_keyed_hash(self.salt, 0, b"rt", req.path),
                    tier: 0,
                };
                out.len = 1;
            }
            KeyStrategy::Header | KeyStrategy::Priority => {
                let tag = if matches!(self.strategy, KeyStrategy::Header) {
                    b"hd"
                } else {
                    b"pr"
                };
                let mut ip_buf = [0u8; 16];
                for src in &self.sources {
                    if let Some(val) = lookup_source_bytes(req, src, &mut ip_buf) {
                        out.items[0] = ExtractedKey {
                            hash: swar_keyed_hash(self.salt, 0, tag, val),
                            tier: 0,
                        };
                        out.len = 1;
                        return out;
                    }
                }
                out.items[0] = ExtractedKey {
                    hash: hash_client_ip(self.salt, 0, b"ip", req.state.client_ip),
                    tier: 0,
                };
                out.len = 1;
            }
            KeyStrategy::Composite => {
                let mut acc = seed_state(self.salt, 0, b"cm");
                let mut ip_buf = [0u8; 16];
                if self.sources.is_empty() {
                    out.items[0] = ExtractedKey {
                        hash: hash_client_ip(self.salt, 0, b"cm", req.state.client_ip),
                        tier: 0,
                    };
                } else {
                    for (idx, src) in self.sources.iter().enumerate() {
                        if idx > 0 {
                            acc = feed_bytes(acc, self.salt, b"|");
                        }
                        let val = lookup_source_bytes(req, src, &mut ip_buf).unwrap_or(b"-");
                        acc = feed_bytes(acc, self.salt, val);
                    }
                    out.items[0] = ExtractedKey {
                        hash: finalize_state(acc, self.salt),
                        tier: 0,
                    };
                }
                out.len = 1;
            }
            KeyStrategy::Hierarchical => {
                let max_tiers = self.sources.len().min(MAX_HIERARCHICAL_TIERS);
                if max_tiers == 0 {
                    out.items[0] = ExtractedKey {
                        hash: hash_client_ip(self.salt, 0, b"hr", req.state.client_ip),
                        tier: 0,
                    };
                    out.len = 1;
                    return out;
                }
                let mut acc = seed_state(self.salt, 0, b"hr");
                let mut ip_buf = [0u8; 16];
                for (tier_idx, src) in self.sources.iter().take(max_tiers).enumerate() {
                    if tier_idx > 0 {
                        acc = feed_bytes(acc, self.salt, b"|");
                    }
                    let val = lookup_source_bytes(req, src, &mut ip_buf).unwrap_or(b"-");
                    acc = feed_bytes(acc, self.salt, val);
                    let tier_mix = acc ^ ((tier_idx as u64 + 1).wrapping_mul(P1));
                    out.items[tier_idx] = ExtractedKey {
                        hash: finalize_state(tier_mix, self.salt),
                        tier: tier_idx as u8,
                    };
                    out.len = tier_idx + 1;
                }
            }
        }

        out
    }
}

#[inline]
fn lookup_source_bytes<'a>(
    req: &'a L7Request<'_>,
    src: &KeySource,
    ip_buf: &'a mut [u8; 16],
) -> Option<&'a [u8]> {
    match src {
        KeySource::ClientIp => {
            if req.state.client_ip == 0 {
                Some(b"no-peer")
            } else {
                *ip_buf = req.state.client_ip.to_be_bytes();
                Some(ip_buf.as_slice())
            }
        }
        KeySource::Route => Some(req.path),
        KeySource::Header(key) => {
            let raw = req.headers.get(key)?;
            let trimmed = trim_ascii_ws(raw);
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
    }
}

#[inline]
fn trim_ascii_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

#[inline]
fn hash_client_ip(salt: [u64; 2], tier: u64, tag: &[u8; 2], client_ip: u128) -> u64 {
    if client_ip == 0 {
        return swar_keyed_hash(salt, tier, tag, b"no-peer");
    }
    let bytes = client_ip.to_be_bytes();
    swar_keyed_hash(salt, tier, tag, &bytes)
}

const P1: u64 = 0x9e37_79b1_85eb_ca87;
const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;

#[inline(always)]
fn mix128(a: u64, b: u64) -> u64 {
    let prod = u128::from(a).wrapping_mul(u128::from(b));
    (prod as u64) ^ ((prod >> 64) as u64)
}

#[inline(always)]
fn seed_state(salt: [u64; 2], tier: u64, tag: &[u8; 2]) -> u64 {
    salt[0] ^ ((tier + 1).wrapping_mul(P1)) ^ u64::from(u16::from_le_bytes(*tag))
}

#[inline]
fn feed_bytes(mut acc: u64, salt: [u64; 2], data: &[u8]) -> u64 {
    let (chunks, tail) = data.as_chunks::<8>();
    for c in chunks {
        acc = mix128(acc ^ u64::from_le_bytes(*c), salt[1] ^ P2);
    }
    let mut tail_word = (data.len() as u64) << 56;
    for (idx, &b) in tail.iter().enumerate() {
        tail_word |= u64::from(b) << (idx * 8);
    }
    mix128(acc ^ tail_word, salt[0] ^ salt[1])
}

#[inline(always)]
fn finalize_state(acc: u64, salt: [u64; 2]) -> u64 {
    let h = mix128(acc ^ (acc >> 31), salt[0] ^ P1);
    if h == 0 { 1 } else { h }
}

#[inline]
pub fn swar_keyed_hash(salt: [u64; 2], tier: u64, tag: &[u8; 2], data: &[u8]) -> u64 {
    let acc = feed_bytes(seed_state(salt, tier, tag), salt, data);
    finalize_state(acc, salt)
}

pub fn deterministic_cluster_salt(key_prefix: &str) -> [u64; 2] {
    const BASE: [u64; 2] = [0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344];
    let a = swar_keyed_hash(BASE, 0, b"c0", key_prefix.as_bytes()) | 1;
    let b = swar_keyed_hash(BASE, 1, b"c1", key_prefix.as_bytes()) | 1;
    [a, b]
}

pub fn plugin_id_hash(plugin_id: &str) -> u64 {
    const BASE: [u64; 2] = [0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9];
    swar_keyed_hash(BASE, 0, b"pl", plugin_id.as_bytes())
}

#[cfg(test)]
mod tests {
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};

    use super::*;

    #[test]
    fn client_ip_ignores_xff_spoofing() {
        let ext = CompiledKeyExtractor::new(
            KeyStrategy::ClientIp,
            &[],
            deterministic_cluster_salt("velda:rl:"),
        );
        let mut h1 = HeaderView::empty();
        h1.insert("x-forwarded-for", b"1.1.1.1");
        let mut r1 = L7Request::new(HttpMethod::Get, b"/", HttpVersion::Http11, h1, &[]);
        r1.state.client_ip = u128::from(std::net::Ipv4Addr::new(10, 0, 0, 5).to_ipv6_mapped());

        let mut h2 = HeaderView::empty();
        h2.insert("x-forwarded-for", b"9.9.9.9");
        let mut r2 = L7Request::new(HttpMethod::Get, b"/", HttpVersion::Http11, h2, &[]);
        r2.state.client_ip = r1.state.client_ip;

        assert_eq!(ext.extract(&r1).items[0].hash, ext.extract(&r2).items[0].hash);
    }

    #[test]
    fn hierarchical_cascades_and_matches_cluster_salt() {
        let s1 = deterministic_cluster_salt("velda:rl:");
        let s2 = deterministic_cluster_salt("velda:rl:");
        assert_eq!(s1, s2);

        let ext = CompiledKeyExtractor::new(
            KeyStrategy::Hierarchical,
            &["x-tenant-id".into(), "client_ip".into()],
            s1,
        );
        let mut h1 = HeaderView::empty();
        h1.insert("x-tenant-id", b"acme");
        let mut r1 = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, h1, &[]);
        r1.state.client_ip = 1;

        let mut h2 = HeaderView::empty();
        h2.insert("x-tenant-id", b"acme");
        let mut r2 = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, h2, &[]);
        r2.state.client_ip = 2;

        let d1 = ext.extract(&r1);
        let d2 = ext.extract(&r2);
        assert_eq!(d1.len, 2);
        assert_eq!(d1.items[0].hash, d2.items[0].hash);
        assert_ne!(d1.items[1].hash, d2.items[1].hash);
    }
}
