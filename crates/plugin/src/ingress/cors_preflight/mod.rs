pub mod origin;

use std::mem::MaybeUninit;

use aurora_engine::{Action, HeaderKey, HttpMethod, L7Request, LocalResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use origin::OriginPattern;
use origin::validate_origin_pattern;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreRoutePlugin;

pub mod validation {
    pub use super::{CorsPreflightConfig, validate_cors_preflight_config};
}

const KEY_ORIGIN: HeaderKey = HeaderKey::from_static("origin");
const KEY_ACRM: HeaderKey = HeaderKey::from_static("access-control-request-method");
const KEY_ACRH: HeaderKey = HeaderKey::from_static("access-control-request-headers");
const KEY_ACAO: HeaderKey = HeaderKey::from_static("access-control-allow-origin");
const KEY_ACAM: HeaderKey = HeaderKey::from_static("access-control-allow-methods");
const KEY_ACAH: HeaderKey = HeaderKey::from_static("access-control-allow-headers");
const KEY_ACAC: HeaderKey = HeaderKey::from_static("access-control-allow-credentials");
const KEY_ACMA: HeaderKey = HeaderKey::from_static("access-control-max-age");
const KEY_VARY: HeaderKey = HeaderKey::from_static("vary");

const FLAG_ALLOW_ALL_ORIGINS: u8 = 1 << 0;
const FLAG_ALLOW_ALL_HEADERS: u8 = 1 << 1;
const FLAG_ALLOW_CREDENTIALS: u8 = 1 << 2;

const MAX_REFLECT_HEADER_BYTES: usize = 512;
const MAX_AGE_CAP_SECS: u64 = 86_400;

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

const ACRH_LUT: [bool; 256] = {
    let mut t = TCHAR_LUT;
    t[b',' as usize] = true;
    t[b' ' as usize] = true;
    t[b'\t' as usize] = true;
    t
};

#[inline]
fn is_valid_token(b: &[u8]) -> bool {
    !b.is_empty() && b.len() <= 255 && b.iter().all(|&c| TCHAR_LUT[c as usize])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorsPreflightConfig {
    pub allowed_origins: Vec<String>,
    pub allowed_methods: Vec<String>,
    pub allowed_headers: Vec<String>,
    pub allow_credentials: bool,
    pub max_age_secs: u64,
}

pub fn validate_cors_preflight_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<CorsPreflightConfig, PluginError> {
    let cfg: CorsPreflightConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid cors_preflight config: {e}"
        ))
    })?;

    if cfg.allowed_origins.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': allowed_origins cannot be empty"
        )));
    }
    let mut normalized_origins = Vec::with_capacity(cfg.allowed_origins.len());
    for raw in &cfg.allowed_origins {
        let norm = validate_origin_pattern(raw, true, true)
            .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}': {e}")))?;
        if cfg.allow_credentials && (norm == "*" || norm == "null") {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': allow_credentials=true forbids '*' or 'null' origin"
            )));
        }
        normalized_origins.push(norm);
    }

    if cfg.allowed_methods.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': allowed_methods cannot be empty"
        )));
    }
    let mut normalized_methods = Vec::with_capacity(cfg.allowed_methods.len());
    for raw in &cfg.allowed_methods {
        let trimmed = raw.trim();
        if !is_valid_token(trimmed.as_bytes()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid allowed_methods token '{raw}'"
            )));
        }
        let up = trimmed.to_ascii_uppercase();
        if !normalized_methods.contains(&up) {
            normalized_methods.push(up);
        }
    }

    let mut normalized_headers = Vec::with_capacity(cfg.allowed_headers.len());
    for raw in &cfg.allowed_headers {
        let trimmed = raw.trim();
        if trimmed == "*" {
            normalized_headers.push("*".to_string());
        } else if is_valid_token(trimmed.as_bytes()) {
            normalized_headers.push(trimmed.to_string());
        } else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid allowed_headers token '{raw}'"
            )));
        }
    }

    if cfg.max_age_secs > MAX_AGE_CAP_SECS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': max_age_secs ({}) exceeds max {MAX_AGE_CAP_SECS}",
            cfg.max_age_secs
        )));
    }

    Ok(CorsPreflightConfig {
        allowed_origins: normalized_origins,
        allowed_methods: normalized_methods,
        allowed_headers: normalized_headers,
        allow_credentials: cfg.allow_credentials,
        max_age_secs: cfg.max_age_secs,
    })
}

