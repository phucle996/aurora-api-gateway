use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum HttpMethod {
    #[default]
    Unknown = 0,
    Get = 1,
    Post = 2,
    Put = 3,
    Delete = 4,
    Head = 5,
    Options = 6,
    Patch = 7,
    Connect = 8,
    Trace = 9,
}

pub static HTTP_METHOD_NAMES: [&str; 10] = [
    "NONE", "GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS", "PATCH", "CONNECT", "TRACE",
];

const METHOD_ALL: [HttpMethod; 10] = [
    HttpMethod::Unknown,
    HttpMethod::Get,
    HttpMethod::Post,
    HttpMethod::Put,
    HttpMethod::Delete,
    HttpMethod::Head,
    HttpMethod::Options,
    HttpMethod::Patch,
    HttpMethod::Connect,
    HttpMethod::Trace,
];

const _: () = assert!(METHOD_ALL.len() == HTTP_METHOD_NAMES.len());
const _: () = assert!(std::mem::size_of::<HttpMethod>() == 1);

impl HttpMethod {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        if (v as usize) < METHOD_ALL.len() {
            METHOD_ALL[v as usize]
        } else {
            Self::Unknown
        }
    }

    #[inline(always)]
    pub const fn try_from_u8(v: u8) -> Option<Self> {
        if (v as usize) < METHOD_ALL.len() {
            Some(METHOD_ALL[v as usize])
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_str(self) -> &'static str {
        HTTP_METHOD_NAMES[self as usize]
    }

    #[inline(always)]
    pub const fn as_bytes(self) -> &'static [u8] {
        HTTP_METHOD_NAMES[self as usize].as_bytes()
    }

    #[inline(always)]
    pub const fn from_bytes(b: &[u8]) -> Self {
        match b.len() {
            3 => match (b[0], b[1], b[2]) {
                (b'G', b'E', b'T') | (b'g', b'e', b't') => Self::Get,
                (b'P', b'U', b'T') | (b'p', b'u', b't') => Self::Put,
                _ => Self::Unknown,
            },
            4 => match (b[0], b[1], b[2], b[3]) {
                (b'P', b'O', b'S', b'T') | (b'p', b'o', b's', b't') => Self::Post,
                (b'H', b'E', b'A', b'D') | (b'h', b'e', b'a', b'd') => Self::Head,
                _ => Self::Unknown,
            },
            5 => match (b[0], b[1], b[2], b[3], b[4]) {
                (b'P', b'A', b'T', b'C', b'H') | (b'p', b'a', b't', b'c', b'h') => Self::Patch,
                (b'T', b'R', b'A', b'C', b'E') | (b't', b'r', b'a', b'c', b'e') => Self::Trace,
                _ => Self::Unknown,
            },
            6 => match (b[0], b[1], b[2], b[3], b[4], b[5]) {
                (b'D', b'E', b'L', b'E', b'T', b'E') | (b'd', b'e', b'l', b'e', b't', b'e') => {
                    Self::Delete
                }
                _ => Self::Unknown,
            },
            7 => match (b[0], b[1], b[2], b[3], b[4], b[5], b[6]) {
                (b'O', b'P', b'T', b'I', b'O', b'N', b'S')
                | (b'o', b'p', b't', b'i', b'o', b'n', b's') => Self::Options,
                (b'C', b'O', b'N', b'N', b'E', b'C', b'T')
                | (b'c', b'o', b'n', b'n', b'e', b'c', b't') => Self::Connect,
                _ => Self::Unknown,
            },
            _ => Self::Unknown,
        }
    }
}

impl TryFrom<u8> for HttpMethod {
    type Error = u8;

    #[inline(always)]
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        Self::try_from_u8(v).ok_or(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_method() {
        for i in 0..10u8 {
            let m = HttpMethod::from_u8(i);
            assert_eq!(m as u8, i);
            assert_eq!(HTTP_METHOD_NAMES[i as usize], m.as_str());
            assert_eq!(HttpMethod::try_from_u8(i), Some(m));
        }
        assert_eq!(HttpMethod::from_u8(10), HttpMethod::Unknown);
        assert!(HttpMethod::try_from_u8(10).is_none());
        assert_eq!(HttpMethod::from_bytes(b"GET"), HttpMethod::Get);
        assert_eq!(HttpMethod::from_bytes(b"post"), HttpMethod::Post);
        assert_eq!(HttpMethod::from_bytes(b"DELETE"), HttpMethod::Delete);
        assert_eq!(HttpMethod::from_bytes(b"OPTIONS"), HttpMethod::Options);
        assert_eq!(HttpMethod::from_bytes(b"OPTIXYZ"), HttpMethod::Unknown);
        assert_eq!(HttpMethod::from_bytes(b"CONNECT"), HttpMethod::Connect);
        assert_eq!(HttpMethod::from_bytes(b"CONN123"), HttpMethod::Unknown);
    }
}
