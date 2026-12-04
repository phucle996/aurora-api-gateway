use std::collections::{BTreeMap, HashMap};

use aurora_engine::{Action, HeaderKey, L7Request};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;

const MAX_MUTATION_OPS: usize = 64;
const OP_REMOVE: u8 = 0;
const OP_SET: u8 = 1;
const OP_APPEND: u8 = 2;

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
    s.bytes().all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeaderMutationConfig {
    #[serde(default)]
    pub remove_headers: Vec<String>,
    #[serde(default)]
    pub set_headers: HashMap<String, String>,
    #[serde(default)]
    pub append_headers: HashMap<String, String>,
}

pub fn validate_header_mutation_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<HeaderMutationConfig, PluginError> {
    let cfg: HeaderMutationConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid header_mutation config: {e}"
        ))
    })?;

    let total_ops = cfg.remove_headers.len() + cfg.set_headers.len() + cfg.append_headers.len();
    if total_ops > MAX_MUTATION_OPS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': total header mutation rules ({total_ops}) exceeds max {MAX_MUTATION_OPS}"
        )));
    }

    let mut remove_headers = Vec::with_capacity(cfg.remove_headers.len());
    for h in &cfg.remove_headers {
        let lower = h.trim().to_ascii_lowercase();
        if !is_valid_header_name(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid remove_headers name '{h}'"
            )));
        }
        if !remove_headers.contains(&lower) {
            remove_headers.push(lower);
        }
    }

    let mut set_headers = HashMap::with_capacity(cfg.set_headers.len());
    for (k, v) in &cfg.set_headers {
        let lower = k.trim().to_ascii_lowercase();
        if !is_valid_header_name(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid set_headers name '{k}'"
            )));
        }
        if !is_valid_header_value(v) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid set_headers value for '{k}'"
            )));
        }
        set_headers.insert(lower, v.clone());
    }

    let mut append_headers = HashMap::with_capacity(cfg.append_headers.len());
    for (k, v) in &cfg.append_headers {
        let lower = k.trim().to_ascii_lowercase();
        if !is_valid_header_name(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid append_headers name '{k}'"
            )));
        }
        if !is_valid_header_value(v) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid append_headers value for '{k}'"
            )));
        }
        append_headers.insert(lower, v.clone());
    }

    Ok(HeaderMutationConfig {
        remove_headers,
        set_headers,
        append_headers,
    })
}

struct CompiledOp {
    key: HeaderKey,
    val_off: u32,
    val_len: u32,
    op: u8,
}

#[repr(C, align(64))]
pub struct HeaderMutationPlugin {
    ops: Box<[CompiledOp]>,
    arena: Box<[u8]>,
    id: Box<str>,
}

const _: () = assert!(std::mem::size_of::<HeaderMutationPlugin>() == 64);

impl HeaderMutationPlugin {
    pub fn new(id: impl Into<String>, config: HeaderMutationConfig) -> Result<Self, PluginError> {
        let id_str = id.into();
        let raw = serde_json::to_value(&config).map_err(|e| PluginError::Config(e.to_string()))?;
        let cfg = validate_header_mutation_config(&id_str, &raw)?;
        Ok(Self::from_validated(id_str, cfg))
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_header_mutation_config(&config.id, &config.config)?;
        Ok(Self::from_validated(config.id.clone(), cfg))
    }

    fn from_validated(id_str: String, cfg: HeaderMutationConfig) -> Self {
        let total = cfg.remove_headers.len() + cfg.set_headers.len() + cfg.append_headers.len();
        let mut ops = Vec::with_capacity(total);
        let mut arena = Vec::new();

        for name in &cfg.remove_headers {
            ops.push(CompiledOp {
                key: HeaderKey::from_bytes(name.as_bytes()),
                val_off: 0,
                val_len: 0,
                op: OP_REMOVE,
            });
        }

        let sorted_set: BTreeMap<_, _> = cfg.set_headers.into_iter().collect();
        for (name, val) in sorted_set {
            let off = arena.len() as u32;
            arena.extend_from_slice(val.as_bytes());
            ops.push(CompiledOp {
                key: HeaderKey::from_bytes(name.as_bytes()),
                val_off: off,
                val_len: val.len() as u32,
                op: OP_SET,
            });
        }

        let sorted_append: BTreeMap<_, _> = cfg.append_headers.into_iter().collect();
        for (name, val) in sorted_append {
            let off = arena.len() as u32;
            arena.extend_from_slice(val.as_bytes());
            ops.push(CompiledOp {
                key: HeaderKey::from_bytes(name.as_bytes()),
                val_off: off,
                val_len: val.len() as u32,
                op: OP_APPEND,
            });
        }

        Self {
            ops: ops.into_boxed_slice(),
            arena: arena.into_boxed_slice(),
            id: id_str.into_boxed_str(),
        }
    }
}

impl PreUpstreamPlugin for HeaderMutationPlugin {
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
        for op in self.ops.iter() {
            match op.op {
                OP_REMOVE => {
                    if req.headers.contains_key(&op.key) {
                        req.headers.remove(&op.key);
                    }
                }
                OP_SET => {
                    let start = op.val_off as usize;
                    let end = start + op.val_len as usize;
                    // SAFETY: `val_off..val_off+val_len` was populated directly from `arena` in `from_validated`.
                    let val = unsafe { self.arena.get_unchecked(start..end) };
                    req.headers.insert(&op.key, val);
                }
                _ => {
                    let start = op.val_off as usize;
                    let end = start + op.val_len as usize;
                    // SAFETY: `val_off..val_off+val_len` was populated directly from `arena` in `from_validated`.
                    let val = unsafe { self.arena.get_unchecked(start..end) };
                    req.headers.append(&op.key, val);
                }
            }
        }
        Action::Continue
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Write)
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
    fn remove_set_append_ordering() {
        let cfg = PluginConfig {
            id: "hm-1".into(),
            kind: "header_mutation".into(),
            config: json!({
                "remove_headers": ["X-Internal"],
                "set_headers": {"X-Gateway": "aurora"},
                "append_headers": {"X-Trace": "hop-1"}
            }),
        };
        let plugin = HeaderMutationPlugin::from_config(&cfg).unwrap();
        let mut hv = HeaderView::new(&[]);
        hv.insert("x-internal", b"secret");
        hv.insert("x-trace", b"hop-0");
        let mut req = L7Request::new(HttpMethod::Get, b"/", HttpVersion::Http11, hv, b"");
        let mut targets = 0u32;
        assert!(matches!(
            plugin.on_upstream_request(&mut req, &mut targets),
            Action::Continue
        ));
        assert_eq!(req.headers.get("x-internal"), None);
        assert_eq!(req.headers.get("x-gateway"), Some(b"aurora".as_slice()));
        let traces: Vec<&[u8]> = req.headers.get_all("x-trace").collect();
        assert_eq!(traces, vec![b"hop-0".as_slice(), b"hop-1".as_slice()]);
    }
}
