use aurora_engine::{Action, HeaderKey, HttpMethod, L7Request, LocalResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::cors_preflight::OriginPattern;
use crate::ingress::cors_preflight::origin::validate_origin_pattern;
use crate::ingress::hmac_auth::canonical::constant_time_eq;
use crate::ingress::PreUpstreamPlugin;

pub mod validation {
    pub use super::{CsrfConfig, CsrfDoubleSubmitConfig, validate_csrf_config};
}

const KEY_SEC_FETCH_SITE: HeaderKey = HeaderKey::from_static("sec-fetch-site");
const KEY_ORIGIN: HeaderKey = HeaderKey::from_static("origin");
const KEY_REFERER: HeaderKey = HeaderKey::from_static("referer");
const KEY_HOST: HeaderKey = HeaderKey::from_static("host");
const KEY_COOKIE: HeaderKey = HeaderKey::from_static("cookie");

const FLAG_ALLOW_SAME_SITE: u8 = 1 << 0;
const FLAG_ENFORCE_ORIGIN: u8 = 1 << 1;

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

#[inline]
fn is_valid_token(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 255 && b.iter().all(|&c| TCHAR_LUT[c as usize])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsrfDoubleSubmitConfig {
    pub cookie_name: String,
    pub header_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsrfConfig {
    pub safe_methods: Vec<String>,
    pub trusted_origins: Vec<String>,
    pub allow_same_site: bool,
    pub enforce_origin: bool,
    pub double_submit: Option<CsrfDoubleSubmitConfig>,
}

fn parse_safe_method(s: &str) -> Option<(HttpMethod, &'static str)> {
    let b = s.as_bytes();
    match b.len() {
        3 if b.eq_ignore_ascii_case(b"GET") => Some((HttpMethod::Get, "GET")),
        4 if b.eq_ignore_ascii_case(b"HEAD") => Some((HttpMethod::Head, "HEAD")),
        5 if b.eq_ignore_ascii_case(b"TRACE") => Some((HttpMethod::Trace, "TRACE")),
        7 if b.eq_ignore_ascii_case(b"OPTIONS") => Some((HttpMethod::Options, "OPTIONS")),
        _ => None,
    }
}

pub fn validate_csrf_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<CsrfConfig, PluginError> {
    let cfg: CsrfConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid csrf config: {e}"
        ))
    })?;

    if cfg.safe_methods.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': safe_methods cannot be empty"
        )));
    }
    let mut safe_methods = Vec::with_capacity(cfg.safe_methods.len());
    for m in &cfg.safe_methods {
        let Some((_, canonical)) = parse_safe_method(m.trim()) else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': unsafe or unknown method '{m}' in safe_methods (allowed: GET, HEAD, OPTIONS, TRACE)"
            )));
        };
        let s = canonical.to_string();
        if !safe_methods.contains(&s) {
            safe_methods.push(s);
        }
    }

    let mut trusted_origins = Vec::with_capacity(cfg.trusted_origins.len());
    for raw in &cfg.trusted_origins {
        let norm = validate_origin_pattern(raw, false, false)
            .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}': {e}")))?;
        trusted_origins.push(norm);
    }

    let double_submit = match cfg.double_submit {
        Some(ds) => {
            let cookie = ds.cookie_name.trim().to_string();
            let header = ds.header_name.trim().to_ascii_lowercase();
            if !is_valid_token(&cookie) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid double_submit.cookie_name '{}'",
                    ds.cookie_name
                )));
            }
            if !is_valid_token(&header) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': invalid double_submit.header_name '{}'",
                    ds.header_name
                )));
            }
            Some(CsrfDoubleSubmitConfig {
                cookie_name: cookie,
                header_name: header,
            })
        }
        None => None,
    };

    Ok(CsrfConfig {
        safe_methods,
        trusted_origins,
        allow_same_site: cfg.allow_same_site,
        enforce_origin: cfg.enforce_origin,
        double_submit,
    })
}

struct CompiledDoubleSubmit {
    cookie_name: Box<[u8]>,
    header_key: HeaderKey,
}

