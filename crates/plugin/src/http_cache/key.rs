use aurora_engine::{HeaderKey, HeaderView, HttpMethod};

const KEY_PSEUDO_AUTHORITY: HeaderKey = HeaderKey::from_static(":authority");
const KEY_PSEUDO_PATH: HeaderKey = HeaderKey::from_static(":path");
const KEY_HOST: HeaderKey = HeaderKey::from_static("host");

#[derive(Debug, Clone)]
pub struct CompiledKeyHeader {
    pub key: HeaderKey,
}

pub fn compile_key_headers(names: &[String]) -> Box<[CompiledKeyHeader]> {
    let mut norm: Vec<String> = names
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    norm.sort_unstable();
    norm.dedup();
    norm.into_iter()
        .map(|n| CompiledKeyHeader {
            key: HeaderKey::from_bytes(n.as_bytes()),
        })
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[inline]
pub fn extract_egress_uri_parts<'a>(req_headers: &'a HeaderView<'a>) -> (&'a [u8], &'a [u8], &'a [u8]) {
    let host = req_headers
        .get(&KEY_PSEUDO_AUTHORITY)
        .or_else(|| req_headers.get(&KEY_HOST))
        .unwrap_or(b"");
    let raw_uri = req_headers.get(&KEY_PSEUDO_PATH).unwrap_or(b"/");
    let (path, query) = match raw_uri.iter().position(|&b| b == b'?') {
        Some(q) => (&raw_uri[..q], &raw_uri[q + 1..]),
        None => (raw_uri, b"".as_slice()),
    };
    (host, path, query)
}

#[inline(always)]
fn sipround(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13);
    *v1 ^= *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16);
    *v3 ^= *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21);
    *v3 ^= *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17);
    *v1 ^= *v2;
    *v2 = v2.rotate_left(32);
}

struct Sip128Hasher {
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    buf: [u8; 8],
    buf_len: usize,
    total_len: usize,
}

impl Sip128Hasher {
    #[inline(always)]
    fn new(k0: u64, k1: u64) -> Self {
        Self {
            v0: 0x736f_6d65_7073_6575u64 ^ k0,
            v1: (0x646f_7261_6e64_6f6du64 ^ k1) ^ 0xee,
            v2: 0x6c79_6765_6e65_7261u64 ^ k0,
            v3: 0x7465_6462_7974_6573u64 ^ k1,
            buf: [0u8; 8],
            buf_len: 0,
            total_len: 0,
        }
    }

    #[inline(always)]
    fn compress(&mut self, m: u64) {
        self.v3 ^= m;
        sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        self.v0 ^= m;
    }

    #[inline]
    fn write(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len());
        if self.buf_len > 0 {
            let need = 8 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..8].copy_from_slice(&data[..need]);
            let m = u64::from_le_bytes(self.buf);
            self.compress(m);
            self.buf_len = 0;
            data = &data[need..];
        }
        let (chunks, rem) = data.as_chunks::<8>();
        for c in chunks {
            self.compress(u64::from_le_bytes(*c));
        }
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    #[inline]
    fn write_len_prefixed(&mut self, slice: &[u8]) {
        self.write(&(slice.len() as u32).to_le_bytes());
        self.write(slice);
    }

    #[inline]
    fn finish(mut self) -> u128 {
        let mut b = ((self.total_len as u64) & 0xff) << 56;
        for i in 0..self.buf_len {
            b |= (self.buf[i] as u64) << (i * 8);
        }
        self.compress(b);

        self.v2 ^= 0xee;
        for _ in 0..4 {
            sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        }
        let lo = self.v0 ^ self.v1 ^ self.v2 ^ self.v3;

        self.v1 ^= 0xdd;
        for _ in 0..4 {
            sipround(&mut self.v0, &mut self.v1, &mut self.v2, &mut self.v3);
        }
        let hi = self.v0 ^ self.v1 ^ self.v2 ^ self.v3;
        (lo as u128) | ((hi as u128) << 64)
    }
}

pub struct CacheKeyInput<'a> {
    pub k0: u64,
    pub k1: u64,
    pub route_id: u16,
    pub method: HttpMethod,
    pub host: &'a [u8],
    pub path: &'a [u8],
    pub query: &'a [u8],
    pub headers: &'a HeaderView<'a>,
    pub key_headers: &'a [CompiledKeyHeader],
}

#[inline]
pub fn hash_route_request(input: &CacheKeyInput<'_>) -> u128 {
    let mut h = Sip128Hasher::new(input.k0, input.k1);
    let prefix = [
        (input.route_id & 0xFF) as u8,
        (input.route_id >> 8) as u8,
        input.method as u8,
        0,
    ];
    h.write(&prefix);
    let norm_host = input.host.trim_ascii();
    h.write(&(norm_host.len() as u32).to_le_bytes());
    let mut lower_buf = [0u8; 128];
    if norm_host.len() <= lower_buf.len() {
        for (dst, &src) in lower_buf.iter_mut().zip(norm_host.iter()) {
            *dst = src.to_ascii_lowercase();
        }
        h.write(&lower_buf[..norm_host.len()]);
    } else {
        for &b in norm_host {
            h.write(&[b.to_ascii_lowercase()]);
        }
    }
    let clean_path = if input.path.is_empty() { b"/" } else { input.path };
    h.write_len_prefixed(clean_path);
    h.write_len_prefixed(input.query);

    for kh in input.key_headers {
        let mut count = 0u32;
        for val in input.headers.get_all(&kh.key) {
            count += 1;
            h.write_len_prefixed(val.trim_ascii());
        }
        h.write(&count.to_le_bytes());
    }
    h.finish()
}
