pub mod decimal;
pub mod ip;
pub mod method;

pub use ip::{
    encode_ip_u128, encode_ipv4_u128, encode_upstream_ip_u32, fast_write_ip, format_ip_bytes,
    is_ipv4_mapped_u128, parse_ip_u128, parse_ipv4_bytes, parse_ipv6_u128,
};
pub use method::{HTTP_METHOD_NAMES, HttpMethod};

const _: () = assert!(std::mem::size_of::<HttpMethod>() == 1);
