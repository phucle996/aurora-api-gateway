// QUIRK: Bit layouts mirror `AURORA_TLS_*` and `AURORA_WIRE_*` in `adapters/nginx/include/ffi.h`.

pub const TLS_VER_MASK: u16 = 0x0007;
pub const TLS_VER_NONE: u16 = 0;
pub const TLS_VER_LEGACY: u16 = 1;
pub const TLS_VER_12: u16 = 2;
pub const TLS_VER_13: u16 = 3;

pub const TLS_ALPN_SHIFT: u16 = 3;
pub const TLS_ALPN_MASK: u16 = 0x0007 << TLS_ALPN_SHIFT;
pub const TLS_ALPN_NONE: u16 = 0;
pub const TLS_ALPN_H1: u16 = 1;
pub const TLS_ALPN_H2: u16 = 2;
pub const TLS_ALPN_H3: u16 = 3;
pub const TLS_ALPN_OTHER: u16 = 4;

pub const TLS_FLAG_HAS_SNI: u16 = 1 << 6;
pub const TLS_FLAG_HAS_GREASE: u16 = 1 << 7;
pub const TLS_FLAG_HAS_PSK: u16 = 1 << 8;
pub const TLS_FLAG_HAS_CERT_COMPRESS: u16 = 1 << 9;
pub const TLS_FLAG_HAS_ALPS: u16 = 1 << 10;
pub const TLS_FLAG_HAS_SESSION_TICKET: u16 = 1 << 11;

pub const TLS_CIPHER_BUCKET_SHIFT: u16 = 12;
pub const TLS_CIPHER_BUCKET_MASK: u16 = 0x0003 << TLS_CIPHER_BUCKET_SHIFT;
pub const TLS_EXT_BUCKET_SHIFT: u16 = 14;
pub const TLS_EXT_BUCKET_MASK: u16 = 0x0003 << TLS_EXT_BUCKET_SHIFT;

pub const WIRE_PSEUDO_ORDER_MASK: u16 = 0x0007;
pub const WIRE_PSEUDO_OTHER: u16 = 0;
pub const WIRE_PSEUDO_MASP: u16 = 1;
pub const WIRE_PSEUDO_MPAS: u16 = 2;
pub const WIRE_PSEUDO_MSPA: u16 = 3;
pub const WIRE_PSEUDO_MSAP: u16 = 4;
pub const WIRE_PSEUDO_MAPS: u16 = 5;

pub const WIRE_FLAG_ODD_SETTINGS: u16 = 1 << 3;
pub const WIRE_FLAG_NO_RFC7540_PRIORITIES: u16 = 1 << 4;
pub const WIRE_FLAG_OBSERVED: u16 = 1 << 5;

pub const WIRE_INIT_WIN_SHIFT: u16 = 8;
pub const WIRE_INIT_WIN_MASK: u16 = 0x000F << WIRE_INIT_WIN_SHIFT;
pub const WIRE_CONN_WIN_SHIFT: u16 = 12;
pub const WIRE_CONN_WIN_MASK: u16 = 0x0007 << WIRE_CONN_WIN_SHIFT;
