use aurora_engine::{Action, HeaderKey, HeaderView, L7Request, LocalResponse};
use ring::hmac;

use super::canonical::{
    CanonicalRequest, SignedHeadersSpec, compute_sha256, constant_time_eq, decode_client_signature,
    normalize_hex64, sign_canonical_request,
};
use super::credential::{CredentialEntry, CredentialTable};
use super::nonce::NonceCache;
use super::validation::{HmacAuthConfig, validate_and_normalize, validate_hmac_auth_config};
use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;
use crate::wire_baked::format_hex64;

const EMPTY_SHA256_HEX: &[u8; 64] =
    b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

const KEY_X_CONSUMER_ID: HeaderKey = HeaderKey::from_static("x-consumer-id");

#[inline(always)]
fn parse_u64_bytes(bytes: &[u8]) -> Option<u64> {
    let trimmed = bytes.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in trimmed {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(val)
}

#[inline(always)]
fn single_header<'a>(headers: &'a HeaderView<'a>, key: &HeaderKey) -> Option<&'a [u8]> {
    let mut vals = headers.get_all(key);
    let first = vals.next()?;
    if vals.next().is_some() {
        return None;
    }
    Some(first)
}

#[inline(always)]
fn optional_single_header<'a>(
    headers: &'a HeaderView<'a>,
    key: &HeaderKey,
) -> Result<Option<&'a [u8]>, ()> {
    let mut vals = headers.get_all(key);
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(());
    }
    Ok(Some(first))
}

#[repr(C, align(64))]
pub struct HmacAuthPlugin {
    is_base64_encoding: bool,
    is_sha512: bool,
    enforce_nonce: bool,
    hide_credentials: bool,
    max_payload_hash: u64,
    clock_skew_seconds: u64,
    credentials: CredentialTable,
    nonce_cache: Option<NonceCache>,
    access_key_header: HeaderKey,
    signature_header: HeaderKey,
    timestamp_header: HeaderKey,
    content_sha256_header: HeaderKey,
    nonce_header: HeaderKey,
    signed_headers: SignedHeadersSpec,
    id: Box<str>,
}

impl HmacAuthPlugin {
    pub fn new(id: impl Into<String>, config: HmacAuthConfig) -> Result<Self, PluginError> {
        let id_str = id.into();
        let config = validate_and_normalize(&id_str, config)?;

        let access_key_header = HeaderKey::from_bytes(config.access_key_header.as_bytes());
        let signature_header = HeaderKey::from_bytes(config.signature_header.as_bytes());
        let timestamp_header = HeaderKey::from_bytes(config.timestamp_header.as_bytes());
        let content_sha256_header = HeaderKey::from_bytes(config.content_sha256_header.as_bytes());
        let nonce_header = HeaderKey::from_bytes(config.nonce_header.as_bytes());

        let is_sha512 = config.signature_algorithm == "hmac-sha512";
        let is_base64_encoding = config.signature_encoding == "base64";
        let hmac_algo = if is_sha512 {
            hmac::HMAC_SHA512
        } else {
            hmac::HMAC_SHA256
        };

        let mut entries = Vec::with_capacity(config.credentials.len());
        for cred in &config.credentials {
            let key = hmac::Key::new(hmac_algo, cred.secret_key.as_bytes());
            let consumer_header = cred
                .consumer_id
                .as_ref()
                .map(|cid| cid.as_bytes().to_vec().into_boxed_slice());
            entries.push(CredentialEntry {
                access_key_id: cred.access_key_id.as_bytes().to_vec().into_boxed_slice(),
                key,
                consumer_header,
            });
        }

        let credentials = CredentialTable::build(entries);
        let signed_headers = SignedHeadersSpec::compile(&config.signed_headers, &id_str)?;
        let nonce_cache = config.enforce_nonce.then(NonceCache::new);

        Ok(Self {
            is_base64_encoding,
            is_sha512,
            enforce_nonce: config.enforce_nonce,
            hide_credentials: config.hide_credentials,
            max_payload_hash: config.max_payload_hash,
            clock_skew_seconds: config.clock_skew_seconds,
            credentials,
            nonce_cache,
            access_key_header,
            signature_header,
            timestamp_header,
            content_sha256_header,
            nonce_header,
            signed_headers,
            id: id_str.into_boxed_str(),
        })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_hmac_auth_config(&config.id, &config.config)?;
        Self::new(&config.id, cfg)
    }

