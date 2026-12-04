use std::mem::MaybeUninit;

use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreRoutePlugin;
use crate::wire_baked::simd_copy_nonoverlapping;

const KEY_HOST: HeaderKey = HeaderKey::from_static("host");
const KEY_LOCATION: HeaderKey = HeaderKey::from_static("location");
const KEY_X_FORWARDED_PROTO: HeaderKey = HeaderKey::from_static("x-forwarded-proto");
const MAX_REDIRECT_STACK: usize = 2048;

const fn default_status_code() -> u16 {
    308
}

const fn default_https_port() -> u16 {
    443
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpsRedirectConfig {
    #[serde(default = "default_status_code")]
    pub status_code: u16,
    #[serde(default = "default_https_port")]
    pub https_port: u16,
    #[serde(default)]
    pub trust_x_forwarded_proto: bool,
}

impl Default for HttpsRedirectConfig {
    fn default() -> Self {
        Self {
            status_code: 308,
            https_port: 443,
            trust_x_forwarded_proto: false,
        }
    }
}

pub fn validate_https_redirect_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<HttpsRedirectConfig, PluginError> {
    let cfg: HttpsRedirectConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid https_redirect config: {e}"
        ))
    })?;

    if !matches!(cfg.status_code, 301 | 302 | 307 | 308) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid status_code {} (expected 301, 302, 307, or 308)",
            cfg.status_code
        )));
    }
    if cfg.https_port == 0 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': https_port cannot be 0"
        )));
    }
    Ok(cfg)
}

const HOST_BYTE_LUT: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_');
        i += 1;
    }
    t
};

const IPV6_BYTE_LUT: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        t[i] = b.is_ascii_hexdigit() || b == b':' || b == b'.';
        i += 1;
    }
    t
};

#[inline]
fn extract_valid_host(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = raw.trim_ascii();
    if trimmed.is_empty() || trimmed.len() > 255 {
        return None;
    }
    if trimmed[0] == b'[' {
        let close = trimmed.iter().position(|&b| b == b']')?;
        let inner = &trimmed[1..close];
        if inner.is_empty() || !inner.iter().all(|&b| IPV6_BYTE_LUT[b as usize]) {
            return None;
        }
        let rest = &trimmed[close + 1..];
        if !rest.is_empty()
            && (rest[0] != b':' || rest.len() == 1 || !rest[1..].iter().all(u8::is_ascii_digit))
        {
            return None;
        }
        return Some(&trimmed[..=close]);
    }
    let host = if let Some(colon) = trimmed.iter().position(|&b| b == b':') {
        let port = &trimmed[colon + 1..];
        if port.is_empty() || port.len() > 5 || !port.iter().all(u8::is_ascii_digit) {
            return None;
        }
        &trimmed[..colon]
    } else {
        trimmed
    };
    if host.is_empty() || !host.iter().all(|&b| HOST_BYTE_LUT[b as usize]) {
        return None;
    }
    Some(host)
}

#[inline]
fn is_valid_uri_component(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| (0x21..=0x7E).contains(&b))
}

#[repr(C, align(64))]
pub struct HttpsRedirectPlugin {
    status: u16,
    port_suffix_len: u8,
    trust_xfp: bool,
    port_suffix: [u8; 6],
    id: Box<str>,
}

const _: () = assert!(std::mem::size_of::<HttpsRedirectPlugin>() == 64);

impl HttpsRedirectPlugin {
    pub fn new(id: impl Into<String>, config: HttpsRedirectConfig) -> Result<Self, PluginError> {
        let id_str = id.into();
        let raw = serde_json::to_value(&config).map_err(|e| PluginError::Config(e.to_string()))?;
        let cfg = validate_https_redirect_config(&id_str, &raw)?;
        Ok(Self::from_validated(id_str, cfg))
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_https_redirect_config(&config.id, &config.config)?;
        Ok(Self::from_validated(config.id.clone(), cfg))
    }

    fn from_validated(id_str: String, cfg: HttpsRedirectConfig) -> Self {
        let mut port_suffix = [0u8; 6];
        let port_suffix_len = if cfg.https_port == 443 {
            0
        } else {
            let mut buf = itoa::Buffer::new();
            let s = buf.format(cfg.https_port).as_bytes();
            port_suffix[0] = b':';
            port_suffix[1..1 + s.len()].copy_from_slice(s);
            (1 + s.len()) as u8
        };

        Self {
            status: cfg.status_code,
            port_suffix_len,
            trust_xfp: cfg.trust_x_forwarded_proto,
            port_suffix,
            id: id_str.into_boxed_str(),
        }
    }

