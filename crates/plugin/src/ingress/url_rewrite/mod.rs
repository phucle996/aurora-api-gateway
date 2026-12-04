mod engine;

use std::collections::HashSet;

use aurora_engine::{Action, L7Request, LocalResponse, RewrittenUri};
use serde::{Deserialize, Serialize};

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;
use engine::{RewriteEngine, RewriteOutcome, is_safe_path};

const BAD_REQUEST_BODY: &[u8] = br#"{"error":"bad_request"}"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExactRewriteRule {
    pub match_path: String,
    pub replace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrefixRewriteRule {
    pub match_prefix: String,
    pub replace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateRewriteRule {
    pub match_template: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathRewriteRule {
    pub find: String,
    pub replace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryParamSet {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryRewriteMode {
    #[default]
    Keep,
    Drop,
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UrlRewriteConfig {
    #[serde(default)]
    pub path_exact: Vec<ExactRewriteRule>,
    #[serde(default)]
    pub path_prefix: Vec<PrefixRewriteRule>,
    #[serde(default)]
    pub path_template: Vec<TemplateRewriteRule>,
    #[serde(default)]
    pub path_rules: Vec<PathRewriteRule>,
    #[serde(default)]
    pub query_mode: QueryRewriteMode,
    #[serde(default)]
    pub query_replace: Option<String>,
    #[serde(default)]
    pub remove_params: Vec<String>,
    #[serde(default)]
    pub set_params: Vec<QueryParamSet>,
}

fn validate_path_bytes(
    plugin_id: &str,
    field: &str,
    s: &str,
    forbid_percent: bool,
) -> Result<(), PluginError> {
    for b in s.bytes() {
        if b < 0x20 || b == 0x7F || b == b'?' || b == b'#' || b == b'\\' {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': '{field}' contains invalid URI path byte 0x{b:02X}"
            )));
        }
        if forbid_percent && b == b'%' {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': '{field}' must use decoded path characters, not '%' escapes"
            )));
        }
    }
    Ok(())
}

fn validate_query_fragment(plugin_id: &str, field: &str, q: &str) -> Result<(), PluginError> {
    if q.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': '{field}' cannot be empty"
        )));
    }
    if q.starts_with('?') || q.contains('#') {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': '{field}' must not start with '?' or contain '#'"
        )));
    }
    if q.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': '{field}' contains whitespace or control bytes"
        )));
    }
    Ok(())
}

fn validate_param_key(plugin_id: &str, field: &str, key: &str) -> Result<(), PluginError> {
    if key.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': '{field}' cannot contain an empty key"
        )));
    }
    if key
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7F || matches!(b, b'&' | b'=' | b'?' | b'#'))
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid query parameter key '{key}' in '{field}'"
        )));
    }
    Ok(())
}

