use std::sync::Arc;

use aurora_engine::{HeaderKey, HeaderView, HttpMethod, L7Response, RequestState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::egress::PostResponsePlugin;
use crate::egress::response_compression::CompressionAlgorithm;
use crate::error::PluginError;
use crate::http_cache::{
    CacheKeyInput, CacheStoreInput, CompiledKeyHeader, HttpCacheRegistry, HttpCacheStorage,
    compile_key_headers, extract_egress_uri_parts, hash_route_request, is_valid_header_name,
    max_cache_memory_mb, parse_cache_control_fast, request_disallows_cache, upstream_age_secs,
};

pub mod validation {
    pub use super::{HttpCacheStoreConfig, validate_http_cache_store_config};
}

const KEY_AUTHORIZATION: HeaderKey = HeaderKey::from_static("authorization");
const KEY_COOKIE: HeaderKey = HeaderKey::from_static("cookie");
const KEY_SET_COOKIE: HeaderKey = HeaderKey::from_static("set-cookie");
const KEY_VARY: HeaderKey = HeaderKey::from_static("vary");
const KEY_CACHE_CONTROL: HeaderKey = HeaderKey::from_static("cache-control");
const KEY_CONTENT_TYPE: HeaderKey = HeaderKey::from_static("content-type");
const KEY_CONTENT_ENCODING: HeaderKey = HeaderKey::from_static("content-encoding");
const KEY_ETAG: HeaderKey = HeaderKey::from_static("etag");
const KEY_LOCATION: HeaderKey = HeaderKey::from_static("location");
const KEY_LAST_MODIFIED: HeaderKey = HeaderKey::from_static("last-modified");

fn default_cacheable_methods() -> Vec<String> {
    vec!["GET".to_string(), "HEAD".to_string()]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpCacheStoreConfig {
    pub zone: String,
    #[serde(default = "default_cacheable_methods")]
    pub cacheable_methods: Vec<String>,
    pub cacheable_status: Vec<u16>,
    pub max_payload_bytes: usize,
    pub default_ttl_secs: u64,
    pub respect_cache_control: bool,
    pub bypass_authenticated_requests: bool,
    pub key_headers: Vec<String>,
    pub async_precompression: bool,
    pub max_memory_mb: usize,
}

fn parse_cacheable_method(m: &str) -> Option<(HttpMethod, &'static str)> {
    let t = m.trim();
    if t.eq_ignore_ascii_case("GET") {
        Some((HttpMethod::Get, "GET"))
    } else if t.eq_ignore_ascii_case("HEAD") {
        Some((HttpMethod::Head, "HEAD"))
    } else {
        None
    }
}

pub fn validate_http_cache_store_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<HttpCacheStoreConfig, PluginError> {
    let mut cfg: HttpCacheStoreConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid http_cache_store config: {e}"
        ))
    })?;

    cfg.zone = cfg.zone.trim().to_string();
    if cfg.zone.is_empty()
        || !cfg
            .zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid zone '{}'",
            cfg.zone
        )));
    }
    if cfg.cacheable_methods.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': cacheable_methods cannot be empty"
        )));
    }
    let mut norm_methods = Vec::with_capacity(cfg.cacheable_methods.len());
    for m in &cfg.cacheable_methods {
        let Some((_, canon)) = parse_cacheable_method(m) else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': unsupported cacheable method '{m}' (expected GET or HEAD)"
            )));
        };
        let s = canon.to_string();
        if !norm_methods.contains(&s) {
            norm_methods.push(s);
        }
    }
    cfg.cacheable_methods = norm_methods;

    if cfg.cacheable_status.is_empty()
        || cfg
            .cacheable_status
            .iter()
            .any(|&s| !(200..=599).contains(&s))
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': cacheable_status must be non-empty and in 200..=599"
        )));
    }
    cfg.cacheable_status.sort_unstable();
    cfg.cacheable_status.dedup();

    if cfg.max_payload_bytes == 0 || cfg.max_payload_bytes > 2 * 1024 * 1024 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_payload_bytes ({}) must be in 1..=2097152",
            cfg.max_payload_bytes
        )));
    }
    if cfg.default_ttl_secs == 0 || cfg.default_ttl_secs > 31_536_000 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': default_ttl_secs ({}) must be in 1..=31536000",
            cfg.default_ttl_secs
        )));
    }

    let mut norm_kh = Vec::with_capacity(cfg.key_headers.len());
    for h in &cfg.key_headers {
        let lower = h.trim().to_ascii_lowercase();
        if !is_valid_header_name(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid key_headers entry '{h}'"
            )));
        }
        if !norm_kh.contains(&lower) {
            norm_kh.push(lower);
        }
    }
    norm_kh.sort_unstable();
    cfg.key_headers = norm_kh;

    let max_mb = max_cache_memory_mb();
    if cfg.max_memory_mb == 0 || cfg.max_memory_mb > max_mb {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_memory_mb ({}) must be in 1..={max_mb}",
            cfg.max_memory_mb
        )));
    }

    Ok(cfg)
}

