use std::net::{Ipv4Addr, Ipv6Addr};

use aurora_engine::{HeaderKey, HeaderView, L7Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::egress::PostResponsePlugin;
use crate::error::PluginError;

const MAX_HEADER_NAME_LEN: usize = 256;
const MAX_HOST_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;

const KEY_ORIGIN: HeaderKey = HeaderKey::from_static("origin");
const KEY_VARY: HeaderKey = HeaderKey::from_static("vary");
const KEY_ACCESS_CONTROL_ALLOW_ORIGIN: HeaderKey =
    HeaderKey::from_static("access-control-allow-origin");
const KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS: HeaderKey =
    HeaderKey::from_static("access-control-allow-credentials");
const KEY_ACCESS_CONTROL_EXPOSE_HEADERS: HeaderKey =
    HeaderKey::from_static("access-control-expose-headers");

const TCHAR_LUT: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            );
        i += 1;
    }
    t
};

const CHAR_INVALID: u8 = 0;
const CHAR_ALNUM: u8 = 1;
const CHAR_HYPHEN: u8 = 2;
const CHAR_DOT: u8 = 4;

const SUBDOMAIN_CHAR_LUT: [u8; 256] = {
    let mut table = [CHAR_INVALID; 256];
    let mut i = b'0';
    while i <= b'9' {
        table[i as usize] = CHAR_ALNUM;
        i += 1;
    }
    let mut i = b'a';
    while i <= b'z' {
        table[i as usize] = CHAR_ALNUM;
        i += 1;
    }
    let mut i = b'A';
    while i <= b'Z' {
        table[i as usize] = CHAR_ALNUM;
        i += 1;
    }
    table[b'-' as usize] = CHAR_HYPHEN;
    table[b'.' as usize] = CHAR_DOT;
    table
};

#[inline]
fn is_valid_expose_header_token(h: &str) -> bool {
    if h == "*" {
        return true;
    }
    let b = h.as_bytes();
    !b.is_empty() && b.len() <= MAX_HEADER_NAME_LEN && b.iter().all(|&c| TCHAR_LUT[c as usize])
}

#[inline]
fn is_valid_dns_label(label: &[u8]) -> bool {
    if label.is_empty() || label.len() > MAX_DNS_LABEL_LEN {
        return false;
    }
    if !label[0].is_ascii_alphanumeric() || !label[label.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    label.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}

#[inline]
fn is_valid_port(port: &str) -> bool {
    if port.is_empty() || port.starts_with('0') || !port.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    port.parse::<u16>().is_ok_and(|p| p > 0)
}

#[inline]
fn is_valid_subdomain_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_HOST_LEN {
        return false;
    }
    if (SUBDOMAIN_CHAR_LUT[bytes[0] as usize] & CHAR_ALNUM) == 0
        || (SUBDOMAIN_CHAR_LUT[bytes[bytes.len() - 1] as usize] & CHAR_ALNUM) == 0
    {
        return false;
    }

    let mut prev_dot = false;
    let mut prev_hyphen = false;
    let mut label_len = 0usize;
    for &b in bytes {
        let flag = SUBDOMAIN_CHAR_LUT[b as usize];
        if flag == CHAR_INVALID {
            return false;
        }
        let is_dot = (flag & CHAR_DOT) != 0;
        let is_hyphen = (flag & CHAR_HYPHEN) != 0;
        if (is_dot && prev_dot) || (is_dot && prev_hyphen) || (is_hyphen && prev_dot) {
            return false;
        }
        if is_dot {
            label_len = 0;
        } else {
            label_len += 1;
            if label_len > MAX_DNS_LABEL_LEN {
                return false;
            }
        }
        prev_dot = is_dot;
        prev_hyphen = is_hyphen;
    }
    true
}