#[repr(C, align(64))]
pub struct CorsPreflightPlugin {
    allowed_methods_mask: u16,
    flags: u8,
    allowed_origins: Box<[OriginPattern]>,
    custom_methods: Box<[Box<[u8]>]>,
    base_headers: Box<[(HeaderKey, Box<[u8]>)]>,
    id: Box<str>,
}

impl CorsPreflightPlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_cors_preflight_config(&config.id, &config.config)?;
        Self::from_validated(config.id.clone(), cfg)
    }

    pub fn new(
        id: impl Into<String>,
        allowed_origins: Vec<OriginPattern>,
        allowed_methods: Vec<String>,
        allowed_headers: Vec<String>,
        allow_credentials: bool,
        max_age_secs: u64,
    ) -> Result<Self, PluginError> {
        let id_str = id.into();
        let origins_str: Vec<String> = allowed_origins
            .into_iter()
            .map(|p| match p {
                OriginPattern::Any => "*".to_string(),
                OriginPattern::Exact(b) => String::from_utf8_lossy(&b).into_owned(),
                OriginPattern::Subdomain { prefix, suffix } => format!(
                    "{}*{}",
                    String::from_utf8_lossy(&prefix),
                    String::from_utf8_lossy(&suffix)
                ),
            })
            .collect();
        let raw = serde_json::json!({
            "allowed_origins": origins_str,
            "allowed_methods": allowed_methods,
            "allowed_headers": allowed_headers,
            "allow_credentials": allow_credentials,
            "max_age_secs": max_age_secs,
        });
        let cfg = validate_cors_preflight_config(&id_str, &raw)?;
        Self::from_validated(id_str, cfg)
    }

    fn from_validated(id_str: String, cfg: CorsPreflightConfig) -> Result<Self, PluginError> {
        let mut flags = 0u8;
        let mut patterns = Vec::with_capacity(cfg.allowed_origins.len());
        for o in &cfg.allowed_origins {
            let p = OriginPattern::parse(o);
            if matches!(p, OriginPattern::Any) {
                flags |= FLAG_ALLOW_ALL_ORIGINS;
            }
            patterns.push(p);
        }
        if cfg.allow_credentials {
            flags |= FLAG_ALLOW_CREDENTIALS;
        }
        if cfg.allowed_headers.iter().any(|h| h == "*") {
            flags |= FLAG_ALLOW_ALL_HEADERS;
        }

        let mut allowed_methods_mask = 0u16;
        let mut custom_methods = Vec::new();
        for m in &cfg.allowed_methods {
            let hm = HttpMethod::from_bytes(m.as_bytes());
            if hm != HttpMethod::Unknown {
                allowed_methods_mask |= 1u16 << (hm as u8);
            } else {
                custom_methods.push(m.as_bytes().to_vec().into_boxed_slice());
            }
        }

        let mut base_headers = Vec::with_capacity(5);
        base_headers.push((
            KEY_ACAM,
            cfg.allowed_methods.join(", ").into_bytes().into_boxed_slice(),
        ));
        if (flags & FLAG_ALLOW_ALL_HEADERS) == 0 && !cfg.allowed_headers.is_empty() {
            base_headers.push((
                KEY_ACAH,
                cfg.allowed_headers.join(", ").into_bytes().into_boxed_slice(),
            ));
        } else if (flags & FLAG_ALLOW_ALL_HEADERS) != 0 && (flags & FLAG_ALLOW_CREDENTIALS) == 0 {
            base_headers.push((KEY_ACAH, b"*".to_vec().into_boxed_slice()));
        }
        if cfg.allow_credentials {
            base_headers.push((KEY_ACAC, b"true".to_vec().into_boxed_slice()));
        }
        if cfg.max_age_secs > 0 {
            base_headers.push((
                KEY_ACMA,
                cfg.max_age_secs.to_string().into_bytes().into_boxed_slice(),
            ));
        }
        let vary_val: &[u8] = if (flags & FLAG_ALLOW_ALL_ORIGINS) != 0
            && (flags & FLAG_ALLOW_CREDENTIALS) == 0
        {
            b"Access-Control-Request-Method, Access-Control-Request-Headers"
        } else {
            b"Origin, Access-Control-Request-Method, Access-Control-Request-Headers"
        };
        base_headers.push((KEY_VARY, vary_val.to_vec().into_boxed_slice()));

        Ok(Self {
            allowed_methods_mask,
            flags,
            allowed_origins: patterns.into_boxed_slice(),
            custom_methods: custom_methods.into_boxed_slice(),
            base_headers: base_headers.into_boxed_slice(),
            id: id_str.into_boxed_str(),
        })
    }

    #[inline]
    fn is_method_allowed(&self, raw: &[u8]) -> bool {
        let m = raw.trim_ascii();
        if m.is_empty() {
            return false;
        }
        let hm = HttpMethod::from_bytes(m);
        if hm != HttpMethod::Unknown {
            return (self.allowed_methods_mask & (1u16 << (hm as u8))) != 0;
        }
        self.custom_methods
            .iter()
            .any(|cm| cm.len() == m.len() && cm.eq_ignore_ascii_case(m))
    }

    #[cold]
    #[inline(never)]
    fn reject_preflight(req: &mut L7Request<'_>) -> Action {
        req.headers.insert_bypass_static(b"vary", b"Origin");
        req.headers
            .insert_bypass_static(b"cache-control", b"no-store");
        Action::Respond(LocalResponse::from_static(
            403,
            br#"{"error":"cors_preflight_rejected"}"#,
        ))
    }

    #[cold]
    #[inline(never)]
    fn handle_preflight(&self, req: &mut L7Request<'_>) -> Action {
        let (Some(origin_raw), Some(acrm_raw)) =
            (req.headers.get(&KEY_ORIGIN), req.headers.get(&KEY_ACRM))
        else {
            return Action::Continue;
        };

        let origin = origin_raw.trim_ascii();
        if origin.is_empty() || !origin.iter().all(|&b| (0x21..=0x7E).contains(&b)) {
            return Self::reject_preflight(req);
        }

        let origin_allowed = (self.flags & FLAG_ALLOW_ALL_ORIGINS) != 0
            || self.allowed_origins.iter().any(|p| p.matches_bytes(origin));
        if !origin_allowed || !self.is_method_allowed(acrm_raw) {
            return Self::reject_preflight(req);
        }

        let reflect_origin = (self.flags & FLAG_ALLOW_ALL_ORIGINS) == 0
            || (self.flags & FLAG_ALLOW_CREDENTIALS) != 0;
        let reflect_acrh = (self.flags & FLAG_ALLOW_ALL_HEADERS) != 0
            && (self.flags & FLAG_ALLOW_CREDENTIALS) != 0;

        let mut origin_buf = MaybeUninit::<[u8; MAX_REFLECT_HEADER_BYTES]>::uninit();
        let origin_len = if reflect_origin {
            if origin.len() > MAX_REFLECT_HEADER_BYTES {
                return Self::reject_preflight(req);
            }
            // SAFETY: `origin.len() <= MAX_REFLECT_HEADER_BYTES`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    origin.as_ptr(),
                    origin_buf.as_mut_ptr().cast::<u8>(),
                    origin.len(),
                );
            }
            origin.len()
        } else {
            0
        };

        let mut acrh_buf = MaybeUninit::<[u8; MAX_REFLECT_HEADER_BYTES]>::uninit();
        let acrh_len = if reflect_acrh {
            if let Some(raw_acrh) = req.headers.get(&KEY_ACRH) {
                let trimmed = raw_acrh.trim_ascii();
                if trimmed.len() > MAX_REFLECT_HEADER_BYTES
                    || !trimmed.iter().all(|&b| ACRH_LUT[b as usize])
                {
                    return Self::reject_preflight(req);
                }
                if !trimmed.is_empty() {
                    // SAFETY: `trimmed.len() <= MAX_REFLECT_HEADER_BYTES`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            trimmed.as_ptr(),
                            acrh_buf.as_mut_ptr().cast::<u8>(),
                            trimmed.len(),
                        );
                    }
                    trimmed.len()
                } else {
                    0
                }
            } else {
                0
            }
        } else {
            0
        };

        if reflect_origin {
            // SAFETY: First `origin_len` bytes of `origin_buf` were initialized above.
            let slice =
                unsafe { std::slice::from_raw_parts(origin_buf.as_ptr().cast::<u8>(), origin_len) };
            req.headers.insert_bypass(&KEY_ACAO, slice);
        } else {
            req.headers
                .insert_bypass_static(b"access-control-allow-origin", b"*");
        }

        if acrh_len > 0 {
            // SAFETY: First `acrh_len` bytes of `acrh_buf` were initialized above.
            let slice =
                unsafe { std::slice::from_raw_parts(acrh_buf.as_ptr().cast::<u8>(), acrh_len) };
            req.headers.insert_bypass(&KEY_ACAH, slice);
        }

        for (hk, val) in self.base_headers.iter() {
            req.headers.insert_bypass(hk, val);
        }

        Action::Respond(LocalResponse::from_static(204, b""))
    }
}

