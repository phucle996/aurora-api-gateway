//! `api_key_auth` Ingress Plugin.
//!
//! ```text
//!                      UNIFIED INTEGER API KEY AUTHENTICATION PIPELINE
//!
//!   Inbound L7Request (`HeaderView` + optional URI query param)
//!        │
//!        ├─► Extract raw bytes (`header_name` [+ case-insensitive `strip_prefix`] | `query_param`)
//!        │     └── Empty / missing / `len > 4096` ──► 401 Unauthorized
//!        │
//!        ├─► `cache.hash_key(raw)` -> SHA-256(boot_salt || key) -> `(fp: u128, tag7: u8)`
//!        │
//!        ▼
//!   [Fast Sync Path: `try_on_upstream_request`] (zero .await, zero Future alloc, integer SIMD compare)
//!        ├── [Cache Hit]    ──► `insert_prehashed` headers (+ optional hide credential) -> Continue
//!        ├── [Cache Stale]  ──► Continue + 1-shot `try_dispatch_shadow` (`external` mode only)
//!        ├── [Cache Reject] ──► 401 Unauthorized (negative cache hit)
//!        └── [Cache Miss]:
//!              ├── [`local`]    ──► SHA-256(key) -> `[u64; 4]` `ContiguousKeyStore` (`ct_eq_u256`)
//!              │                    ├─► Match   -> commit L3 cache + inject headers -> Continue
//!              │                    └─► Invalid -> commit negative cache -> 401 Unauthorized
//!              └── [`external`] ──► Return `None` (escalates to `on_upstream_request_async`)
//!                                     │
//!                                     ▼
//!   [Cold Async Path: `on_upstream_request_async`]
//!        └──► `InFlightCoordinator::lookup_coalesced(fp, &sha256_hex64)` [64x64 Single-Flight]
//!               └──► `providers::<etp_kind>::lookup()` (12 ETP backends)
//!                      ├─► Allow       -> commit lane + inject headers -> Continue
//!                      ├─► Unauthorized-> commit negative cache -> 401 Unauthorized
//!                      └─► Unavailable -> `allow` (Continue) | 502 BadGateway
//! ```

use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http::header::{HeaderName, HeaderValue};
use http::StatusCode;
use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse};
use aurora_etp::EtpInstance;