pub fn validate_config_fields(plugin_id: &str, cfg: &UrlRewriteConfig) -> Result<(), PluginError> {
    if cfg.path_exact.is_empty()
        && cfg.path_prefix.is_empty()
        && cfg.path_template.is_empty()
        && cfg.path_rules.is_empty()
        && cfg.query_mode == QueryRewriteMode::Keep
        && cfg.remove_params.is_empty()
        && cfg.set_params.is_empty()
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': url_rewrite must declare at least one path or query transformation"
        )));
    }

    let mut seen_exact = HashSet::with_capacity(cfg.path_exact.len());
    for rule in &cfg.path_exact {
        if !rule.match_path.starts_with('/') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_exact.match_path must start with '/'"
            )));
        }
        if !seen_exact.insert(rule.match_path.as_str()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate path_exact.match_path '{}'",
                rule.match_path
            )));
        }
        validate_path_bytes(plugin_id, "path_exact.match_path", &rule.match_path, false)?;
        validate_path_bytes(plugin_id, "path_exact.replace", &rule.replace, true)?;
        if !is_safe_path(rule.replace.as_bytes()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_exact.replace '{}' is not a safe absolute path",
                rule.replace
            )));
        }
    }

    let mut seen_prefix = HashSet::with_capacity(cfg.path_prefix.len());
    for rule in &cfg.path_prefix {
        if !rule.match_prefix.starts_with('/') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_prefix.match_prefix must start with '/'"
            )));
        }
        if rule.match_prefix.len() > 1 && rule.match_prefix.ends_with('/') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_prefix.match_prefix '{}' must not have a trailing '/'",
                rule.match_prefix
            )));
        }
        if !seen_prefix.insert(rule.match_prefix.as_str()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate path_prefix.match_prefix '{}'",
                rule.match_prefix
            )));
        }
        validate_path_bytes(
            plugin_id,
            "path_prefix.match_prefix",
            &rule.match_prefix,
            false,
        )?;
        validate_path_bytes(plugin_id, "path_prefix.replace", &rule.replace, true)?;
        if !rule.replace.is_empty() && !is_safe_path(rule.replace.as_bytes()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_prefix.replace '{}' must be empty or a safe absolute path",
                rule.replace
            )));
        }
    }

    for rule in &cfg.path_template {
        if !rule.match_template.starts_with('/') || !rule.target.starts_with('/') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_template match_template and target must start with '/'"
            )));
        }
        validate_path_bytes(
            plugin_id,
            "path_template.match_template",
            &rule.match_template,
            false,
        )?;
        validate_path_bytes(plugin_id, "path_template.target", &rule.target, true)?;
        if !is_safe_path(rule.target.as_bytes()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_template.target '{}' is not a safe absolute path",
                rule.target
            )));
        }
    }

    let mut seen_finds = HashSet::with_capacity(cfg.path_rules.len());
    for (idx, rule) in cfg.path_rules.iter().enumerate() {
        if rule.find.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': path_rules[{idx}].find cannot be empty"
            )));
        }
        if !seen_finds.insert(rule.find.as_str()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate path_rules.find '{}'",
                rule.find
            )));
        }
        validate_path_bytes(plugin_id, "path_rules.find", &rule.find, false)?;
        validate_path_bytes(plugin_id, "path_rules.replace", &rule.replace, true)?;
    }

    match cfg.query_mode {
        QueryRewriteMode::Drop => {
            if cfg.query_replace.is_some()
                || !cfg.remove_params.is_empty()
                || !cfg.set_params.is_empty()
            {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': query_mode 'drop' forbids query_replace, remove_params, and set_params"
                )));
            }
        }
        QueryRewriteMode::Replace => {
            if !cfg.remove_params.is_empty() || !cfg.set_params.is_empty() {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': query_mode 'replace' forbids remove_params and set_params"
                )));
            }
            let rep = cfg.query_replace.as_deref().ok_or_else(|| {
                PluginError::Config(format!(
                    "Plugin '{plugin_id}': query_mode 'replace' requires query_replace"
                ))
            })?;
            validate_query_fragment(plugin_id, "query_replace", rep)?;
        }
        QueryRewriteMode::Keep => {
            if cfg.query_replace.is_some() {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': query_mode 'keep' forbids query_replace"
                )));
            }
            let mut seen_remove = HashSet::with_capacity(cfg.remove_params.len());
            for key in &cfg.remove_params {
                validate_param_key(plugin_id, "remove_params", key)?;
                if !seen_remove.insert(key.as_str()) {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': duplicate key '{key}' in remove_params"
                    )));
                }
            }
            let mut seen_set = HashSet::with_capacity(cfg.set_params.len());
            for item in &cfg.set_params {
                validate_param_key(plugin_id, "set_params.key", &item.key)?;
                if item
                    .value
                    .bytes()
                    .any(|b| b <= 0x20 || b == 0x7F || matches!(b, b'&' | b'#'))
                {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': invalid value for set_params key '{}'",
                        item.key
                    )));
                }
                if seen_remove.contains(item.key.as_str()) {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': key '{}' cannot appear in both remove_params and set_params",
                        item.key
                    )));
                }
                if !seen_set.insert(item.key.as_str()) {
                    return Err(PluginError::Config(format!(
                        "Plugin '{plugin_id}': duplicate key '{}' in set_params",
                        item.key
                    )));
                }
            }
        }
    }

    Ok(())
}

pub fn validate_url_rewrite_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<UrlRewriteConfig, PluginError> {
    let cfg: UrlRewriteConfig = serde_json::from_value(config_val.clone()).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has malformed url_rewrite config: {e}"
        ))
    })?;
    validate_config_fields(plugin_id, &cfg)?;
    let _ = RewriteEngine::compile(plugin_id, &cfg)?;
    Ok(cfg)
}

#[derive(Debug, Clone)]
pub struct UrlRewritePlugin {
    engine: RewriteEngine,
    pub id: String,
    pub config: UrlRewriteConfig,
}

impl UrlRewritePlugin {
    pub fn new(id: impl Into<String>, config: UrlRewriteConfig) -> Result<Self, PluginError> {
        let id = id.into();
        validate_config_fields(&id, &config)?;
        let engine = RewriteEngine::compile(&id, &config)?;
        Ok(Self { engine, id, config })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_url_rewrite_config(&config.id, &config.config)?;
        Self::new(&config.id, cfg)
    }
}

