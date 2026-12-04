use aurora_engine::{Action, L7Request, LocalResponse, RawHeader, header_key};
use serde::{Deserialize, Serialize};

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreRoutePlugin;

pub const MAX_URI_LIMIT: usize = 65_536;
pub const MAX_QUERY_PARAMS_LIMIT: usize = 4_096;
pub const MAX_HEADERS_COUNT_LIMIT: usize = 1_024;
pub const MAX_HEADER_BYTES_LIMIT: usize = 1_048_576;
pub const MAX_BODY_BYTES_LIMIT: u64 = 1_073_741_824;

const DEFAULT_MAX_URI_LENGTH: usize = 8_192;
const DEFAULT_MAX_HEADERS_COUNT: usize = 64;
const DEFAULT_MAX_HEADER_BYTES: usize = 16_384;
const DEFAULT_MAX_SINGLE_HEADER_BYTES: usize = 8_192;

const fn default_max_uri_length() -> usize {
    DEFAULT_MAX_URI_LENGTH
}

const fn default_max_headers_count() -> usize {
    DEFAULT_MAX_HEADERS_COUNT
}

const fn default_max_header_bytes() -> usize {
    DEFAULT_MAX_HEADER_BYTES
}

const fn default_max_single_header_bytes() -> usize {
    DEFAULT_MAX_SINGLE_HEADER_BYTES
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceLimitConfig {
    #[serde(default = "default_max_uri_length")]
    pub max_uri_length: usize,
    #[serde(default)]
    pub max_query_params: usize,
    #[serde(default = "default_max_headers_count")]
    pub max_headers_count: usize,
    #[serde(default = "default_max_header_bytes")]
    pub max_header_bytes: usize,
    #[serde(default = "default_max_single_header_bytes")]
    pub max_single_header_bytes: usize,
    #[serde(default)]
    pub max_body_bytes: u64,
    #[serde(default)]
    pub require_content_length: bool,
}

impl Default for ResourceLimitConfig {
    fn default() -> Self {
        Self {
            max_uri_length: DEFAULT_MAX_URI_LENGTH,
            max_query_params: 0,
            max_headers_count: DEFAULT_MAX_HEADERS_COUNT,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_single_header_bytes: DEFAULT_MAX_SINGLE_HEADER_BYTES,
            max_body_bytes: 0,
            require_content_length: false,
        }
    }
}

pub fn validate_resource_limit_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<ResourceLimitConfig, PluginError> {
    let cfg: ResourceLimitConfig = serde_json::from_value(config_val.clone()).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid resource_limit config: {e}"
        ))
    })?;

    if cfg.max_uri_length > MAX_URI_LIMIT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_uri_length ({}) exceeds {MAX_URI_LIMIT}",
            cfg.max_uri_length
        )));
    }
    if cfg.max_query_params > MAX_QUERY_PARAMS_LIMIT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_query_params ({}) exceeds {MAX_QUERY_PARAMS_LIMIT}",
            cfg.max_query_params
        )));
    }
    if cfg.max_headers_count > MAX_HEADERS_COUNT_LIMIT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_headers_count ({}) exceeds {MAX_HEADERS_COUNT_LIMIT}",
            cfg.max_headers_count
        )));
    }
    if cfg.max_header_bytes > MAX_HEADER_BYTES_LIMIT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_header_bytes ({}) exceeds {MAX_HEADER_BYTES_LIMIT}",
            cfg.max_header_bytes
        )));
    }
    if cfg.max_single_header_bytes > MAX_HEADER_BYTES_LIMIT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_single_header_bytes ({}) exceeds {MAX_HEADER_BYTES_LIMIT}",
            cfg.max_single_header_bytes
        )));
    }
    if cfg.max_single_header_bytes > 0
        && cfg.max_header_bytes > 0
        && cfg.max_single_header_bytes > cfg.max_header_bytes
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_single_header_bytes ({}) exceeds max_header_bytes ({})",
            cfg.max_single_header_bytes, cfg.max_header_bytes
        )));
    }
    if cfg.max_body_bytes > MAX_BODY_BYTES_LIMIT {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_body_bytes ({}) exceeds {MAX_BODY_BYTES_LIMIT}",
            cfg.max_body_bytes
        )));
    }
    if cfg.max_uri_length == 0
        && cfg.max_query_params == 0
        && cfg.max_headers_count == 0
        && cfg.max_header_bytes == 0
        && cfg.max_single_header_bytes == 0
        && cfg.max_body_bytes == 0
        && !cfg.require_content_length
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': at least one resource_limit bound must be enabled"
        )));
    }

    Ok(cfg)
}

