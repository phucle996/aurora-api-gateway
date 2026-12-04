//! Aurora Plugin Engine and Edge Extensions (`aurora-plugin`).
//!
//! Phase modules follow Aurora's 3-phase NGINX dataplane model:
//! - [`ingress`]: Phase 1 NGINX Access (all request-level guards, auth, rate-limit, header/url/canary routing).
//! - [`egress`]: Phase 2 NGINX Header/Body Filter (`cors`, `security_headers`, `response_header_mutation`, `response_compression`, `http_cache_store`, `openai_token_quota`).
//! - [`background`]: Phase 3 / Shadow Runtime (`metrics_exporter`, `log_exporter`, `trace_exporter`, `health_probe`).

pub mod background;
pub mod bundle;
pub mod capability;
pub mod config;
pub mod coordinator;
pub mod egress;
pub mod error;
pub mod factory;
pub mod hook;
pub mod http_cache;
pub mod ingress;
pub mod task;
pub mod validation;
pub(crate) mod wire_baked;

pub use background::{BackgroundPlane, BackgroundPlugin, BackgroundScope};
pub use bundle::{
    BUNDLE_SCHEMA_VERSION, BUNDLE_SHM_WIRE_MAGIC, CompiledBundlePayload, CompiledBundleSnapshot,
    CompiledGatewaySpace, CompiledRoutePlan, DEFAULT_MAX_COMPRESS_BODY_BYTES, EGRESS_FLAG_BODY,
    EGRESS_FLAG_HEAD, INGRESS_FLAG_BODY, INGRESS_FLAG_BODY_SHA256, MAX_INLINE_PLUGINS_PER_ROUTE,
    RoutePlanConfig, SpaceIngressStep, compile_bundle, compile_bundle_from_shm,
    pack_compiled_bundle_shm, pack_snapshot_to_shm,
};
pub use capability::{AccessLevel, Direction, PluginCapability, SupportedProtocols};
pub use config::{OutboundTlsConfig, PluginConfig};
pub use coordinator::{
    PluginTaskState, RunningPluginTask, WorkerTopology, create_plugin_task_state,
    reconcile_plugin_tasks, reconcile_plugin_tasks_for_worker, shutdown_plugin_tasks,
};
pub use egress::{EgressPlugin, run_egress_plugins, run_post_response_plugins};
pub use error::PluginError;
pub use factory::{LoadedPlugin, instantiate_plugin, wire_plugin_etps};
pub use hook::{
    TrafficHandleSlot, current_worker_lane, register_traffic_runtime_handles,
    set_core_shadow_handle, set_current_worker_lane, set_supervisor_handle,
    traffic_runtime_handles, try_dispatch_shadow, try_dispatch_supervisor,
};
pub use ingress::rate_limit::{SharedRateLimitPool, init_global_rate_limit_pool};
pub use ingress::{
    AsyncHeaderOp, AsyncIngressJob, AsyncIngressOutcome, IngressEval, IngressPlugin,
    PreRoutePlugin, PreUpstreamPlugin, TARGET_UNASSIGNED, TARGETS_CANCELLED, run_ingress_ids,
    run_pre_route_plugins, run_pre_upstream_plugins, run_pre_upstream_plugins_async,
    target_cancel_all, target_init, target_mirror, target_pair, target_primary, target_set_mirror,
    target_set_primary,
};
pub use task::{
    Task, TaskHandle, create_task_handle, current_task_handle, select_lightest_handle, spawn_task,
    try_spawn_task, wait_tasks_idle,
};
pub use validation::*;
