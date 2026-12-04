pub mod key;
pub mod providers;
pub mod quota;
pub mod store;
pub mod sync;

use std::sync::{Arc, OnceLock};

use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse};
use aurora_etp::EtpInstance;
use serde::{Deserialize, Serialize};

use crate::background::BackgroundScope;
use crate::capability::{AccessLevel, Direction, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;
use crate::ingress::rate_limit::key::{
    CompiledKeyExtractor, deterministic_cluster_salt, plugin_id_hash,
};
use crate::ingress::rate_limit::providers::validate_etp_instance;
use crate::ingress::rate_limit::store::{
    RateLimitStore, SOT_HEALTH_FAIL_CLOSED, SOT_HEALTH_FAIL_OPEN,
};
use crate::ingress::rate_limit::sync::run_sot_sync_loop;

pub use key::CompiledKeyExtractor as RateLimitKeyExtractor;
pub use store::{
    DirtyKeyDelta, ReconciledClusterTotal, SharedRateLimitPool, global_rate_limit_pool,
    init_global_rate_limit_pool,
};

pub const MAX_ALLOWED_ENTRIES: usize = 4_194_304;

const HDR_LIMIT: HeaderKey = HeaderKey::from_static("x-ratelimit-limit");
const HDR_RETRY_AFTER: HeaderKey = HeaderKey::from_static("retry-after");
const RATE_LIMITED_BODY: &[u8] = br#"{"error":"rate_limited"}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitAlgorithm {
    #[default]
    TokenBucket,
    SlidingWindow,
    FixedWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStrategy {
    ClientIp,
    Header,
    Route,
    #[default]
    Priority,
    Composite,
    Hierarchical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackBehavior {
    #[default]
    Memory,
    Allow,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitConfig {
    #[serde(default)]
    pub algorithm: RateLimitAlgorithm,
    #[serde(default)]
    pub etp_id: Option<String>,
    #[serde(default)]
    pub etp_kind: Option<String>,
    #[serde(default = "default_rate_per_second")]
    pub rate_per_second: u64,
    #[serde(default = "default_burst_capacity")]
    pub burst_capacity: u64,
    #[serde(default = "default_overdraft_percent")]
    pub overdraft_percent: u8,
    #[serde(default)]
    pub key_strategy: KeyStrategy,
    #[serde(default)]
    pub key_headers: Vec<String>,
    #[serde(default)]
    pub fallback_behavior: FallbackBehavior,
    #[serde(default = "default_key_prefix")]
    pub key_prefix: String,
    #[serde(default = "default_sync_interval_ms")]
    pub sync_interval_ms: u64,
    #[serde(default = "default_max_entries")]
    pub max_entries: usize,
    #[serde(default = "default_task_weight")]
    pub task_weight: u32,
}

fn default_rate_per_second() -> u64 {
    1000
}

fn default_burst_capacity() -> u64 {
    1000
}

fn default_overdraft_percent() -> u8 {
    5
}

fn default_key_prefix() -> String {
    "velda:rl:".to_string()
}

fn default_sync_interval_ms() -> u64 {
    200
}

fn default_max_entries() -> usize {
    65_536
}

fn default_task_weight() -> u32 {
    20
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            algorithm: RateLimitAlgorithm::TokenBucket,
            etp_id: None,
            etp_kind: None,
            rate_per_second: default_rate_per_second(),
            burst_capacity: default_burst_capacity(),
            overdraft_percent: default_overdraft_percent(),
            key_strategy: KeyStrategy::Priority,
            key_headers: Vec::new(),
            fallback_behavior: FallbackBehavior::Memory,
            key_prefix: default_key_prefix(),
            sync_interval_ms: default_sync_interval_ms(),
            max_entries: default_max_entries(),
            task_weight: default_task_weight(),
        }
    }
}

pub fn validate_rate_limit_config(raw: &serde_json::Value) -> Result<RateLimitConfig, PluginError> {
    let mut cfg: RateLimitConfig = serde_json::from_value(raw.clone())
        .map_err(|e| PluginError::Config(format!("Invalid rate_limit config: {e}")))?;

    if cfg.rate_per_second == 0 {
        return Err(PluginError::Config(
            "rate_limit 'rate_per_second' must be >= 1".to_string(),
        ));
    }
    if cfg.burst_capacity == 0 {
        return Err(PluginError::Config(
            "rate_limit 'burst_capacity' must be >= 1".to_string(),
        ));
    }
    if cfg.overdraft_percent > 100 {
        return Err(PluginError::Config(format!(
            "rate_limit 'overdraft_percent' ({}) must be in 0..=100",
            cfg.overdraft_percent
        )));
    }
    if !(10..=60_000).contains(&cfg.sync_interval_ms) {
        return Err(PluginError::Config(format!(
            "rate_limit 'sync_interval_ms' ({}) must be in 10..=60000",
            cfg.sync_interval_ms
        )));
    }
    if cfg.max_entries < 64 || cfg.max_entries > MAX_ALLOWED_ENTRIES {
        return Err(PluginError::Config(format!(
            "rate_limit 'max_entries' ({}) must be in 64..={MAX_ALLOWED_ENTRIES}",
            cfg.max_entries
        )));
    }

    if let Some(ref etp_id) = cfg.etp_id {
        let trimmed = etp_id.trim();
        if trimmed.is_empty() {
            return Err(PluginError::Config(
                "rate_limit 'etp_id' cannot be blank when specified; omit or set null for local-only mode".to_string(),
            ));
        }
        cfg.etp_id = Some(trimmed.to_string());
    }

    cfg.key_headers.retain(|s| !s.trim().is_empty());
    if matches!(
        cfg.key_strategy,
        KeyStrategy::Header | KeyStrategy::Composite | KeyStrategy::Hierarchical
    ) && cfg.key_headers.is_empty()
    {
        return Err(PluginError::Config(format!(
            "rate_limit key_strategy '{:?}' requires non-empty 'key_headers'",
            cfg.key_strategy
        )));
    }

    cfg.key_prefix = cfg.key_prefix.trim().to_string();
    if cfg.key_prefix.is_empty() {
        cfg.key_prefix = default_key_prefix();
    }

    if cfg.etp_id.is_none() {
        cfg.task_weight = 0;
    } else if cfg.task_weight > 100 {
        return Err(PluginError::Config(format!(
            "rate_limit 'task_weight' ({}) must be in 0..=100",
            cfg.task_weight
        )));
    }

    Ok(cfg)
}

pub struct RateLimitPlugin {
    pub id: String,
    pub config: RateLimitConfig,
    extractor: CompiledKeyExtractor,
    store: Arc<RateLimitStore>,
    etp: OnceLock<Arc<EtpInstance>>,
    limit_bytes: Box<[u8]>,
}

impl std::fmt::Debug for RateLimitPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimitPlugin")
            .field("id", &self.id)
            .field("etp_id", &self.config.etp_id)
            .field("rate_per_second", &self.config.rate_per_second)
            .field("burst_capacity", &self.config.burst_capacity)
            .field("overdraft_percent", &self.config.overdraft_percent)
            .field("key_strategy", &self.config.key_strategy)
            .finish()
    }
}

