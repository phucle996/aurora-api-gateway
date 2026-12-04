use std::mem::MaybeUninit;

use aurora_engine::{HeaderKey, HeaderView, HttpMethod};
use base64::prelude::*;
use ring::{digest, hmac};

use super::validation::is_valid_header_name;
use crate::error::PluginError;

const KEY_HOST: HeaderKey = HeaderKey::from_static("host");
const STAGE_BUF_LEN: usize = 512;
const HEX_INVALID: u8 = 0xFF;

const HEX_LUT: [u8; 256] = {
    let mut t = [HEX_INVALID; 256];
    let mut i = 0usize;
    while i < 10 {
        t[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut i = 0usize;
    while i < 6 {
        t[b'a' as usize + i] = (10 + i) as u8;
        t[b'A' as usize + i] = (10 + i) as u8;
        i += 1;
    }
    t
};

pub struct CanonicalRequest<'a> {
    pub method: HttpMethod,
    pub path: &'a [u8],
    pub query: &'a [u8],
    pub headers: &'a HeaderView<'a>,
    pub authority: Option<&'a [u8]>,
    pub payload_hash: &'a [u8],
}

pub struct SignedHeadersSpec {
    pub h1_headers: Box<[(HeaderKey, Box<[u8]>)]>,
    pub h2_before_host: Box<[(HeaderKey, Box<[u8]>)]>,
    pub h2_has_host: bool,
    pub h2_after_host: Box<[(HeaderKey, Box<[u8]>)]>,
    pub joined_line: Box<[u8]>,
}

impl SignedHeadersSpec {
    pub fn compile(signed_headers: &[String], plugin_id: &str) -> Result<Self, PluginError> {
        let mut h1_headers = Vec::with_capacity(signed_headers.len());
        let mut h2_before_host = Vec::new();
        let mut h2_after_host = Vec::new();
        let mut h2_has_host = false;
        let mut joined_names = Vec::with_capacity(signed_headers.len());

        for h in signed_headers {
            let lower = h.trim().to_ascii_lowercase();
            if !is_valid_header_name(&lower) {
                return Err(PluginError::Config(format!(
                    "Invalid signed_header '{h}' for plugin '{plugin_id}'"
                )));
            }
            joined_names.push(lower.clone());

            let key = HeaderKey::from_bytes(lower.as_bytes());
            let is_host = lower == "host";
            let mut prefix = lower.into_bytes();
            prefix.push(b':');
            let prefix_boxed = prefix.into_boxed_slice();

            h1_headers.push((key.clone(), prefix_boxed.clone()));

            if is_host {
                h2_has_host = true;
            } else if !h2_has_host {
                h2_before_host.push((key, prefix_boxed));
            } else {
                h2_after_host.push((key, prefix_boxed));
            }
        }

        let mut joined_line = joined_names.join(";").into_bytes();
        joined_line.push(b'\n');

        Ok(Self {
            h1_headers: h1_headers.into_boxed_slice(),
            h2_before_host: h2_before_host.into_boxed_slice(),
            h2_has_host,
            h2_after_host: h2_after_host.into_boxed_slice(),
            joined_line: joined_line.into_boxed_slice(),
        })
    }
}

struct HmacStager {
    ctx: hmac::Context,
    buf: [MaybeUninit<u8>; STAGE_BUF_LEN],
    len: usize,
}

impl HmacStager {
    #[inline(always)]
    fn new(key: &hmac::Key) -> Self {
        Self {
            ctx: hmac::Context::with_key(key),
            buf: [const { MaybeUninit::uninit() }; STAGE_BUF_LEN],
            len: 0,
        }
    }

    #[inline(always)]
    fn push(&mut self, data: &[u8]) {
        let n = data.len();
        if n == 0 {
            return;
        }
        if self.len + n <= STAGE_BUF_LEN {
            // SAFETY: `self.len + n <= STAGE_BUF_LEN`, and `data` cannot overlap stack `self.buf`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    self.buf.as_mut_ptr().add(self.len).cast::<u8>(),
                    n,
                );
            }
            self.len += n;
            return;
        }
        self.push_overflow(data);
    }

    #[inline(always)]
    fn push_byte(&mut self, b: u8) {
        if self.len < STAGE_BUF_LEN {
            self.buf[self.len].write(b);
            self.len += 1;
            return;
        }
        self.push_overflow(&[b]);
    }

    #[cold]
    #[inline(never)]
    fn push_overflow(&mut self, data: &[u8]) {
        if self.len > 0 {
            // SAFETY: `self.buf[..self.len]` was initialized by prior `push`/`push_byte` calls.
            let staged =
                unsafe { core::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), self.len) };
            self.ctx.update(staged);
            self.len = 0;
        }
        if data.len() >= STAGE_BUF_LEN {
            self.ctx.update(data);
        } else {
            // SAFETY: `data.len() < STAGE_BUF_LEN`, and `data` cannot overlap stack `self.buf`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    self.buf.as_mut_ptr().cast::<u8>(),
                    data.len(),
                );
            }
            self.len = data.len();
        }
    }

    #[inline(always)]
    fn finish(mut self) -> hmac::Tag {
        if self.len > 0 {
            // SAFETY: `self.buf[..self.len]` was initialized by prior `push`/`push_byte` calls.
            let staged =
                unsafe { core::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), self.len) };
            self.ctx.update(staged);
        }
        self.ctx.sign()
    }
}

