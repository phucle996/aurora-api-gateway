//! Plugin Factory and Runtime Compilation Dispatcher.
//!
//! Instantiates concrete plugin instances from compiled [`PluginConfig`] definitions.

use std::sync::Arc;

use crate::config::PluginConfig;
use rustc_hash::FxHashMap;

use crate::capability::{PluginCapability, SupportedProtocols};
use crate::error::PluginError;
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

    /// Returns the process ownership scope for background workloads (`PerWorker` vs `NodeSingleton`).
    pub fn background_scope(&self) -> crate::background::BackgroundScope {
        match self {
            Self::Background(p) => p.scope(),
            Self::PreUpstream(p) => p.background_scope(),
            _ => crate::background::BackgroundScope::PerWorker,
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
    pub fn attach_worker_heartbeats(&self, heartbeats: Arc<crate::background::WorkerHeartbeats>) {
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
}
