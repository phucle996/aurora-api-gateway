use std::cell::RefCell;
use std::io::{self, Write};
use std::sync::Arc;

use base64::Engine as _;
use bytes::Bytes;
use flate2::Compression;
use flate2::write::{DeflateEncoder, GzEncoder};
use zstd::dict::EncoderDictionary;

pub const BUILTIN_COMMON_JSON_REST_DICT: &[u8] =
    include_bytes!("dictionaries/common_json_rest.dict");

thread_local! {
    static SCRATCH_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(64 * 1024));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CompressionAlgorithm {
    Zstd = 0,
    Brotli = 1,
    Gzip = 2,
    Deflate = 3,
}

impl CompressionAlgorithm {
    #[inline]
    pub fn from_token(token: &str) -> Option<Self> {
        Self::from_token_bytes(token.trim().as_bytes())
    }

    #[inline]
    pub fn from_token_bytes(b: &[u8]) -> Option<Self> {
        match b.len() {
            2 if b.eq_ignore_ascii_case(b"br") => Some(Self::Brotli),
            4 if b.eq_ignore_ascii_case(b"zstd") => Some(Self::Zstd),
            4 if b.eq_ignore_ascii_case(b"gzip") => Some(Self::Gzip),
            6 if b.eq_ignore_ascii_case(b"brotli") => Some(Self::Brotli),
            6 if b.eq_ignore_ascii_case(b"x-gzip") => Some(Self::Gzip),
            7 if b.eq_ignore_ascii_case(b"deflate") => Some(Self::Deflate),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Brotli => "br",
            Self::Gzip => "gzip",
            Self::Deflate => "deflate",
        }
    }

    #[inline(always)]
    pub const fn as_bytes(self) -> &'static [u8] {
        self.as_str().as_bytes()
    }
}

#[inline]
fn parse_qvalue_milli(val: &[u8]) -> Option<u16> {
    let v = val.trim_ascii();
    if v.is_empty() {
        return None;
    }
    if v[0] == b'1' {
        if v.len() == 1 {
            return Some(1000);
        }
        if v[1] != b'.' || v.len() > 5 || !v[2..].iter().all(|&b| b == b'0') {
            return None;
        }
        return Some(1000);
    }
    if v[0] != b'0' {
        return None;
    }
    if v.len() == 1 {
        return Some(0);
    }
    if v[1] != b'.' || v.len() > 5 {
        return None;
    }
    let frac = &v[2..];
    if frac.is_empty() || !frac.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut q = 0u16;
    let mut scale = 100u16;
    for &b in frac {
        q += ((b - b'0') as u16) * scale;
        scale /= 10;
    }
    Some(q)
}

#[inline]
fn parse_item_q(params: &[u8]) -> Option<u16> {
    for param in params.split(|&b| b == b';') {
        let p = param.trim_ascii();
        let Some(eq) = p.iter().position(|&b| b == b'=') else {
            continue;
        };
        if p[..eq].trim_ascii().eq_ignore_ascii_case(b"q") {
            return parse_qvalue_milli(&p[eq + 1..]);
        }
    }
    Some(1000)
}

pub fn negotiate_algorithm(
    accept_encoding: &str,
    supported: &[CompressionAlgorithm],
) -> Option<CompressionAlgorithm> {
    negotiate_algorithm_bytes(accept_encoding.as_bytes(), supported)
}

pub fn negotiate_algorithm_bytes(
    accept_encoding: &[u8],
    supported: &[CompressionAlgorithm],
) -> Option<CompressionAlgorithm> {
    if accept_encoding.is_empty() || supported.is_empty() {
        return None;
    }
    let mut scores = [None::<u16>; 4];
    let mut wildcard_q: Option<u16> = None;

    for raw_item in accept_encoding.split(|&b| b == b',') {
        let item = raw_item.trim_ascii();
        if item.is_empty() {
            continue;
        }
        let (coding_raw, params) = match item.iter().position(|&b| b == b';') {
            Some(semi) => (&item[..semi], &item[semi + 1..]),
            None => (item, b"".as_slice()),
        };
        let coding = coding_raw.trim_ascii();
        let Some(q) = parse_item_q(params) else {
            continue;
        };
        if coding == b"*" {
            wildcard_q = Some(q);
            continue;
        }
        if let Some(alg) = CompressionAlgorithm::from_token_bytes(coding) {
            let slot = &mut scores[alg as usize];
            *slot = Some(slot.map_or(q, |prev| prev.max(q)));
        }
    }

    let mut best: Option<(CompressionAlgorithm, u16)> = None;
    for &alg in supported {
        let q = match scores[alg as usize] {
            Some(v) => v,
            None => wildcard_q.unwrap_or(0),
        };
        if q == 0 {
            continue;
        }
        if best.is_none_or(|(_, best_q)| q > best_q) {
            best = Some((alg, q));
        }
    }
    best.map(|(alg, _)| alg)
}

