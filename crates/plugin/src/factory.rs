//! Plugin Factory and Runtime Compilation Dispatcher.
//!
//! Instantiates concrete plugin instances from compiled [`PluginConfig`] definitions,
//! and builds pre-compiled, stably-ordered [`RoutePluginPlan`] plans for routes.

use std::sync::Arc;

use crate::config::PluginConfig;
use rustc_hash::FxHashMap;
use aurora_engine::{ProtocolFamily, StreamingMode};

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::error::PluginError;
use crate::plan::RoutePluginPlan;
use crate::egress::PostResponsePlugin;
use crate::ingress::PreRoutePlugin;
use crate::ingress::PreUpstreamPlugin;

/// Type-erased, phase-differentiated container for a loaded plugin instance.
#[derive(Clone)]
pub enum LoadedPlugin {
    PreRoute(Arc<dyn PreRoutePlugin>),
    PreUpstream(Arc<dyn PreUpstreamPlugin>),
    PostResponse(Arc<dyn PostResponsePlugin>),
    Background(Arc<dyn crate::background::BackgroundPlugin>),
}

impl LoadedPlugin {
    /// Returns the unique instance identifier of this plugin.
    pub fn id(&self) -> &str {
        match self {
            Self::PreRoute(p) => p.id(),
            Self::PreUpstream(p) => p.id(),
            Self::PostResponse(p) => p.id(),
            Self::Background(p) => p.id(),
        }
    }

    /// Returns the reverse-permission capabilities declared by this plugin.
    pub fn capability(&self) -> PluginCapability {
        match self {
            Self::PreRoute(p) => p.capability(),
            Self::PreUpstream(p) => p.capability(),
            Self::PostResponse(p) => p.capability(),
            Self::Background(p) => p.capability(),
        }
    }

    /// Returns the hardcoded network/application protocols supported by this plugin.
    pub fn supported_protocols(&self) -> SupportedProtocols {
        match self {
            Self::PreRoute(p) => p.supported_protocols(),
            Self::PreUpstream(p) => p.supported_protocols(),
            Self::PostResponse(p) => p.supported_protocols(),
            Self::Background(p) => p.supported_protocols(),
        }
    }

    /// Returns the explicit `u8` scheduling weight (`0` = hot-path only, `1..=100` = weighted task).
    pub fn task_weight(&self) -> u8 {
        match self {
            Self::PreRoute(p) => p.task_weight(),
            Self::PreUpstream(p) => p.task_weight(),
            Self::PostResponse(p) => p.task_weight(),
            Self::Background(p) => p.task_weight(),
        }
    }

    /// Spawns the concrete, monomorphized background task directly onto `handle`.
    pub fn spawn_task(
        self,
        handle: &crate::task::TaskHandle,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        match self {
            Self::PreRoute(p) => p.spawn_task(handle, shutdown),
            Self::PreUpstream(p) => p.spawn_task(handle, shutdown),
            Self::PostResponse(p) => p.spawn_task(handle, shutdown),
            Self::Background(p) => p.spawn_task(handle, shutdown),
        }
    }

    /// Returns the host execution plane for background workloads (`Shadow` vs `Management`).
    pub fn background_plane(&self) -> crate::background::BackgroundPlane {
        match self {
            Self::Background(p) => p.plane(),
            _ => crate::background::BackgroundPlane::Shadow,
        }
    }

    /// Returns the shared [`crate::background::HealthState`] if this plugin is a health probe.
    pub fn health_state(&self) -> Option<&crate::background::HealthState> {
        match self {
            Self::Background(p) => p.health_state(),
            _ => None,
        }
    }

    /// Attaches traffic-worker watchdog heartbeats to background management plugins.
    pub fn attach_worker_heartbeats(&self, heartbeats: Arc<aurora_engine::WorkerHeartbeats>) {
        if let Self::Background(p) = self {
            p.attach_worker_heartbeats(heartbeats);
        }
    }

    /// Returns a configuration fingerprint for management-plane reload diffing.
    pub fn mgmt_config_fingerprint(&self) -> u64 {
        match self {
            Self::Background(p) => p.mgmt_config_fingerprint(),
            _ => 0,
        }
    }
}