    #[cold]
    #[inline(never)]
    fn reject_unauthorized(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"www-authenticate", b"HMAC realm=\"aurora\"");
        req.headers
            .insert_bypass_static(b"cache-control", b"no-store");
        Action::Respond(LocalResponse::from_static(
            401,
            br#"{"error":"unauthorized"}"#,
        ))
    }

    #[inline(always)]
    fn compute_payload_hash_bytes<'buf>(
        &self,
        req: &L7Request<'_>,
        stack_buf: &'buf mut [u8; 64],
    ) -> Option<&'buf [u8]> {
        if self.max_payload_hash == 0 {
            return Some(b"UNSIGNED-PAYLOAD");
        }

        let header_val = optional_single_header(&req.headers, &self.content_sha256_header).ok()?;

        if let Some(ref prehashed) = req.body_sha256 {
            format_hex64(prehashed, stack_buf);
            if let Some(val) = header_val {
                let mut client_hex = [0u8; 64];
                if !normalize_hex64(val.trim_ascii(), &mut client_hex)
                    || !constant_time_eq(&client_hex, stack_buf)
                {
                    return None;
                }
            }
            return Some(stack_buf.as_slice());
        }

        if !req.body.is_empty()
            && !req.body_truncated
            && (req.body.len() as u64) <= self.max_payload_hash
            && req.content_length <= req.body.len() as u64
        {
            let digest = compute_sha256(req.body);
            format_hex64(&digest, stack_buf);
            if let Some(val) = header_val {
                let mut client_hex = [0u8; 64];
                if !normalize_hex64(val.trim_ascii(), &mut client_hex)
                    || !constant_time_eq(&client_hex, stack_buf)
                {
                    return None;
                }
            }
            return Some(stack_buf.as_slice());
        }

        let has_unbuffered_or_large_payload = req.body_truncated
            || (req.body.len() as u64) > self.max_payload_hash
            || req.content_length > 0
            || req.body_chunked;

        if has_unbuffered_or_large_payload {
            let val = header_val?;
            if !normalize_hex64(val.trim_ascii(), stack_buf) {
                return None;
            }
            return Some(stack_buf.as_slice());
        }

        if let Some(val) = header_val {
            let mut client_hex = [0u8; 64];
            if !normalize_hex64(val.trim_ascii(), &mut client_hex)
                || !constant_time_eq(&client_hex, EMPTY_SHA256_HEX)
            {
                return None;
            }
        }
        Some(EMPTY_SHA256_HEX.as_slice())
    }
}

