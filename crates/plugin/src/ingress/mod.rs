//! Phase 1 Ingress Execution Plugins (`aurora_plugin::ingress`).
//!
//! Unifies ingress and ingress request hooks under one sequential Phase 1 array:
//! - Evaluated linearly over a route's compiled `ingress_ids: &[u16]`.
//! - `Action::Continue` advances to the next integer ID; any non-`Continue` returns
//!   immediately to the dataplane / NGINX adapter.

use std::sync::Arc;

use aurora_engine::{Action, L7Request};

use crate::capability::{Direction, PluginCapability, SupportedProtocols};
use crate::error::PluginError;

pub mod api_key_auth;
pub mod api_metering;
pub mod bot_detection;
pub mod canary;
pub mod cors_preflight;
pub mod csrf;
pub mod fault_injection;
pub mod header_mutation;
pub mod hmac_auth;
pub mod http_cache_lookup;
pub mod https_redirect;
pub mod ip_filter;
pub mod ja4_filter;
pub mod jwt_auth;
pub mod method_filter;
pub mod oauth2_introspection;
pub mod rate_limit;
pub mod request_mirror;
pub mod request_termination;
pub mod resource_limit;
pub mod targets;
pub mod url_rewrite;
pub mod waf_lite;

pub use api_key_auth::{ApiKeyAuthConfig, ApiKeyAuthPlugin, ApiKeyEntryConfig, ApiKeyMode};
pub use api_metering::{
    AccountState, ApiMeteringConfig, ApiMeteringPlugin, ExhaustedAction, MICRO_CREDITS_PER_UNIT,
    MeteringDecision, QuotaAlgorithm, QuotaWindowConfig, ShardedMeteringState, TierConfig,
};
pub use bot_detection::{
    BotDetectionConfig, BotDetectionMode, BotDetectionPlugin, BotDetectionPreset,
    BotDetectionThresholds, BotEscalationConfig, BotRuleConfig, BotRuleWhen,
};
pub use canary::{CanaryConfig, CanaryPlugin, HeaderRule};
pub use cors_preflight::{CorsPreflightPlugin, OriginPattern};
pub use csrf::{CsrfConfig, CsrfPlugin};
pub use fault_injection::{
    FaultAbortConfig, FaultCondition, FaultDelayConfig, FaultHeaderMatchRule, FaultInjectionPlugin,
    IpRangeMatcher,
};
pub use header_mutation::{HeaderMutationConfig, HeaderMutationPlugin};
pub use hmac_auth::{HmacAuthConfig, HmacAuthPlugin, HmacCredentialConfig};
pub use http_cache_lookup::{HttpCacheLookupConfig, HttpCacheLookupPlugin};
pub use https_redirect::{HttpsRedirectConfig, HttpsRedirectPlugin};
pub use ip_filter::{IpFilterMode, IpFilterPlugin};
pub use ja4_filter::{Ja4FilterConfig, Ja4FilterPlugin};
pub use jwt_auth::{JwtAlgorithm, JwtAuthPlugin, TokenSource};
pub use method_filter::{MethodFilterConfig, MethodFilterPlugin};
pub use oauth2_introspection::{
    ClaimToHeaderConfig, IntrospectionCache, Oauth2IntrospectionConfig, Oauth2IntrospectionPlugin,
};
pub use rate_limit::{
    FallbackBehavior, KeyStrategy, RateLimitAlgorithm, RateLimitConfig, RateLimitPlugin,
};
pub use request_mirror::{RequestMirrorConfig, RequestMirrorPlugin};
pub use request_termination::{RequestTerminationConfig, RequestTerminationPlugin};
pub use resource_limit::{ResourceLimitConfig, ResourceLimitPlugin};
pub use targets::{
    TARGET_UNASSIGNED, TARGETS_CANCELLED, target_cancel_all, target_init, target_mirror,
    target_pair, target_primary, target_set_mirror, target_set_primary,
};
pub use url_rewrite::{
    ExactRewriteRule, PathRewriteRule, PrefixRewriteRule, QueryParamSet, QueryRewriteMode,
    TemplateRewriteRule, UrlRewriteConfig, UrlRewritePlugin,
};
pub use waf_lite::{WafLiteConfig, WafLitePlugin};

/// Sub-trait implemented by pure request-head guards (`ip_filter`, `waf_lite`, etc.).
pub trait PreRoutePlugin: Send + Sync {
    fn id(&self) -> &str;
    fn on_request(&self, req: &mut L7Request<'_>) -> Action;
    fn capability(&self) -> PluginCapability;
    fn supported_protocols(&self) -> SupportedProtocols;

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Request
    }