#[repr(C, align(64))]
#[derive(Debug, Clone)]
pub struct ResourceLimitPlugin {
    max_uri_length: u32,
    max_query_params: u32,
    max_headers_count: u32,
    max_header_bytes: u32,
    max_single_header_bytes: u32,
    require_content_length: bool,
    check_header_bytes: bool,
    _pad: [u8; 2],
    max_body_bytes: u64,
    id: Box<str>,
}

const _: () = assert!(std::mem::size_of::<ResourceLimitPlugin>() == 64);

#[inline(always)]
const fn limit_or_sentinel_u32(v: usize) -> u32 {
    if v == 0 { u32::MAX } else { v as u32 }
}

impl ResourceLimitPlugin {
    pub fn new(id: impl Into<String>, cfg: ResourceLimitConfig) -> Self {
        Self {
            max_uri_length: limit_or_sentinel_u32(cfg.max_uri_length),
            max_query_params: limit_or_sentinel_u32(cfg.max_query_params),
            max_headers_count: limit_or_sentinel_u32(cfg.max_headers_count),
            max_header_bytes: limit_or_sentinel_u32(cfg.max_header_bytes),
            max_single_header_bytes: limit_or_sentinel_u32(cfg.max_single_header_bytes),
            require_content_length: cfg.require_content_length,
            check_header_bytes: cfg.max_header_bytes > 0 || cfg.max_single_header_bytes > 0,
            _pad: [0; 2],
            max_body_bytes: if cfg.max_body_bytes == 0 {
                u64::MAX
            } else {
                cfg.max_body_bytes
            },
            id: id.into().into_boxed_str(),
        }
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_resource_limit_config(&config.id, &config.config)?;
        Ok(Self::new(&config.id, cfg))
    }
}

#[cold]
#[inline(never)]
fn reject(req: &mut L7Request<'_>, status: u16, body: &'static [u8]) -> Action {
    req.headers.insert_bypass_static(b"cache-control", b"no-store");
    Action::Respond(LocalResponse::from_static(status, body))
}

#[cold]
#[inline(never)]
fn exceeds_query_params(query: &[u8], limit: usize) -> bool {
    memchr::memchr_iter(b'&', query).nth(limit - 1).is_some()
}

#[derive(Clone, Copy)]
struct AggSlot {
    hash64: u64,
    first_idx: u32,
    agg_bytes: u32,
}

impl AggSlot {
    const EMPTY: Self = Self {
        hash64: 0,
        first_idx: 0,
        agg_bytes: 0,
    };
}

#[inline(always)]
fn raw_names_eq(a: &RawHeader<'_>, b: &RawHeader<'_>) -> bool {
    if a.name.len() != b.name.len() {
        return false;
    }
    if a.lowcase_name.len() == a.name.len() && b.lowcase_name.len() == b.name.len() {
        a.lowcase_name == b.lowcase_name
    } else {
        a.name.eq_ignore_ascii_case(b.name)
    }
}