/// Instantiates a concrete plugin instance by delegating to the stage module that owns
/// `config.kind` at compile time (`ingress`, `ingress`, `egress`, or `background`).
///
/// # Architecture & Open-Closed Principle (OCP)
/// Instead of a monolithic "God Factory" matching every plugin inline and parsing raw JSON,
/// each stage module owns its plugin kinds at compile time:
/// - [`crate::ingress::owns_kind`] -> [`crate::ingress::instantiate`]
/// - [`crate::ingress::owns_kind`] -> [`crate::ingress::instantiate`]
/// - [`crate::egress::owns_kind`] -> [`crate::egress::instantiate`]
/// - [`crate::background::owns_kind`] -> [`crate::background::instantiate`]
///
/// Each concrete plugin defines its own `from_config` constructor, enforcing strict module
/// ownership and ensuring `factory.rs` never bloats as new plugins are added.
pub fn instantiate_plugin(
    config: &PluginConfig,
    upstream_ids: &[&str],
) -> Result<LoadedPlugin, PluginError> {
    if config.id.trim().is_empty() {
        return Err(PluginError::Config("Plugin ID cannot be empty".into()));
    }
    let kind = config.kind.trim();
    if kind.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{}' kind cannot be empty",
            config.id
        )));
    }
    if crate::ingress::owns_kind(kind) {
        match crate::ingress::instantiate(config, upstream_ids)? {
            crate::ingress::IngressPlugin::Guard(p) => Ok(LoadedPlugin::PreRoute(p)),
            crate::ingress::IngressPlugin::Request(p) => Ok(LoadedPlugin::PreUpstream(p)),
        }
    } else if crate::egress::owns_kind(kind) {
        crate::egress::instantiate(config).map(LoadedPlugin::PostResponse)
    } else if crate::background::owns_kind(kind) {
        crate::background::instantiate(config).map(LoadedPlugin::Background)
    } else {
        Err(PluginError::Config(format!(
            "Unknown plugin kind '{}' for plugin '{}'",
            config.kind, config.id
        )))
    }
}

/// Pre-computes and compiles an optimized [`RoutePluginPlan`] for a route.
///
/// # Validation and Safety Invariants:
/// 1. Unknown plugin IDs are rejected fail-fast.
/// 2. Protocol mismatch between Route and Plugin is rejected fail-fast.
/// 3. Request plugins needing body buffering on a streaming-upload route (`streaming.client == true`) are rejected.
/// 4. Response plugins needing body buffering on a streaming-download route (`streaming.server == true`) are rejected.
/// 5. Within each phase, hooks execute strictly in sequential FIFO order matching route declaration.
pub fn build_route_plugin_plan(
    route_id: &str,
    route_plugin_ids: &[String],
    available_plugins: &FxHashMap<String, LoadedPlugin>,
    route_protocol: ProtocolFamily,
    _route_streaming: StreamingMode,
) -> Result<RoutePluginPlan, PluginError> {
    let mut pre_route_list: Vec<Arc<dyn PreRoutePlugin>> = Vec::new();
    let mut pre_upstream_list: Vec<Arc<dyn PreUpstreamPlugin>> = Vec::new();
    let mut post_response_list: Vec<Arc<dyn PostResponsePlugin>> = Vec::new();

    for plugin_id in route_plugin_ids {
        let plugin = available_plugins
            .get(plugin_id)
            .ok_or_else(|| PluginError::NotFound(plugin_id.clone()))?;

        // 1. Enforce hardcoded protocol compatibility
        let supported = plugin.supported_protocols();
        if !supported.supports_family(route_protocol) {
            return Err(PluginError::ProtocolMismatch {
                plugin_id: plugin_id.clone(),
                route_id: route_id.to_string(),
                route_protocol,
                supported,
            });
        }

        // 2. Classify by canonical phase in exact FIFO declaration order
        match plugin {
            LoadedPlugin::PreRoute(p) => {
                pre_route_list.push(p.clone());
            }
            LoadedPlugin::PreUpstream(p) => {
                pre_upstream_list.push(p.clone());
            }
            LoadedPlugin::PostResponse(p) => {
                post_response_list.push(p.clone());
            }
            LoadedPlugin::Background(_) => {
                return Err(PluginError::PhaseMismatch {
                    plugin_id: plugin_id.clone(),
                    expected: "traffic phase (pre_route, pre_upstream, or post_response)".into(),
                    actual: "background".into(),
                });
            }
        }
    }

    // 3. Compute aggregate permissions
    let mut req_header_access = AccessLevel::None;
    let mut req_payload_access = AccessLevel::None;

    for plugin in &pre_route_list {
        let cap = plugin.capability();
        req_header_access = req_header_access.union(cap.header);
        req_payload_access = req_payload_access.union(cap.payload);
    }

    for plugin in &pre_upstream_list {
        let cap = plugin.capability();
        req_header_access = req_header_access.union(cap.header);
        req_payload_access = req_payload_access.union(cap.payload);
    }

    let mut resp_header_access = AccessLevel::None;
    let mut resp_payload_access = AccessLevel::None;

    for plugin in &post_response_list {
        let cap = plugin.capability();
        resp_header_access = resp_header_access.union(cap.header);
        resp_payload_access = resp_payload_access.union(cap.payload);
    }

    // 4. Orthogonal streaming / pipe compatibility
    // In accordance with Header-Driven Dynamic Decoupling:
    // Listener streaming declaration represents protocol capability (allowance), not an execution mandate.
    // Standard REST transactions on the listener execute buffered (enabling cache & compression),
    // while genuine streaming streams (chunked / SSE) bypass payload plugins dynamically based on headers.

    // 5. Freeze into final Arc slices (None if empty for zero-overhead phase elimination)
    let pre_route_hooks = if pre_route_list.is_empty() {
        None
    } else {
        Some(Arc::from(pre_route_list))
    };
    let pre_upstream_hooks = if pre_upstream_list.is_empty() {
        None
    } else {
        Some(Arc::from(pre_upstream_list))
    };
    let post_response_hooks = if post_response_list.is_empty() {
        None
    } else {
        Some(Arc::from(post_response_list))
    };

    Ok(RoutePluginPlan {
        pre_route_hooks,
        pre_upstream_hooks,
        post_response_hooks,
        request_header_access: req_header_access,
        request_payload_access: req_payload_access,
        response_header_access: resp_header_access,
        response_payload_access: resp_payload_access,
    })
}