fn validate_origin_pattern(
    pattern: &str,
    allow_credentials: bool,
    plugin_id: &str,
) -> Result<(), PluginError> {
    if pattern.is_empty() || !pattern.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': origin '{pattern}' must contain non-empty visible ASCII (0x21..=0x7E) with no spaces or control characters"
        )));
    }

    if pattern == "*" {
        if allow_credentials {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': allow_credentials cannot be true when allow_origins contains '*' (RFC 6454 violation)"
            )));
        }
        return Ok(());
    }

    if pattern.eq_ignore_ascii_case("null") {
        if allow_credentials {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': allow_credentials cannot be true when allow_origins contains 'null'"
            )));
        }
        return Ok(());
    }

    let authority = if pattern.len() >= 8 && pattern[..8].eq_ignore_ascii_case("https://") {
        &pattern[8..]
    } else if pattern.len() >= 7 && pattern[..7].eq_ignore_ascii_case("http://") {
        &pattern[7..]
    } else {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': origin '{pattern}' must start with 'http://' or 'https://'"
        )));
    };

    if authority.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': origin '{pattern}' has empty authority"
        )));
    }

    if authority
        .bytes()
        .any(|b| matches!(b, b'/' | b'@' | b'?' | b'#' | b'\\'))
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': origin '{pattern}' must not contain path, userinfo, query, or fragment"
        )));
    }

    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ip_str, rest)) = after_open.split_once(']') else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': malformed IPv6 host in origin '{pattern}'"
            )));
        };
        if ip_str.parse::<Ipv6Addr>().is_err() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid IPv6 address in origin '{pattern}'"
            )));
        }
        if !rest.is_empty() {
            let Some(port_str) = rest.strip_prefix(':') else {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid suffix after IPv6 host in origin '{pattern}'"
                )));
            };
            if !is_valid_port(port_str) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid port in origin '{pattern}'"
                )));
            }
        }
        return Ok(());
    }

    if authority.contains('[') || authority.contains(']') {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid bracket in origin '{pattern}'"
        )));
    }

    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };

    if let Some(p) = port
        && !is_valid_port(p)
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid port in origin '{pattern}'"
        )));
    }

    if host.is_empty() || host.len() > MAX_HOST_LEN {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid host length in origin '{pattern}'"
        )));
    }

    if host.contains('*') {
        let Some(base) = host.strip_prefix("*.") else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': wildcard origin '{pattern}' must use '*.domain' syntax"
            )));
        };
        if base.contains('*') || !base.contains('.') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': wildcard origin '{pattern}' cannot match a bare TLD"
            )));
        }
        let mut last_label: &[u8] = &[];
        for label in base.as_bytes().split(|&b| b == b'.') {
            if !is_valid_dns_label(label) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid wildcard domain label in origin '{pattern}'"
                )));
            }
            last_label = label;
        }
        if last_label.iter().all(u8::is_ascii_digit) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': wildcard origin '{pattern}' cannot use numeric TLD"
            )));
        }
        return Ok(());
    }

    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        if host.parse::<Ipv4Addr>().is_err() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid IPv4 host in origin '{pattern}'"
            )));
        }
        return Ok(());
    }

    for label in host.as_bytes().split(|&b| b == b'.') {
        if !is_valid_dns_label(label) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid host label in origin '{pattern}'"
            )));
        }
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorsOriginPattern {
    Any,
    Exact(Box<[u8]>),
    Subdomain {
        prefix: Box<[u8]>,
        suffix: Box<[u8]>,
    },
}

impl CorsOriginPattern {
    pub fn parse(s: &str) -> Self {
        if s == "*" {
            Self::Any
        } else if let Some((prefix, suffix)) = s.split_once('*') {
            Self::Subdomain {
                prefix: prefix.as_bytes().to_ascii_lowercase().into_boxed_slice(),
                suffix: suffix.as_bytes().to_ascii_lowercase().into_boxed_slice(),
            }
        } else {
            Self::Exact(s.as_bytes().to_ascii_lowercase().into_boxed_slice())
        }
    }