impl PreUpstreamPlugin for UrlRewritePlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        let (path_in, query_in) = match req.rewrite_uri.as_ref() {
            Some(rw) => (rw.path(), rw.query()),
            None => (req.path, req.query),
        };

        match self.engine.apply(path_in, query_in) {
            RewriteOutcome::Unchanged => Action::Continue,
            RewriteOutcome::Rewritten { bytes, path_len } => {
                req.rewrite_uri = Some(RewrittenUri { bytes, path_len });
                Action::Continue
            }
            RewriteOutcome::InvalidOutput => {
                Action::Respond(LocalResponse::from_static(400, BAD_REQUEST_BODY))
            }
        }
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::new(AccessLevel::Write, AccessLevel::None)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};

    use super::*;

    fn req_parts(path: &'static [u8], query: &'static [u8]) -> L7Request<'static> {
        let mut req = L7Request::new(
            HttpMethod::Get,
            path,
            HttpVersion::Http11,
            HeaderView::empty(),
            &[],
        );
        req.query = query;
        req
    }

    #[test]
    fn validate_config() {
        let legacy = serde_json::json!({ "query_append": "a=1" });
        assert!(validate_url_rewrite_config("rw", &legacy).is_err());

        let pct = serde_json::json!({
            "path_prefix": [{ "match_prefix": "/v1", "replace": "/v2%20x" }]
        });
        assert!(validate_url_rewrite_config("rw", &pct).is_err());

        let bad_tpl = serde_json::json!({
            "path_template": [{ "match_template": "/u/:id", "target": "/v2/:missing" }]
        });
        assert!(validate_url_rewrite_config("rw", &bad_tpl).is_err());

        let ok = serde_json::json!({
            "path_prefix": [{ "match_prefix": "/api/v1", "replace": "" }],
            "remove_params": ["debug"],
            "set_params": [{ "key": "edge", "value": "1" }]
        });
        assert!(validate_url_rewrite_config("rw", &ok).is_ok());
    }

    #[test]
    fn prefix_exact_template_and_decoded_uri() {
        let plugin = UrlRewritePlugin::from_config(&PluginConfig {
            id: "rw".into(),
            kind: "url_rewrite".into(),
            config: serde_json::json!({
                "path_exact": [{ "match_path": "/health", "replace": "/internal/healthz" }],
                "path_prefix": [
                    { "match_prefix": "/api/v1", "replace": "" },
                    { "match_prefix": "/api/v1/admin", "replace": "/internal/admin" }
                ],
                "path_template": [
                    { "match_template": "/users/:id/orders/:oid", "target": "/v2/orders/:oid/user/:id" },
                    { "match_template": "/files/:bkt/*rest", "target": "/s3/:bkt/:rest" }
                ]
            }),
        })
        .unwrap();
        let mut t = 1;

        let mut r1 = req_parts(b"/api/v1/my file.txt", b"a=1");
        assert!(matches!(plugin.on_upstream_request(&mut r1, &mut t), Action::Continue));
        let rw1 = r1.rewrite_uri.as_ref().unwrap();
        assert_eq!(rw1.path(), b"/my file.txt");
        assert_eq!(rw1.query(), b"a=1");

        let mut r_root = req_parts(b"/api/v1", b"");
        assert!(matches!(plugin.on_upstream_request(&mut r_root, &mut t), Action::Continue));
        assert_eq!(r_root.rewrite_uri.as_ref().unwrap().path(), b"/");

        let mut r_v10 = req_parts(b"/api/v10/orders", b"");
        assert!(matches!(plugin.on_upstream_request(&mut r_v10, &mut t), Action::Continue));
        assert!(r_v10.rewrite_uri.is_none());

        let mut r_long = req_parts(b"/api/v1/admin/users", b"");
        assert!(matches!(plugin.on_upstream_request(&mut r_long, &mut t), Action::Continue));
        assert_eq!(r_long.rewrite_uri.as_ref().unwrap().path(), b"/internal/admin/users");

        let mut r_tpl = req_parts(b"/users/42/orders/99", b"");
        assert!(matches!(plugin.on_upstream_request(&mut r_tpl, &mut t), Action::Continue));
        assert_eq!(r_tpl.rewrite_uri.as_ref().unwrap().path(), b"/v2/orders/99/user/42");

        let mut r_wc = req_parts(b"/files/img/2026/a.png", b"");
        assert!(matches!(plugin.on_upstream_request(&mut r_wc, &mut t), Action::Continue));
        assert_eq!(r_wc.rewrite_uri.as_ref().unwrap().path(), b"/s3/img/2026/a.png");

        let mut r_qmark = req_parts(b"/api/v1/what?now", b"role=user");
        assert!(matches!(plugin.on_upstream_request(&mut r_qmark, &mut t), Action::Continue));
        let rw_q = r_qmark.rewrite_uri.as_ref().unwrap();
        assert_eq!(rw_q.path(), b"/what?now");
        assert_eq!(rw_q.query(), b"role=user");
    }

    #[test]
    fn post_rewrite_traversal_and_hpp_dedup() {
        let plugin = UrlRewritePlugin::from_config(&PluginConfig {
            id: "rw".into(),
            kind: "url_rewrite".into(),
            config: serde_json::json!({
                "path_rules": [{ "find": "X", "replace": "" }],
                "remove_params": ["token"],
                "set_params": [{ "key": "edge", "value": "1" }]
            }),
        })
        .unwrap();
        let mut t = 1;

        let mut traversal = req_parts(b"/public/.X./secret", b"");
        assert!(matches!(
            plugin.on_upstream_request(&mut traversal, &mut t),
            Action::Respond(resp) if resp.status == 400
        ));

        let mut hpp = req_parts(b"/ok", b"edge=0&token=abc&keep=1&edge=fake");
        assert!(matches!(plugin.on_upstream_request(&mut hpp, &mut t), Action::Continue));
        let rw = hpp.rewrite_uri.as_ref().unwrap();
        assert_eq!(rw.path(), b"/ok");
        assert_eq!(rw.query(), b"keep=1&edge=1");
    }
}