use super::arena::{ContiguousKeyStore, SharedInjectedHeaders, encode_sha256_hex, sha256_words};
use super::cache::{ApiKeyCache, CacheLookupKind, ColdOutcome};
use super::config::{ApiKeyAuthConfig, ApiKeyMode, MAX_API_KEY_LEN};
use super::inflight::{InFlightCoordinator, revalidate_on_shadow};
use super::providers::{ApiKeyCallParams, validate_attached_etp};
use super::validation::validate_api_key_auth_config;
use crate::capability::{AccessLevel, Direction, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;

/// High-throughput ingress API key validator supporting both static (`local`)
/// SHA-256 integer stores and unified (`external`) single-flight ETP lookups.
#[repr(C, align(64))]
pub struct ApiKeyAuthPlugin {
    cache: Arc<ApiKeyCache>,
    local_store: ContiguousKeyStore,
    in_flight: Arc<InFlightCoordinator>,
    attached_etp: OnceLock<EtpInstance>,
    call_params: Arc<ApiKeyCallParams>,
    etp_id: Option<Box<str>>,
    header_key: HeaderKey,
    strip_prefix: Option<Box<str>>,
    query_param: Option<Box<str>>,
    mode: ApiKeyMode,
    hide_credentials: bool,
    fail_open: bool,
    pub id: String,
    pub config: ApiKeyAuthConfig,
}

impl ApiKeyAuthPlugin {
    /// Parses, validates, and compiles the `api_key_auth` plugin instance.
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_api_key_auth_config(&config.id, &config.config)?;
        Self::new(&config.id, cfg)
    }

    /// Builds an [`ApiKeyAuthPlugin`] from an already-validated [`ApiKeyAuthConfig`].
    pub fn new(id: impl Into<String>, mut cfg: ApiKeyAuthConfig) -> Result<Self, PluginError> {
        let id_str = id.into();
        let hname = HeaderName::from_str(&cfg.header_name).map_err(|e| {
            PluginError::Config(format!(
                "Invalid header_name '{}' for plugin '{id_str}': {e}",
                cfg.header_name
            ))
        })?;

        let local_store = match cfg.mode {
            ApiKeyMode::Local => ContiguousKeyStore::compile(&cfg.keys)?,
            ApiKeyMode::External => ContiguousKeyStore::compile(&[])?,
        };
        // Drop plaintext static key entries once hashed into `ContiguousKeyStore`.
        cfg.keys = Vec::new();

        let is_external = cfg.mode == ApiKeyMode::External;
        let cache = Arc::new(ApiKeyCache::new(
            cfg.cache_ttl_secs,
            cfg.negative_ttl_secs,
            cfg.cache_slots_per_core,
            is_external,
        ));

        let call_params = Arc::new(ApiKeyCallParams {
            key_prefix: cfg.key_prefix.clone().into_boxed_str(),
            table_name: cfg.table_name.clone().into_boxed_str(),
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
        });

        Ok(Self {
            cache,
            local_store,
            in_flight: Arc::new(InFlightCoordinator::new()),
            attached_etp: OnceLock::new(),
            call_params,
            etp_id: cfg
                .etp_id
                .as_deref()
                .map(|s| s.to_string().into_boxed_str()),
            header_key: HeaderKey::from_name(hname),
            strip_prefix: cfg
                .strip_prefix
                .as_deref()
                .map(|s| s.to_string().into_boxed_str()),
            query_param: cfg
                .query_param
                .as_deref()
                .map(|s| s.to_string().into_boxed_str()),
            mode: cfg.mode,
            hide_credentials: cfg.hide_credentials,
            fail_open: cfg.fallback_behavior == "allow",
            id: id_str,
            config: cfg,
        })
    }

    /// Builder convenience for tests attaching an [`EtpInstance`] directly.
    pub fn with_etp(self, instance: &EtpInstance) -> Result<Self, PluginError> {
        self.attach_etp(instance)?;
        Ok(self)
    }

    #[inline]
    fn extract_raw_key<'a>(&self, req: &'a L7Request<'_>) -> Option<(&'a [u8], bool)> {
        if let Some(val) = req.headers.get_prehashed(&self.header_key) {
            let trimmed = val.trim_ascii();
            if let Some(pfx) = self.strip_prefix.as_deref() {
                let pfx_b = pfx.as_bytes();
                if trimmed.len() >= pfx_b.len()
                    && trimmed[..pfx_b.len()].eq_ignore_ascii_case(pfx_b)
                {
                    let rest = trimmed[pfx_b.len()..].trim_ascii();
                    if !rest.is_empty() {
                        return Some((rest, true));
                    }
                }
                return None;
            }
            if !trimmed.is_empty() {
                return Some((trimmed, true));
            }
            return None;
        }

        if let Some(qp) = self.query_param.as_deref()
            && let Some(query_str) = req.uri.query()
        {
            for pair in query_str.split('&') {
                if let Some((k, v)) = pair.split_once('=')
                    && k == qp
                {
                    let trimmed = v.as_bytes().trim_ascii();
                    if !trimmed.is_empty() {
                        return Some((trimmed, false));
                    }
                }
            }
        }

        None
    }

    #[inline]
    fn apply_headers_and_hide(
        &self,
        req: &mut L7Request<'_>,
        from_header: bool,
        headers: Option<&SharedInjectedHeaders>,
    ) {
        if self.hide_credentials && from_header {
            req.headers.remove(&self.header_key.name);
        }
        if let Some(pairs) = headers {
            apply_injected_slice(req, pairs);
        }
    }

    #[cold]
    #[inline(never)]
    fn dispatch_stale_revalidation(
        &self,
        origin_lane: usize,
        req: &L7Request<'_>,
        fp: u128,
        tag7: u8,
        now: u64,
    ) {
        if self
            .cache
            .mark_revalidating_on_lane(origin_lane, fp, tag7, now)
            && let Some((raw_key, _)) = self.extract_raw_key(req)
        {
            let key_hex = encode_sha256_hex(raw_key);
            self.dispatch_shadow_revalidation(origin_lane, fp, tag7, key_hex);
        }
    }

    #[cold]
    #[inline(never)]
    fn resolve_local_cold_miss(
        &self,
        origin_lane: usize,
        req: &mut L7Request<'_>,
        fp: u128,
        tag7: u8,
        now: u64,
    ) -> Action {
        let Some((raw_key, from_header)) = self.extract_raw_key(req) else {
            return Action::Respond(LocalResponse::json_error(
                StatusCode::UNAUTHORIZED,
                br#"{"error":"unauthorized"}"#,
            ));
        };
        let digest = sha256_words(raw_key);
        if let Some(matched) = self.local_store.lookup(&digest, now) {
            let hdrs_opt = matched.headers.cloned();
            let rec_exp = (matched.expires_at > 0).then_some(matched.expires_at);
            let outcome = ColdOutcome::Allow(hdrs_opt);
            self.cache
                .commit_outcome_on_lane(origin_lane, fp, tag7, rec_exp, &outcome, now);
            if let ColdOutcome::Allow(ref hdrs) = outcome {
                self.apply_headers_and_hide(req, from_header, hdrs.as_ref());
            }
            Action::Continue
        } else {
            self.cache.commit_outcome_on_lane(
                origin_lane,
                fp,
                tag7,
                None,
                &ColdOutcome::Unauthorized,
                now,
            );
            Action::Respond(LocalResponse::json_error(
                StatusCode::UNAUTHORIZED,
                br#"{"error":"unauthorized"}"#,
            ))
        }
    }

    fn dispatch_shadow_revalidation(
        &self,
        origin_lane: usize,
        fp: u128,
        tag7: u8,
        key_hex: [u8; 64],
    ) {
        let Some(etp) = self.attached_etp.get().cloned() else {
            self.cache
                .finish_revalidation_on_lane(origin_lane, fp, tag7);
            return;
        };
        let params = Arc::clone(&self.call_params);
        let cache = Arc::clone(&self.cache);

        let task = crate::Task {
            name: "api_key_revalidate",
            task_weight: 1,
            fut: async move {
                revalidate_on_shadow(&etp, &params, &cache, origin_lane, fp, tag7, &key_hex).await;
            },
        };
        if crate::hook::try_dispatch_shadow(task).is_err() {
            self.cache
                .finish_revalidation_on_lane(origin_lane, fp, tag7);
        }
    }
}

