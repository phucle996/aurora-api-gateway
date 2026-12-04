pub mod codec;

use std::borrow::Cow;

use aurora_engine::{HeaderKey, HeaderView, L7Response, RequestState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use codec::{
    BUILTIN_COMMON_JSON_REST_DICT, CompressionAlgorithm, encode_brotli, encode_deflate,
    encode_gzip, encode_zstd, is_identity_acceptable, negotiate_algorithm,
};
use codec::{CompiledZstdDict, compress_to_vec, negotiate_algorithm_bytes, resolve_zstd_dict};

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::egress::PostResponsePlugin;
use crate::error::PluginError;

pub mod validation {
    pub use super::{ResponseCompressionConfig, validate_response_compression_config};
}

const KEY_ACCEPT_ENCODING: HeaderKey = HeaderKey::from_static("accept-encoding");
const KEY_CONTENT_ENCODING: HeaderKey = HeaderKey::from_static("content-encoding");
const KEY_CONTENT_TYPE: HeaderKey = HeaderKey::from_static("content-type");
const KEY_CONTENT_RANGE: HeaderKey = HeaderKey::from_static("content-range");
const KEY_CACHE_CONTROL: HeaderKey = HeaderKey::from_static("cache-control");
const KEY_VARY: HeaderKey = HeaderKey::from_static("vary");
const KEY_ETAG: HeaderKey = HeaderKey::from_static("etag");
const KEY_ACCEPT_RANGES: HeaderKey = HeaderKey::from_static("accept-ranges");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseCompressionConfig {
    pub algorithms: Vec<String>,
    pub min_length_bytes: usize,
    pub gzip_level: u32,
    pub brotli_level: u32,
    pub zstd_level: i32,
    pub zstd_dict: Option<String>,
    pub content_types: Vec<String>,
}

pub fn validate_response_compression_config(
    plugin_id: &str,
    config_val: &Value,
) -> Result<ResponseCompressionConfig, PluginError> {
    let mut cfg: ResponseCompressionConfig = Deserialize::deserialize(config_val).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid response_compression config: {e}"
        ))
    })?;

    if cfg.algorithms.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': algorithms cannot be empty"
        )));
    }
    let mut norm_algs = Vec::with_capacity(cfg.algorithms.len());
    for alg in &cfg.algorithms {
        let Some(parsed) = CompressionAlgorithm::from_token(alg) else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': unsupported compression algorithm '{alg}'"
            )));
        };
        let canonical = parsed.as_str().to_string();
        if !norm_algs.contains(&canonical) {
            norm_algs.push(canonical);
        }
    }
    cfg.algorithms = norm_algs;

    if !(64..=10_485_760).contains(&cfg.min_length_bytes) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': min_length_bytes ({}) must be in 64..=10485760",
            cfg.min_length_bytes
        )));
    }
    if !(1..=9).contains(&cfg.gzip_level) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': gzip_level ({}) must be in 1..=9",
            cfg.gzip_level
        )));
    }
    if cfg.brotli_level > 11 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': brotli_level ({}) must be in 0..=11",
            cfg.brotli_level
        )));
    }
    if !(1..=22).contains(&cfg.zstd_level) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': zstd_level ({}) must be in 1..=22",
            cfg.zstd_level
        )));
    }
    resolve_zstd_dict(cfg.zstd_dict.as_deref())
        .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}': {e}")))?;

    if cfg.content_types.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': content_types cannot be empty"
        )));
    }
    let mut norm_cts = Vec::with_capacity(cfg.content_types.len());
    for ct in &cfg.content_types {
        let lower = ct.trim().to_ascii_lowercase();
        if lower.is_empty() || !lower.contains('/') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid content_type '{ct}'"
            )));
        }
        if !norm_cts.contains(&lower) {
            norm_cts.push(lower);
        }
    }
    cfg.content_types = norm_cts;
    Ok(cfg)
}

enum MimeRule {
    Prefix(Box<[u8]>),
    Exact(Box<[u8]>),
}

impl MimeRule {
    #[inline]
    fn matches(&self, mime: &[u8]) -> bool {
        match self {
            Self::Prefix(pfx) => mime.len() >= pfx.len() && mime[..pfx.len()].eq_ignore_ascii_case(pfx),
            Self::Exact(ex) => mime.len() == ex.len() && mime.eq_ignore_ascii_case(ex),
        }
    }
}