    #[inline(always)]
    pub fn is_wildcard_or_null(&self) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(bytes) => bytes.eq_ignore_ascii_case(b"null"),
            Self::Subdomain { .. } => false,
        }
    }

    #[inline]
    pub fn matches_bytes(&self, origin: &[u8]) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(expected) => expected.eq_ignore_ascii_case(origin),
            Self::Subdomain { prefix, suffix } => {
                let Some((o_prefix, after_prefix)) = origin.split_at_checked(prefix.len()) else {
                    return false;
                };
                if after_prefix.len() <= suffix.len() || !o_prefix.eq_ignore_ascii_case(prefix) {
                    return false;
                }
                let wildcard_len = after_prefix.len() - suffix.len();
                let Some((wildcard_part, o_suffix)) = after_prefix.split_at_checked(wildcard_len)
                else {
                    return false;
                };
                if !o_suffix.eq_ignore_ascii_case(suffix) {
                    return false;
                }
                is_valid_subdomain_bytes(wildcard_part)
            }
        }
    }

    fn validate(&self, allow_credentials: bool, plugin_id: &str) -> Result<(), PluginError> {
        match self {
            Self::Any => validate_origin_pattern("*", allow_credentials, plugin_id),
            Self::Exact(bytes) => {
                let s = std::str::from_utf8(bytes).map_err(|_| {
                    PluginError::Config(format!(
                        "Plugin '{plugin_id}': origin pattern must be valid ASCII"
                    ))
                })?;
                validate_origin_pattern(s, allow_credentials, plugin_id)
            }
            Self::Subdomain { prefix, suffix } => {
                let p = std::str::from_utf8(prefix).map_err(|_| {
                    PluginError::Config(format!(
                        "Plugin '{plugin_id}': origin pattern must be valid ASCII"
                    ))
                })?;
                let s = std::str::from_utf8(suffix).map_err(|_| {
                    PluginError::Config(format!(
                        "Plugin '{plugin_id}': origin pattern must be valid ASCII"
                    ))
                })?;
                let reconstructed = format!("{p}*{s}");
                validate_origin_pattern(&reconstructed, allow_credentials, plugin_id)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorsResponseConfig {
    pub allow_origins: Vec<String>,
    pub expose_headers: Vec<String>,
    pub allow_credentials: bool,
}

pub fn validate_cors_response_config(
    plugin_id: &str,
    config_val: &Value,
) -> Result<CorsResponseConfig, PluginError> {
    let cfg: CorsResponseConfig = Deserialize::deserialize(config_val).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid cors config: {e}"
        ))
    })?;

    if cfg.allow_origins.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': allow_origins cannot be empty"
        )));
    }

    for origin in &cfg.allow_origins {
        validate_origin_pattern(origin, cfg.allow_credentials, plugin_id)?;
    }

    for h in &cfg.expose_headers {
        if !is_valid_expose_header_token(h) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid header token '{h}' in expose_headers"
            )));
        }
        if cfg.allow_credentials && h == "*" {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': expose_headers cannot contain '*' when allow_credentials is true"
            )));
        }
    }

    Ok(cfg)
}

pub mod validation {
    pub use super::{CorsResponseConfig, validate_cors_response_config};
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorsConfig {
    pub allow_origins: Vec<CorsOriginPattern>,
    pub allow_credentials: bool,
    pub expose_headers: Vec<String>,
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self {
            allow_origins: vec![CorsOriginPattern::Any],
            allow_credentials: false,
            expose_headers: Vec::new(),
        }
    }
}

#[inline]
fn vary_contains_origin_or_star(header_val: &[u8]) -> bool {
    header_val.split(|&b| b == b',').any(|part| {
        let token = part.trim_ascii();
        token.eq_ignore_ascii_case(b"origin") || token == b"*"
    })
}

#[repr(align(64))]
pub struct CorsResponsePlugin {
    allow_origins: Box<[CorsOriginPattern]>,
    expose_headers: Option<Box<[u8]>>,
    id: Box<str>,
    allow_all_origins: bool,
    allow_credentials: bool,
}

const _: () = assert!(std::mem::size_of::<CorsResponsePlugin>() == 64);

impl CorsResponsePlugin {
    pub fn new(
        id: impl Into<String>,
        allow_origin: impl AsRef<str>,
        allow_credentials: bool,
    ) -> Result<Self, PluginError> {
        let plugin_id = id.into();
        let raw = allow_origin.as_ref();
        validate_origin_pattern(raw, allow_credentials, &plugin_id)?;
        Self::with_config(
            plugin_id,
            CorsConfig {
                allow_origins: vec![CorsOriginPattern::parse(raw)],
                allow_credentials,
                expose_headers: Vec::new(),
            },
        )
    }