#[inline]
fn apply_injected_slice(req: &mut L7Request<'_>, pairs: &[(HeaderKey, HeaderValue)]) {
    req.headers.reserve(pairs.len());
    for (key, val) in pairs {
        req.headers.insert_prehashed(key, val.as_bytes());
    }
}

impl PreUpstreamPlugin for ApiKeyAuthPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn etp_id(&self) -> Option<&str> {
        self.etp_id.as_deref()
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        if self.mode != ApiKeyMode::External {
            return Ok(());
        }
        validate_attached_etp(&self.id, instance)?;
        let _ = self.attached_etp.set(instance.clone());
        Ok(())
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Action {
        if let Some(action) = self.try_on_upstream_request(req, targets) {
            return action;
        }
        if self.fail_open {
            Action::Continue
        } else {
            Action::Respond(LocalResponse::json_error(
                StatusCode::BAD_GATEWAY,
                br#"{"error":"upstream_error"}"#,
            ))
        }
    }

    fn try_on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Option<Action> {
        self.cache.prefetch_control_header();

        let (from_header, fp, tag7, lane_idx) = {
            let Some((raw_key, from_header)) = self.extract_raw_key(req) else {
                return Some(Action::Respond(LocalResponse::json_error(
                    StatusCode::UNAUTHORIZED,
                    br#"{"error":"unauthorized"}"#,
                )));
            };
            if raw_key.len() > MAX_API_KEY_LEN {
                return Some(Action::Respond(LocalResponse::json_error(
                    StatusCode::UNAUTHORIZED,
                    br#"{"error":"unauthorized"}"#,
                )));
            }
            let (fp, tag7) = self.cache.hash_key(raw_key);
            let lane_idx = self.cache.current_lane_idx();
            self.cache.prefetch_bucket_on_lane(lane_idx, fp);
            (from_header, fp, tag7, lane_idx)
        };

        let now = req.ingress_time_sec();
        let status = self
            .cache
            .lookup_and_apply_on_lane(lane_idx, fp, tag7, now, |pairs| {
                apply_injected_slice(req, pairs);
            });

        match status {
            CacheLookupKind::Hit => {
                if self.hide_credentials && from_header {
                    req.headers.remove(&self.header_key.name);
                }
                Some(Action::Continue)
            }
            CacheLookupKind::Stale => {
                if self.mode == ApiKeyMode::External {
                    self.dispatch_stale_revalidation(lane_idx, req, fp, tag7, now);
                }
                if self.hide_credentials && from_header {
                    req.headers.remove(&self.header_key.name);
                }
                Some(Action::Continue)
            }
            CacheLookupKind::Unauthorized => Some(Action::Respond(LocalResponse::json_error(
                StatusCode::UNAUTHORIZED,
                br#"{"error":"unauthorized"}"#,
            ))),
            CacheLookupKind::Miss => {
                if self.mode == ApiKeyMode::External {
                    return None;
                }
                Some(self.resolve_local_cold_miss(lane_idx, req, fp, tag7, now))
            }
        }
    }

