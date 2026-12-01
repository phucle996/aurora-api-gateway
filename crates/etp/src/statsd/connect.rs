//! StatsD-local UDP integer endpoint resolver and LKG IP freeze (`StatsdTargetAddr`).
//!
//! ```text
//!   StatsdTargetAddr::parse(host, port)
//!     ├─► Ip  { ip_u128, port_be, addr }               [zero DNS]
//!     └─► Dns { host, port, port_be, SeqLock(lo, hi) } [freeze first lookup atomically]
//! ```

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

/// Pre-encoded UDP endpoint target isolating integer literals vs SeqLock-cached DNS.
#[derive(Debug)]
pub enum StatsdTargetAddr {
    Ip {
        ip_u128: u128,
        port_be: u16,
        addr: SocketAddr,
    },
    Dns {
        host: Box<str>,
        port: u16,
        port_be: u16,
        cached_ip_lo: AtomicU64,
        cached_ip_hi: AtomicU64,
        cached_ip_seq: AtomicU64,
    },
}

impl Clone for StatsdTargetAddr {
    fn clone(&self) -> Self {
        match self {
            Self::Ip {
                ip_u128,
                port_be,
                addr,
            } => Self::Ip {
                ip_u128: *ip_u128,
                port_be: *port_be,
                addr: *addr,
            },
            Self::Dns {
                host,
                port,
                port_be,
                ..
            } => {
                let ip = self.cached_ip_u128();
                Self::Dns {
                    host: host.clone(),
                    port: *port,
                    port_be: *port_be,
                    cached_ip_lo: AtomicU64::new(ip as u64),
                    cached_ip_hi: AtomicU64::new((ip >> 64) as u64),
                    cached_ip_seq: AtomicU64::new(0),
                }
            }
        }
    }
}

#[inline(always)]
pub(crate) fn ip_u128_to_socket_addr(ip_u128: u128, port_be: u16) -> SocketAddr {
    if aurora_engine::lut::ip::is_v4_u128(ip_u128) {
        SocketAddr::V4(aurora_engine::lut::ip::v4itoaddr(ip_u128, port_be))
    } else {
        SocketAddr::V6(aurora_engine::lut::ip::v6itoaddr(ip_u128, port_be))
    }
}

impl StatsdTargetAddr {
    pub fn parse(host: &str, port: u16) -> Self {
        Self::parse_with_seed(host, port, None)
    }

    pub fn parse_with_seed(host: &str, port: u16, seed_ip: Option<[u8; 16]>) -> Self {
        let trimmed = host.trim();
        let clean_host = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        let port_be = port.to_be();

        if let Some(ip_u128) = aurora_engine::lut::ip::parse_ip_u128(clean_host.as_bytes()) {
            let addr = ip_u128_to_socket_addr(ip_u128, port_be);
            Self::Ip {
                ip_u128,
                port_be,
                addr,
            }
        } else {
            let seed_u128 = seed_ip.map(u128::from_le_bytes).unwrap_or(0);
            Self::Dns {
                host: clean_host.into(),
                port,
                port_be,
                cached_ip_lo: AtomicU64::new(seed_u128 as u64),
                cached_ip_hi: AtomicU64::new((seed_u128 >> 64) as u64),
                cached_ip_seq: AtomicU64::new(0),
            }
        }
    }

    #[inline]
    pub fn cached_ip_u128(&self) -> u128 {
        match self {
            Self::Ip { ip_u128, .. } => *ip_u128,
            Self::Dns {
                cached_ip_lo,
                cached_ip_hi,
                cached_ip_seq,
                ..
            } => loop {
                let seq1 = cached_ip_seq.load(Ordering::Acquire);
                if (seq1 & 1) != 0 {
                    std::hint::spin_loop();
                    continue;
                }
                let lo = cached_ip_lo.load(Ordering::Acquire);
                let hi = cached_ip_hi.load(Ordering::Acquire);
                std::sync::atomic::fence(Ordering::Acquire);
                let seq2 = cached_ip_seq.load(Ordering::Relaxed);
                if seq1 == seq2 {
                    return ((hi as u128) << 64) | (lo as u128);
                }
            },
        }
    }

    #[inline]
    pub(crate) fn freeze_ip(&self, ip: std::net::IpAddr) {
        if let Self::Dns {
            cached_ip_lo,
            cached_ip_hi,
            cached_ip_seq,
            ..
        } = self
        {
            let ip_u128 = aurora_engine::lut::ip::encode_ip_u128(ip);
            let mut seq = cached_ip_seq.load(Ordering::Relaxed);
            loop {
                if (seq & 1) != 0 {
                    std::hint::spin_loop();
                    seq = cached_ip_seq.load(Ordering::Relaxed);
                    continue;
                }
                match cached_ip_seq.compare_exchange_weak(
                    seq,
                    seq.wrapping_add(1),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(observed) => seq = observed,
                }
            }
            std::sync::atomic::fence(Ordering::Release);
            cached_ip_lo.store(ip_u128 as u64, Ordering::Release);
            cached_ip_hi.store((ip_u128 >> 64) as u64, Ordering::Release);
            cached_ip_seq.store(seq.wrapping_add(2), Ordering::Release);
        }
    }
}