    fn task_weight(&self) -> u8;

    #[inline(always)]
    fn background_scope(&self) -> crate::background::BackgroundScope {
        crate::background::BackgroundScope::PerWorker
    }

    #[inline]
    fn max_body_bytes(&self) -> u64 {
        0
    }

    #[inline]
    fn require_content_length(&self) -> bool {
        false
    }

    #[inline]
    fn spawn_task(
        self: Arc<Self>,
        _handle: &crate::task::TaskHandle,
        _shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        None
    }
}

pub enum AsyncHeaderOp {
    Set(aurora_engine::HeaderKey, Box<[u8]>),
    Remove(aurora_engine::HeaderKey),
}

pub enum AsyncIngressOutcome {
    Continue {
        headers: Vec<AsyncHeaderOp>,
        rewrite_uri: Option<aurora_engine::RewrittenUri>,
    },
    Respond {
        response: aurora_engine::LocalResponse,
        headers: Vec<(&'static [u8], &'static [u8])>,
    },
}

impl AsyncIngressOutcome {
    #[cold]
    #[inline(never)]
    pub fn apply_to(self, req: &mut L7Request<'_>) -> Action {
        match self {
            Self::Continue {
                headers,
                rewrite_uri,
            } => {
                for op in headers {
                    match op {
                        AsyncHeaderOp::Set(key, val) => req.headers.insert(&key, &val),
                        AsyncHeaderOp::Remove(key) => req.headers.remove(&key),
                    }
                }
                if let Some(rw) = rewrite_uri {
                    req.rewrite_uri = Some(rw);
                }
                Action::Continue
            }
            Self::Respond { response, headers } => {
                for (name, val) in headers {
                    req.headers.insert_bypass_static(name, val);
                }
                Action::Respond(response)
            }
        }
    }
}

pub type AsyncIngressJob =
    std::pin::Pin<Box<dyn std::future::Future<Output = AsyncIngressOutcome> + Send + 'static>>;

pub enum IngressEval {
    Done(Action),
    Suspend(AsyncIngressJob),
}

/// Sub-trait implemented by routing/auth/rate-limit ingress plugins.
pub trait PreUpstreamPlugin: Send + Sync {
    fn id(&self) -> &str;
    fn on_upstream_request(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Action;

    #[inline(always)]
    fn eval_ingress(&self, req: &mut L7Request<'_>, targets: &mut u32) -> IngressEval {
        IngressEval::Done(self.on_upstream_request(req, targets))
    }

    #[inline(always)]
    fn try_on_upstream_request(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Option<Action> {
        Some(self.on_upstream_request(req, targets))
    }

    fn on_upstream_request_async<'a, 'req: 'a>(
        &'a self,
        req: &'a mut L7Request<'req>,
        targets: &'a mut u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Action> + Send + 'a>> {
        let action = self.on_upstream_request(req, targets);
        Box::pin(async move { action })
    }

    fn capability(&self) -> PluginCapability;
    fn supported_protocols(&self) -> SupportedProtocols;

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Request
    }

    fn task_weight(&self) -> u8;

    #[inline(always)]
    fn background_scope(&self) -> crate::background::BackgroundScope {
        crate::background::BackgroundScope::PerWorker
    }

    #[inline]
    fn body_hash_limit(&self) -> u64 {
        0
    }

    #[inline]
    fn needs_full_body(&self) -> bool {
        false
    }

    #[inline]
    fn etp_id(&self) -> Option<&str> {
        None
    }

    #[inline]
    fn attach_etp(
        &self,
        _instance: &aurora_etp::EtpInstance,
    ) -> Result<(), PluginError> {
        Ok(())
    }

    #[inline]
    fn spawn_task(
        self: Arc<Self>,
        _handle: &crate::task::TaskHandle,
        _shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        None
    }
}

/// Unified Phase 1 Ingress Plugin wrapper stored in `CompiledGatewaySpace.ingress`.
#[derive(Clone)]
pub enum IngressPlugin {
    Guard(Arc<dyn PreRoutePlugin>),
    Request(Arc<dyn PreUpstreamPlugin>),
}

impl IngressPlugin {
    #[inline]
    pub fn id(&self) -> &str {
        match self {
            Self::Guard(p) => p.id(),
            Self::Request(p) => p.id(),
        }
    }

    #[inline]
    pub fn capability(&self) -> PluginCapability {
        match self {
            Self::Guard(p) => p.capability(),
            Self::Request(p) => p.capability(),
        }
    }

