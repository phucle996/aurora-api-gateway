//! Egress Execution Stage Plugins (`PostResponsePlugin`).
//!
//! Evaluated on upstream responses immediately before encoding and transmitting
//! frames back to the downstream client (e.g., security response headers, compression, response body masking).
//!
//! # Execution Invariants
//! - **Response Mutability**: Plugins in this phase operate directly on outgoing [`L7Response`] headers and status.
//! - **Non-failing**: At this phase, the upstream interaction has completed. Plugins mutate headers or status in-place.

use std::sync::Arc;
use aurora_engine::L7Response;

use crate::capability::{Direction, PluginCapability, SupportedProtocols};

pub mod cors;
pub mod http_cache_store;
pub mod openai_token_quota;
pub mod response_compression;
pub mod response_header_mutation;
pub mod security_headers;

pub use cors::{CorsConfig, CorsOriginPattern, CorsResponsePlugin};
pub use http_cache_store::{HttpCacheStoreConfig, HttpCacheStorePlugin};
pub use openai_token_quota::{
    OpenAiTokenQuotaConfig, OpenAiTokenQuotaPlugin, SharedUsageArena, TokenUsage,
};
pub use response_compression::{
    CompressionAlgorithm, ResponseCompressionConfig, ResponseCompressionPlugin,
};
pub use response_header_mutation::{
    ResponseDynamicVar, ResponseHeaderMutationConfig, ResponseHeaderMutationPlugin,
    ResponseHeaderValueSpec,
};
pub use security_headers::SecurityHeadersPlugin;

pub use PostResponsePlugin as EgressPlugin;
pub use run_post_response_plugins as run_egress_plugins;

/// Contract for plugins evaluated on outgoing upstream responses.
pub trait PostResponsePlugin: Send + Sync {
    /// Unique identifier of this plugin instance.
    fn id(&self) -> &str;

    /// Evaluated on outgoing response before downstream encoding.
    ///
    /// Receives the request's lifecycle [`aurora_engine::RequestState`] and borrowed `req_headers`
    /// workspace strictly belonging to this specific in-flight request.
    fn on_response(
        &self,
        req_state: &aurora_engine::RequestState,
        req_headers: &aurora_engine::HeaderView<'_>,
        resp: &mut L7Response<'_>,
    );

    #[inline(always)]
    fn wants_response_body(
        &self,
        _req_state: &aurora_engine::RequestState,
        _req_headers: &aurora_engine::HeaderView<'_>,
        _resp: &L7Response<'_>,
        _content_length: usize,
    ) -> bool {
        false
    }

    /// Declares the reverse-permission capabilities required by this plugin.
    fn capability(&self) -> PluginCapability;

    /// Hardcoded network/application protocols supported by this plugin.
    fn supported_protocols(&self) -> SupportedProtocols;

    /// Execution direction. Always [`Direction::Response`] for egress plugins.
    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Response
    }

    /// Explicit scalar `u8` scheduling weight (`0` = hot-path only, `1..=100` = weighted daemon).
    fn task_weight(&self) -> u8;

    /// Optional `etp_id` referencing an external third-party pool in `EtpRegistry`.
    #[inline(always)]
    fn etp_id(&self) -> Option<&str> {
        None
    }

    /// Attaches the resolved [`aurora_etp::EtpInstance`] from `EtpRegistry` before
    /// `spawn_task()` runs.
    fn attach_etp(
        &self,
        _instance: &aurora_etp::EtpInstance,
    ) -> Result<(), crate::error::PluginError> {
        Ok(())
    }

    /// Spawns optional background workload directly onto `handle` (`task_weight() > 0`).
    #[inline]
    fn spawn_task(
        self: Arc<Self>,
        _handle: &crate::task::TaskHandle,
        _shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        None
    }
}