#[repr(C, align(64))]
pub struct HttpCacheStorePlugin {
    storage: Arc<HttpCacheStorage>,
    key_headers: Box<[CompiledKeyHeader]>,
    cacheable_status: Box<[u16]>,
    max_payload_bytes: usize,
    default_ttl_secs: u64,
    method_mask: u16,
    respect_cache_control: bool,
    bypass_authenticated: bool,
    async_precompression: bool,
    id: Box<str>,
}

impl HttpCacheStorePlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_http_cache_store_config(&config.id, &config.config)?;
        let mut method_mask = 0u16;
        for m in &cfg.cacheable_methods {
            if let Some((hm, _)) = parse_cacheable_method(m) {
                method_mask |= 1u16 << (hm as u8);
            }
        }
        let storage = HttpCacheRegistry::global()
            .get_or_create(&cfg.zone, cfg.max_memory_mb.saturating_mul(1024 * 1024));

        Ok(Self {
            storage,
            key_headers: compile_key_headers(&cfg.key_headers),
            cacheable_status: cfg.cacheable_status.into_boxed_slice(),
            max_payload_bytes: cfg.max_payload_bytes,
            default_ttl_secs: cfg.default_ttl_secs,
            method_mask,
            respect_cache_control: cfg.respect_cache_control,
            bypass_authenticated: cfg.bypass_authenticated_requests,
            async_precompression: cfg.async_precompression,
            id: config.id.clone().into_boxed_str(),
        })
    }

    #[inline]
    fn is_vary_cacheable(&self, resp: &L7Response<'_>) -> bool {
        for vary in resp.headers.get_all(&KEY_VARY) {
            for raw_tok in vary.split(|&b| b == b',') {
                let tok = raw_tok.trim_ascii();
                if tok.is_empty() {
                    continue;
                }
                if tok == b"*" {
                    return false;
                }
                if tok.eq_ignore_ascii_case(b"accept-encoding") {
                    continue;
                }
                let in_key = self
                    .key_headers
                    .iter()
                    .any(|kh| kh.key.as_bytes().eq_ignore_ascii_case(tok));
                if !in_key {
                    return false;
                }
            }
        }
        true
    }

    #[inline]
    fn parse_upstream_encoding(resp: &L7Response<'_>) -> Result<Option<CompressionAlgorithm>, ()> {
        let Some(raw) = resp.headers.get(&KEY_CONTENT_ENCODING) else {
            return Ok(None);
        };
        let t = raw.trim_ascii();
        if t.is_empty() || t.eq_ignore_ascii_case(b"identity") {
            return Ok(None);
        }
        match CompressionAlgorithm::from_token_bytes(t) {
            Some(alg @ (CompressionAlgorithm::Gzip | CompressionAlgorithm::Brotli | CompressionAlgorithm::Zstd)) => {
                Ok(Some(alg))
            }
            _ => Err(()),
        }
    }

    #[inline]
    fn compute_store_ttl(
        &self,
        req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &L7Response<'_>,
    ) -> Option<(u64, u64, Option<CompressionAlgorithm>)> {
        if (self.method_mask & (1u16 << (req_state.method as u8))) == 0 {
            return None;
        }
        if self.cacheable_status.binary_search(&resp.status).is_err() {
            return None;
        }
        if self.bypass_authenticated
            && (req_headers.contains_key(&KEY_AUTHORIZATION)
                || req_headers.contains_key(&KEY_COOKIE))
        {
            return None;
        }
        if request_disallows_cache(req_headers) {
            return None;
        }
        if resp.headers.contains_key(&KEY_SET_COOKIE) || !self.is_vary_cacheable(resp) {
            return None;
        }
        let Ok(upstream_enc) = Self::parse_upstream_encoding(resp) else {
            return None;
        };

        let mut ttl = self.default_ttl_secs;
        if self.respect_cache_control {
            for cc in resp.headers.get_all(&KEY_CACHE_CONTROL) {
                let parsed = parse_cache_control_fast(cc);
                ttl = parsed.effective_ttl(ttl)?;
            }
        }
        let origin_age = upstream_age_secs(&resp.headers);
        let remaining = ttl.saturating_sub(origin_age);
        (remaining > 0).then_some((remaining, origin_age, upstream_enc))
    }
}