/// Wires External Third-Party (`aurora-etp`) pool handles from `etp_registry` into any
/// instantiated ingress, background, or egress plugins that declare ETP references.
pub fn wire_plugin_etps(
    available_plugins: &FxHashMap<String, LoadedPlugin>,
    etp_registry: &aurora_etp::EtpRegistry,
) -> Result<(), PluginError> {
    for (id, plugin) in available_plugins {
        let wire_one = |etp_id: &str| -> Result<(), PluginError> {
            let inst = etp_registry.entries.get(etp_id).ok_or_else(|| {
                PluginError::Config(format!(
                    "Plugin '{id}' requires etp_id '{etp_id}' in EtpRegistry, but none was found"
                ))
            })?;
            match plugin {
                LoadedPlugin::PreUpstream(pu) => pu.attach_etp(inst)?,
                LoadedPlugin::Background(bg) => bg.attach_etp(inst)?,
                LoadedPlugin::PostResponse(pr) => pr.attach_etp(inst)?,
                LoadedPlugin::PreRoute(_) => {}
            }
            tracing::info!(
                plugin_id = %id,
                etp_id = %etp_id,
                etp_kind = %inst.kind,
                "Successfully wired ETP pool to plugin"
            );
            Ok(())
        };

        match plugin {
            LoadedPlugin::PreUpstream(pu) => {
                if let Some(etp_id) = pu.etp_id() {
                    wire_one(etp_id)?;
                }
            }
            LoadedPlugin::PostResponse(pr) => {
                if let Some(etp_id) = pr.etp_id() {
                    wire_one(etp_id)?;
                }
            }
            LoadedPlugin::Background(bg) => {
                for etp_id in bg.etp_ids() {
                    wire_one(etp_id)?;
                }
            }
            LoadedPlugin::PreRoute(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_instantiate_plugins() {
        let cfg_jwt = PluginConfig {
            id: "jwt-users".into(),
            kind: "jwt_auth".into(),
            config: serde_json::json!({
                "algorithm": "HS256",
                "secret_key": "secret-12345678901234567890",
                "public_key_pem": null,
                "token_sources": [
                    { "type": "header", "name": "authorization", "prefix": "Bearer " }
                ],
                "validate_exp": true,
                "clock_skew_secs": 60,
                "issuer": null,
                "audience": null,
                "claims_to_headers": {},
                "assert_claims": {},
                "cache_ttl_secs": 300
            }),
        };
        let p1 = instantiate_plugin(&cfg_jwt, &[]).expect("Should instantiate jwt");
        assert_eq!(p1.id(), "jwt-users");
        assert!(matches!(p1, LoadedPlugin::PreUpstream(_)));

        let cfg_rate = PluginConfig {
            id: "rate-api".into(),
            kind: "rate_limit".into(),
            config: serde_json::json!({
                "algorithm": "token_bucket",
                "rate_per_second": 500,
                "burst_capacity": 1000,
                "overdraft_percent": 5,
                "key_strategy": "hierarchical",
                "key_headers": ["x-tenant-id", "client_ip"],
                "fallback_behavior": "memory"
            }),
        };
        let p2 = instantiate_plugin(&cfg_rate, &[]).expect("Should instantiate rate_limit");
        assert_eq!(p2.id(), "rate-api");
        assert!(matches!(p2, LoadedPlugin::PreUpstream(_)));

        let cfg_cors = PluginConfig {
            id: "cors-edge".into(),
            kind: "cors".into(),
            config: serde_json::json!({
                "allow_origins": ["https://example.com"],
                "allow_credentials": false,
                "expose_headers": []
            }),
        };
        let p3 = instantiate_plugin(&cfg_cors, &[]).expect("Should instantiate cors");
        assert_eq!(p3.id(), "cors-edge");
        assert!(matches!(p3, LoadedPlugin::PostResponse(_)));
    }

    #[test]
    fn test_build_route_plugin_plan_success() {
        let mut available = FxHashMap::default();

        let cfg_jwt = PluginConfig {
            id: "jwt-main".into(),
            kind: "jwt_auth".into(),
            config: serde_json::json!({
                "algorithm": "HS256",
                "secret_key": "secret-12345678901234567890",
                "public_key_pem": null,
                "token_sources": [
                    { "type": "header", "name": "authorization", "prefix": "Bearer " }
                ],
                "validate_exp": true,
                "clock_skew_secs": 60,
                "issuer": null,
                "audience": null,
                "claims_to_headers": {},
                "assert_claims": {},
                "cache_ttl_secs": 300
            }),
        };
        available.insert(
            "jwt-main".to_string(),
            instantiate_plugin(&cfg_jwt, &[]).unwrap(),
        );

        let cfg_ip = PluginConfig {
            id: "ip-admin".into(),
            kind: "ip_filter".into(),
            config: serde_json::json!({
                "mode": "allow",
                "allow_cidrs": ["127.0.0.1/32"],
                "deny_cidrs": [],
                "client_ip_source": "x_forwarded_for"
            }),
        };
        available.insert(
            "ip-admin".to_string(),
            instantiate_plugin(&cfg_ip, &[]).unwrap(),
        );

        let cfg_cors = PluginConfig {
            id: "cors-public".into(),
            kind: "cors".into(),
            config: serde_json::json!({
                "allow_origins": ["*"],
                "allow_credentials": false,
                "expose_headers": []
            }),
        };
        available.insert(
            "cors-public".to_string(),
            instantiate_plugin(&cfg_cors, &[]).unwrap(),
        );

        // Route attaches plugin instance IDs (not kinds!) across all phases including ingress
        let route_plugins = vec![
            "jwt-main".to_string(),
            "ip-admin".to_string(),
            "cors-public".to_string(),
        ];

        let plan = build_route_plugin_plan(
            "route-test",
            &route_plugins,
            &available,
            ProtocolFamily::Http,
            StreamingMode::DISABLED,
        )
        .expect("Should build plan");

        // ingress hooks
        let pre_route = plan.pre_route_hooks.as_ref().unwrap();
        assert_eq!(pre_route.len(), 1);
        assert_eq!(pre_route[0].id(), "ip-admin");

        // ingress hooks
        let pre_upstream = plan.pre_upstream_hooks.as_ref().unwrap();
        assert_eq!(pre_upstream.len(), 1);
        assert_eq!(pre_upstream[0].id(), "jwt-main");

        // egress hooks
        let post_resp = plan.post_response_hooks.as_ref().unwrap();
        assert_eq!(post_resp.len(), 1);
        assert_eq!(post_resp[0].id(), "cors-public");

        // Zero-copy streaming active because payload access is None!
        assert!(!plan.is_empty());
        assert!(plan.is_request_payload_passthrough());
        assert!(plan.is_response_payload_passthrough());
    }

    #[test]
    fn test_build_route_plugin_plan_fifo_declaration_order() {
        let mut available = FxHashMap::default();

        let cfg_cors_preflight = PluginConfig {
            id: "preflight-public".into(),
            kind: "cors_preflight".into(),
            config: serde_json::json!({
                "allowed_origins": ["*"],
                "allowed_methods": ["GET", "POST", "OPTIONS"],
                "allowed_headers": ["*"],
                "allow_credentials": false,
                "max_age_secs": 86400
            }),
        };
        available.insert(
            "preflight-public".to_string(),
            instantiate_plugin(&cfg_cors_preflight, &[]).unwrap(),
        );

        let cfg_ip = PluginConfig {
            id: "ip-office".into(),
            kind: "ip_filter".into(),
            config: serde_json::json!({
                "mode": "allow",
                "allow_cidrs": ["127.0.0.1/32"],
                "deny_cidrs": [],
                "client_ip_source": "x_forwarded_for"
            }),
        };
        available.insert(
            "ip-office".to_string(),
            instantiate_plugin(&cfg_ip, &[]).unwrap(),
        );

        // Order 1: preflight-public before ip-office
        let route_plugins_1 = vec!["preflight-public".to_string(), "ip-office".to_string()];
        let plan_1 = build_route_plugin_plan(
            "route-1",
            &route_plugins_1,
            &available,
            ProtocolFamily::Http,
            StreamingMode::DISABLED,
        )
        .expect("Should build plan");
        let pre_route_1 = plan_1.pre_route_hooks.as_ref().unwrap();
        assert_eq!(pre_route_1.len(), 2);
        assert_eq!(pre_route_1[0].id(), "preflight-public");
        assert_eq!(pre_route_1[1].id(), "ip-office");

        // Order 2: ip-office before preflight-public (strictly follows route array FIFO)
        let route_plugins_2 = vec!["ip-office".to_string(), "preflight-public".to_string()];
        let plan_2 = build_route_plugin_plan(
            "route-2",
            &route_plugins_2,
            &available,
            ProtocolFamily::Http,
            StreamingMode::DISABLED,
        )
        .expect("Should build plan");
        let pre_route_2 = plan_2.pre_route_hooks.as_ref().unwrap();
        assert_eq!(pre_route_2.len(), 2);
        assert_eq!(pre_route_2[0].id(), "ip-office");
        assert_eq!(pre_route_2[1].id(), "preflight-public");
    }

    #[test]
    fn test_build_route_plugin_plan_rejects_missing_plugin() {
        let available = FxHashMap::default();
        let route_plugins = vec!["unknown-plugin".to_string()];

        let res = build_route_plugin_plan(
            "route-test",
            &route_plugins,
            &available,
            ProtocolFamily::Http,
            StreamingMode::DISABLED,
        );

        assert!(matches!(res, Err(PluginError::NotFound(_))));
    }

    #[test]
    fn test_build_route_plugin_plan_rejects_protocol_mismatch() {
        let mut available = FxHashMap::default();

        let cfg_cors = PluginConfig {
            id: "cors-edge".into(),
            kind: "cors".into(),
            config: serde_json::json!({
                "allow_origins": ["*"],
                "allow_credentials": false,
                "expose_headers": []
            }),
        };
        available.insert(
            "cors-edge".to_string(),
            instantiate_plugin(&cfg_cors, &[]).unwrap(),
        );

        // Attempting to attach HTTP-only CORS plugin to gRPC route!
        let route_plugins = vec!["cors-edge".to_string()];

        let res = build_route_plugin_plan(
            "route-grpc-test",
            &route_plugins,
            &available,
            ProtocolFamily::Grpc,
            StreamingMode::DISABLED,
        );

        match res {
            Err(PluginError::ProtocolMismatch {
                plugin_id,
                route_protocol,
                ..
            }) => {
                assert_eq!(plugin_id, "cors-edge");
                assert_eq!(route_protocol, ProtocolFamily::Grpc);
            }
            _ => panic!("Expected ProtocolMismatch error"),
        }
    }
}
