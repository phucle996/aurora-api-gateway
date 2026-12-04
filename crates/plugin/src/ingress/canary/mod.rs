use std::collections::HashSet;

use aurora_engine::{Action, HeaderKey, L7Request};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;
use crate::ingress::targets::target_set_primary;

const MAX_RULES: usize = 64;
const MAX_HASH_HEADERS: usize = 16;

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
fn is_valid_header_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 255 && b.iter().all(|&c| TCHAR_LUT[c as usize])
}

#[inline]
fn is_valid_header_value(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeaderRule {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanaryConfig {
    pub canary_upstream: String,
    pub ratio: u32,
    #[serde(default)]
    pub rules: Vec<HeaderRule>,
    pub hash_headers: Vec<String>,
}

pub fn validate_canary_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<CanaryConfig, PluginError> {
    let mut cfg: CanaryConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid canary config: {e}"
        ))
    })?;

    cfg.canary_upstream = cfg.canary_upstream.trim().to_string();
    if cfg.canary_upstream.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': canary_upstream cannot be empty"
        )));
    }
    if cfg.ratio == 0 || cfg.ratio > 999 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': ratio ({}) must be in 1..=999",
            cfg.ratio
        )));
    }
    if cfg.rules.len() > MAX_RULES {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': rules count exceeds max {MAX_RULES}"
        )));
    }
    for r in &mut cfg.rules {
        r.name = r.name.trim().to_ascii_lowercase();
        if !is_valid_header_name(&r.name) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid rule header name '{}'",
                r.name
            )));
        }
        r.value = r.value.trim().to_string();
        if !is_valid_header_value(&r.value) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid rule header value for '{}'",
                r.name
            )));
        }
    }

    if cfg.hash_headers.is_empty() || cfg.hash_headers.len() > MAX_HASH_HEADERS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': hash_headers must have 1..={MAX_HASH_HEADERS} entries"
        )));
    }
    let mut seen = HashSet::with_capacity(cfg.hash_headers.len());
    for h in &mut cfg.hash_headers {
        *h = h.trim().to_ascii_lowercase();
        if !is_valid_header_name(h) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid hash_headers entry '{h}'"
            )));
        }
        if !seen.insert(h.clone()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate hash_headers entry '{h}'"
            )));
        }
    }

    Ok(cfg)
}

#[inline(always)]
pub const fn hash_to_permille(hash: u64) -> u32 {
    (((hash as u128).wrapping_mul(1000)) >> 64) as u32
}

#[inline(always)]
const fn ratio_to_threshold(ratio: u32) -> u64 {
    (((ratio as u128) << 64).div_ceil(1000)) as u64
}