/// Executes a linear chain of egress plugins on the outgoing response
/// and batch-renders all arithmetic header mutations into `resp.headers` in a single pass.
#[inline]
pub fn run_post_response_plugins(
    chain: &[Arc<dyn PostResponsePlugin>],
    req_state: &aurora_engine::RequestState,
    req_headers: &aurora_engine::HeaderView<'_>,
    resp: &mut L7Response<'_>,
) {
    for plugin in chain {
        plugin.on_response(req_state, req_headers, resp);
    }
}

/// Compile-time registry check for plugin kinds owned by the `egress` stage.
#[inline]
pub fn owns_kind(kind: &str) -> bool {
    matches!(
        kind,
        "security_headers"
            | "cors"
            | "http_cache_store"
            | "response_header_mutation"
            | "response_compression"
            | "openai_token_quota"
    )
}

/// Sub-dispatcher: instantiates concrete [`PostResponsePlugin`] instances for this stage.
///
/// # Open-Closed Principle (OCP)
/// Adding a new egress plugin kind requires adding it to [`owns_kind`] and 1 match arm here,
/// delegating config extraction and validation to the plugin's own `from_config` implementation.
pub fn instantiate(
    config: &crate::config::PluginConfig,
) -> Result<Arc<dyn PostResponsePlugin>, crate::error::PluginError> {
    match config.kind.as_str() {
        "security_headers" => Ok(Arc::new(SecurityHeadersPlugin::from_config(config)?)),
        "cors" => Ok(Arc::new(CorsResponsePlugin::from_config(config)?)),
        "http_cache_store" => Ok(Arc::new(HttpCacheStorePlugin::from_config(config)?)),
        "response_header_mutation" => {
            Ok(Arc::new(ResponseHeaderMutationPlugin::from_config(config)?))
        }
        "response_compression" => Ok(Arc::new(ResponseCompressionPlugin::from_config(config)?)),
        "openai_token_quota" => Ok(Arc::new(OpenAiTokenQuotaPlugin::from_config(config)?)),
        other => Err(crate::error::PluginError::Config(format!(
            "Unsupported post_response plugin kind '{other}' for plugin '{}'",
            config.id
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use aurora_engine::{HeaderView, HttpVersion};

    use super::*;

    #[test]
    fn test_post_response_security_headers_injection() {
        let plugin = Arc::new(SecurityHeadersPlugin::new("sec-1"));
        let chain: Vec<Arc<dyn PostResponsePlugin>> = vec![plugin];

        let mut resp = L7Response::new(
            200,
            HttpVersion::Http11,
            HeaderView::empty(),
            Cow::Borrowed(b"{\"status\":\"ok\"}".as_slice()),
        );
        let req_state = aurora_engine::RequestState::default();
        let req_headers = HeaderView::empty();

        run_post_response_plugins(&chain, &req_state, &req_headers, &mut resp);

        assert!(resp.headers.contains_key("strict-transport-security"));
        assert_eq!(
            resp.headers.get("x-content-type-options").unwrap(),
            b"nosniff"
        );
        assert_eq!(resp.headers.get("x-frame-options").unwrap(), b"DENY");
        assert_eq!(
            resp.headers.get("referrer-policy").unwrap(),
            b"strict-origin-when-cross-origin"
        );
    }

    #[test]
    fn test_post_response_cors_injection() {
        let plugin =
            Arc::new(CorsResponsePlugin::new("cors-1", "https://app.example.com", true).unwrap());
        let chain: Vec<Arc<dyn PostResponsePlugin>> = vec![plugin];

        let mut resp = L7Response::empty(204);
        let req_state = aurora_engine::RequestState::default();
        let mut req_headers = HeaderView::empty();
        req_headers.insert("origin", b"https://app.example.com");

        run_post_response_plugins(&chain, &req_state, &req_headers, &mut resp);

        assert_eq!(
            resp.headers.get("access-control-allow-origin").unwrap(),
            b"https://app.example.com"
        );
        assert_eq!(
            resp.headers
                .get("access-control-allow-credentials")
                .unwrap(),
            b"true"
        );
        assert_eq!(resp.headers.get("vary").unwrap(), b"Origin");
    }
}