impl PreUpstreamPlugin for HmacAuthPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        let now = req.state.ingress_time_sec();

        let Some(access_key_val) = single_header(&req.headers, &self.access_key_header) else {
            return Self::reject_unauthorized(req);
        };
        let access_key_id = access_key_val.trim_ascii();
        let Some(cred) = self.credentials.lookup(access_key_id) else {
            return Self::reject_unauthorized(req);
        };

        let Some(ts_val) = single_header(&req.headers, &self.timestamp_header) else {
            return Self::reject_unauthorized(req);
        };
        let Some(req_timestamp) = parse_u64_bytes(ts_val) else {
            return Self::reject_unauthorized(req);
        };
        if now.abs_diff(req_timestamp) > self.clock_skew_seconds {
            return Self::reject_unauthorized(req);
        }

        let nonce_bytes = if self.enforce_nonce {
            let Some(nonce_val) = single_header(&req.headers, &self.nonce_header) else {
                return Self::reject_unauthorized(req);
            };
            let trimmed = nonce_val.trim_ascii();
            if trimmed.is_empty() {
                return Self::reject_unauthorized(req);
            }
            Some(trimmed)
        } else {
            None
        };

        let Some(sig_val) = single_header(&req.headers, &self.signature_header) else {
            return Self::reject_unauthorized(req);
        };
        let client_sig = sig_val.trim_ascii();
        let mut decoded_sig = [0u8; 64];
        let Some(sig_len) = decode_client_signature(
            client_sig,
            self.is_sha512,
            self.is_base64_encoding,
            &mut decoded_sig,
        ) else {
            return Self::reject_unauthorized(req);
        };

        let mut payload_buf = [0u8; 64];
        let Some(payload_hash) = self.compute_payload_hash_bytes(req, &mut payload_buf) else {
            return Self::reject_unauthorized(req);
        };

        let authority = (!req.host.is_empty()).then_some(req.host);
        let canonical_req = CanonicalRequest {
            method: req.method,
            path: req.path,
            query: req.query,
            headers: &req.headers,
            authority,
            payload_hash,
        };
        let tag = sign_canonical_request(&cred.key, &canonical_req, &self.signed_headers);
        if !constant_time_eq(tag.as_ref(), &decoded_sig[..sig_len]) {
            return Self::reject_unauthorized(req);
        }

        if let (Some(nonce), Some(cache)) = (nonce_bytes, self.nonce_cache.as_ref()) {
            let expiry = req_timestamp.saturating_add(self.clock_skew_seconds);
            if !cache.check_and_record(access_key_id, nonce, expiry, now) {
                return Self::reject_unauthorized(req);
            }
        }

        match &cred.consumer_header {
            Some(hval) => {
                req.headers.insert(&KEY_X_CONSUMER_ID, hval);
            }
            None => {
                if req.headers.contains_key(&KEY_X_CONSUMER_ID) {
                    req.headers.remove(&KEY_X_CONSUMER_ID);
                }
            }
        }

        if self.hide_credentials {
            req.headers.remove(&self.access_key_header);
            req.headers.remove(&self.signature_header);
            req.headers.remove(&self.timestamp_header);
            if self.enforce_nonce || req.headers.contains_key(&self.nonce_header) {
                req.headers.remove(&self.nonce_header);
            }
        }

        Action::Continue
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        if self.max_payload_hash > 0 {
            PluginCapability::new(AccessLevel::Write, AccessLevel::Read)
        } else {
            PluginCapability::header_only(AccessLevel::Write)
        }
    }

    #[inline(always)]
    fn body_hash_limit(&self) -> u64 {
        self.max_payload_hash
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use super::super::validation::HmacCredentialConfig;
    use super::*;
    use aurora_engine::{HttpMethod, HttpVersion};

    fn to_hex(bytes: &[u8]) -> String {
        const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(HEX_CHARS[(b >> 4) as usize] as char);
            out.push(HEX_CHARS[(b & 0x0f) as usize] as char);
        }
        out
    }

    fn make_plugin(
        validate_body: bool,
        enforce_nonce: bool,
        hide_credentials: bool,
    ) -> HmacAuthPlugin {
        let config = HmacAuthConfig {
            access_key_header: "x-access-key-id".to_string(),
            signature_header: "x-signature".to_string(),
            signature_algorithm: "hmac-sha256".to_string(),
            signature_encoding: "hex".to_string(),
            timestamp_header: "x-timestamp".to_string(),
            clock_skew_seconds: 60,
            signed_headers: vec![
                "host".to_string(),
                "x-timestamp".to_string(),
                "x-nonce".to_string(),
            ],
            max_payload_hash: if validate_body { 4096 } else { 0 },
            content_sha256_header: "x-content-sha256".to_string(),
            nonce_header: "x-nonce".to_string(),
            enforce_nonce,
            hide_credentials,
            credentials: vec![
                HmacCredentialConfig {
                    access_key_id: "test_key_01".to_string(),
                    secret_key: "sec_secret_key_123456789".to_string(),
                    consumer_id: Some("test-consumer".to_string()),
                },
                HmacCredentialConfig {
                    access_key_id: "anon_key_02".to_string(),
                    secret_key: "sec_anon_secret_987654321".to_string(),
                    consumer_id: None,
                },
            ],
        };

        HmacAuthPlugin::new("hmac-1", config).unwrap()
    }

    fn make_signed_req(
        method: HttpMethod,
        uri_str: &'static str,
        version: HttpVersion,
        body_bytes: &'static [u8],
        nonce: &str,
        cred: (&'static str, &[u8]),
    ) -> L7Request<'static> {
        let (access_key_id, secret) = cred;
        let now = aurora_engine::clock::coarse_sec();
        let payload_hash = to_hex(&compute_sha256(body_bytes));
        let mut headers = HeaderView::empty();
        let (host, rest) = if let Some(after) = uri_str
            .strip_prefix("https://")
            .or_else(|| uri_str.strip_prefix("http://"))
        {
            match after.find('/') {
                Some(idx) => (&after[..idx], &after[idx..]),
                None => (after, "/"),
            }
        } else {
            ("", uri_str)
        };
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));

        if matches!(version, HttpVersion::Http11 | HttpVersion::Unknown) {
            headers.insert("host", b"api.aurora.io");
        }
        headers.set_u64("x-timestamp", now);
        headers.insert("x-nonce", nonce.as_bytes());
        headers.insert("x-access-key-id", access_key_id.as_bytes());

        let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
        let signed = vec![
            "host".to_string(),
            "x-timestamp".to_string(),
            "x-nonce".to_string(),
        ];
        let spec = SignedHeadersSpec::compile(&signed, "test").unwrap();

        let authority = (!host.is_empty()).then_some(host.as_bytes());
        let canonical_req = CanonicalRequest {
            method,
            path: path.as_bytes(),
            query: query.as_bytes(),
            headers: &headers,
            authority,
            payload_hash: payload_hash.as_bytes(),
        };

        let tag = sign_canonical_request(&key, &canonical_req, &spec);
        headers.insert("x-signature", to_hex(tag.as_ref()).as_bytes());

        let mut req = L7Request::new(method, path.as_bytes(), version, headers, body_bytes);
        req.host = host.as_bytes();
        req.query = query.as_bytes();
        req.state.ingress_time_nanos = now * 1_000_000_000;
        req
    }

    fn assert_unauthorized(action: Action, req: &L7Request<'_>) {
        match action {
            Action::Respond(resp) => {
                assert_eq!(resp.status, 401);
                assert_eq!(resp.body.as_ref(), br#"{"error":"unauthorized"}"#);
                assert_eq!(
                    req.headers.bypass_get("www-authenticate"),
                    Some(b"HMAC realm=\"aurora\"".as_slice())
                );
                assert_eq!(
                    req.headers.bypass_get("cache-control"),
                    Some(b"no-store".as_slice())
                );
            }
            other => panic!("Expected 401 unauthorized, got {other:?}"),
        }
    }

    #[test]
    fn verify_and_replay() {
        let plugin = make_plugin(true, true, false);
        let cred = ("test_key_01", b"sec_secret_key_123456789".as_slice());
        let mut target = 1;

        let mut forged = make_signed_req(
            HttpMethod::Post,
            "/v1/payments",
            HttpVersion::Http11,
            b"{\"amount\":100}",
            "nonce-01",
            cred,
        );
        forged.headers.insert("x-signature", b"bad_sig");
        let act = plugin.on_upstream_request(&mut forged, &mut target);
        assert_unauthorized(act, &forged);

        let mut req = make_signed_req(
            HttpMethod::Post,
            "/v1/payments",
            HttpVersion::Http11,
            b"{\"amount\":100}",
            "nonce-01",
            cred,
        );
        assert!(matches!(
            plugin.on_upstream_request(&mut req, &mut target),
            Action::Continue
        ));
        assert_eq!(req.headers.get("x-consumer-id"), Some(b"test-consumer".as_slice()));

        let replay = plugin.on_upstream_request(&mut req, &mut target);
        assert_unauthorized(replay, &req);
    }

    #[test]
    fn payload_integrity() {
        let plugin = make_plugin(true, false, false);
        let cred = ("test_key_01", b"sec_secret_key_123456789".as_slice());
        let mut target = 1;

        let mut tampered = make_signed_req(
            HttpMethod::Post,
            "/v1/payments",
            HttpVersion::Http11,
            b"{\"amount\":100}",
            "nonce-p1",
            cred,
        );
        tampered.body = b"{\"amount\":999}";
        let act = plugin.on_upstream_request(&mut tampered, &mut target);
        assert_unauthorized(act, &tampered);

        let mut empty_sha_hdr = make_signed_req(
            HttpMethod::Get,
            "/v1/ping",
            HttpVersion::Http11,
            b"",
            "nonce-p2",
            cred,
        );
        empty_sha_hdr.headers.insert("x-content-sha256", b"");
        let act = plugin.on_upstream_request(&mut empty_sha_hdr, &mut target);
        assert_unauthorized(act, &empty_sha_hdr);

        let large_body: &'static [u8] = &[b'x'; 5000];
        let full_digest = compute_sha256(large_body);
        let full_hex = to_hex(&full_digest);

        let mut bad_hex = make_signed_req(
            HttpMethod::Post,
            "/v1/upload",
            HttpVersion::Http11,
            large_body,
            "nonce-p3",
            cred,
        );
        bad_hex.body_truncated = true;
        bad_hex.headers.insert("x-content-sha256", &[b'z'; 64]);
        let act = plugin.on_upstream_request(&mut bad_hex, &mut target);
        assert_unauthorized(act, &bad_hex);

        let mut req_prehashed = make_signed_req(
            HttpMethod::Post,
            "/v1/upload",
            HttpVersion::Http11,
            large_body,
            "nonce-p4",
            cred,
        );
        req_prehashed
            .headers
            .insert("x-content-sha256", full_hex.to_ascii_uppercase().as_bytes());
        req_prehashed.body = &[];
        req_prehashed.body_sha256 = Some(full_digest);
        assert!(matches!(
            plugin.on_upstream_request(&mut req_prehashed, &mut target),
            Action::Continue
        ));
    }

    #[test]
    fn http2_and_hygiene() {
        let plugin = make_plugin(true, false, true);
        let anon = ("anon_key_02", b"sec_anon_secret_987654321".as_slice());
        let mut target = 1;

        let mut req = make_signed_req(
            HttpMethod::Post,
            "https://api.aurora.io/v1/payments?b=2&a=1",
            HttpVersion::Http2,
            b"{\"ok\":true}",
            "nonce-h2",
            anon,
        );
        req.headers.remove("host");
        req.headers.insert("x-consumer-id", b"spoofed");
        assert!(matches!(
            plugin.on_upstream_request(&mut req, &mut target),
            Action::Continue
        ));
        assert!(!req.headers.contains_key("x-consumer-id"));
        assert!(!req.headers.contains_key("x-access-key-id"));
        assert!(!req.headers.contains_key("x-signature"));
        assert!(!req.headers.contains_key("x-timestamp"));
        assert!(!req.headers.contains_key("x-nonce"));

        let mut dup = make_signed_req(
            HttpMethod::Get,
            "/v1/ping",
            HttpVersion::Http11,
            b"",
            "nonce-dup",
            anon,
        );
        dup.headers.append("x-access-key-id", b"test_key_01");
        let act = plugin.on_upstream_request(&mut dup, &mut target);
        assert_unauthorized(act, &dup);
    }
}