    pub fn with_config(id: impl Into<String>, config: CorsConfig) -> Result<Self, PluginError> {
        let plugin_id = id.into();
        if config.allow_origins.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': allow_origins cannot be empty"
            )));
        }

        for pattern in &config.allow_origins {
            pattern.validate(config.allow_credentials, &plugin_id)?;
        }

        for h in &config.expose_headers {
            if !is_valid_expose_header_token(h) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid header token '{h}' in expose_headers"
                )));
            }
            if config.allow_credentials && h == "*" {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': expose_headers cannot contain '*' when allow_credentials is true"
                )));
            }
        }

        let allow_all_origins = config
            .allow_origins
            .iter()
            .any(|p| matches!(p, CorsOriginPattern::Any));

        let expose_headers = if config.expose_headers.is_empty() {
            None
        } else {
            Some(config.expose_headers.join(", ").into_bytes().into_boxed_slice())
        };

        Ok(Self {
            allow_origins: config.allow_origins.into_boxed_slice(),
            expose_headers,
            id: plugin_id.into_boxed_str(),
            allow_all_origins,
            allow_credentials: config.allow_credentials,
        })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_cors_response_config(&config.id, &config.config)?;
        let allow_origins = cfg
            .allow_origins
            .iter()
            .map(|s| CorsOriginPattern::parse(s))
            .collect();
        Self::with_config(
            &config.id,
            CorsConfig {
                allow_origins,
                allow_credentials: cfg.allow_credentials,
                expose_headers: cfg.expose_headers,
            },
        )
    }
}

