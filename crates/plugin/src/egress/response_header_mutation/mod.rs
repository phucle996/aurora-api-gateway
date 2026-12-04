use std::collections::{BTreeMap, HashMap, HashSet};

use aurora_engine::{HeaderKey, HeaderView, L7Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::egress::PostResponsePlugin;
use crate::error::PluginError;

const MAX_HEADER_NAME_LEN: usize = 256;
const MAX_HEADER_VALUE_LEN: usize = 8192;

const KEY_X_REQUEST_ID: HeaderKey = HeaderKey::from_static("x-request-id");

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
    !b.is_empty() && b.len() <= MAX_HEADER_NAME_LEN && b.iter().all(|&c| TCHAR_LUT[c as usize])
}

#[inline]
fn is_valid_header_value(s: &str) -> bool {
    s.len() <= MAX_HEADER_VALUE_LEN
        && s.bytes().all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
}

#[inline]
fn is_forbidden_header(lower: &str) -> bool {
    matches!(
        lower,
        "keep-alive"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "content-length"
            | "connection"
            | "upgrade"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseDynamicVar {
    RequestId,
    Status,
    TimestampEpoch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseHeaderValueSpec {
    Static(Box<[u8]>),
    Variable(ResponseDynamicVar),
}

impl ResponseHeaderValueSpec {
    pub fn parse(s: &str) -> Result<Self, PluginError> {
        if !is_valid_header_value(s) {
            return Err(PluginError::Config(format!(
                "invalid response header value '{s}'"
            )));
        }
        match s {
            "$request_id" => Ok(Self::Variable(ResponseDynamicVar::RequestId)),
            "$status" => Ok(Self::Variable(ResponseDynamicVar::Status)),
            "$timestamp_epoch" => Ok(Self::Variable(ResponseDynamicVar::TimestampEpoch)),
            _ if s.starts_with("$$") => Ok(Self::Static(s.as_bytes()[1..].into())),
            _ => Ok(Self::Static(s.as_bytes().into())),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseHeaderMutationConfig {
    #[serde(default)]
    pub remove_headers: Vec<String>,
    #[serde(default)]
    pub set_headers: HashMap<String, String>,
    #[serde(default)]
    pub append_headers: HashMap<String, String>,
    #[serde(default)]
    pub set_if_missing: HashMap<String, String>,
}

fn validate_header_map(
    plugin_id: &str,
    field: &str,
    map: &HashMap<String, String>,
) -> Result<HashMap<String, String>, PluginError> {
    let mut normalized = HashMap::with_capacity(map.len());
    for (k, v) in map {
        if !is_valid_header_name(k) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid header name '{k}' in {field}"
            )));
        }
        let lower = k.to_ascii_lowercase();
        if is_forbidden_header(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': hop-by-hop or framing header '{k}' is forbidden in {field}"
            )));
        }
        if !is_valid_header_value(v) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid header value for '{k}' in {field}"
            )));
        }
        if normalized.insert(lower, v.clone()).is_some() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate case-insensitive header '{k}' in {field}"
            )));
        }
    }
    Ok(normalized)
}

fn validate_config_fields(
    plugin_id: &str,
    cfg: &ResponseHeaderMutationConfig,
) -> Result<ResponseHeaderMutationConfig, PluginError> {
    if cfg.remove_headers.is_empty()
        && cfg.set_headers.is_empty()
        && cfg.append_headers.is_empty()
        && cfg.set_if_missing.is_empty()
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': response_header_mutation must declare at least one rule"
        )));
    }

    let mut remove_seen = HashSet::with_capacity(cfg.remove_headers.len());
    let mut remove_headers = Vec::with_capacity(cfg.remove_headers.len());
    for h in &cfg.remove_headers {
        if !is_valid_header_name(h) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid header name '{h}' in remove_headers"
            )));
        }
        let lower = h.to_ascii_lowercase();
        if is_forbidden_header(&lower) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': hop-by-hop or framing header '{h}' is forbidden in remove_headers"
            )));
        }
        if !remove_seen.insert(lower.clone()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate case-insensitive header '{h}' in remove_headers"
            )));
        }
        remove_headers.push(lower);
    }
    remove_headers.sort_unstable();

    let set_headers = validate_header_map(plugin_id, "set_headers", &cfg.set_headers)?;
    let append_headers = validate_header_map(plugin_id, "append_headers", &cfg.append_headers)?;
    let set_if_missing = validate_header_map(plugin_id, "set_if_missing", &cfg.set_if_missing)?;

    Ok(ResponseHeaderMutationConfig {
        remove_headers,
        set_headers,
        append_headers,
        set_if_missing,
    })
}

