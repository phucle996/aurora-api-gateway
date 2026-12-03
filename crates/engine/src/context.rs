use crate::lut::HttpMethod;

pub const UNMATCHED_ROUTE_ID: u16 = u16::MAX;
pub const UNASSIGNED_UPSTREAM_ID: u16 = u16::MAX;

#[inline]
pub const fn ja4_fingerprint_id(ja4: &str) -> u64 {
    let bytes = ja4.as_bytes();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    if hash == 0 { 1 } else { hash }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestState {
    pub request_id: u128,
    pub client_ip: u128,
    pub ingress_time_nanos: u64,
    pub ja4: u64,
    pub route_id: u16,
    pub upstream_id: u16,
    pub tls_traits: u16,
    pub wire_traits: u16,
    pub method: HttpMethod,
    pub is_tls: bool,
}

const _: () = assert!(std::mem::size_of::<RequestState>() == 64);

impl Default for RequestState {
    #[inline]
    fn default() -> Self {
        Self::new(0)
    }
}

impl RequestState {
    #[inline]
    pub const fn new(request_id: u128) -> Self {
        Self {
            request_id,
            client_ip: 0,
            ingress_time_nanos: crate::request_id::timestamp_nanos(request_id),
            ja4: 0,
            route_id: UNMATCHED_ROUTE_ID,
            upstream_id: UNASSIGNED_UPSTREAM_ID,
            tls_traits: 0,
            wire_traits: 0,
            method: HttpMethod::Unknown,
            is_tls: false,
        }
    }

    #[inline(always)]
    pub const fn ingress_time_sec(&self) -> u64 {
        self.ingress_time_nanos / 1_000_000_000
    }
}