pub fn is_identity_acceptable(accept_encoding: &str) -> bool {
    is_identity_acceptable_bytes(accept_encoding.as_bytes())
}

pub fn is_identity_acceptable_bytes(accept_encoding: &[u8]) -> bool {
    if accept_encoding.is_empty() {
        return true;
    }
    let mut identity_q: Option<u16> = None;
    let mut wildcard_q: Option<u16> = None;

    for raw_item in accept_encoding.split(|&b| b == b',') {
        let item = raw_item.trim_ascii();
        if item.is_empty() {
            continue;
        }
        let (coding_raw, params) = match item.iter().position(|&b| b == b';') {
            Some(semi) => (&item[..semi], &item[semi + 1..]),
            None => (item, b"".as_slice()),
        };
        let coding = coding_raw.trim_ascii();
        if coding.eq_ignore_ascii_case(b"identity") {
            if let Some(q) = parse_item_q(params) {
                identity_q = Some(q);
            }
        } else if coding == b"*"
            && let Some(q) = parse_item_q(params)
        {
            wildcard_q = Some(q);
        }
    }

    if let Some(q) = identity_q {
        return q > 0;
    }
    if let Some(wq) = wildcard_q {
        return wq > 0;
    }
    true
}

pub(crate) fn resolve_zstd_dict(raw_opt: Option<&str>) -> Result<Option<Vec<u8>>, String> {
    let Some(raw) = raw_opt.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.eq_ignore_ascii_case("common_json_rest")
        || raw.eq_ignore_ascii_case("built-in:common_json_rest")
        || raw.eq_ignore_ascii_case("default")
    {
        return Ok(Some(BUILTIN_COMMON_JSON_REST_DICT.to_vec()));
    }
    base64::prelude::BASE64_STANDARD
        .decode(raw)
        .map(Some)
        .map_err(|_| "zstd_dict must be a known builtin name or valid Base64".to_string())
}

pub(crate) struct CompiledZstdDict {
    dict: Arc<EncoderDictionary<'static>>,
}

impl CompiledZstdDict {
    pub(crate) fn new(bytes: &[u8], level: i32) -> Self {
        Self {
            dict: Arc::new(EncoderDictionary::copy(bytes, level)),
        }
    }
}

pub(crate) fn compress_to_vec(
    alg: CompressionAlgorithm,
    payload: &[u8],
    gzip_level: u32,
    brotli_level: u32,
    zstd_level: i32,
    zstd_dict: Option<&CompiledZstdDict>,
) -> io::Result<Vec<u8>> {
    SCRATCH_BUF.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.clear();
        match alg {
            CompressionAlgorithm::Gzip => {
                let mut enc = GzEncoder::new(&mut *scratch, Compression::new(gzip_level));
                enc.write_all(payload)?;
                enc.finish()?;
            }
            CompressionAlgorithm::Deflate => {
                let mut enc = DeflateEncoder::new(&mut *scratch, Compression::new(gzip_level));
                enc.write_all(payload)?;
                enc.finish()?;
            }
            CompressionAlgorithm::Brotli => {
                let mut enc = brotli::CompressorWriter::new(&mut *scratch, 4096, brotli_level, 20);
                enc.write_all(payload)?;
                enc.flush()?;
                drop(enc);
            }
            CompressionAlgorithm::Zstd => {
                let mut enc = if let Some(d) = zstd_dict {
                    zstd::stream::write::Encoder::with_prepared_dictionary(&mut *scratch, &d.dict)?
                } else {
                    zstd::stream::write::Encoder::new(&mut *scratch, zstd_level)?
                };
                enc.write_all(payload)?;
                enc.finish()?;
            }
        }
        let out = scratch.clone();
        if scratch.capacity() > 512 * 1024 {
            scratch.shrink_to(64 * 1024);
        }
        Ok(out)
    })
}

pub fn encode_gzip(payload: &[u8], level: u32) -> io::Result<Bytes> {
    compress_to_vec(CompressionAlgorithm::Gzip, payload, level, 0, 3, None).map(Bytes::from)
}

pub fn encode_deflate(payload: &[u8], level: u32) -> io::Result<Bytes> {
    compress_to_vec(CompressionAlgorithm::Deflate, payload, level, 0, 3, None).map(Bytes::from)
}

pub fn encode_brotli(payload: &[u8], level: u32) -> io::Result<Bytes> {
    compress_to_vec(CompressionAlgorithm::Brotli, payload, 6, level, 3, None).map(Bytes::from)
}

pub fn encode_zstd(payload: &[u8], level: i32) -> io::Result<Bytes> {
    compress_to_vec(CompressionAlgorithm::Zstd, payload, 6, 4, level, None).map(Bytes::from)
}
