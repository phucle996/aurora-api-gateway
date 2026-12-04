use std::collections::HashSet;

use aurora_engine::{Action, L7Request, LocalResponse, ja4_fingerprint_id};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;

const INLINE_CAP: usize = 8;
const FIB_MULT: u64 = 0x9E37_79B9_7F4A_7C15;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ja4FilterConfig {
    #[serde(default)]
    pub deny: Vec<String>,
}

pub fn parse_ja4_entry(entry: &str) -> Result<u64, String> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Err("JA4 entry cannot be empty".to_string());
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        if hex.is_empty() || hex.len() > 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("invalid hex JA4 fingerprint ID '{entry}'"));
        }
        let id = u64::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid hex JA4 fingerprint ID '{entry}'"))?;
        if id == 0 {
            return Err("JA4 fingerprint ID 0 is reserved".to_string());
        }
        return Ok(id);
    }

    let b = trimmed.as_bytes();
    if b.len() != 36 || b[10] != b'_' || b[23] != b'_' {
        return Err(format!(
            "invalid JA4 string '{entry}': expected 36-byte '<a10>_<b12>_<c12>'"
        ));
    }
    if !matches!(b[0], b't' | b'T' | b'q' | b'Q')
        || !b[1..10].iter().all(u8::is_ascii_alphanumeric)
        || !b[11..23].iter().all(u8::is_ascii_hexdigit)
        || !b[24..36].iter().all(u8::is_ascii_hexdigit)
    {
        return Err(format!("invalid JA4 characters in '{entry}'"));
    }

    let mut lower = [0u8; 36];
    for (dst, &src) in lower.iter_mut().zip(b.iter()) {
        *dst = src.to_ascii_lowercase();
    }
    // SAFETY: Every byte in `lower` was verified ASCII above.
    let lower_str = unsafe { std::str::from_utf8_unchecked(&lower) };
    Ok(ja4_fingerprint_id(lower_str))
}

pub fn validate_ja4_filter_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<Ja4FilterConfig, PluginError> {
    let cfg: Ja4FilterConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid ja4_filter config: {e}"
        ))
    })?;

    if cfg.deny.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': 'deny' list cannot be empty"
        )));
    }

    let mut normalized = Vec::with_capacity(cfg.deny.len());
    for entry in &cfg.deny {
        parse_ja4_entry(entry).map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}': {e}")))?;
        normalized.push(entry.trim().to_ascii_lowercase());
    }

    Ok(Ja4FilterConfig { deny: normalized })
}

#[repr(C, align(64))]
pub struct Ja4FilterPlugin {
    inline_ids: [u64; INLINE_CAP],
    table: Box<[u64]>,
    id: Box<str>,
    shift: u8,
    use_table: bool,
}

const _: () = assert!(std::mem::size_of::<Ja4FilterPlugin>() == 128);

impl Ja4FilterPlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_ja4_filter_config(&config.id, &config.config)?;
        let mut unique = HashSet::with_capacity(cfg.deny.len());
        let mut ids = Vec::with_capacity(cfg.deny.len());
        for entry in &cfg.deny {
            let id = parse_ja4_entry(entry)
                .map_err(|e| PluginError::Config(format!("Plugin '{}': {e}", config.id)))?;
            if unique.insert(id) {
                ids.push(id);
            }
        }

        let mut inline_ids = [0u64; INLINE_CAP];
        if ids.len() <= INLINE_CAP {
            inline_ids[..ids.len()].copy_from_slice(&ids);
            return Ok(Self {
                inline_ids,
                table: Box::new([]),
                id: config.id.clone().into_boxed_str(),
                shift: 0,
                use_table: false,
            });
        }

        let cap = (ids.len() * 2).next_power_of_two();
        let mask = cap - 1;
        let shift = (64 - cap.trailing_zeros()) as u8;
        let mut table = vec![0u64; cap];
        for id in ids {
            let mut idx = (id.wrapping_mul(FIB_MULT) >> shift) as usize;
            while table[idx] != 0 {
                idx = (idx + 1) & mask;
            }
            table[idx] = id;
        }

        Ok(Self {
            inline_ids,
            table: table.into_boxed_slice(),
            id: config.id.clone().into_boxed_str(),
            shift,
            use_table: true,
        })
    }

    #[inline(always)]
    fn is_denied_inline(&self, ja4: u64) -> bool {
        let a = &self.inline_ids;
        let hit = u8::from(a[0] == ja4)
            | u8::from(a[1] == ja4)
            | u8::from(a[2] == ja4)
            | u8::from(a[3] == ja4)
            | u8::from(a[4] == ja4)
            | u8::from(a[5] == ja4)
            | u8::from(a[6] == ja4)
            | u8::from(a[7] == ja4);
        hit != 0
    }

    #[inline]
    fn is_denied_table(&self, ja4: u64) -> bool {
        let mask = self.table.len() - 1;
        let mut idx = (ja4.wrapping_mul(FIB_MULT) >> self.shift) as usize;
        loop {
            // SAFETY: `self.table.len()` is a power of two >= 32, `self.shift == 64 - log2(len)`, and `mask == len - 1`.
            let slot = unsafe { *self.table.get_unchecked(idx) };
            if slot == ja4 {
                return true;
            }
            if slot == 0 {
                return false;
            }
            idx = (idx + 1) & mask;
        }
    }

    #[cold]
    #[inline(never)]
    fn reject_ja4(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"cache-control", b"no-store");
        Action::Respond(LocalResponse::from_static(
            403,
            br#"{"error":"ja4_blocked"}"#,
        ))
    }
}

impl PreUpstreamPlugin for Ja4FilterPlugin {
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
        let ja4 = req.state.ja4;
        if ja4 == 0 {
            return Action::Continue;
        }
        let denied = if !self.use_table {
            self.is_denied_inline(ja4)
        } else {
            self.is_denied_table(ja4)
        };
        if denied {
            return Self::reject_ja4(req);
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
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    #[test]
    fn inline_and_hash_table_deny() {
        let ja4_str = "t13d1516h2_8daaf6152771_e5627efa2ab1";
        let fp = parse_ja4_entry(ja4_str).unwrap();
        assert_eq!(fp, parse_ja4_entry(&ja4_str.to_ascii_uppercase()).unwrap());
        assert!(parse_ja4_entry("__________").is_err());

        let cfg_small = PluginConfig {
            id: "j1".into(),
            kind: "ja4_filter".into(),
            config: json!({"deny": [ja4_str]}),
        };
        let p_small = Ja4FilterPlugin::from_config(&cfg_small).unwrap();
        let mut req = L7Request::new(
            HttpMethod::Get,
            b"/",
            HttpVersion::Http11,
            HeaderView::new(&[]),
            b"",
        );
        req.state.ja4 = fp;
        let mut targets = 0u32;
        assert!(matches!(
            p_small.on_upstream_request(&mut req, &mut targets),
            Action::Respond(r) if r.status == 403
        ));

        let big_list: Vec<String> = (1..=32u64).map(|i| format!("0x{i:016x}")).collect();
        let cfg_big = PluginConfig {
            id: "j2".into(),
            kind: "ja4_filter".into(),
            config: json!({"deny": big_list}),
        };
        let p_big = Ja4FilterPlugin::from_config(&cfg_big).unwrap();
        req.state.ja4 = 27;
        assert!(matches!(
            p_big.on_upstream_request(&mut req, &mut targets),
            Action::Respond(r) if r.status == 403
        ));
        req.state.ja4 = 999;
        assert!(matches!(
            p_big.on_upstream_request(&mut req, &mut targets),
            Action::Continue
        ));
    }
}