#[inline(never)]
fn feed_canonical_query_multi(stager: &mut HmacStager, query: &[u8]) {
    let mut stack_pairs: [MaybeUninit<(&[u8], &[u8])>; 16] = [const { MaybeUninit::uninit() }; 16];
    let mut count = 0usize;
    let mut overflow: Vec<(&[u8], &[u8])> = Vec::new();

    for part in query.split(|&b| b == b'&') {
        if part.is_empty() {
            continue;
        }
        let pair = match memchr::memchr(b'=', part) {
            Some(eq) => (&part[..eq], &part[eq + 1..]),
            None => (part, &[][..]),
        };
        if overflow.is_empty() && count < stack_pairs.len() {
            stack_pairs[count].write(pair);
            count += 1;
        } else {
            if overflow.is_empty() {
                overflow.reserve(count + 4);
                for slot in &stack_pairs[..count] {
                    // SAFETY: `stack_pairs[..count]` elements were initialized above.
                    overflow.push(unsafe { slot.assume_init() });
                }
            }
            overflow.push(pair);
        }
    }

    let slice: &mut [(&[u8], &[u8])] = if !overflow.is_empty() {
        &mut overflow
    } else {
        // SAFETY: `stack_pairs[..count]` elements were initialized in the loop above.
        unsafe { core::slice::from_raw_parts_mut(stack_pairs.as_mut_ptr().cast(), count) }
    };

    slice.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));

    for (idx, (k, v)) in slice.iter().enumerate() {
        if idx > 0 {
            stager.push_byte(b'&');
        }
        stager.push(k);
        stager.push_byte(b'=');
        stager.push(v);
    }
}

#[inline(always)]
fn feed_canonical_query(stager: &mut HmacStager, query: &[u8]) {
    if query.is_empty() {
        return;
    }
    if memchr::memchr(b'&', query).is_none() {
        stager.push(query);
        if memchr::memchr(b'=', query).is_none() {
            stager.push_byte(b'=');
        }
        return;
    }
    feed_canonical_query_multi(stager, query);
}

#[inline(always)]
fn feed_prehashed_header(
    stager: &mut HmacStager,
    headers: &HeaderView<'_>,
    key: &HeaderKey,
    prefix: &[u8],
) {
    stager.push(prefix);
    let mut vals = headers.get_all(key);
    if let Some(first) = vals.next() {
        stager.push(first.trim_ascii());
        for extra in vals {
            stager.push_byte(b',');
            stager.push(extra.trim_ascii());
        }
    }
    stager.push_byte(b'\n');
}

#[inline]
pub fn sign_canonical_request(
    key: &hmac::Key,
    req: &CanonicalRequest<'_>,
    spec: &SignedHeadersSpec,
) -> hmac::Tag {
    let mut stager = HmacStager::new(key);

    stager.push(req.method.as_bytes());
    stager.push_byte(b'\n');

    let path = if req.path.is_empty() {
        b"/".as_slice()
    } else {
        req.path
    };
    stager.push(path);
    stager.push_byte(b'\n');

    feed_canonical_query(&mut stager, req.query);
    stager.push_byte(b'\n');

    if req.authority.is_none() {
        for (hkey, prefix) in spec.h1_headers.iter() {
            feed_prehashed_header(&mut stager, req.headers, hkey, prefix);
        }
    } else {
        for (hkey, prefix) in spec.h2_before_host.iter() {
            feed_prehashed_header(&mut stager, req.headers, hkey, prefix);
        }
        if spec.h2_has_host {
            stager.push(b"host:");
            let mut vals = req.headers.get_all(&KEY_HOST);
            if let Some(first) = vals.next() {
                stager.push(first.trim_ascii());
                for extra in vals {
                    stager.push_byte(b',');
                    stager.push(extra.trim_ascii());
                }
            } else if let Some(auth) = req.authority {
                stager.push(auth.trim_ascii());
            }
            stager.push_byte(b'\n');
        }
        for (hkey, prefix) in spec.h2_after_host.iter() {
            feed_prehashed_header(&mut stager, req.headers, hkey, prefix);
        }
    }

    stager.push(&spec.joined_line);
    stager.push(req.payload_hash);

    stager.finish()
}