pub struct ResponseCompressionPlugin {
    algorithms: Box<[CompressionAlgorithm]>,
    content_types: Box<[MimeRule]>,
    min_length_bytes: usize,
    gzip_level: u32,
    brotli_level: u32,
    zstd_level: i32,
    zstd_dict: Option<CompiledZstdDict>,
    id: Box<str>,
}

impl ResponseCompressionPlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_response_compression_config(&config.id, &config.config)?;
        let algorithms: Box<[CompressionAlgorithm]> = cfg
            .algorithms
            .iter()
            .filter_map(|s| CompressionAlgorithm::from_token(s))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let content_types: Box<[MimeRule]> = cfg
            .content_types
            .iter()
            .map(|ct| {
                let bytes = ct.as_bytes().to_vec().into_boxed_slice();
                if ct.ends_with('/') {
                    MimeRule::Prefix(bytes)
                } else {
                    MimeRule::Exact(bytes)
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let zstd_dict = resolve_zstd_dict(cfg.zstd_dict.as_deref())
            .map_err(|e| PluginError::Config(format!("Plugin '{}': {e}", config.id)))?
            .map(|bytes| CompiledZstdDict::new(&bytes, cfg.zstd_level));

        Ok(Self {
            algorithms,
            content_types,
            min_length_bytes: cfg.min_length_bytes,
            gzip_level: cfg.gzip_level,
            brotli_level: cfg.brotli_level,
            zstd_level: cfg.zstd_level,
            zstd_dict,
            id: config.id.clone().into_boxed_str(),
        })
    }

    #[inline]
    fn is_status_compressible(status: u16) -> bool {
        (200..300).contains(&status) && status != 204 && status != 206
    }

    #[inline]
    fn is_mime_compressible(&self, resp: &L7Response<'_>) -> bool {
        let Some(raw_ct) = resp.headers.get(&KEY_CONTENT_TYPE) else {
            return false;
        };
        let mime = match raw_ct.iter().position(|&b| b == b';') {
            Some(semi) => raw_ct[..semi].trim_ascii(),
            None => raw_ct.trim_ascii(),
        };
        self.content_types.iter().any(|r| r.matches(mime))
    }

    #[inline]
    fn has_no_transform(resp: &L7Response<'_>) -> bool {
        for cc in resp.headers.get_all(&KEY_CACHE_CONTROL) {
            for dir in cc.split(|&b| b == b',') {
                if dir.trim_ascii().eq_ignore_ascii_case(b"no-transform") {
                    return true;
                }
            }
        }
        false
    }

    #[inline]
    fn select_algorithm(
        &self,
        req_headers: &HeaderView<'_>,
        resp: &L7Response<'_>,
    ) -> Option<CompressionAlgorithm> {
        if !Self::is_status_compressible(resp.status) {
            return None;
        }
        if resp.headers.contains_key(&KEY_CONTENT_ENCODING)
            || resp.headers.contains_key(&KEY_CONTENT_RANGE)
            || Self::has_no_transform(resp)
            || !self.is_mime_compressible(resp)
        {
            return None;
        }
        let ae = req_headers.get(&KEY_ACCEPT_ENCODING)?;
        negotiate_algorithm_bytes(ae, &self.algorithms)
    }

    fn ensure_vary_accept_encoding(resp: &mut L7Response<'_>) {
        let mut has_any = false;
        for vary in resp.headers.get_all(&KEY_VARY) {
            has_any = true;
            for tok in vary.split(|&b| b == b',') {
                let t = tok.trim_ascii();
                if t == b"*" || t.eq_ignore_ascii_case(b"accept-encoding") {
                    return;
                }
            }
        }
        if has_any {
            resp.headers.add_static(b"vary", b"Accept-Encoding");
        } else {
            resp.headers.set_static(b"vary", b"Accept-Encoding");
        }
    }

    fn weaken_strong_etag(resp: &mut L7Response<'_>) {
        let Some(etag) = resp.headers.get(&KEY_ETAG) else {
            return;
        };
        let trimmed = etag.trim_ascii();
        if trimmed.starts_with(b"\"") {
            let mut weak = Vec::with_capacity(trimmed.len() + 2);
            weak.extend_from_slice(b"W/");
            weak.extend_from_slice(trimmed);
            resp.headers.insert(&KEY_ETAG, &weak);
        }
    }
}

impl PostResponsePlugin for ResponseCompressionPlugin {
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
        _req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &L7Response<'_>,
        content_length: usize,
    ) -> bool {
        if content_length != usize::MAX && content_length < self.min_length_bytes {
            return false;
        }
        self.select_algorithm(req_headers, resp).is_some()
    }

    fn on_response(
        &self,
        _req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        let original = resp.body.as_ref();
        if original.len() < self.min_length_bytes {
            return;
        }
        let Some(alg) = self.select_algorithm(req_headers, resp) else {
            return;
        };

        let Ok(compressed) = compress_to_vec(
            alg,
            original,
            self.gzip_level,
            self.brotli_level,
            self.zstd_level,
            self.zstd_dict.as_ref(),
        ) else {
            return;
        };
        if compressed.len() >= original.len() {
            return;
        }

        resp.body = Cow::Owned(compressed);
        resp.headers.set_static(b"content-encoding", alg.as_bytes());
        Self::ensure_vary_accept_encoding(resp);
        Self::weaken_strong_etag(resp);
        if resp.headers.contains_key(&KEY_ACCEPT_RANGES) {
            resp.headers.remove(&KEY_ACCEPT_RANGES);
        }
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::new(AccessLevel::Write, AccessLevel::Write)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::HttpVersion;
    use serde_json::json;

    #[test]
    fn compress_preserves_vary_weakens_etag_and_honors_no_transform() {
        let cfg = PluginConfig {
            id: "rc-1".into(),
            kind: "response_compression".into(),
            config: json!({
                "algorithms": ["zstd", "br", "gzip", "deflate"],
                "min_length_bytes": 64,
                "gzip_level": 6,
                "brotli_level": 4,
                "zstd_level": 3,
                "zstd_dict": null,
                "content_types": ["application/json", "text/"]
            }),
        };
        let plugin = ResponseCompressionPlugin::from_config(&cfg).unwrap();
        let req_state = RequestState::new(1);

        let mut req_hdrs = HeaderView::new(&[]);
        req_hdrs.insert("accept-encoding", b"gzip;q=0.5, deflate;q=1.0");
        let payload = "{\"data\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}";

        let mut resp_hdrs = HeaderView::new(&[]);
        resp_hdrs.insert("content-type", b"application/json; charset=utf-8");
        resp_hdrs.insert("vary", b"Origin");
        resp_hdrs.insert("etag", b"\"abc123\"");
        resp_hdrs.insert("accept-ranges", b"bytes");
        let mut resp = L7Response::new(
            200,
            HttpVersion::Http11,
            resp_hdrs,
            Cow::Borrowed(payload.as_bytes()),
        );

        assert!(plugin.wants_response_body(&req_state, &req_hdrs, &resp, payload.len()));
        plugin.on_response(&req_state, &req_hdrs, &mut resp);
        assert_eq!(resp.headers.get("content-encoding"), Some(b"deflate".as_slice()));
        assert_eq!(resp.headers.get("etag"), Some(b"W/\"abc123\"".as_slice()));
        assert_eq!(resp.headers.get("accept-ranges"), None);
        let varies: Vec<&[u8]> = resp.headers.get_all("vary").collect();
        assert_eq!(varies, vec![b"Origin".as_slice(), b"Accept-Encoding".as_slice()]);
        assert!(resp.body.len() < payload.len());

        // Cache-Control: no-transform skips compression.
        let mut nt_hdrs = HeaderView::new(&[]);
        nt_hdrs.insert("content-type", b"application/json");
        nt_hdrs.insert("cache-control", b"public, no-transform");
        let resp_nt = L7Response::new(
            200,
            HttpVersion::Http11,
            nt_hdrs,
            Cow::Borrowed(payload.as_bytes()),
        );
        assert!(!plugin.wants_response_body(&req_state, &req_hdrs, &resp_nt, payload.len()));
    }
}