pub fn validate_response_header_mutation_config(
    plugin_id: &str,
    config_val: &Value,
) -> Result<ResponseHeaderMutationConfig, PluginError> {
    let cfg: ResponseHeaderMutationConfig = Deserialize::deserialize(config_val).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid response_header_mutation config: {e}"
        ))
    })?;
    validate_config_fields(plugin_id, &cfg)
}

pub mod validation {
    pub use super::{ResponseHeaderMutationConfig, validate_response_header_mutation_config};
}

fn compile_map(
    map: HashMap<String, String>,
) -> Result<Box<[(HeaderKey, ResponseHeaderValueSpec)]>, PluginError> {
    let sorted: BTreeMap<String, String> = map.into_iter().collect();
    let mut compiled = Vec::with_capacity(sorted.len());
    for (name, val) in sorted {
        let key = HeaderKey::from_bytes(name.as_bytes());
        let spec = ResponseHeaderValueSpec::parse(&val)?;
        compiled.push((key, spec));
    }
    Ok(compiled.into_boxed_slice())
}

#[repr(align(64))]
pub struct ResponseHeaderMutationPlugin {
    remove_keys: Box<[HeaderKey]>,
    sets: Box<[(HeaderKey, ResponseHeaderValueSpec)]>,
    adds: Box<[(HeaderKey, ResponseHeaderValueSpec)]>,
    set_if_missing: Box<[(HeaderKey, ResponseHeaderValueSpec)]>,
    id: Box<str>,
}

impl ResponseHeaderMutationPlugin {
    pub fn new(
        id: impl Into<String>,
        config: ResponseHeaderMutationConfig,
    ) -> Result<Self, PluginError> {
        let id_str = id.into();
        let validated = validate_config_fields(&id_str, &config)?;
        Self::from_validated(id_str, validated)
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let validated = validate_response_header_mutation_config(&config.id, &config.config)?;
        Self::from_validated(config.id.clone(), validated)
    }

    fn from_validated(
        id: String,
        cfg: ResponseHeaderMutationConfig,
    ) -> Result<Self, PluginError> {
        let remove_keys: Box<[HeaderKey]> = cfg
            .remove_headers
            .iter()
            .map(|h| HeaderKey::from_bytes(h.as_bytes()))
            .collect();
        let sets = compile_map(cfg.set_headers)?;
        let adds = compile_map(cfg.append_headers)?;
        let set_if_missing = compile_map(cfg.set_if_missing)?;

        Ok(Self {
            remove_keys,
            sets,
            adds,
            set_if_missing,
            id: id.into_boxed_str(),
        })
    }
}