impl PostResponsePlugin for CorsResponsePlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline]
    fn on_response(
        &self,
        _req_state: &aurora_engine::RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        if self.allow_all_origins {
            resp.headers.set_static(b"access-control-allow-origin", b"*");
            if resp.headers.contains_key(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS) {
                resp.headers.remove(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS);
            }
            if let Some(ref expose) = self.expose_headers {
                resp.headers.insert(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS, expose);
            } else if resp.headers.contains_key(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS) {
                resp.headers.remove(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS);
            }
            return;
        }

        let mut vary_iter = resp.headers.get_all(&KEY_VARY);
        match vary_iter.next() {
            None => resp.headers.set_static(b"vary", b"Origin"),
            Some(first) => {
                if !vary_contains_origin_or_star(first)
                    && !vary_iter.any(vary_contains_origin_or_star)
                {
                    resp.headers.add_static(b"vary", b"Origin");
                }
            }
        }

        let allowed_origin = req_headers
            .get(&KEY_ORIGIN)
            .filter(|origin| self.allow_origins.iter().any(|p| p.matches_bytes(origin)));

        let Some(origin_val) = allowed_origin else {
            if resp.headers.contains_key(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN) {
                resp.headers.remove(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN);
            }
            if resp.headers.contains_key(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS) {
                resp.headers.remove(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS);
            }
            if resp.headers.contains_key(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS) {
                resp.headers.remove(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS);
            }
            return;
        };

        resp.headers
            .insert(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN, origin_val);

        if self.allow_credentials {
            resp.headers
                .set_static(b"access-control-allow-credentials", b"true");
        } else if resp.headers.contains_key(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS) {
            resp.headers.remove(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS);
        }

        if let Some(ref expose) = self.expose_headers {
            resp.headers
                .insert(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS, expose);
        } else if resp.headers.contains_key(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS) {
            resp.headers.remove(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS);
        }
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Write)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::RequestState;
    use serde_json::json;

    #[test]
    fn wildcard_emits_unconditionally() {
        let plugin = CorsResponsePlugin::new("cors", "*", false).unwrap();
        let mut resp = L7Response::empty(200);
        resp.headers
            .insert(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS, b"true");
        resp.headers
            .insert(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS, b"x-leak");

        plugin.on_response(&RequestState::default(), &HeaderView::empty(), &mut resp);

        assert_eq!(
            resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(b"*".as_slice())
        );
        assert_eq!(resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS), None);
        assert_eq!(resp.headers.get(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS), None);
        assert_eq!(resp.headers.get(&KEY_VARY), None);
    }

    #[test]
    fn strip_upstream_cors_on_disallowed_or_absent_origin() {
        let plugin = CorsResponsePlugin::new("cors", "https://app.example.com", false).unwrap();

        for origin in [Some(b"https://evil.example".as_slice()), None] {
            let mut resp = L7Response::empty(200);
            resp.headers
                .insert(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN, b"https://evil.example");
            resp.headers
                .insert(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS, b"true");
            resp.headers
                .insert(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS, b"x-secret");

            let mut req_headers = HeaderView::empty();
            if let Some(o) = origin {
                req_headers.insert(&KEY_ORIGIN, o);
            }
            plugin.on_response(&RequestState::default(), &req_headers, &mut resp);

            assert_eq!(resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN), None);
            assert_eq!(resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS), None);
            assert_eq!(resp.headers.get(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS), None);
            assert_eq!(resp.headers.get(&KEY_VARY), Some(b"Origin".as_slice()));
        }
    }

    #[test]
    fn strip_disallowed_upstream_creds_and_expose_on_allowed_origin() {
        let plugin = CorsResponsePlugin::new("cors", "https://app.example.com", false).unwrap();
        let mut resp = L7Response::empty(200);
        resp.headers
            .insert(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS, b"true");
        resp.headers
            .insert(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS, b"x-secret");

        let mut req_headers = HeaderView::empty();
        req_headers.insert(&KEY_ORIGIN, b"https://app.example.com");

        plugin.on_response(&RequestState::default(), &req_headers, &mut resp);

        assert_eq!(
            resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(b"https://app.example.com".as_slice())
        );
        assert_eq!(resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS), None);
        assert_eq!(resp.headers.get(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS), None);
        assert_eq!(resp.headers.get(&KEY_VARY), Some(b"Origin".as_slice()));
    }

    #[test]
    fn subdomain_and_expose_headers() {
        let cfg = PluginConfig {
            id: "cors".into(),
            kind: "cors".into(),
            config: json!({
                "allow_origins": ["https://*.partner.example"],
                "allow_credentials": true,
                "expose_headers": ["x-request-id", "x-total-count"]
            }),
        };
        let plugin = CorsResponsePlugin::from_config(&cfg).unwrap();
        let mut resp = L7Response::empty(200);
        resp.headers.insert(&KEY_VARY, b"Accept-Encoding");

        let mut req_headers = HeaderView::empty();
        req_headers.insert(&KEY_ORIGIN, b"https://api.partner.example");
        plugin.on_response(&RequestState::default(), &req_headers, &mut resp);

        assert_eq!(
            resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(b"https://api.partner.example".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_ACCESS_CONTROL_ALLOW_CREDENTIALS),
            Some(b"true".as_slice())
        );
        assert_eq!(
            resp.headers.get(&KEY_ACCESS_CONTROL_EXPOSE_HEADERS),
            Some(b"x-request-id, x-total-count".as_slice())
        );
        let vary: Vec<&[u8]> = resp.headers.get_all(&KEY_VARY).collect();
        assert_eq!(vary, vec![b"Accept-Encoding".as_slice(), b"Origin".as_slice()]);
    }

    #[test]
    fn validate_origin_and_config() {
        assert!(CorsResponsePlugin::new("c", "*", true).is_err());
        assert!(CorsResponsePlugin::new("c", "null", true).is_err());
        assert!(CorsResponsePlugin::new("c", "https://*.com", false).is_err());
        assert!(CorsResponsePlugin::new("c", "https://user@app.example.com", false).is_err());
        assert!(CorsResponsePlugin::new("c", "https://app.example.com/path", false).is_err());
        assert!(CorsResponsePlugin::new("c", "https://app.example.com ", false).is_err());
        assert!(CorsResponsePlugin::new("c", "https://app.example.com\r\n", false).is_err());
        assert!(CorsResponsePlugin::new("c", "https://app.example.com:0", false).is_err());
        assert!(CorsResponsePlugin::new("c", "http://[::1]:8080", false).is_ok());

        let unknown = json!({
            "allow_origins": ["https://app.example.com"],
            "allow_credentials": false,
            "expose_headers": [],
            "extra": 1
        });
        assert!(validate_cors_response_config("c", &unknown).is_err());
    }
}
