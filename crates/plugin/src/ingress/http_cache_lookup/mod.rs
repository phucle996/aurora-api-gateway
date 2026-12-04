use std::sync::Arc;

use aurora_engine::{Action, HeaderKey, HttpMethod, L7Request, LocalResponse, RewrittenUri};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::egress::response_compression::CompressionAlgorithm;
use crate::error::PluginError;
use crate::http_cache::{
    CacheKeyInput, CompiledKeyHeader, HttpCacheRegistry, HttpCacheStorage, compile_key_headers,
    hash_route_request, is_valid_header_name, max_cache_memory_mb, request_disallows_cache,
};
use crate::ingress::PreUpstreamPlugin;

pub mod validation {
    pub use super::{HttpCacheLookupConfig, validate_http_cache_lookup_config};
}

const KEY_AUTHORIZATION: HeaderKey = HeaderKey::from_static("authorization");
const KEY_COOKIE: HeaderKey = HeaderKey::from_static("cookie");
const KEY_ACCEPT_ENCODING: HeaderKey = HeaderKey::from_static("accept-encoding");
const KEY_AGE: HeaderKey = HeaderKey::from_static("age");
const KEY_CONTENT_TYPE: HeaderKey = HeaderKey::from_static("content-type");
const KEY_CONTENT_ENCODING: HeaderKey = HeaderKey::from_static("content-encoding");
const KEY_ETAG: HeaderKey = HeaderKey::from_static("etag");
const KEY_LOCATION: HeaderKey = HeaderKey::from_static("location");
const KEY_LAST_MODIFIED: HeaderKey = HeaderKey::from_static("last-modified");
const KEY_CACHE_CONTROL: HeaderKey = HeaderKey::from_static("cache-control");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpCacheLookupConfig {
    pub zone: String,
    pub cacheable_methods: Vec<String>,
    pub bypass_authenticated_requests: bool,
    pub key_headers: Vec<String>,
    pub preferred_encodings: Vec<String>,
    pub max_memory_mb: usize,
    pub default_ttl_secs: u64,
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

pub fn validate_http_cache_lookup_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<HttpCacheLookupConfig, PluginError> {
    let mut cfg: HttpCacheLookupConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid http_cache_lookup config: {e}"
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

    if cfg.preferred_encodings.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': preferred_encodings cannot be empty"
        )));
    }
    let mut norm_enc = Vec::with_capacity(cfg.preferred_encodings.len());
    for e in &cfg.preferred_encodings {
        let Some(alg) = CompressionAlgorithm::from_token(e) else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': unsupported preferred_encoding '{e}'"
            )));
        };
        if matches!(alg, CompressionAlgorithm::Deflate) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': 'deflate' is not supported in http_cache preferred_encodings"
            )));
        }
        let s = alg.as_str().to_string();
        if norm_enc.contains(&s) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate preferred_encoding '{s}'"
            )));
        }
        norm_enc.push(s);
    }
    cfg.preferred_encodings = norm_enc;

    let max_mb = max_cache_memory_mb();
    if cfg.max_memory_mb == 0 || cfg.max_memory_mb > max_mb {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_memory_mb ({}) must be in 1..={max_mb}",
            cfg.max_memory_mb
        )));
    }
    if cfg.default_ttl_secs == 0 || cfg.default_ttl_secs > 31_536_000 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': default_ttl_secs ({}) must be in 1..=31536000",
            cfg.default_ttl_secs
        )));
    }

    Ok(cfg)
}

#[repr(C, align(64))]
pub struct HttpCacheLookupPlugin {
    storage: Arc<HttpCacheStorage>,
    key_headers: Box<[CompiledKeyHeader]>,
    preferred_encodings: Box<[CompressionAlgorithm]>,
    method_mask: u16,
    bypass_authenticated: bool,
    id: Box<str>,
}

impl HttpCacheLookupPlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_http_cache_lookup_config(&config.id, &config.config)?;
        let mut method_mask = 0u16;
        for m in &cfg.cacheable_methods {
            if let Some((hm, _)) = parse_cacheable_method(m) {
                method_mask |= 1u16 << (hm as u8);
            }
        }
        let preferred_encodings: Box<[CompressionAlgorithm]> = cfg
            .preferred_encodings
            .iter()
            .filter_map(|e| CompressionAlgorithm::from_token(e))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let storage = HttpCacheRegistry::global()
            .get_or_create(&cfg.zone, cfg.max_memory_mb.saturating_mul(1024 * 1024));

        Ok(Self {
            storage,
            key_headers: compile_key_headers(&cfg.key_headers),
            preferred_encodings,
            method_mask,
            bypass_authenticated: cfg.bypass_authenticated_requests,
            id: config.id.clone().into_boxed_str(),
        })
    }
}

impl PreUpstreamPlugin for HttpCacheLookupPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline]
    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        if (self.method_mask & (1u16 << (req.method as u8))) == 0 {
            return Action::Continue;
        }
        if self.bypass_authenticated
            && (req.headers.contains_key(&KEY_AUTHORIZATION)
                || req.headers.contains_key(&KEY_COOKIE))
        {
            return Action::Continue;
        }
        if request_disallows_cache(&req.headers) {
            return Action::Continue;
        }

        let (k0, k1) = self.storage.hash_keys();
        let path = req
            .rewrite_uri
            .as_ref()
            .map_or(req.path, RewrittenUri::path);
        let query = req
            .rewrite_uri
            .as_ref()
            .map_or(req.query, RewrittenUri::query);
        let key_hash = hash_route_request(&CacheKeyInput {
            k0,
            k1,
            route_id: req.state.route_id,
            method: req.method,
            host: req.host,
            path,
            query,
            headers: &req.headers,
            key_headers: &self.key_headers,
        });

        let ae = req
            .headers
            .get(&KEY_ACCEPT_ENCODING)
            .and_then(|b| std::str::from_utf8(b).ok());
        let now = req.state.ingress_time_sec();
        let Some(hit) = self
            .storage
            .lookup(key_hash, now, ae, &self.preferred_encodings)
        else {
            return Action::Continue;
        };

        req.headers.insert_bypass_static(b"x-cache", b"HIT");
        req.headers.insert_bypass_u64(&KEY_AGE, hit.age_secs);
        req.headers
            .insert_bypass_static(b"vary", b"Accept-Encoding");
        let meta = &hit.meta;
        if let Some(ref ct) = meta.content_type {
            req.headers.insert_bypass(&KEY_CONTENT_TYPE, ct);
        }
        if let Some(enc) = hit.content_encoding {
            req.headers.insert_bypass(&KEY_CONTENT_ENCODING, enc.as_bytes());
        }
        if let Some(ref etag) = meta.etag {
            req.headers.insert_bypass(&KEY_ETAG, etag);
        }
        if let Some(ref loc) = meta.location {
            req.headers.insert_bypass(&KEY_LOCATION, loc);
        }
        if let Some(ref lm) = meta.last_modified {
            req.headers.insert_bypass(&KEY_LAST_MODIFIED, lm);
        }
        if let Some(ref cc) = meta.cache_control {
            req.headers.insert_bypass(&KEY_CACHE_CONTROL, cc);
        }

        let body = if req.method == HttpMethod::Head {
            Arc::from(&[][..])
        } else {
            hit.body
        };
        Action::Respond(LocalResponse::from_shared(meta.status, body))
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Read)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}