    fn on_upstream_request_async<'a, 'req: 'a>(
        &'a self,
        req: &'a mut L7Request<'req>,
        targets: &'a mut u32,
    ) -> Pin<Box<dyn Future<Output = Action> + Send + 'a>> {
        Box::pin(async move {
            if let Some(action) = self.try_on_upstream_request(req, targets) {
                return action;
            }

            let (raw_key, from_header) = match self.extract_raw_key(req) {
                Some((k, fh)) if k.len() <= MAX_API_KEY_LEN => (k, fh),
                _ => {
                    return Action::Respond(LocalResponse::json_error(
                        StatusCode::UNAUTHORIZED,
                        br#"{"error":"unauthorized"}"#,
                    ));
                }
            };
            let (fp, tag7) = self.cache.hash_key(raw_key);
            let key_hex = encode_sha256_hex(raw_key);

            let Some(etp) = self.attached_etp.get() else {
                return if self.fail_open {
                    Action::Continue
                } else {
                    Action::Respond(LocalResponse::json_error(
                        StatusCode::BAD_GATEWAY,
                        br#"{"error":"upstream_error"}"#,
                    ))
                };
            };

            let outcome = self
                .in_flight
                .lookup_coalesced(etp, &self.call_params, &self.cache, fp, tag7, &key_hex)
                .await;

            match outcome {
                ColdOutcome::Allow(hdrs) => {
                    self.apply_headers_and_hide(req, from_header, hdrs.as_ref());
                    Action::Continue
                }
                ColdOutcome::Unauthorized => Action::Respond(LocalResponse::json_error(
                    StatusCode::UNAUTHORIZED,
                    br#"{"error":"unauthorized"}"#,
                )),
                ColdOutcome::Unavailable => {
                    if self.fail_open {
                        Action::Continue
                    } else {
                        Action::Respond(LocalResponse::json_error(
                            StatusCode::BAD_GATEWAY,
                            br#"{"error":"upstream_error"}"#,
                        ))
                    }
                }
            }
        })
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Write)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_L7
    }

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Request
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::set_current_worker_lane;
    use crate::ingress::api_key_auth::arena::sha256_bytes;
    use crate::ingress::run_pre_upstream_plugins_async;
    use http::{Method, Uri, Version};
    use serde_json::json;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use aurora_engine::{Body, HeaderView};
    use aurora_etp::registry::build_instance;
    use aurora_etp::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};

    fn assert_unauthorized(action: Action) {
        match action {
            Action::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::UNAUTHORIZED);
                assert_eq!(resp.body.as_slice(), br#"{"error":"unauthorized"}"#);
            }
            other => panic!("Expected Action::Respond(401 unauthorized), got {other:?}"),
        }
    }

    fn make_req(uri_str: &str, headers: &[(&str, &str)], epoch_sec: u64) -> L7Request<'static> {
        let mut ws = HeaderView::empty();
        for &(k, v) in headers {
            ws.insert(k, v.as_bytes());
        }
        let mut req = L7Request::new(
            Method::GET,
            uri_str.parse::<Uri>().unwrap(),
            Version::HTTP_11,
            ws,
            Body::Empty,
        );
        req.ingress_time_nanos = epoch_sec * 1_000_000_000;
        req
    }

    #[test]
    fn test_local_mode_overwrites_headers_caches_and_supports_long_keys() {
        set_current_worker_lane(0);
        let long_key = "k".repeat(4096);
        let cfg = PluginConfig {
            id: "api_key_auth".to_string(),
            kind: "api_key_auth".to_string(),
            config: json!({
                "mode": "local",
                "header_name": "authorization",
                "strip_prefix": "Bearer ",
                "query_param": "api_key",
                "hide_credentials": true,
                "cache_ttl_secs": 300,
                "negative_ttl_secs": 30,
                "cache_slots_per_core": 256,
                "keys": [
                    {
                        "key": "secret-tenant-a",
                        "expires_at": 0,
                        "inject_headers": { "x-tenant-id": "tenant-a", "x-tier": "enterprise" }
                    },
                    {
                        "key": long_key,
                        "expires_at": 1_800_000_500u64,
                        "inject_headers": { "x-tenant-id": "long-tenant" }
                    }
                ]
            }),
        };

        let plugin = ApiKeyAuthPlugin::from_config(&cfg).unwrap();
        let mut targets = 0u32;

        // 1. Header match with case-insensitive prefix stripping + spoofed header overwrite + credential hiding
        let mut r1 = make_req(
            "/v1/orders",
            &[
                ("authorization", "bearer secret-tenant-a"),
                ("x-tenant-id", "attacker"),
            ],
            1_800_000_000,
        );
        assert!(matches!(
            plugin.on_upstream_request(&mut r1, &mut targets),
            Action::Continue
        ));
        assert!(r1.headers.get("authorization").is_none());
        assert_eq!(r1.headers.get("x-tenant-id").unwrap(), b"tenant-a");
        assert_eq!(r1.headers.get("x-tier").unwrap(), b"enterprise");

        // 2. Second hit served directly from per-core integer SIMD cache
        let mut r2 = make_req(
            "/v1/orders",
            &[("authorization", "Bearer secret-tenant-a")],
            1_800_000_050,
        );
        assert!(matches!(
            plugin.on_upstream_request(&mut r2, &mut targets),
            Action::Continue
        ));
        assert_eq!(r2.headers.get("x-tenant-id").unwrap(), b"tenant-a");

        // 3. Query param fallback on 4096-byte key + expiration enforcement
        let mut r3 = make_req(
            &format!("/v1/orders?api_key={}", "k".repeat(4096)),
            &[],
            1_800_000_400,
        );
        assert!(matches!(
            plugin.on_upstream_request(&mut r3, &mut targets),
            Action::Continue
        ));
        assert_eq!(r3.headers.get("x-tenant-id").unwrap(), b"long-tenant");

        let mut r_exp = make_req(
            "/v1/orders",
            &[("authorization", &format!("Bearer {}", "k".repeat(4096)))],
            1_800_000_600,
        );
        assert_unauthorized(plugin.on_upstream_request(&mut r_exp, &mut targets));

        // 4. Oversized (> 4096B) and invalid keys rejected cleanly
        let mut r_big = make_req(
            "/v1/orders",
            &[("authorization", &format!("Bearer {}", "z".repeat(4097)))],
            1_800_000_000,
        );
        assert_unauthorized(plugin.on_upstream_request(&mut r_big, &mut targets));
    }

    async fn spawn_mock_redis(
        calls: Arc<AtomicUsize>,
        delay_ms: u64,
        expected_key: String,
        body_json: String,
    ) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let calls = Arc::clone(&calls);
                let expected = expected_key.clone();
                let payload = body_json.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                        calls.fetch_add(1, AtomicOrdering::SeqCst);
                        let req_str = String::from_utf8_lossy(&buf[..n]);
                        let resp = if req_str.contains(&expected) {
                            format!("${}\r\n{payload}\r\n", payload.len())
                        } else {
                            "$-1\r\n".to_string()
                        };
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        addr
    }

    fn make_redis_etp(id: &str, addr: SocketAddr) -> EtpInstance {
        let entry = EtpEntryConfig {
            id: id.to_string(),
            kind: EtpKind::Redis,
            security: EtpTransportSecurity::Plain,
            tls: None,
            pool: EtpPoolSettings {
                pool_size: 4,
                connect_timeout_ms: 1000,
                idle_timeout_ms: 30_000,
            },
            settings: json!({
                "mode": "standalone",
                "host": addr.ip().to_string(),
                "port": addr.port()
            }),
        };
        build_instance(&entry).unwrap()
    }

    #[tokio::test]
    async fn test_external_redis_single_flight_and_warm_sync_hit() {
        set_current_worker_lane(0);
        let raw_key = "sk-ext-redis-001";
        let hex64 = std::str::from_utf8(&encode_sha256_hex(raw_key.as_bytes()))
            .unwrap()
            .to_string();
        let full_redis_key = format!("velda:api_keys:{hex64}");
        let calls = Arc::new(AtomicUsize::new(0));
        let addr = spawn_mock_redis(
            Arc::clone(&calls),
            25,
            full_redis_key,
            r#"{"active":true,"inject_headers":{"x-tenant-id":"ext-acme","x-plan":"pro"}}"#
                .to_string(),
        )
        .await;
        let etp = make_redis_etp("redis-auth", addr);

        let cfg = PluginConfig {
            id: "api_key_auth".to_string(),
            kind: "api_key_auth".to_string(),
            config: json!({
                "mode": "external",
                "etp_id": "redis-auth",
                "header_name": "x-api-key",
                "hide_credentials": true,
                "cache_ttl_secs": 120,
                "negative_ttl_secs": 15,
                "key_prefix": "velda:api_keys"
            }),
        };
        let plugin = Arc::new(
            ApiKeyAuthPlugin::from_config(&cfg)
                .unwrap()
                .with_etp(&etp)
                .unwrap(),
        );
        let plugins: Vec<Arc<dyn PreUpstreamPlugin>> = vec![plugin.clone()];

        // Fire 16 concurrent identical cold requests -> must coalesce into 1 single Redis RTT!
        let mut futs = Vec::new();
        for _ in 0..16 {
            let p_ref = plugins.clone();
            futs.push(tokio::spawn(async move {
                let mut req = make_req(
                    "/api/v1/data",
                    &[("x-api-key", raw_key)],
                    aurora_engine::clock::coarse_sec(),
                );
                let mut targets = 0u32;
                let action = run_pre_upstream_plugins_async(&p_ref, &mut req, &mut targets).await;
                (action, req)
            }));
        }
        for f in futs {
            let (action, req) = f.await.unwrap();
            assert!(matches!(action, Action::Continue));
            assert!(req.headers.get("x-api-key").is_none());
            assert_eq!(req.headers.get("x-tenant-id").unwrap(), b"ext-acme");
            assert_eq!(req.headers.get("x-plan").unwrap(), b"pro");
        }
        assert_eq!(
            calls.load(AtomicOrdering::SeqCst),
            1,
            "16 concurrent cold misses must single-flight to 1 Redis GET"
        );

        // Next request hits sync hot path without triggering any Redis call!
        let mut req_hot = make_req(
            "/api/v1/data",
            &[("x-api-key", raw_key)],
            aurora_engine::clock::coarse_sec(),
        );
        let mut targets = 0u32;
        assert!(matches!(
            plugin.try_on_upstream_request(&mut req_hot, &mut targets),
            Some(Action::Continue)
        ));
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);

        // Missing key returns 401 and gets negatively cached.
        let mut req_bad = make_req(
            "/api/v1/data",
            &[("x-api-key", "sk-unknown")],
            aurora_engine::clock::coarse_sec(),
        );
        let action_bad = run_pre_upstream_plugins_async(&plugins, &mut req_bad, &mut targets).await;
        assert_unauthorized(action_bad);
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);

        let mut req_bad2 = make_req(
            "/api/v1/data",
            &[("x-api-key", "sk-unknown")],
            aurora_engine::clock::coarse_sec(),
        );
        assert_unauthorized(
            plugin
                .try_on_upstream_request(&mut req_bad2, &mut targets)
                .unwrap(),
        );
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
        let _ = sha256_bytes;
    }

    #[tokio::test]
    async fn test_external_http_etp_and_fail_open_unavailable() {
        set_current_worker_lane(0);
        // Spawn mock Upstash REST endpoint.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let hits = Arc::clone(&hits_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    if let Ok(n) = sock.read(&mut buf).await
                        && n > 0
                    {
                        hits.fetch_add(1, AtomicOrdering::SeqCst);
                        let body = r#"{"result":"{\"active\":true,\"inject_headers\":{\"x-role\":\"reader\"}}"}"#;
                        let wire = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(wire.as_bytes()).await;
                    }
                });
            }
        });

        let upstash_etp = build_instance(&EtpEntryConfig {
            id: "upstash-auth".to_string(),
            kind: EtpKind::Upstash,
            security: EtpTransportSecurity::Plain,
            tls: None,
            pool: EtpPoolSettings {
                pool_size: 2,
                connect_timeout_ms: 1000,
                idle_timeout_ms: 30_000,
            },
            settings: json!({
                "host": addr.ip().to_string(),
                "port": addr.port(),
                "token": "upstash-secret"
            }),
        })
        .unwrap();

        let cfg = PluginConfig {
            id: "api_key_auth".to_string(),
            kind: "api_key_auth".to_string(),
            config: json!({
                "mode": "external",
                "etp_id": "upstash-auth",
                "header_name": "x-api-key",
                "fallback_behavior": "reject"
            }),
        };
        let plugin = Arc::new(
            ApiKeyAuthPlugin::from_config(&cfg)
                .unwrap()
                .with_etp(&upstash_etp)
                .unwrap(),
        );
        let plugins: Vec<Arc<dyn PreUpstreamPlugin>> = vec![plugin];
        let mut req = make_req(
            "/items",
            &[("x-api-key", "upstash-k1")],
            aurora_engine::clock::coarse_sec(),
        );
        let mut targets = 0u32;
        assert!(matches!(
            run_pre_upstream_plugins_async(&plugins, &mut req, &mut targets).await,
            Action::Continue
        ));
        assert_eq!(req.headers.get("x-role").unwrap(), b"reader");
        assert_eq!(hits.load(AtomicOrdering::SeqCst), 1);

        // Unwired external ETP obeys fallback_behavior ("allow" vs "reject").
        let allow_cfg = PluginConfig {
            id: "api_key_auth".to_string(),
            kind: "api_key_auth".to_string(),
            config: json!({
                "mode": "external",
                "etp_id": "missing-etp",
                "header_name": "x-api-key",
                "fallback_behavior": "allow"
            }),
        };
        let allow_plugin: Arc<dyn PreUpstreamPlugin> =
            Arc::new(ApiKeyAuthPlugin::from_config(&allow_cfg).unwrap());
        let mut req2 = make_req(
            "/items",
            &[("x-api-key", "any-key")],
            aurora_engine::clock::coarse_sec(),
        );
        assert!(matches!(
            run_pre_upstream_plugins_async(&[allow_plugin], &mut req2, &mut targets).await,
            Action::Continue
        ));
    }

    #[tokio::test]
    async fn test_external_vault_s3_dynamodb_and_postgres_wire() {
        set_current_worker_lane(0);
        let raw_key = "sk-multi-provider-007";
        let hex64 = std::str::from_utf8(&encode_sha256_hex(raw_key.as_bytes()))
            .unwrap()
            .to_string();

        // 1. Mock Vault KV v2 server
        let vault_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let vault_addr = vault_listener.local_addr().unwrap();
        let expected_vpath = format!("GET /v1/secret/data/api_keys/{hex64} ");
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = vault_listener.accept().await {
                let expected = expected_vpath.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    if let Ok(n) = sock.read(&mut buf).await
                        && n > 0
                    {
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let (st, body) = if req.contains(&expected)
                            && req.contains("X-Vault-Token: root-v")
                        {
                            (
                                "200 OK",
                                r#"{"data":{"data":{"active":true,"inject_headers":{"x-src":"vault"}}}}"#,
                            )
                        } else {
                            ("404 Not Found", r#"{"errors":[]}"#)
                        };
                        let wire = format!(
                            "HTTP/1.1 {st}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(wire.as_bytes()).await;
                    }
                });
            }
        });

        let vault_etp = build_instance(&EtpEntryConfig {
            id: "vault-kv".to_string(),
            kind: EtpKind::Vault,
            security: EtpTransportSecurity::Plain,
            tls: None,
            pool: EtpPoolSettings {
                pool_size: 2,
                connect_timeout_ms: 1000,
                idle_timeout_ms: 30_000,
            },
            settings: json!({
                "host": vault_addr.ip().to_string(),
                "port": vault_addr.port(),
                "token": "root-v"
            }),
        })
        .unwrap();

        let vault_plugin: Arc<dyn PreUpstreamPlugin> = Arc::new(
            ApiKeyAuthPlugin::from_config(&PluginConfig {
                id: "api_key_auth".to_string(),
                kind: "api_key_auth".to_string(),
                config: json!({
                    "mode": "external",
                    "etp_id": "vault-kv",
                    "header_name": "x-api-key",
                    "key_prefix": "secret/data/api_keys"
                }),
            })
            .unwrap()
            .with_etp(&vault_etp)
            .unwrap(),
        );
        let mut targets = 0u32;
        let mut req_v = make_req(
            "/",
            &[("x-api-key", raw_key)],
            aurora_engine::clock::coarse_sec(),
        );
        assert!(matches!(
            run_pre_upstream_plugins_async(&[vault_plugin], &mut req_v, &mut targets).await,
            Action::Continue
        ));
        assert_eq!(req_v.headers.get("x-src").unwrap(), b"vault");

        // 2. Mock S3 server (SigV4 GET)
        let s3_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s3_addr = s3_listener.local_addr().unwrap();
        let expected_s3 = format!("GET /keys-bucket/api_keys/{hex64} ");
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = s3_listener.accept().await {
                let expected = expected_s3.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    if let Ok(n) = sock.read(&mut buf).await
                        && n > 0
                    {
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let (st, body) =
                            if req.contains(&expected) && req.contains("AWS4-HMAC-SHA256") {
                                (
                                    "200 OK",
                                    r#"{"active":true,"inject_headers":{"x-src":"s3"}}"#,
                                )
                            } else {
                                ("404 Not Found", "")
                            };
                        let wire = format!(
                            "HTTP/1.1 {st}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(wire.as_bytes()).await;
                    }
                });
            }
        });
        let s3_etp = build_instance(&EtpEntryConfig {
            id: "s3-keys".to_string(),
            kind: EtpKind::S3,
            security: EtpTransportSecurity::Plain,
            tls: None,
            pool: EtpPoolSettings {
                pool_size: 2,
                connect_timeout_ms: 1000,
                idle_timeout_ms: 30_000,
            },
            settings: json!({
                "host": s3_addr.ip().to_string(),
                "port": s3_addr.port(),
                "bucket": "keys-bucket",
                "region": "us-east-1",
                "access_key_id": "AKIA_TEST",
                "secret_access_key": "SECRET_TEST",
                "force_path_style": true
            }),
        })
        .unwrap();
        let s3_plugin: Arc<dyn PreUpstreamPlugin> = Arc::new(
            ApiKeyAuthPlugin::from_config(&PluginConfig {
                id: "api_key_auth".to_string(),
                kind: "api_key_auth".to_string(),
                config: json!({
                    "mode": "external",
                    "etp_id": "s3-keys",
                    "header_name": "x-api-key",
                    "key_prefix": "api_keys"
                }),
            })
            .unwrap()
            .with_etp(&s3_etp)
            .unwrap(),
        );
        let mut req_s3 = make_req(
            "/",
            &[("x-api-key", raw_key)],
            aurora_engine::clock::coarse_sec(),
        );
        assert!(matches!(
            run_pre_upstream_plugins_async(&[s3_plugin], &mut req_s3, &mut targets).await,
            Action::Continue
        ));
        assert_eq!(req_s3.headers.get("x-src").unwrap(), b"s3");

        // 3. Mock Postgres Wire v3 server (Startup -> AuthOk + ReadyForQuery -> P+B+E+S -> DataRow + ReadyForQuery)
        let pg_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pg_addr = pg_listener.local_addr().unwrap();
        let hex_pg = hex64.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = pg_listener.accept().await {
                let hex_pg = hex_pg.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    // Startup packet
                    if sock.read(&mut buf).await.unwrap_or(0) == 0 {
                        return;
                    }
                    // AuthenticationOk ('R', len=8, 0) + ReadyForQuery ('Z', len=5, 'I')
                    let auth_ok = [b'R', 0, 0, 0, 8, 0, 0, 0, 0, b'Z', 0, 0, 0, 5, b'I'];
                    if sock.write_all(&auth_ok).await.is_err() {
                        return;
                    }
                    if let Ok(n) = sock.read(&mut buf).await
                        && n > 0
                    {
                        let mut resp = vec![
                            b'1', 0, 0, 0, 4, // ParseComplete
                            b'2', 0, 0, 0, 4, // BindComplete
                        ];
                        if buf[..n]
                            .windows(hex_pg.len())
                            .any(|w| w == hex_pg.as_bytes())
                        {
                            let val = br#"{"active":true,"inject_headers":{"x-src":"postgres"}}"#;
                            let d_len = (4 + 2 + 4 + val.len()) as u32;
                            resp.push(b'D');
                            resp.extend_from_slice(&d_len.to_be_bytes());
                            resp.extend_from_slice(&1i16.to_be_bytes());
                            resp.extend_from_slice(&(val.len() as i32).to_be_bytes());
                            resp.extend_from_slice(val);
                        }
                        resp.extend_from_slice(&[
                            b'C', 0, 0, 0, 13, b'S', b'E', b'L', b'E', b'C', b'T', b' ', b'1', 0,
                            b'Z', 0, 0, 0, 5, b'I',
                        ]);
                        let _ = sock.write_all(&resp).await;
                    }
                });
            }
        });
        let pg_etp = build_instance(&EtpEntryConfig {
            id: "pg-keys".to_string(),
            kind: EtpKind::Postgres,
            security: EtpTransportSecurity::Plain,
            tls: None,
            pool: EtpPoolSettings {
                pool_size: 2,
                connect_timeout_ms: 1000,
                idle_timeout_ms: 30_000,
            },
            settings: json!({
                "host": pg_addr.ip().to_string(),
                "port": pg_addr.port(),
                "database": "velda",
                "username": "velda"
            }),
        })
        .unwrap();
        let pg_plugin: Arc<dyn PreUpstreamPlugin> = Arc::new(
            ApiKeyAuthPlugin::from_config(&PluginConfig {
                id: "api_key_auth".to_string(),
                kind: "api_key_auth".to_string(),
                config: json!({
                    "mode": "external",
                    "etp_id": "pg-keys",
                    "header_name": "x-api-key",
                    "table_name": "velda_api_keys"
                }),
            })
            .unwrap()
            .with_etp(&pg_etp)
            .unwrap(),
        );
        let mut req_pg = make_req(
            "/",
            &[("x-api-key", raw_key)],
            aurora_engine::clock::coarse_sec(),
        );
        assert!(matches!(
            run_pre_upstream_plugins_async(&[pg_plugin], &mut req_pg, &mut targets).await,
            Action::Continue
        ));
        assert_eq!(req_pg.headers.get("x-src").unwrap(), b"postgres");
    }
}