    /// Maximum payload size (in bytes) eligible for streaming SHA-256 verification on this plugin.
    #[inline]
    pub fn body_hash_limit(&self) -> u64 {
        match self {
            Self::Guard(_) => 0,
            Self::Request(p) => p.body_hash_limit(),
        }
    }

    #[inline]
    pub fn max_body_bytes(&self) -> u64 {
        match self {
            Self::Guard(p) => p.max_body_bytes(),
            Self::Request(_) => 0,
        }
    }

    #[inline]
    pub fn require_content_length(&self) -> bool {
        match self {
            Self::Guard(p) => p.require_content_length(),
            Self::Request(_) => false,
        }
    }

    #[inline]
    pub fn needs_full_body(&self) -> bool {
        match self {
            Self::Guard(_) => false,
            Self::Request(p) => p.needs_full_body(),
        }
    }

    /// Returns `true` if this plugin inspects raw request body bytes (32 KB prefix) rather than
    /// delegating body hashing solely to streaming SHA-256.
    #[inline]
    pub fn needs_body_prefix(&self) -> bool {
        !self.capability().is_payload_passthrough()
            && self.body_hash_limit() == 0
            && !self.needs_full_body()
    }

    #[inline]
    pub fn supported_protocols(&self) -> SupportedProtocols {
        match self {
            Self::Guard(p) => p.supported_protocols(),
            Self::Request(p) => p.supported_protocols(),
        }
    }

    #[inline]
    pub fn task_weight(&self) -> u8 {
        match self {
            Self::Guard(p) => p.task_weight(),
            Self::Request(p) => p.task_weight(),
        }
    }

    #[inline]
    pub fn etp_id(&self) -> Option<&str> {
        match self {
            Self::Guard(_) => None,
            Self::Request(p) => p.etp_id(),
        }
    }

    #[inline]
    pub fn attach_etp(&self, instance: &aurora_etp::EtpInstance) -> Result<(), PluginError> {
        match self {
            Self::Guard(_) => Ok(()),
            Self::Request(p) => p.attach_etp(instance),
        }
    }

    #[inline]
    pub fn spawn_task(
        self,
        handle: &crate::task::TaskHandle,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        match self {
            Self::Guard(p) => p.spawn_task(handle, shutdown),
            Self::Request(p) => p.spawn_task(handle, shutdown),
        }
    }