impl PreRoutePlugin for CorsPreflightPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn on_request(&self, req: &mut L7Request<'_>) -> Action {
        if req.method != HttpMethod::Options {
            return Action::Continue;
        }
        self.handle_preflight(req)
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
    fn preflight_exact_custom_methods_and_rejection() {
        let cfg = PluginConfig {
            id: "cp-1".into(),
            kind: "cors_preflight".into(),
            config: json!({
                "allowed_origins": ["https://*.example.com"],
                "allowed_methods": ["GET", "PURGE"],
                "allowed_headers": ["*"],
                "allow_credentials": true,
                "max_age_secs": 600
            }),
        };
        let plugin = CorsPreflightPlugin::from_config(&cfg).unwrap();

        let mut hv_ok = HeaderView::new(&[]);
        hv_ok.insert("origin", b"https://app.example.com");
        hv_ok.insert("access-control-request-method", b"PURGE");
        hv_ok.insert("access-control-request-headers", b"Authorization, X-Custom");
        let mut req_ok = L7Request::new(HttpMethod::Options, b"/x", HttpVersion::Http11, hv_ok, b"");
        assert!(matches!(
            plugin.on_request(&mut req_ok),
            Action::Respond(r) if r.status == 204
        ));

        let mut hv_bad_method = HeaderView::new(&[]);
        hv_bad_method.insert("origin", b"https://app.example.com");
        hv_bad_method.insert("access-control-request-method", b"MKCOL");
        let mut req_bad = L7Request::new(
            HttpMethod::Options,
            b"/x",
            HttpVersion::Http11,
            hv_bad_method,
            b"",
        );
        assert!(matches!(
            plugin.on_request(&mut req_bad),
            Action::Respond(r) if r.status == 403
        ));

        let mut hv_bad_acrh = HeaderView::new(&[]);
        hv_bad_acrh.insert("origin", b"https://app.example.com");
        hv_bad_acrh.insert("access-control-request-method", b"GET");
        hv_bad_acrh.insert("access-control-request-headers", b"Bad\r\nHeader");
        let mut req_bad_acrh = L7Request::new(
            HttpMethod::Options,
            b"/x",
            HttpVersion::Http11,
            hv_bad_acrh,
            b"",
        );
        assert!(matches!(
            plugin.on_request(&mut req_bad_acrh),
            Action::Respond(r) if r.status == 403
        ));
    }
}