    #[cold]
    #[inline(never)]
    fn reject_bad_request(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"cache-control", b"no-store");
        Action::Respond(LocalResponse::from_static(
            400,
            br#"{"error":"bad_request"}"#,
        ))
    }

    #[cold]
    #[inline(never)]
    fn redirect_cold(&self, req: &mut L7Request<'_>) -> Action {
        if self.trust_xfp
            && let Some(xfp) = req.headers.get(&KEY_X_FORWARDED_PROTO)
            && xfp.trim_ascii().eq_ignore_ascii_case(b"https")
        {
            return Action::Continue;
        }

        let raw_host = if !req.host.is_empty() {
            req.host
        } else if let Some(h) = req.headers.get(&KEY_HOST) {
            h
        } else {
            return Self::reject_bad_request(req);
        };
        let Some(host) = extract_valid_host(raw_host) else {
            return Self::reject_bad_request(req);
        };

        let path = if req.path.is_empty() {
            b"/".as_slice()
        } else {
            if req.path[0] != b'/' || !is_valid_uri_component(req.path) {
                return Self::reject_bad_request(req);
            }
            req.path
        };
        let query = req.query;
        if !query.is_empty() && !is_valid_uri_component(query) {
            return Self::reject_bad_request(req);
        }

        let port = &self.port_suffix[..self.port_suffix_len as usize];
        let q_extra = if query.is_empty() { 0 } else { 1 + query.len() };
        let total = 8 + host.len() + port.len() + path.len() + q_extra;

        if total <= MAX_REDIRECT_STACK {
            let mut stack = MaybeUninit::<[u8; MAX_REDIRECT_STACK]>::uninit();
            let base = stack.as_mut_ptr().cast::<u8>();
            let mut pos = 0usize;
            // SAFETY: Total copied length equals `total <= MAX_REDIRECT_STACK`; source slices do not alias `stack`.
            unsafe {
                simd_copy_nonoverlapping(b"https://".as_ptr(), base.add(pos), 8);
                pos += 8;
                simd_copy_nonoverlapping(host.as_ptr(), base.add(pos), host.len());
                pos += host.len();
                if !port.is_empty() {
                    simd_copy_nonoverlapping(port.as_ptr(), base.add(pos), port.len());
                    pos += port.len();
                }
                simd_copy_nonoverlapping(path.as_ptr(), base.add(pos), path.len());
                pos += path.len();
                if !query.is_empty() {
                    *base.add(pos) = b'?';
                    pos += 1;
                    simd_copy_nonoverlapping(query.as_ptr(), base.add(pos), query.len());
                    pos += query.len();
                }
                let loc = std::slice::from_raw_parts(base, pos);
                req.headers.insert_bypass(&KEY_LOCATION, loc);
            }
        } else {
            let mut buf = Vec::with_capacity(total);
            buf.extend_from_slice(b"https://");
            buf.extend_from_slice(host);
            buf.extend_from_slice(port);
            buf.extend_from_slice(path);
            if !query.is_empty() {
                buf.push(b'?');
                buf.extend_from_slice(query);
            }
            req.headers.insert_bypass(&KEY_LOCATION, &buf);
        }

        Action::Respond(LocalResponse::from_static(self.status, b""))
    }
}

impl PreRoutePlugin for HttpsRedirectPlugin {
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
        if req.state.is_tls {
            return Action::Continue;
        }
        self.redirect_cold(req)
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
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    #[test]
    fn redirects_http_and_blocks_xfp_spoof_and_open_redirect() {
        let cfg = PluginConfig {
            id: "hr-1".into(),
            kind: "https_redirect".into(),
            config: json!({"status_code": 308, "https_port": 8443}),
        };
        let plugin = HttpsRedirectPlugin::from_config(&cfg).unwrap();

        let mut hv = HeaderView::new(&[]);
        hv.insert("x-forwarded-proto", b"https");
        let mut req = L7Request::new(HttpMethod::Get, b"/v1/pay", HttpVersion::Http11, hv, b"");
        req.host = b"api.example.com:80";
        req.query = b"a=1";
        assert!(matches!(
            plugin.on_request(&mut req),
            Action::Respond(r) if r.status == 308
        ));
        assert_eq!(
            req.headers.bypass_get("location"),
            Some(b"https://api.example.com:8443/v1/pay?a=1".as_slice())
        );

        let mut evil = L7Request::new(
            HttpMethod::Get,
            b"/v1",
            HttpVersion::Http11,
            HeaderView::new(&[]),
            b"",
        );
        evil.host = b"evil.com@good.com";
        assert!(matches!(
            plugin.on_request(&mut evil),
            Action::Respond(r) if r.status == 400
        ));

        let mut tls_req = L7Request::new(
            HttpMethod::Get,
            b"/v1",
            HttpVersion::Http11,
            HeaderView::new(&[]),
            b"",
        );
        tls_req.state.is_tls = true;
        assert!(matches!(plugin.on_request(&mut tls_req), Action::Continue));
    }
}