impl PostResponsePlugin for HttpCacheStorePlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    fn wants_response_body(
        &self,
        req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &L7Response<'_>,
        content_length: usize,
    ) -> bool {
        if content_length != usize::MAX && content_length > self.max_payload_bytes {
            return false;
        }
        self.compute_store_ttl(req_state, req_headers, resp)
            .is_some()
    }

    fn on_response(
        &self,
        req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        if resp.body.len() > self.max_payload_bytes {
            return;
        }
        let Some((ttl_secs, origin_age, upstream_encoding)) =
            self.compute_store_ttl(req_state, req_headers, resp)
        else {
            return;
        };

        let (k0, k1) = self.storage.hash_keys();
        let (host, path, query) = extract_egress_uri_parts(req_headers);
        let key_hash = hash_route_request(&CacheKeyInput {
            k0,
            k1,
            route_id: req_state.route_id,
            method: req_state.method,
            host,
            path,
            query,
            headers: req_headers,
            key_headers: &self.key_headers,
        });
        let now_secs = req_state.ingress_time_sec();

        let stored = self.storage.store(CacheStoreInput {
            key_hash,
            status: resp.status,
            ttl_secs,
            origin_age,
            now_secs,
            body: resp.body.as_ref(),
            upstream_encoding,
            content_type: resp.headers.get(&KEY_CONTENT_TYPE),
            etag: resp.headers.get(&KEY_ETAG),
            location: resp.headers.get(&KEY_LOCATION),
            last_modified: resp.headers.get(&KEY_LAST_MODIFIED),
            cache_control: resp.headers.get(&KEY_CACHE_CONTROL),
        });
        if stored {
            resp.headers.set_static(b"x-cache", b"MISS");
            if self.async_precompression && upstream_encoding.is_none() {
                self.storage
                    .schedule_precompression(key_hash, now_secs, Arc::from(resp.body.as_ref()));
            }
        }
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::new(AccessLevel::Write, AccessLevel::Read)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use aurora_engine::{Action, HttpVersion, L7Request};
    use serde_json::json;

    use super::*;
    use crate::ingress::PreUpstreamPlugin;
    use crate::ingress::http_cache_lookup::HttpCacheLookupPlugin;

    #[test]
    fn lookup_store_keys_on_path_query_and_blocks_set_cookie_vary_star() {
        let lookup = HttpCacheLookupPlugin::from_config(&PluginConfig {
            id: "cl-1".into(),
            kind: "http_cache_lookup".into(),
            config: json!({
                "zone": "test_zone_roundtrip",
                "cacheable_methods": ["GET"],
                "bypass_authenticated_requests": true,
                "key_headers": ["accept-language"],
                "preferred_encodings": ["zstd", "br", "gzip"],
                "max_memory_mb": 4,
                "default_ttl_secs": 60
            }),
        })
        .unwrap();

        let store = HttpCacheStorePlugin::from_config(&PluginConfig {
            id: "cs-1".into(),
            kind: "http_cache_store".into(),
            config: json!({
                "zone": "test_zone_roundtrip",
                "cacheable_methods": ["GET"],
                "cacheable_status": [200, 301],
                "max_payload_bytes": 65536,
                "default_ttl_secs": 60,
                "respect_cache_control": true,
                "bypass_authenticated_requests": true,
                "key_headers": ["accept-language"],
                "async_precompression": false,
                "max_memory_mb": 4
            }),
        })
        .unwrap();

        let mut req_hdrs = HeaderView::new(&[]);
        req_hdrs.insert(":authority", b"api.example.com");
        req_hdrs.insert(":path", b"/v1/users/1?page=2");
        req_hdrs.insert("accept-language", b"en");
        let mut state = RequestState::new(1);
        state.route_id = 7;
        state.method = HttpMethod::Get;

        // Set-Cookie must NOT be cached.
        let mut resp_sc_hdrs = HeaderView::new(&[]);
        resp_sc_hdrs.insert("set-cookie", b"sid=secret");
        let mut resp_sc = L7Response::new(
            200,
            HttpVersion::Http11,
            resp_sc_hdrs,
            Cow::Borrowed(b"private"),
        );
        assert!(!store.wants_response_body(&state, &req_hdrs, &resp_sc, 7));
        store.on_response(&state, &req_hdrs, &mut resp_sc);
        assert_eq!(resp_sc.headers.get("x-cache"), None);

        // Parameterized private="Set-Cookie" must NOT be cached.
        let mut resp_priv_hdrs = HeaderView::new(&[]);
        resp_priv_hdrs.insert("cache-control", b"private=\"Set-Cookie\", max-age=60");
        let resp_priv = L7Response::new(
            200,
            HttpVersion::Http11,
            resp_priv_hdrs,
            Cow::Borrowed(b"secret"),
        );
        assert!(!store.wants_response_body(&state, &req_hdrs, &resp_priv, 6));

        // Normal cacheable response stores and hits ONLY exact (path, query).
        let mut resp_hdrs = HeaderView::new(&[]);
        resp_hdrs.insert("content-type", b"application/json");
        resp_hdrs.insert("cache-control", b"public, max-age=60");
        let mut resp = L7Response::new(
            200,
            HttpVersion::Http11,
            resp_hdrs,
            Cow::Borrowed(br#"{"user":1}"#),
        );
        assert!(store.wants_response_body(&state, &req_hdrs, &resp, 10));
        store.on_response(&state, &req_hdrs, &mut resp);
        assert_eq!(resp.headers.get("x-cache"), Some(b"MISS".as_slice()));

        let mut hit_hdrs = HeaderView::new(&[]);
        hit_hdrs.insert("accept-language", b"en");
        let mut req_hit = L7Request::new(HttpMethod::Get, b"/v1/users/1", HttpVersion::Http11, hit_hdrs, b"");
        req_hit.host = b"api.example.com";
        req_hit.query = b"page=2";
        req_hit.state.route_id = 7;
        let mut targets = 0u32;
        assert!(matches!(
            lookup.on_upstream_request(&mut req_hit, &mut targets),
            Action::Respond(r) if r.status == 200 && r.body.as_ref() == br#"{"user":1}"#
        ));

        // Different path (/v1/users/2) MUST MISS!
        let mut miss_hdrs = HeaderView::new(&[]);
        miss_hdrs.insert("accept-language", b"en");
        let mut req_miss = L7Request::new(HttpMethod::Get, b"/v1/users/2", HttpVersion::Http11, miss_hdrs, b"");
        req_miss.host = b"api.example.com";
        req_miss.query = b"page=2";
        req_miss.state.route_id = 7;
        assert!(matches!(
            lookup.on_upstream_request(&mut req_miss, &mut targets),
            Action::Continue
        ));
    }
}
