use crate::lut::HttpMethod;

pub const UNMATCHED_ROUTE_ID: u16 = u16::MAX;
pub const UNASSIGNED_UPSTREAM_ID: u16 = u16::MAX;

#[inline]
pub const fn ja4_fingerprint_id_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    if hash == 0 { 1 } else { hash }
}

#[inline]
pub const fn ja4_fingerprint_id(ja4: &str) -> u64 {
    ja4_fingerprint_id_bytes(ja4.as_bytes())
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
        let ingress_time_nanos = crate::request_id::timestamp_nanos(request_id);
        Self {
            request_id,
            client_ip: 0,
            ingress_time_nanos,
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
    pub const fn with_tls_traits(mut self, tls_traits: u16) -> Self {
        self.tls_traits = tls_traits;
        self
    }

    #[inline(always)]
    pub const fn with_wire_traits(mut self, wire_traits: u16) -> Self {
        self.wire_traits = wire_traits;
        self
    }

    #[inline(always)]
    pub fn with_ingress_time(mut self, ingress_time_nanos: u64) -> Self {
        self.ingress_time_nanos = ingress_time_nanos;
        self
    }

    #[inline(always)]
    pub const fn with_tls(mut self, is_tls: bool) -> Self {
        self.is_tls = is_tls;
        self
    }

    #[inline(always)]
    pub fn ingress_time_sec(&self) -> u64 {
        self.ingress_time_nanos / 1_000_000_000
    }

    #[inline(always)]
    pub const fn with_method(mut self, method: HttpMethod) -> Self {
        self.method = method;
        self
    }

    #[inline(always)]
    pub fn set_method(&mut self, method: HttpMethod) {
        self.method = method;
    }

    #[inline]
    pub fn set_route(&mut self, route_id: u16) {
        self.route_id = route_id;
    }
}