#[inline(always)]
fn splitmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn mix_bytes(mut acc: u64, bytes: &[u8]) -> u64 {
    let (chunks, rem) = bytes.as_chunks::<8>();
    for chunk in chunks {
        acc = (acc ^ u64::from_le_bytes(*chunk)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    let rlen = rem.len();
    if rlen > 0 {
        let tail = if rlen >= 4 {
            let mut t = u32::from_le_bytes([rem[0], rem[1], rem[2], rem[3]]) as u64;
            if rlen >= 6 {
                t |= (u16::from_le_bytes([rem[4], rem[5]]) as u64) << 32;
                if rlen == 7 {
                    t |= (rem[6] as u64) << 48;
                }
            } else if rlen == 5 {
                t |= (rem[4] as u64) << 32;
            }
            t
        } else if rlen >= 2 {
            let mut t = u16::from_le_bytes([rem[0], rem[1]]) as u64;
            if rlen == 3 {
                t |= (rem[2] as u64) << 16;
            }
            t
        } else {
            rem[0] as u64
        };
        acc = (acc ^ tail).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    acc ^ ((bytes.len() as u64) << 32) ^ 0xA076_1D64_78BD_642F
}

#[repr(C, align(64))]
pub struct CanaryPlugin {
    ratio_threshold: u64,
    canary_upstream_id: u16,
    rules_len: u16,
    keys: Box<[HeaderKey]>,
    rule_spans: Box<[u64]>,
    arena: Box<[u8]>,
    id: Box<str>,
}

impl CanaryPlugin {
    pub fn from_config(config: &PluginConfig, upstream_ids: &[&str]) -> Result<Self, PluginError> {
        let cfg = validate_canary_config(&config.id, &config.config)?;
        let uid = upstream_ids
            .iter()
            .position(|&u| u == cfg.canary_upstream)
            .ok_or_else(|| {
                PluginError::Config(format!(
                    "Plugin '{}': canary_upstream '{}' not found in upstreams",
                    config.id, cfg.canary_upstream
                ))
            })?;
        let canary_upstream_id = u16::try_from(uid).map_err(|_| {
            PluginError::Config(format!("Plugin '{}': upstream index overflow", config.id))
        })?;

        let mut keys = Vec::with_capacity(cfg.rules.len() + cfg.hash_headers.len());
        let mut rule_spans = Vec::with_capacity(cfg.rules.len());
        let mut arena = Vec::new();
        for rule in &cfg.rules {
            keys.push(HeaderKey::from_bytes(rule.name.as_bytes()));
            let off = arena.len() as u32;
            arena.extend_from_slice(rule.value.as_bytes());
            rule_spans.push((off as u64) | ((rule.value.len() as u64) << 32));
        }
        for h in &cfg.hash_headers {
            keys.push(HeaderKey::from_bytes(h.as_bytes()));
        }

        Ok(Self {
            ratio_threshold: ratio_to_threshold(cfg.ratio),
            canary_upstream_id,
            rules_len: cfg.rules.len() as u16,
            keys: keys.into_boxed_slice(),
            rule_spans: rule_spans.into_boxed_slice(),
            arena: arena.into_boxed_slice(),
            id: config.id.clone().into_boxed_str(),
        })
    }

    #[cold]
    #[inline(never)]
    fn find_non_empty_value<'a>(req: &'a L7Request<'_>, key: &HeaderKey) -> Option<&'a [u8]> {
        for raw in req.headers.get_all(key) {
            let trimmed = raw.trim_ascii();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        None
    }
}

impl PreUpstreamPlugin for CanaryPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline]
    fn on_upstream_request(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Action {
        let rlen = self.rules_len as usize;
        for i in 0..rlen {
            // SAFETY: `i < rlen == self.rule_spans.len() <= self.keys.len()`.
            let (key, span) = unsafe {
                (
                    self.keys.get_unchecked(i),
                    *self.rule_spans.get_unchecked(i),
                )
            };
            let off = span as u32 as usize;
            let len = (span >> 32) as usize;
            // SAFETY: `off..off+len` was populated directly from `self.arena`.
            let expected = unsafe { self.arena.get_unchecked(off..off + len) };
            for raw in req.headers.get_all(key) {
                let v = raw.trim_ascii();
                if v.len() == expected.len() && v.eq_ignore_ascii_case(expected) {
                    target_set_primary(targets, self.canary_upstream_id);
                    return Action::Continue;
                }
            }
        }

        let mut acc = 0x517C_C1B7_2722_0A95u64;
        let mut hashed_any = false;
        for key in &self.keys[rlen..] {
            if let Some(first) = req.headers.get(key) {
                let trimmed = first.trim_ascii();
                let val = if !trimmed.is_empty() {
                    Some(trimmed)
                } else {
                    Self::find_non_empty_value(req, key)
                };
                if let Some(v) = val {
                    acc = mix_bytes(acc, v);
                    hashed_any = true;
                }
            }
        }

        if hashed_any && splitmix64(acc) < self.ratio_threshold {
            target_set_primary(targets, self.canary_upstream_id);
        }
        Action::Continue
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Read)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_L7
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingress::targets::{target_init, target_primary};
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    #[test]
    fn rule_override_and_deterministic_ratio() {
        let cfg = PluginConfig {
            id: "can-1".into(),
            kind: "canary".into(),
            config: json!({
                "canary_upstream": "v2",
                "ratio": 250,
                "rules": [{"name": "x-beta", "value": "true"}],
                "hash_headers": ["x-user-id"]
            }),
        };
        let plugin = CanaryPlugin::from_config(&cfg, &["v1", "v2"]).unwrap();

        let mut hv_rule = HeaderView::new(&[]);
        hv_rule.insert("x-beta", b"TRUE");
        let mut req_rule = L7Request::new(HttpMethod::Get, b"/", HttpVersion::Http11, hv_rule, b"");
        let mut targets = target_init(0);
        plugin.on_upstream_request(&mut req_rule, &mut targets);
        assert_eq!(target_primary(targets), Some(1));

        let mut hits = 0u32;
        for i in 0..4000u32 {
            let mut hv = HeaderView::new(&[]);
            let uid = format!("user-{i}");
            hv.insert("x-user-id", uid.as_bytes());
            let mut req = L7Request::new(HttpMethod::Get, b"/", HttpVersion::Http11, hv, b"");
            let mut t = target_init(0);
            plugin.on_upstream_request(&mut req, &mut t);
            if target_primary(t) == Some(1) {
                hits += 1;
            }
        }
        assert!((850..=1150).contains(&hits), "hits={hits}");

        for r in [1u32, 250, 500, 999] {
            let th = ratio_to_threshold(r);
            assert!(hash_to_permille(th.wrapping_sub(1)) < r);
            assert!(hash_to_permille(th) >= r);
        }
    }
}