#[repr(C, align(64))]
pub struct CsrfPlugin {
    safe_method_mask: u16,
    flags: u8,
    trusted_origins: Box<[OriginPattern]>,
    double_submit: Option<CompiledDoubleSubmit>,
    id: Box<str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SingleHeader<'a> {
    Absent,
    One(&'a [u8]),
    Duplicate,
}

#[inline]
fn single_header<'a>(req: &'a L7Request<'_>, key: &HeaderKey) -> SingleHeader<'a> {
    let mut it = req.headers.get_all(key);
    let Some(first) = it.next() else {
        return SingleHeader::Absent;
    };
    if it.next().is_some() {
        return SingleHeader::Duplicate;
    }
    SingleHeader::One(first.trim_ascii())
}

#[inline(always)]
fn classify_sec_fetch_site(val: &[u8]) -> u8 {
    // 1 = same-origin | none, 2 = same-site, 0 = other/cross-site
    match val.len() {
        4 => {
            let w = u32::from_le_bytes([val[0], val[1], val[2], val[3]]) | 0x2020_2020;
            u8::from(w == u32::from_le_bytes(*b"none"))
        }
        9 => {
            let w0 = u64::from_le_bytes([
                val[0], val[1], val[2], val[3], val[4], val[5], val[6], val[7],
            ]) | 0x2020_2000_2020_2020;
            let b8 = val[8] | 0x20;
            if w0 == u64::from_le_bytes(*b"same-sit") && b8 == b'e' {
                2
            } else {
                0
            }
        }
        11 => {
            let w0 = u64::from_le_bytes([
                val[0], val[1], val[2], val[3], val[4], val[5], val[6], val[7],
            ]) | 0x2020_2000_2020_2020;
            let b8 = val[8] | 0x20;
            let b9 = val[9] | 0x20;
            let b10 = val[10] | 0x20;
            u8::from(w0 == u64::from_le_bytes(*b"same-ori") && b8 == b'g' && b9 == b'i' && b10 == b'n')
        }
        _ => 0,
    }
}

#[inline]
fn extract_referer_origin(referer: &[u8]) -> Option<&[u8]> {
    let scheme_end = if referer.len() > 8 && referer[..8].eq_ignore_ascii_case(b"https://") {
        8
    } else if referer.len() > 7 && referer[..7].eq_ignore_ascii_case(b"http://") {
        7
    } else {
        return None;
    };
    let rest = &referer[scheme_end..];
    let auth_len = rest
        .iter()
        .position(|&b| matches!(b, b'/' | b'?' | b'#'))
        .unwrap_or(rest.len());
    if auth_len == 0 {
        return None;
    }
    Some(&referer[..scheme_end + auth_len])
}

#[inline]
fn matches_request_host(origin: &[u8], req: &L7Request<'_>) -> bool {
    let (is_https, auth) = if origin.len() > 8 && origin[..8].eq_ignore_ascii_case(b"https://") {
        (true, &origin[8..])
    } else if origin.len() > 7 && origin[..7].eq_ignore_ascii_case(b"http://") {
        (false, &origin[7..])
    } else {
        return false;
    };
    if is_https != req.state.is_tls {
        return false;
    }
    let host_raw = if !req.host.is_empty() {
        req.host
    } else if let Some(h) = req.headers.get(&KEY_HOST) {
        h
    } else {
        return false;
    };
    let host = host_raw.trim_ascii();
    !host.is_empty() && auth.len() == host.len() && auth.eq_ignore_ascii_case(host)
}

impl CsrfPlugin {
    pub fn new(id: impl Into<String>, config: CsrfConfig) -> Result<Self, PluginError> {
        let id_str = id.into();
        let raw = serde_json::to_value(&config).map_err(|e| PluginError::Config(e.to_string()))?;
        let cfg = validate_csrf_config(&id_str, &raw)?;
        Ok(Self::from_validated(id_str, cfg))
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_csrf_config(&config.id, &config.config)?;
        Ok(Self::from_validated(config.id.clone(), cfg))
    }

    fn from_validated(id_str: String, cfg: CsrfConfig) -> Self {
        let mut safe_method_mask = 0u16;
        for m in &cfg.safe_methods {
            if let Some((hm, _)) = parse_safe_method(m) {
                safe_method_mask |= 1u16 << (hm as u8);
            }
        }
        let mut flags = 0u8;
        if cfg.allow_same_site {
            flags |= FLAG_ALLOW_SAME_SITE;
        }
        if cfg.enforce_origin {
            flags |= FLAG_ENFORCE_ORIGIN;
        }
        let trusted_origins: Box<[OriginPattern]> = cfg
            .trusted_origins
            .iter()
            .map(|o| OriginPattern::parse(o))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let double_submit = cfg.double_submit.map(|ds| CompiledDoubleSubmit {
            cookie_name: ds.cookie_name.into_bytes().into_boxed_slice(),
            header_key: HeaderKey::from_bytes(ds.header_name.as_bytes()),
        });

        Self {
            safe_method_mask,
            flags,
            trusted_origins,
            double_submit,
            id: id_str.into_boxed_str(),
        }
    }

    #[inline]
    fn is_origin_trusted(&self, origin: &[u8], req: &L7Request<'_>) -> bool {
        if matches_request_host(origin, req) {
            return true;
        }
        self.trusted_origins.iter().any(|p| p.matches_bytes(origin))
    }