    /// Evaluates one plugin synchronously on ingress, respecting NGINX's non-blocking worker rule.
    #[inline]
    pub fn evaluate_sync(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Action {
        match self {
            Self::Guard(p) => p.on_request(req),
            Self::Request(p) => p.on_upstream_request(req, targets),
        }
    }

    #[inline]
    pub fn evaluate_step(&self, req: &mut L7Request<'_>, targets: &mut u32) -> IngressEval {
        match self {
            Self::Guard(p) => IngressEval::Done(p.on_request(req)),
            Self::Request(p) => p.eval_ingress(req, targets),
        }
    }
}

#[inline]
pub fn run_pre_route_plugins(chain: &[Arc<dyn PreRoutePlugin>], req: &mut L7Request<'_>) -> Action {
    for plugin in chain {
        match plugin.on_request(req) {
            Action::Continue => continue,
            action => return action,
        }
    }
    Action::Continue
}

#[inline]
pub fn run_pre_upstream_plugins(
    chain: &[Arc<dyn PreUpstreamPlugin>],
    req: &mut L7Request<'_>,
    targets: &mut u32,
) -> Action {
    for (idx, plugin) in chain.iter().enumerate() {
        match plugin.on_upstream_request(req, targets) {
            Action::Continue => continue,
            Action::Delay { duration, and_then } => {
                if and_then.is_continue() {
                    let next = run_pre_upstream_plugins(&chain[idx + 1..], req, targets);
                    return Action::delay(duration, next);
                } else {
                    target_cancel_all(targets);
                    return Action::Delay { duration, and_then };
                }
            }
            action => {
                target_cancel_all(targets);
                return action;
            }
        }
    }
    Action::Continue
}

#[inline]
pub async fn run_pre_upstream_plugins_async(
    chain: &[Arc<dyn PreUpstreamPlugin>],
    req: &mut L7Request<'_>,
    targets: &mut u32,
) -> Action {
    for plugin in chain {
        let res = match plugin.try_on_upstream_request(req, targets) {
            Some(action) => action,
            None => plugin.on_upstream_request_async(req, targets).await,
        };
        match res {
            Action::Continue => continue,
            Action::Delay { duration, and_then } => {
                tokio::time::sleep(duration).await;
                match *and_then {
                    Action::Continue => continue,
                    other => {
                        target_cancel_all(targets);
                        return other;
                    }
                }
            }
            action => {
                target_cancel_all(targets);
                return action;
            }
        }
    }
    Action::Continue
}

/// Straight-through execution over a contiguous slice of dense `u16` plugin IDs.
#[inline]
pub fn run_ingress_ids(
    plugins: &[IngressPlugin],
    ids: &[u16],
    req: &mut L7Request<'_>,
    targets: &mut u32,
) -> Action {
    for &pid in ids {
        let Some(plugin) = plugins.get(pid as usize) else {
            continue;
        };
        match plugin.evaluate_sync(req, targets) {
            Action::Continue => continue,
            other => {
                target_cancel_all(targets);
                return other;
            }
        }
    }
    Action::Continue
}

#[inline]
pub fn owns_kind(kind: &str) -> bool {
    matches!(
        kind,
        "ip_filter"
            | "cors_preflight"
            | "resource_limit"
            | "waf_lite"
            | "method_filter"
            | "https_redirect"
            | "api_key_auth"
            | "jwt_auth"
            | "rate_limit"
            | "header_mutation"
            | "canary"
            | "request_mirror"
            | "url_rewrite"
            | "http_cache_lookup"
            | "fault_injection"
            | "request_termination"
            | "csrf"
            | "hmac_auth"
            | "oauth2_introspection"
            | "api_metering"
            | "ja4_filter"
            | "bot_detection"
    )
}

pub fn instantiate(
    config: &crate::config::PluginConfig,
    upstream_ids: &[&str],
) -> Result<IngressPlugin, PluginError> {
    match config.kind.as_str() {
        "ip_filter" => Ok(IngressPlugin::Guard(Arc::new(IpFilterPlugin::from_config(config)?))),
        "cors_preflight" => Ok(IngressPlugin::Guard(Arc::new(CorsPreflightPlugin::from_config(config)?))),
        "resource_limit" => Ok(IngressPlugin::Guard(Arc::new(ResourceLimitPlugin::from_config(config)?))),
        "waf_lite" => Ok(IngressPlugin::Guard(Arc::new(WafLitePlugin::from_config(config)?))),
        "method_filter" => Ok(IngressPlugin::Guard(Arc::new(MethodFilterPlugin::from_config(config)?))),
        "https_redirect" => Ok(IngressPlugin::Guard(Arc::new(HttpsRedirectPlugin::from_config(config)?))),
        "api_key_auth" => Ok(IngressPlugin::Request(Arc::new(ApiKeyAuthPlugin::from_config(config)?))),
        "jwt_auth" => Ok(IngressPlugin::Request(Arc::new(JwtAuthPlugin::from_config(config)?))),
        "rate_limit" => Ok(IngressPlugin::Request(Arc::new(RateLimitPlugin::from_config(config)?))),
        "header_mutation" => Ok(IngressPlugin::Request(Arc::new(HeaderMutationPlugin::from_config(config)?))),
        "canary" => Ok(IngressPlugin::Request(Arc::new(CanaryPlugin::from_config(config, upstream_ids)?))),
        "request_mirror" => Ok(IngressPlugin::Request(Arc::new(RequestMirrorPlugin::from_config(config)?))),
        "url_rewrite" => Ok(IngressPlugin::Request(Arc::new(UrlRewritePlugin::from_config(config)?))),
        "http_cache_lookup" => Ok(IngressPlugin::Request(Arc::new(HttpCacheLookupPlugin::from_config(config)?))),
        "fault_injection" => Ok(IngressPlugin::Request(Arc::new(FaultInjectionPlugin::from_config(config)?))),
        "request_termination" => Ok(IngressPlugin::Request(Arc::new(RequestTerminationPlugin::from_config(config)?))),
        "csrf" => Ok(IngressPlugin::Request(Arc::new(CsrfPlugin::from_config(config)?))),
        "hmac_auth" => Ok(IngressPlugin::Request(Arc::new(HmacAuthPlugin::from_config(config)?))),
        "oauth2_introspection" => Ok(IngressPlugin::Request(Arc::new(Oauth2IntrospectionPlugin::from_config(config)?))),
        "api_metering" => Ok(IngressPlugin::Request(Arc::new(ApiMeteringPlugin::from_config(config)?))),
        "ja4_filter" => Ok(IngressPlugin::Request(Arc::new(Ja4FilterPlugin::from_config(config)?))),
        "bot_detection" => Ok(IngressPlugin::Request(Arc::new(BotDetectionPlugin::from_config(config)?))),
        other => Err(PluginError::Config(format!(
            "Unsupported ingress plugin kind '{other}' for plugin '{}'",
            config.id
        ))),
    }
}
