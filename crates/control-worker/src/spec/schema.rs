use super::materialize::l4::L4Spec;
use super::materialize::route::RoutingSpec;
use super::materialize::tls::CertificateSpec;
use super::materialize::upstream::UpstreamSpec;
use aurora_etp::EtpEntryConfig;
use aurora_plugin::{
    BUNDLE_SCHEMA_VERSION, CompiledBundleSnapshot, DEFAULT_MAX_COMPRESS_BODY_BYTES,
    MAX_INLINE_PLUGINS_PER_ROUTE, PluginConfig, RoutePlanConfig,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

fn default_version() -> u32 {
    BUNDLE_SCHEMA_VERSION
}

fn default_max_compress_bytes() -> u32 {
    DEFAULT_MAX_COMPRESS_BODY_BYTES
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListenerSpec {
    pub id: String,
    #[serde(default = "default_bind")]
    pub bind: String,
    pub port: u16,
    #[serde(default = "default_http_protocol")]
    pub protocol: String,
    #[serde(default = "default_true")]
    pub http1: bool,
    #[serde(default)]
    pub http2: bool,
    #[serde(default)]
    pub http3: bool,
    #[serde(default)]
    pub proxy_protocol: bool,
    #[serde(default)]
    pub default_ssl_id: String,
}

impl Default for ListenerSpec {
    fn default() -> Self {
        Self {
            id: String::new(),
            bind: default_bind(),
            port: 0,
            protocol: default_http_protocol(),
            http1: true,
            http2: false,
            http3: false,
            proxy_protocol: false,
            default_ssl_id: String::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_bind() -> String {
    "0.0.0.0".to_string()
}

fn default_http_protocol() -> String {
    "http".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SpecRouteConfig {
    pub name: String,
    pub host: String,
    pub path_prefix: String,
    #[serde(default)]
    pub ingress: Vec<String>,
    #[serde(default)]
    pub egress: Vec<String>,
    #[serde(default)]
    pub upstreams: Vec<String>,
    #[serde(default = "default_max_compress_bytes")]
    pub max_compress_body_bytes: u32,
}

/// Unified Dataplane v5 Node JSON Specification.
///
/// Consumed identically in `--mode local` (standalone JSON file) and `--mode control-plane` (HTTP(S)/JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Spec {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub release_id: u64,
    #[serde(default)]
    pub generation: u64,

    // --- NGINX OS Infrastructure ---
    #[serde(default)]
    pub listeners: Vec<ListenerSpec>,
    #[serde(default)]
    pub upstreams: Vec<UpstreamSpec>,
    #[serde(default)]
    pub upstreams_conf: Option<String>,
    #[serde(default)]
    pub routing: RoutingSpec,
    #[serde(default)]
    pub routing_conf: Option<String>,
    #[serde(default)]
    pub certificates: Vec<CertificateSpec>,
    #[serde(default)]
    pub l4: Option<L4Spec>,

    // --- Dataplane v5 ETP + Plugin Bundle ---
    #[serde(default)]
    pub etps: Vec<EtpEntryConfig>,
    #[serde(default)]
    pub ingress_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub egress_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub background_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub routes: Vec<SpecRouteConfig>,
}

fn index_plugin_ids<'a>(
    phase: &str,
    plugins: &'a [PluginConfig],
) -> Result<HashMap<&'a str, u16>, String> {
    if plugins.len() > u16::MAX as usize {
        return Err(format!("{phase}_plugins count exceeds u16::MAX"));
    }
    let mut map = HashMap::with_capacity(plugins.len());
    for (idx, cfg) in plugins.iter().enumerate() {
        let id = cfg.id.trim();
        if id.is_empty() {
            return Err(format!("{phase}_plugins[{idx}] has empty id"));
        }
        if map.insert(id, idx as u16).is_some() {
            return Err(format!("Duplicate {phase} plugin id '{id}'"));
        }
    }
    Ok(map)
}

fn resolve_route_ids(
    phase: &str,
    host: &str,
    path: &str,
    names: &[String],
    lookup: &HashMap<&str, u16>,
) -> Result<Vec<u16>, String> {
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let Some(&idx) = lookup.get(name.as_str()) else {
            return Err(format!(
                "Route '{host}{path}' references unknown {phase} plugin id '{name}'"
            ));
        };
        out.push(idx);
    }
    Ok(out)
}

impl Spec {
    pub fn parse_json(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    pub fn effective_generation(&self) -> u64 {
        if self.generation != 0 {
            self.generation
        } else if self.release_id != 0 {
            self.release_id
        } else {
            1
        }
    }

    /// Compiles string plugin IDs into dense sequential `u16` indices (`0..N-1`) and
    /// produces a `CompiledBundleSnapshot` ready for SHM publication.
    pub fn to_compiled_snapshot(&self) -> Result<CompiledBundleSnapshot, String> {
        if self.version != BUNDLE_SCHEMA_VERSION {
            return Err(format!(
                "Unsupported NodeSpec version {} (expected {BUNDLE_SCHEMA_VERSION})",
                self.version
            ));
        }
        let ingress_idx = index_plugin_ids("ingress", &self.ingress_plugins)?;
        let egress_idx = index_plugin_ids("egress", &self.egress_plugins)?;
        let _bg_idx = index_plugin_ids("background", &self.background_plugins)?;

        let compiled_routes = if !self.routes.is_empty() {
            let mut out = Vec::with_capacity(self.routes.len());
            for r in &self.routes {
                if r.name.trim().is_empty() {
                    return Err(format!(
                        "Route '{}{}' has empty route name",
                        r.host, r.path_prefix
                    ));
                }
                let ingress_ids = resolve_route_ids(
                    "ingress",
                    &r.host,
                    &r.path_prefix,
                    &r.ingress,
                    &ingress_idx,
                )?;
                let egress_ids = resolve_route_ids(
                    "egress",
                    &r.host,
                    &r.path_prefix,
                    &r.egress,
                    &egress_idx,
                )?;
                let total = ingress_ids.len() + egress_ids.len();
                if total > MAX_INLINE_PLUGINS_PER_ROUTE {
                    return Err(format!(
                        "Route '{}{}' attaches {} plugins (max {} inline per cache line)",
                        r.host, r.path_prefix, total, MAX_INLINE_PLUGINS_PER_ROUTE
                    ));
                }
                out.push(RoutePlanConfig {
                    name: r.name.clone(),
                    host: r.host.clone(),
                    path_prefix: r.path_prefix.clone(),
                    ingress_ids,
                    egress_ids,
                    upstreams: r.upstreams.clone(),
                    max_compress_body_bytes: if r.max_compress_body_bytes == 0 {
                        DEFAULT_MAX_COMPRESS_BODY_BYTES
                    } else {
                        r.max_compress_body_bytes
                    },
                });
            }
            out
        } else {
            // Deduplicate (host, path) by highest priority so Dataplane agrees with NGINX materialization.
            let mut winners: std::collections::BTreeMap<
                (String, String),
                (i32, &super::materialize::route::LocationRoutingSpec),
            > = std::collections::BTreeMap::new();
            for domain in &self.routing.domains {
                let host = domain.host.trim().to_ascii_lowercase();
                if host.is_empty() {
                    continue;
                }
                for loc in &domain.locations {
                    let path = loc.path.trim().to_string();
                    if loc.name.trim().is_empty() {
                        return Err(format!("Route '{host}{path}' has empty route name"));
                    }
                    match winners.entry((host.clone(), path)) {
                        std::collections::btree_map::Entry::Vacant(e) => {
                            e.insert((loc.priority, loc));
                        }
                        std::collections::btree_map::Entry::Occupied(mut e) => {
                            if loc.priority > e.get().0 {
                                e.insert((loc.priority, loc));
                            }
                        }
                    }
                }
            }

            let mut derived = Vec::with_capacity(winners.len());
            for ((host, path), (_, loc)) in winners {
                let upstreams = if loc.upstream.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![loc.upstream.clone()]
                };
                let ingress_ids = resolve_route_ids(
                    "ingress",
                    &host,
                    &path,
                    &loc.ingress,
                    &ingress_idx,
                )?;
                let egress_ids = resolve_route_ids(
                    "egress",
                    &host,
                    &path,
                    &loc.egress,
                    &egress_idx,
                )?;
                let total = ingress_ids.len() + egress_ids.len();
                if total > MAX_INLINE_PLUGINS_PER_ROUTE {
                    return Err(format!(
                        "Route '{host}{path}' attaches {} plugins (max {} inline per cache line)",
                        total, MAX_INLINE_PLUGINS_PER_ROUTE
                    ));
                }
                derived.push(RoutePlanConfig {
                    name: loc.name.clone(),
                    host,
                    path_prefix: path,
                    ingress_ids,
                    egress_ids,
                    upstreams,
                    max_compress_body_bytes: if loc.max_compress_body_bytes == 0 {
                        DEFAULT_MAX_COMPRESS_BODY_BYTES
                    } else {
                        loc.max_compress_body_bytes
                    },
                });
            }
            derived
        };

        Ok(CompiledBundleSnapshot {
            version: BUNDLE_SCHEMA_VERSION,
            generation: self.effective_generation(),
            etps: self.etps.clone(),
            ingress_plugins: self.ingress_plugins.clone(),
            egress_plugins: self.egress_plugins.clone(),
            background_plugins: self.background_plugins.clone(),
            routes: compiled_routes,
        })
    }
}

pub fn compute_sha256(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_json_v5_compiles_string_plugin_ids_to_dense_u16() {
        let raw = r#"{
            "version": 5,
            "release_id": 42,
            "ingress_plugins": [
                {"id": "hm0", "kind": "header_mutation", "config": {"set_headers": {"x-a": "1"}}},
                {"id": "qwe", "kind": "request_termination", "config": {"status_code": 200, "body": "ok", "content_type": "text/plain", "headers": {}}}
            ],
            "routing": {
                "domains": [{
                    "host": "api.local",
                    "locations": [{
                        "name": "health-check",
                        "path": "/health",
                        "upstream": "pool_a",
                        "ingress": ["qwe", "hm0"]
                    }]
                }]
            }
        }"#;

        let spec = Spec::parse_json(raw).unwrap();
        let snap = spec.to_compiled_snapshot().unwrap();
        assert_eq!(snap.generation, 42);
        assert_eq!(snap.routes.len(), 1);
        assert_eq!(snap.routes[0].name, "health-check");
        assert_eq!(snap.routes[0].host, "api.local");
        assert_eq!(snap.routes[0].ingress_ids, vec![1, 0]);
        let space = aurora_plugin::compile_bundle(&snap, None)
            .expect("compiled snapshot validates cleanly");
        assert_eq!(space.ingress[1].id(), "qwe");
        assert_eq!(space.plans[0].ingress_slice(), &[1, 0]);
    }

    #[test]
    fn proof_cw_bug_schema_vs_nginx_priority_must_agree() {
        let raw = r#"{
            "version": 5,
            "release_id": 43,
            "ingress_plugins": [
                {"id": "auth", "kind": "header_mutation", "config": {"set_headers": {"x-auth": "1"}}}
            ],
            "routing": {
                "domains": [
                    {
                        "host": "api.local",
                        "locations": [
                            {"name": "v1-high", "path": "/v1", "upstream": "pool_high", "priority": 100, "ingress": ["auth"]},
                            {"name": "v1-low", "path": "/v1", "upstream": "pool_low", "priority": 1, "ingress": []}
                        ]
                    }
                ]
            }
        }"#;

        let spec = Spec::parse_json(raw).unwrap();
        let snap = spec.to_compiled_snapshot().unwrap();
        assert_eq!(snap.routes.len(), 1);
        assert_eq!(snap.routes[0].name, "v1-high");
        assert_eq!(
            snap.routes[0].ingress_ids,
            vec![0],
            "dataplane snapshot must select highest priority route just like NGINX, not last slice element"
        );
    }

    #[test]
    fn test_missing_or_empty_route_name_rejected() {
        let missing_loc_name = r#"{
            "version": 5,
            "routing": {"domains": [{"host": "api.local", "locations": [{"path": "/v1", "upstream": "pool"}]}]}
        }"#;
        assert!(Spec::parse_json(missing_loc_name).is_err());

        let missing_route_name = r#"{
            "version": 5,
            "routes": [{"host": "*", "path_prefix": "/v1"}]
        }"#;
        assert!(Spec::parse_json(missing_route_name).is_err());

        let empty_loc_name = r#"{
            "version": 5,
            "routing": {"domains": [{"host": "api.local", "locations": [{"name": "   ", "path": "/v1", "upstream": "pool"}]}]}
        }"#;
        let err = Spec::parse_json(empty_loc_name)
            .unwrap()
            .to_compiled_snapshot()
            .unwrap_err();
        assert!(err.contains("empty route name"));

        let empty_route_name = r#"{
            "version": 5,
            "routes": [{"name": "", "host": "*", "path_prefix": "/v1"}]
        }"#;
        let err = Spec::parse_json(empty_route_name)
            .unwrap()
            .to_compiled_snapshot()
            .unwrap_err();
        assert!(err.contains("empty route name"));
    }
}