#[inline(always)]
pub fn decode_hex_to_buf(hex: &[u8], out: &mut [u8]) -> Option<usize> {
    if hex.len() != out.len() * 2 {
        return None;
    }
    let mut bad = 0u8;
    for (dst, chunk) in out.iter_mut().zip(hex.as_chunks::<2>().0.iter()) {
        let hi = HEX_LUT[chunk[0] as usize];
        let lo = HEX_LUT[chunk[1] as usize];
        bad |= hi | lo;
        *dst = (hi << 4) | lo;
    }
    ((bad & 0xF0) == 0).then_some(out.len())
}

#[inline(always)]
pub(crate) fn normalize_hex64(src: &[u8], out: &mut [u8; 64]) -> bool {
    if src.len() != 64 {
        return false;
    }
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
    let mut bad = 0u8;
    for (dst, &b) in out.iter_mut().zip(src.iter()) {
        let nib = HEX_LUT[b as usize];
        bad |= nib;
        *dst = HEX_CHARS[(nib & 0x0F) as usize];
    }
    (bad & 0xF0) == 0
}

#[inline(always)]
pub fn decode_client_signature(
    client_sig: &[u8],
    is_sha512: bool,
    is_base64: bool,
    out_digest: &mut [u8; 64],
) -> Option<usize> {
    let raw_len = if is_sha512 { 64 } else { 32 };
    if is_base64 {
        let expected_b64_len = if is_sha512 { 88 } else { 44 };
        if client_sig.len() != expected_b64_len {
            return None;
        }
        let decoded_len = BASE64_STANDARD.decode_slice(client_sig, out_digest).ok()?;
        (decoded_len == raw_len).then_some(raw_len)
    } else {
        decode_hex_to_buf(client_sig, &mut out_digest[..raw_len])
    }
}

#[inline]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let (a_chunks, a_rem) = a.as_chunks::<8>();
    let (b_chunks, b_rem) = b.as_chunks::<8>();
    let mut diff_w = 0u64;
    for (x, y) in a_chunks.iter().zip(b_chunks.iter()) {
        diff_w |= core::hint::black_box(u64::from_ne_bytes(*x) ^ u64::from_ne_bytes(*y));
    }
    let mut diff_b = 0u8;
    for (&x, &y) in a_rem.iter().zip(b_rem.iter()) {
        diff_b |= core::hint::black_box(x ^ y);
    }
    core::hint::black_box(diff_w | u64::from(diff_b)) == 0
}