#[inline]
fn scan_aggregated_headers(table: &mut [AggSlot], raw: &[RawHeader<'_>], max_single: usize) -> bool {
    let mask = table.len() - 1;
    for (idx, h) in raw.iter().enumerate() {
        let hash = header_key(h.canonical_name_or_raw());
        let mut pos = (hash as usize) & mask;
        loop {
            let slot = &mut table[pos];
            if slot.hash64 == 0 {
                let line = h
                    .name
                    .len()
                    .saturating_add(h.value.len())
                    .saturating_add(4)
                    .min(u32::MAX as usize) as u32;
                slot.hash64 = hash;
                slot.first_idx = idx as u32;
                slot.agg_bytes = line;
                break;
            }
            if slot.hash64 == hash && raw_names_eq(&raw[slot.first_idx as usize], h) {
                let delta = h.value.len().saturating_add(2).min(u32::MAX as usize) as u32;
                slot.agg_bytes = slot.agg_bytes.saturating_add(delta);
                if (slot.agg_bytes as usize) > max_single {
                    return true;
                }
                break;
            }
            pos = (pos + 1) & mask;
        }
    }
    false
}

#[cold]
#[inline(never)]
fn has_aggregated_header_overflow(raw: &[RawHeader<'_>], max_single: usize) -> bool {
    if raw.len() <= 128 {
        let mut stack = [AggSlot::EMPTY; 256];
        scan_aggregated_headers(&mut stack, raw, max_single)
    } else {
        let cap = (raw.len().saturating_mul(2)).next_power_of_two();
        let mut heap = vec![AggSlot::EMPTY; cap];
        scan_aggregated_headers(&mut heap, raw, max_single)
    }
}

impl PreRoutePlugin for ResourceLimitPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn max_body_bytes(&self) -> u64 {
        if self.max_body_bytes == u64::MAX {
            0
        } else {
            self.max_body_bytes
        }
    }

    #[inline(always)]
    fn require_content_length(&self) -> bool {
        self.require_content_length
    }

    fn on_request(&self, req: &mut L7Request<'_>) -> Action {
        if self.require_content_length & req.body_chunked {
            return reject(req, 411, br#"{"error":"length_required"}"#);
        }

        let body_bytes = req.content_length.max(req.body.len() as u64);
        if body_bytes > self.max_body_bytes {
            return reject(req, 413, br#"{"error":"payload_too_large"}"#);
        }

        let qlen = req.query.len();
        let uri_len = req.path.len().saturating_add(qlen + usize::from(qlen > 0));
        if uri_len > self.max_uri_length as usize {
            return reject(req, 414, br#"{"error":"uri_too_long"}"#);
        }

        let max_qp = self.max_query_params as usize;
        if qlen >= max_qp && exceeds_query_params(req.query, max_qp) {
            return reject(req, 414, br#"{"error":"uri_too_long"}"#);
        }

        let raw = req.headers.raw_base();
        let n = raw.len();
        if n > self.max_headers_count as usize {
            return reject(req, 431, br#"{"error":"header_fields_too_large"}"#);
        }

        if self.check_header_bytes && n > 0 {
            let mut total_kv = 0usize;
            let mut max_kv = 0usize;
            let mut i = 0usize;
            while i < n {
                let h = &raw[i];
                let kv = h.name.len().saturating_add(h.value.len());
                total_kv = total_kv.saturating_add(kv);
                max_kv = max_kv.max(kv);
                i += 1;
            }
            let total = total_kv.saturating_add(n.saturating_mul(4));
            let max_line = max_kv.saturating_add(4);
            let max_single = self.max_single_header_bytes as usize;
            if (max_line > max_single) | (total > self.max_header_bytes as usize) {
                return reject(req, 431, br#"{"error":"header_fields_too_large"}"#);
            }
            if total > max_single && has_aggregated_header_overflow(raw, max_single) {
                return reject(req, 431, br#"{"error":"header_fields_too_large"}"#);
            }
        }

        Action::Continue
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

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion, X_REQUEST_ID_NAME};
    use serde_json::json;

    fn make_req<'a>(path: &'a [u8], query: &'a [u8], raw: &'a [RawHeader<'a>]) -> L7Request<'a> {
        let mut req = L7Request::new(
            HttpMethod::Get,
            path,
            HttpVersion::Http11,
            HeaderView::new(raw),
            &[],
        );
        req.host = b"very-long-domain-name-not-counted-in-uri.example.com";
        req.query = query;
        req.headers.insert(X_REQUEST_ID_NAME, b"0123456789abcdef0123456789abcdef");
        req
    }

    fn assert_reject(req: &L7Request<'_>, action: Action, status: u16, body: &[u8]) {
        match action {
            Action::Respond(resp) => {
                assert_eq!(resp.status, status);
                assert_eq!(resp.body.as_ref(), body);
                assert_eq!(req.headers.bypass_get("cache-control"), Some(b"no-store".as_slice()));
            }
            other => panic!("expected Respond({status}), got {other:?}"),
        }
    }

    #[test]
    fn validate_config() {
        let cfg = validate_resource_limit_config("rl", &json!({"max_body_bytes": 1024})).unwrap();
        assert_eq!(cfg.max_body_bytes, 1024);
        assert_eq!(cfg.max_uri_length, DEFAULT_MAX_URI_LENGTH);
        assert!(!cfg.require_content_length);

        assert!(validate_resource_limit_config("rl", &json!({"unknown": 1})).is_err());
        assert!(
            validate_resource_limit_config(
                "rl",
                &json!({"max_header_bytes": 128, "max_single_header_bytes": 256})
            )
            .is_err()
        );
        assert!(
            validate_resource_limit_config(
                "rl",
                &json!({
                    "max_uri_length": 0,
                    "max_query_params": 0,
                    "max_headers_count": 0,
                    "max_header_bytes": 0,
                    "max_single_header_bytes": 0,
                    "max_body_bytes": 0,
                    "require_content_length": false
                })
            )
            .is_err()
        );
    }

    #[test]
    fn uri_and_query_limits() {
        let plugin = ResourceLimitPlugin::new(
            "rl",
            ResourceLimitConfig {
                max_uri_length: 20,
                max_query_params: 3,
                ..Default::default()
            },
        );

        let mut ok_req = make_req(b"/api/v1", b"a=1&b=2&c=3", &[]);
        assert!(matches!(plugin.on_request(&mut ok_req), Action::Continue));

        let mut long_req = make_req(b"/api/v1/orders", b"date=2026", &[]);
        let act = plugin.on_request(&mut long_req);
        assert_reject(&long_req, act, 414, br#"{"error":"uri_too_long"}"#);

        let mut flood_req = make_req(b"/a", b"a=1&b=2&c=3&d=4", &[]);
        let act = plugin.on_request(&mut flood_req);
        assert_reject(&flood_req, act, 414, br#"{"error":"uri_too_long"}"#);
    }

    #[test]
    fn header_limits_and_interleaved_dups() {
        let plugin = ResourceLimitPlugin::new(
            "rl",
            ResourceLimitConfig {
                max_headers_count: 3,
                max_header_bytes: 256,
                max_single_header_bytes: 40,
                ..Default::default()
            },
        );

        let ok_hdrs = [
            RawHeader::with_lowcase(b"Host", b"host", b"a.io"),
            RawHeader::with_lowcase(b"Accept", b"accept", b"*/*"),
            RawHeader::with_lowcase(b"X-A", b"x-a", b"1"),
        ];
        let mut ok_req = make_req(b"/ok", b"", &ok_hdrs);
        assert!(matches!(plugin.on_request(&mut ok_req), Action::Continue));

        let interleaved = [
            RawHeader::with_lowcase(b"Cookie", b"cookie", b"session_a=1234567890"),
            RawHeader::with_lowcase(b"X-Pad", b"x-pad", b"1"),
            RawHeader::with_lowcase(b"COOKIE", b"cookie", b"session_b=0987654321"),
        ];
        let mut dup_req = make_req(b"/ok", b"", &interleaved);
        let act = plugin.on_request(&mut dup_req);
        assert_reject(&dup_req, act, 431, br#"{"error":"header_fields_too_large"}"#);

        let many = [
            RawHeader::new(b"h1", b"1"),
            RawHeader::new(b"h2", b"2"),
            RawHeader::new(b"h3", b"3"),
            RawHeader::new(b"h4", b"4"),
        ];
        let mut cnt_req = make_req(b"/ok", b"", &many);
        let act = plugin.on_request(&mut cnt_req);
        assert_reject(&cnt_req, act, 431, br#"{"error":"header_fields_too_large"}"#);
    }

    #[test]
    fn body_limits() {
        let plugin = ResourceLimitPlugin::new(
            "rl",
            ResourceLimitConfig {
                max_body_bytes: 16,
                require_content_length: true,
                ..Default::default()
            },
        );

        let mut chunked_req = make_req(b"/up", b"", &[]);
        chunked_req.body_chunked = true;
        let act = plugin.on_request(&mut chunked_req);
        assert_reject(&chunked_req, act, 411, br#"{"error":"length_required"}"#);

        let mut big_cl_req = make_req(b"/up", b"", &[]);
        big_cl_req.content_length = 32;
        let act = plugin.on_request(&mut big_cl_req);
        assert_reject(&big_cl_req, act, 413, br#"{"error":"payload_too_large"}"#);

        let mut ok_req = make_req(b"/up", b"", &[]);
        ok_req.content_length = 16;
        assert!(matches!(plugin.on_request(&mut ok_req), Action::Continue));
    }
}