impl PostResponsePlugin for ResponseHeaderMutationPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    fn on_response(
        &self,
        req_state: &aurora_engine::RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        if !self.remove_keys.is_empty() && !resp.headers.is_empty() {
            for key in &self.remove_keys {
                if resp.headers.contains_key(key) {
                    resp.headers.remove(key);
                }
            }
        }

        for (key, spec) in &self.sets {
            match spec {
                ResponseHeaderValueSpec::Static(val) => resp.headers.insert(key, val),
                ResponseHeaderValueSpec::Variable(ResponseDynamicVar::RequestId) => {
                    if let Some(val) = req_headers.get(&KEY_X_REQUEST_ID) {
                        resp.headers.insert(key, val);
                    }
                }
                ResponseHeaderValueSpec::Variable(ResponseDynamicVar::Status) => {
                    resp.headers.set_u64(key, resp.status as u64);
                }
                ResponseHeaderValueSpec::Variable(ResponseDynamicVar::TimestampEpoch) => {
                    resp.headers.set_u64(key, req_state.ingress_time_sec());
                }
            }
        }

        for (key, spec) in &self.adds {
            match spec {
                ResponseHeaderValueSpec::Static(val) => resp.headers.append(key, val),
                ResponseHeaderValueSpec::Variable(ResponseDynamicVar::RequestId) => {
                    if let Some(val) = req_headers.get(&KEY_X_REQUEST_ID) {
                        resp.headers.append(key, val);
                    }
                }
                ResponseHeaderValueSpec::Variable(ResponseDynamicVar::Status) => {
                    resp.headers.append_u64(key, resp.status as u64);
                }
                ResponseHeaderValueSpec::Variable(ResponseDynamicVar::TimestampEpoch) => {
                    resp.headers.append_u64(key, req_state.ingress_time_sec());
                }
            }
        }

        for (key, spec) in &self.set_if_missing {
            if !resp.headers.contains_key(key) {
                match spec {
                    ResponseHeaderValueSpec::Static(val) => resp.headers.insert(key, val),
                    ResponseHeaderValueSpec::Variable(ResponseDynamicVar::RequestId) => {
                        if let Some(val) = req_headers.get(&KEY_X_REQUEST_ID) {
                            resp.headers.insert(key, val);
                        }
                    }
                    ResponseHeaderValueSpec::Variable(ResponseDynamicVar::Status) => {
                        resp.headers.set_u64(key, resp.status as u64);
                    }
                    ResponseHeaderValueSpec::Variable(ResponseDynamicVar::TimestampEpoch) => {
                        resp.headers.set_u64(key, req_state.ingress_time_sec());
                    }
                }
            }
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
    fn mutate_headers_and_vars() {
        let cfg = PluginConfig {
            id: "rhm-1".into(),
            kind: "response_header_mutation".into(),
            config: json!({
                "remove_headers": ["X-Powered-By", "X-Absent"],
                "set_headers": {
                    "X-Price": "$100",
                    "X-Escaped": "$$foo",
                    "X-Dollar": "$$",
                    "X-Req-Id": "$request_id",
                    "X-Status": "$status",
                    "X-Ts": "$timestamp_epoch"
                },
                "append_headers": {
                    "Vary": "Accept-Encoding"
                },
                "set_if_missing": {
                    "Cache-Control": "no-store",
                    "X-Existing": "ignored"
                }
            }),
        };
        let plugin = ResponseHeaderMutationPlugin::from_config(&cfg).unwrap();

        let mut req_headers = HeaderView::empty();
        req_headers.insert(&KEY_X_REQUEST_ID, b"req-42");

        let mut resp = L7Response::empty(201);
        resp.headers.insert("x-powered-by", b"upstream");
        resp.headers.insert("x-existing", b"kept");
        resp.headers.insert("vary", b"Origin");

        let req_state = RequestState {
            ingress_time_nanos: 1_700_000_000_000_000_000,
            ..RequestState::default()
        };
        plugin.on_response(&req_state, &req_headers, &mut resp);

        assert_eq!(resp.headers.get("x-powered-by"), None);
        assert_eq!(resp.headers.get("x-price"), Some(b"$100".as_slice()));
        assert_eq!(resp.headers.get("x-escaped"), Some(b"$foo".as_slice()));
        assert_eq!(resp.headers.get("x-dollar"), Some(b"$".as_slice()));
        assert_eq!(resp.headers.get("x-req-id"), Some(b"req-42".as_slice()));
        assert_eq!(resp.headers.get("x-status"), Some(b"201".as_slice()));
        assert_eq!(
            resp.headers.get("x-ts"),
            Some(b"1700000000".as_slice())
        );
        assert_eq!(
            resp.headers.get("cache-control"),
            Some(b"no-store".as_slice())
        );
        assert_eq!(resp.headers.get("x-existing"), Some(b"kept".as_slice()));
        let vary: Vec<&[u8]> = resp.headers.get_all("vary").collect();
        assert_eq!(vary, vec![b"Origin".as_slice(), b"Accept-Encoding".as_slice()]);
        assert!(!resp.headers.non_bypass_directives().any(|d| d.name == b"x-absent"));
    }

    #[test]
    fn validate_config() {
        for forbidden in [
            "keep-alive",
            "proxy-connection",
            "te",
            "trailer",
            "transfer-encoding",
            "content-length",
            "connection",
            "upgrade",
        ] {
            let rm = json!({ "remove_headers": [forbidden] });
            assert!(validate_response_header_mutation_config("rhm", &rm).is_err());

            let set = json!({ "set_headers": { forbidden: "val" } });
            assert!(validate_response_header_mutation_config("rhm", &set).is_err());
        }

        let crlf = json!({ "set_headers": { "x-a": "ok\r\nevil: 1" } });
        assert!(validate_response_header_mutation_config("rhm", &crlf).is_err());

        let noop = json!({});
        assert!(validate_response_header_mutation_config("rhm", &noop).is_err());

        let defaults = json!({ "set_headers": { "x-z": "1", "x-a": "2" } });
        let plugin = ResponseHeaderMutationPlugin::from_config(&PluginConfig {
            id: "rhm".into(),
            kind: "response_header_mutation".into(),
            config: defaults,
        })
        .unwrap();
        let keys: Vec<&[u8]> = plugin.sets.iter().map(|(k, _)| k.as_bytes()).collect();
        assert_eq!(keys, vec![b"x-a".as_slice(), b"x-z".as_slice()]);
    }
}