impl RateLimitPlugin {
    pub fn new(id: impl Into<String>, requests_per_sec: u64) -> Self {
        let rate = requests_per_sec.max(1);
        let config = RateLimitConfig {
            algorithm: RateLimitAlgorithm::TokenBucket,
            rate_per_second: rate,
            burst_capacity: rate,
            overdraft_percent: 0,
            task_weight: 0,
            ..RateLimitConfig::default()
        };
        Self::with_config(id, config)
    }

    pub fn with_config(id: impl Into<String>, mut config: RateLimitConfig) -> Self {
        let id = id.into();
        if config.etp_id.is_none() {
            config.task_weight = 0;
        }
        let phash = plugin_id_hash(&id);
        let store = Arc::new(RateLimitStore::new(
            phash,
            config.algorithm,
            config.rate_per_second,
            config.burst_capacity,
            config.overdraft_percent,
            config.max_entries,
        ));
        let salt = if config.etp_id.is_some() {
            deterministic_cluster_salt(&config.key_prefix)
        } else {
            store.boot_salt()
        };
        let extractor = CompiledKeyExtractor::new(config.key_strategy, &config.key_headers, salt);
        let limit_bytes = config.burst_capacity.to_string().into_bytes().into_boxed_slice();
        Self {
            id,
            config,
            extractor,
            store,
            etp: OnceLock::new(),
            limit_bytes,
        }
    }

    pub fn from_config(cfg: &PluginConfig) -> Result<Self, PluginError> {
        let parsed = validate_rate_limit_config(&cfg.config)?;
        Ok(Self::with_config(cfg.id.clone(), parsed))
    }

    #[inline]
    pub fn store(&self) -> &Arc<RateLimitStore> {
        &self.store
    }

    #[cold]
    #[inline(never)]
    fn reject_429(&self, req: &mut L7Request<'_>, retry_after_secs: u64) -> Action {
        req.headers
            .insert_bypass_u64(&HDR_RETRY_AFTER, retry_after_secs.max(1));
        req.headers
            .insert_bypass_static(b"x-ratelimit-remaining", b"0");
        req.headers.insert_bypass(&HDR_LIMIT, &self.limit_bytes);
        Action::Respond(LocalResponse::from_static(429, RATE_LIMITED_BODY))
    }
}