#[inline]
pub fn compute_sha256(payload: &[u8]) -> [u8; 32] {
    let d = digest::digest(&digest::SHA256, payload);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

#[repr(C, align(8))]
pub struct StreamingSha256Storage {
    pub words: [u64; 32],
}

const _: () = assert!(!std::mem::needs_drop::<digest::Context>());
const _: () =
    assert!(std::mem::size_of::<digest::Context>() <= std::mem::size_of::<StreamingSha256Storage>());
const _: () = assert!(
    std::mem::align_of::<digest::Context>() <= std::mem::align_of::<StreamingSha256Storage>()
);

/// # Safety
/// `storage` must be non-null, writable, and 8-byte aligned for `StreamingSha256Storage`.
#[inline]
pub unsafe fn streaming_sha256_init(storage: *mut StreamingSha256Storage) {
    // SAFETY: Caller passes aligned non-null storage of >= size_of::<digest::Context>().
    unsafe {
        storage
            .cast::<digest::Context>()
            .write(digest::Context::new(&digest::SHA256));
    }
}

/// # Safety
/// `storage` must have been initialized by `streaming_sha256_init` and not yet finished.
#[inline]
pub unsafe fn streaming_sha256_update(storage: *mut StreamingSha256Storage, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    // SAFETY: Caller initialized `storage` via `streaming_sha256_init` and has not finished it yet.
    let ctx = unsafe { &mut *storage.cast::<digest::Context>() };
    ctx.update(data);
}

/// # Safety
/// `storage` must have been initialized by `streaming_sha256_init` and is consumed exactly once.
#[inline]
pub unsafe fn streaming_sha256_finish(storage: *mut StreamingSha256Storage) -> [u8; 32] {
    // SAFETY: Caller moves initialized context out once (`digest::Context` has no Drop glue).
    let ctx = unsafe { storage.cast::<digest::Context>().read() };
    let d = ctx.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire_baked::format_hex64;

    #[test]
    fn sign_canonical() {
        let mut h1_headers = HeaderView::empty();
        h1_headers.insert("host", b"api.aurora.io");
        h1_headers.insert("x-timestamp", b"1729600000");
        h1_headers.insert("x-nonce", b"abc-123");

        let mut h2_headers = HeaderView::empty();
        h2_headers.insert("x-timestamp", b"1729600000");
        h2_headers.insert("x-nonce", b"abc-123");

        let signed_headers = vec![
            "host".to_string(),
            "x-timestamp".to_string(),
            "x-nonce".to_string(),
        ];

        let payload_hash_hex = b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"test_secret_key_12345");
        let spec = SignedHeadersSpec::compile(&signed_headers, "test").unwrap();

        let canonical_str = concat!(
            "POST\n/v1/payments\na=1&b=2&flag=\n",
            "host:api.aurora.io\nx-timestamp:1729600000\nx-nonce:abc-123\n",
            "host;x-timestamp;x-nonce\n",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let expected_tag = hmac::sign(&key, canonical_str.as_bytes());

        let req_h1 = CanonicalRequest {
            method: HttpMethod::Post,
            path: b"/v1/payments",
            query: b"b=2&flag&a=1",
            headers: &h1_headers,
            authority: None,
            payload_hash: payload_hash_hex,
        };
        let req_h2 = CanonicalRequest {
            method: HttpMethod::Post,
            path: b"/v1/payments",
            query: b"b=2&flag&a=1",
            headers: &h2_headers,
            authority: Some(b"api.aurora.io"),
            payload_hash: payload_hash_hex,
        };

        assert_eq!(
            sign_canonical_request(&key, &req_h1, &spec).as_ref(),
            expected_tag.as_ref()
        );
        assert_eq!(
            sign_canonical_request(&key, &req_h2, &spec).as_ref(),
            expected_tag.as_ref()
        );

        let long_path = vec![b'a'; 700];
        let req_overflow = CanonicalRequest {
            method: HttpMethod::Get,
            path: &long_path,
            query: b"",
            headers: &h1_headers,
            authority: None,
            payload_hash: payload_hash_hex,
        };
        let mut expected_overflow = Vec::new();
        expected_overflow.extend_from_slice(b"GET\n");
        expected_overflow.extend_from_slice(&long_path);
        expected_overflow.extend_from_slice(
            b"\n\nhost:api.aurora.io\nx-timestamp:1729600000\nx-nonce:abc-123\nhost;x-timestamp;x-nonce\n",
        );
        expected_overflow.extend_from_slice(payload_hash_hex);
        assert_eq!(
            sign_canonical_request(&key, &req_overflow, &spec).as_ref(),
            hmac::sign(&key, &expected_overflow).as_ref()
        );
    }

    #[test]
    fn decode_signature() {
        let raw = [0xabu8; 32];
        let mut hex = [0u8; 64];
        format_hex64(&raw, &mut hex);
        let hex_upper: Vec<u8> = hex.iter().map(|b| b.to_ascii_uppercase()).collect();

        let mut out = [0u8; 64];
        assert_eq!(
            decode_client_signature(&hex_upper, false, false, &mut out),
            Some(32)
        );
        assert_eq!(&out[..32], &raw);

        let mut bad_hex = hex;
        bad_hex[10] = b'g';
        assert_eq!(
            decode_client_signature(&bad_hex, false, false, &mut out),
            None
        );

        let mut norm = [0u8; 64];
        assert!(normalize_hex64(&hex_upper, &mut norm));
        assert_eq!(norm, hex);
        assert!(!normalize_hex64(&bad_hex, &mut norm));
        assert!(!normalize_hex64(b"", &mut norm));

        let b64 = BASE64_STANDARD.encode(raw);
        let mut out_b64 = [0u8; 64];
        assert_eq!(
            decode_client_signature(b64.as_bytes(), false, true, &mut out_b64),
            Some(32)
        );
        assert_eq!(&out_b64[..32], &raw);
    }

    #[test]
    fn constant_time() {
        assert!(constant_time_eq(b"abcdef0123456789", b"abcdef0123456789"));
        assert!(!constant_time_eq(b"abcdef0123456789", b"abcdef0123456788"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
    }

    #[test]
    fn streaming_sha256() {
        let mut storage = StreamingSha256Storage { words: [0; 32] };
        let digest = unsafe {
            streaming_sha256_init(&mut storage);
            streaming_sha256_update(&mut storage, b"aurora-");
            streaming_sha256_update(&mut storage, b"gateway");
            streaming_sha256_finish(&mut storage)
        };
        assert_eq!(digest, compute_sha256(b"aurora-gateway"));
    }
}