    #[inline]
    fn verify_double_submit(ds: &CompiledDoubleSubmit, req: &L7Request<'_>) -> bool {
        let Some(hdr_raw) = req.headers.get(&ds.header_key) else {
            return false;
        };
        let hdr_tok = hdr_raw.trim_ascii();
        if hdr_tok.is_empty() {
            return false;
        }
        let target = &*ds.cookie_name;
        for cookie_hdr in req.headers.get_all(&KEY_COOKIE) {
            for part in cookie_hdr.split(|&b| b == b';') {
                let pair = part.trim_ascii();
                if let Some(eq) = pair.iter().position(|&b| b == b'=') {
                    let name = pair[..eq].trim_ascii();
                    if name == target {
                        let mut val = pair[eq + 1..].trim_ascii();
                        if val.len() >= 2 && val[0] == b'"' && val[val.len() - 1] == b'"' {
                            val = &val[1..val.len() - 1];
                        }
                        if !val.is_empty() && constant_time_eq(val, hdr_tok) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    #[cold]
    #[inline(never)]
    fn reject_csrf(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"cache-control", b"no-store");
        Action::Respond(LocalResponse::from_static(
            403,
            br#"{"error":"csrf_rejected"}"#,
        ))
    }

    #[cold]
    #[inline(never)]
    fn evaluate_unsafe(&self, req: &mut L7Request<'_>) -> Action {
        let mut origin_verified = false;

        match single_header(req, &KEY_SEC_FETCH_SITE) {
            SingleHeader::Duplicate => return Self::reject_csrf(req),
            SingleHeader::One(sfs) => match classify_sec_fetch_site(sfs) {
                1 => origin_verified = true,
                2 if (self.flags & FLAG_ALLOW_SAME_SITE) != 0 => origin_verified = true,
                _ => {
                    if let SingleHeader::One(orig) = single_header(req, &KEY_ORIGIN) {
                        if !self.is_origin_trusted(orig, req) {
                            return Self::reject_csrf(req);
                        }
                        origin_verified = true;
                    } else {
                        return Self::reject_csrf(req);
                    }
                }
            },
            SingleHeader::Absent => {}
        }

        if !origin_verified && (self.flags & FLAG_ENFORCE_ORIGIN) != 0 {
            match single_header(req, &KEY_ORIGIN) {
                SingleHeader::Duplicate => return Self::reject_csrf(req),
                SingleHeader::One(orig) => {
                    if orig.eq_ignore_ascii_case(b"null") || !self.is_origin_trusted(orig, req) {
                        return Self::reject_csrf(req);
                    }
                }
                SingleHeader::Absent => {
                    let Some(ref_raw) = req.headers.get(&KEY_REFERER) else {
                        return Self::reject_csrf(req);
                    };
                    let Some(ref_origin) = extract_referer_origin(ref_raw.trim_ascii()) else {
                        return Self::reject_csrf(req);
                    };
                    if !self.is_origin_trusted(ref_origin, req) {
                        return Self::reject_csrf(req);
                    }
                }
            }
        }

        if let Some(ref ds) = self.double_submit
            && !Self::verify_double_submit(ds, req)
        {
            return Self::reject_csrf(req);
        }

        Action::Continue
    }
}

impl PreUpstreamPlugin for CsrfPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        if (self.safe_method_mask & (1u16 << (req.method as u8))) != 0 {
            return Action::Continue;
        }
        self.evaluate_unsafe(req)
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
    use aurora_engine::{HeaderView, HttpVersion};
    use serde_json::json;

    #[test]
    fn csrf_safe_tls_scheme_and_double_submit() {
        let cfg = PluginConfig {
            id: "csrf-1".into(),
            kind: "csrf".into(),
            config: json!({
                "safe_methods": ["GET", "HEAD"],
                "trusted_origins": ["https://*.example.com"],
                "allow_same_site": false,
                "enforce_origin": true,
                "double_submit": {
                    "cookie_name": "__Host-aurora_csrf",
                    "header_name": "x-csrf-token"
                }
            }),
        };
        let plugin = CsrfPlugin::from_config(&cfg).unwrap();
        let mut targets = 0u32;

        // Safe method passes immediately.
        let mut req_get = L7Request::new(
            HttpMethod::Get,
            b"/v1",
            HttpVersion::Http11,
            HeaderView::new(&[]),
            b"",
        );
        assert!(matches!(
            plugin.on_upstream_request(&mut req_get, &mut targets),
            Action::Continue
        ));

        // TLS scheme downgrade rejected (http Origin on HTTPS request).
        let mut hv_downgrade = HeaderView::new(&[]);
        hv_downgrade.insert("origin", b"http://api.local");
        hv_downgrade.insert("cookie", b"__Host-aurora_csrf=tok123");
        hv_downgrade.insert("x-csrf-token", b"tok123");
        let mut req_down = L7Request::new(
            HttpMethod::Post,
            b"/v1",
            HttpVersion::Http11,
            hv_downgrade,
            b"",
        );
        req_down.host = b"api.local";
        req_down.state.is_tls = true;
        assert!(matches!(
            plugin.on_upstream_request(&mut req_down, &mut targets),
            Action::Respond(r) if r.status == 403
        ));

        // Shadowed duplicate cookie on same header line still matches valid real cookie.
        let mut hv_ok = HeaderView::new(&[]);
        hv_ok.insert("sec-fetch-site", b"same-origin");
        hv_ok.insert(
            "cookie",
            b"__Host-aurora_csrf=decoy; __Host-aurora_csrf=\"tok123\"",
        );
        hv_ok.insert("x-csrf-token", b"tok123");
        let mut req_ok = L7Request::new(HttpMethod::Post, b"/v1", HttpVersion::Http11, hv_ok, b"");
        assert!(matches!(
            plugin.on_upstream_request(&mut req_ok, &mut targets),
            Action::Continue
        ));
    }
}