impl PreUpstreamPlugin for RateLimitPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        match self.store.sot_health() {
            SOT_HEALTH_FAIL_OPEN => return Action::Continue,
            SOT_HEALTH_FAIL_CLOSED => return self.reject_429(req, 1),
            _ => {}
        }

        let digests = self.extractor.extract(req);
        let now_ms = self.store.now_ms_from_ingress(req.state.ingress_time_nanos);
        let slice = digests.as_slice();

        if slice.len() == 1 {
            let item = slice[0];
            let dec = self.store.evaluate_key(item.hash, item.tier, now_ms);
            if !dec.allowed {
                return self.reject_429(req, dec.retry_after_secs);
            }
            return Action::Continue;
        }

        for item in slice {
            if self.store.is_l1_exhausted(item.hash, now_ms) {
                return self.reject_429(req, 1);
            }
        }

        for item in slice.iter().rev() {
            let dec = self.store.evaluate_key(item.hash, item.tier, now_ms);
            if !dec.allowed {
                return self.reject_429(req, dec.retry_after_secs);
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

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Request
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        if self.config.etp_id.is_some() {
            self.config.task_weight.min(100) as u8
        } else {
            0
        }
    }

    #[inline(always)]
    fn background_scope(&self) -> BackgroundScope {
        if self.store.is_node_shared() {
            BackgroundScope::NodeSingleton
        } else {
            BackgroundScope::PerWorker
        }
    }

    #[inline]
    fn etp_id(&self) -> Option<&str> {
        self.config.etp_id.as_deref()
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        validate_etp_instance(instance)?;
        let _ = self.etp.set(Arc::new(instance.clone()));
        Ok(())
    }

    fn spawn_task(
        self: Arc<Self>,
        handle: &crate::task::TaskHandle,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let weight = self.task_weight();
        if weight == 0 {
            return None;
        }
        let etp = self.etp.get()?.clone();
        let store = Arc::clone(&self.store);
        let config = self.config.clone();
        Some(crate::task::spawn_task(
            handle,
            crate::task::Task {
                name: "rate_limit_sync",
                task_weight: weight,
                fut: run_sot_sync_loop(etp, store, config, shutdown),
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use aurora_etp::registry::build_instance;
    use aurora_etp::{EtpEntryConfig, EtpKind, EtpPoolSettings};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    fn make_req(headers: &[(&str, &str)], ip: u128, path: &'static [u8]) -> L7Request<'static> {
        let mut ws = HeaderView::empty();
        for &(k, v) in headers {
            ws.insert(k, v.as_bytes());
        }
        let mut req = L7Request::new(HttpMethod::Get, path, HttpVersion::Http11, ws, &[]);
        req.state.client_ip = ip;
        req
    }

    fn assert_429(action: Action) {
        match action {
            Action::Respond(resp) => {
                assert_eq!(resp.status, 429);
                assert_eq!(resp.body.as_ref(), RATE_LIMITED_BODY);
            }
            other => panic!("expected 429, got {other:?}"),
        }
    }

    #[test]
    fn validate_config() {
        let legacy = serde_json::json!({ "backend": "memory", "rate_per_second": 100 });
        assert!(validate_rate_limit_config(&legacy).is_err());

        let ok = serde_json::json!({
            "algorithm": "sliding_window",
            "rate_per_second": 200,
            "burst_capacity": 400,
            "overdraft_percent": 10,
            "key_strategy": "hierarchical",
            "key_headers": ["x-tenant-id", "client_ip"]
        });
        let cfg = validate_rate_limit_config(&ok).unwrap();
        assert_eq!(cfg.task_weight, 0);
        assert_eq!(cfg.overdraft_percent, 10);
    }

    #[test]
    fn hierarchical_blocks_flood_without_draining_tenant() {
        let cfg = RateLimitConfig {
            algorithm: RateLimitAlgorithm::FixedWindow,
            rate_per_second: 3,
            burst_capacity: 3,
            overdraft_percent: 0,
            key_strategy: KeyStrategy::Hierarchical,
            key_headers: vec!["x-tenant-id".into(), "client_ip".into()],
            ..RateLimitConfig::default()
        };
        let plugin = RateLimitPlugin::with_config("rl-hier", cfg);
        let mut up = 0;

        for ip in 1..=3u128 {
            let mut r = make_req(&[("x-tenant-id", "acme")], ip, b"/api");
            assert!(matches!(plugin.on_upstream_request(&mut r, &mut up), Action::Continue));
        }

        let mut blocked = make_req(&[("x-tenant-id", "acme")], 99, b"/api");
        assert_429(plugin.on_upstream_request(&mut blocked, &mut up));

        let mut other = make_req(&[("x-tenant-id", "beta")], 99, b"/api");
        assert!(matches!(plugin.on_upstream_request(&mut other, &mut up), Action::Continue));
    }

    #[test]
    fn linear_overdraft_and_rollover() {
        let cfg = RateLimitConfig {
            algorithm: RateLimitAlgorithm::FixedWindow,
            rate_per_second: 10,
            burst_capacity: 10,
            overdraft_percent: 20,
            key_strategy: KeyStrategy::ClientIp,
            ..RateLimitConfig::default()
        };
        let plugin = RateLimitPlugin::with_config("rl-od", cfg);
        let mut up = 0;
        let t0 = 1_750_000_000_000_000_000u64;

        for _ in 0..12 {
            let mut r = make_req(&[], 42, b"/");
            r.state.ingress_time_nanos = t0;
            assert!(matches!(plugin.on_upstream_request(&mut r, &mut up), Action::Continue));
        }
        let mut denied = make_req(&[], 42, b"/");
        denied.state.ingress_time_nanos = t0;
        assert_429(plugin.on_upstream_request(&mut denied, &mut up));

        let mut next = make_req(&[], 42, b"/");
        next.state.ingress_time_nanos = t0 + 1_000_000_000;
        assert!(matches!(plugin.on_upstream_request(&mut next, &mut up), Action::Continue));
    }

    #[tokio::test]
    async fn redis_sync_shares_cluster_key_across_nodes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen_keys = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_c = Arc::clone(&seen_keys);

        let srv = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen_c = Arc::clone(&seen_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        for line in req.lines() {
                            if line.starts_with("velda:rl:") {
                                seen_c.lock().unwrap().push(line.to_string());
                            }
                        }
                        let pairs = req.matches("INCRBY").count();
                        let mut reply = String::new();
                        for _ in 0..pairs {
                            reply.push_str("+OK\r\n:50\r\n");
                        }
                        if !reply.is_empty() && sock.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let entry = EtpEntryConfig {
            id: "redis-rl".into(),
            kind: EtpKind::Redis,
            security: aurora_etp::EtpTransportSecurity::Plain,
            pool: EtpPoolSettings {
                pool_size: 2,
                connect_timeout_ms: 500,
                idle_timeout_ms: 5000,
            },
            tls: None,
            settings: serde_json::json!({ "host": "127.0.0.1", "port": port }),
        };
        let instance = build_instance(&entry).unwrap();

        let make_cfg = || RateLimitConfig {
            algorithm: RateLimitAlgorithm::FixedWindow,
            etp_id: Some("redis-rl".into()),
            rate_per_second: 10,
            burst_capacity: 10,
            overdraft_percent: 0,
            key_strategy: KeyStrategy::ClientIp,
            fallback_behavior: FallbackBehavior::Memory,
            sync_interval_ms: 25,
            task_weight: 20,
            ..RateLimitConfig::default()
        };

        let node_a = Arc::new(RateLimitPlugin::with_config("rl-node", make_cfg()));
        let node_b = Arc::new(RateLimitPlugin::with_config("rl-node", make_cfg()));
        node_a.attach_etp(&instance).unwrap();
        node_b.attach_etp(&instance).unwrap();

        let (tx, rx) = tokio::sync::watch::channel(false);
        let h_a = Arc::clone(&node_a)
            .spawn_task(&crate::task::current_task_handle(), rx.clone())
            .unwrap();
        let h_b = Arc::clone(&node_b)
            .spawn_task(&crate::task::current_task_handle(), rx)
            .unwrap();

        let mut up = 0;
        let t0 = node_a.store().now_ms() * 1_000_000;
        let mut r_a = make_req(&[], 0xABCD, b"/");
        r_a.state.ingress_time_nanos = t0;
        let mut r_b = make_req(&[], 0xABCD, b"/");
        r_b.state.ingress_time_nanos = t0;
        assert!(matches!(node_a.on_upstream_request(&mut r_a, &mut up), Action::Continue));
        assert!(matches!(node_b.on_upstream_request(&mut r_b, &mut up), Action::Continue));

        let mut blocked = false;
        for _ in 0..15 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            let mut probe = make_req(&[], 0xABCD, b"/");
            probe.state.ingress_time_nanos = t0;
            if let Action::Respond(resp) = node_a.on_upstream_request(&mut probe, &mut up) {
                assert_eq!(resp.status, 429);
                blocked = true;
                break;
            }
        }
        assert!(blocked);

        {
            let keys = seen_keys.lock().unwrap();
            assert!(!keys.is_empty());
            assert!(keys.iter().all(|k| k == &keys[0]));
        }

        let _ = tx.send(true);
        let _ = h_a.await;
        let _ = h_b.await;
        srv.abort();
    }
}
