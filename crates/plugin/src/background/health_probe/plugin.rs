//! =========================================================================================
//!         VELDA EDGE — HEALTH & READINESS PROBE MANAGEMENT DAEMON (`health_probe`)
//! =========================================================================================
//!
//!  [ Frontline Traffic Workers ]                [ Control / Supervisor Plane ]
//!   aurora-worker-{0..N-1} (SCHED_OTHER)          aurora-supervisor (SCHED_OTHER, unpinned)
//!   └─► touch WorkerHeartbeats[i] (~250ms)             │  current_rt.mgmt_plugins
//!                                                      ▼
//!                                               ┌────────────────────────────────┐
//!                                               │  HealthProbePlugin::run()      │
//!                                               │  (bound ONLY when enabled!)    │
//!                                               └───────────────┬────────────────┘
//!                                                               │
//!                                                               ▼
//! ┌───────────────────────────────────────────────────────────────────────────────────────┐
//! │                   MANAGEMENT ACCEPT LOOP + TRAFFIC WORKER WATCHDOG                    │
//! │                                                                                       │
//! │   listener.accept() (Management Port 9091)   |  Watchdog Tick (~250ms, relaxed load)  │
//! │          │                                   |    -> all_alive(now_ns, stall_ns)      │
//! │          ▼                                   |    -> HealthState.set_live(alive)      │
//! │   Per-IP Slowloris Guard (<= 16 / IP) + Global JoinSet Cap (<= 32)                    │
//! │          │                                                                            │
//! │          ▼                                                                            │
//! │   tokio::time::timeout(timeout_ms) + 512B stack_buf -> SWAR -> L1D WIRE_RESPONSES     │
//! └───────────────────────────────────────────────────────────────────────────────────────┘
//!
//!  [ SIGTERM Intercepted ] ──> HealthState::set_draining(true)
//!                                   │
//!                                   ▼
//!                       /readyz immediately returns 503
//!                  (Kubelet prunes pod BEFORE traffic drains)
//! =========================================================================================
//!
//! # Technical Decision Records (ADRs) & Core Invariants
//!
//! - **ADR-1: Bounded Concurrent Accept (`JoinSet`, Cap 32)**:
//!   Avoids unbounded per-request `tokio::spawn` while capping concurrent probe handlers at
//!   32 in-flight connections (`JoinSet`). A single stalled or slowloris TCP client cannot
//!   head-of-line block subsequent orchestrator `/livez` or `/readyz` probes.
//!
//! - **ADR-2: Bootstrap Zero-MPSC Direct Handoff**:
//!   Background plugins are compiled into `RuntimeSnapshot` at bootstrap and mounted directly
//!   into `aurora-shadow-{i}` (`bg_tasks`). Frontline Traffic Workers never dispatch tasks or
//!   exchange messages over `mpsc` channels with background daemons.
//!
//! - **ADR-3: Port Isolation Invariant**:
//!   The probe listener binds strictly to a dedicated management port:
//!   $$\text{ManagementPort} \cap \text{TrafficPorts} = \emptyset$$
//!   Severe traffic surges or L7 DDoS saturation on ports 80/443 cannot starve or delay probes.
//!
//! - **ADR-4: Zero-Payload Static Wire Responses**:
//!   Emits immutable static HTTP/1.1 response byte slices (`RESP_200`, `RESP_503`, `RESP_404`)
//!   embedded directly in `.rodata` with `Content-Length: 0` and `Connection: close`.
//!
//! - **ADR-5: Hard Timeout Protection (`timeout_ms`)**:
//!   Every probe connection is bounded by `tokio::time::timeout(timeout_duration, ...)`.
//!   Slowloris probes or stalled TCP connections are dropped immediately after `timeout_ms`.
//!
//! - **ADR-6: Compile-Time Register SWAR over a Zero-Padded Head**:
//!   Path token inspection uses either a single 64-bit register (`u64`) or dual 32-bit registers
//!   (`u32_lo`, `u32_hi`), selected by `cfg!(target_pointer_width)` at compile time with no
//!   function pointer or CPU feature sniffing. The evaluator reads a fixed 16-byte head
//!   (`RequestHead`) taken from the zero-initialised 512-byte stack buffer, so every load is a
//!   constant offset: no bounds-check branches, no length-dependent copy, and zero padding can
//!   never satisfy the `' '` delimiter, so truncated requests cannot false-match.
//!   Liveness/readiness flags live in one `AtomicU8`, read with a single load per evaluation.
//!
//! - **ADR-7: Contiguous L1D Cache-Resident Wire Responses**:
//!   All response payloads are packed into a single 64-byte aligned 195-byte contiguous memory
//!   block (`WIRE_RESPONSES`), fitting within 4 contiguous cache lines ($\approx 0.59\%$ of 32KB L1D).
//!   Provides zero-pointer-indirection socket streaming directly from L1D cache without DRAM bus traffic.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::config::PluginConfig;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::task::JoinSet;

#[repr(C, align(64))]
#[derive(Debug)]
struct WatchdogCacheLine {
    slots: [AtomicU64; 8],
}

#[derive(Debug)]
pub struct WorkerHeartbeats {
    lines: Box<[WatchdogCacheLine]>,
    worker_count: usize,
}

impl WorkerHeartbeats {
    pub fn new(worker_count: usize) -> Self {
        let count = worker_count.max(1);
        let num_lines = count.div_ceil(8);
        let lines = (0..num_lines)
            .map(|_| WatchdogCacheLine {
                slots: std::array::from_fn(|_| AtomicU64::new(0)),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            lines,
            worker_count: count,
        }
    }

    #[inline(always)]
    pub const fn worker_count(&self) -> usize {
        self.worker_count
    }

    #[inline(always)]
    pub fn touch(&self, worker_id: usize, now_ns: u64) {
        if worker_id < self.worker_count {
            self.lines[worker_id >> 3].slots[worker_id & 7].store(now_ns, Ordering::Relaxed);
        }
    }

    pub fn stamp_all(&self, now_ns: u64) {
        for id in 0..self.worker_count {
            self.touch(id, now_ns);
        }
    }

    #[inline]
    pub fn all_alive(&self, now_ns: u64, max_stall_ns: u64) -> bool {
        for id in 0..self.worker_count {
            let last = self.lines[id >> 3].slots[id & 7].load(Ordering::Relaxed);
            if last == 0 || now_ns.saturating_sub(last) > max_stall_ns {
                return false;
            }
        }
        true
    }
}

use super::response::{
    HealthProbeTokens, RequestHead, eval_fallback, eval_probe_request, eval_swar, evaluate_path,
};
use super::state::HealthState;
use crate::background::{BackgroundPlane, BackgroundPlugin, BackgroundScope};
use crate::error::PluginError;

const MAX_INFLIGHT_PROBES: usize = 32;
const MAX_INFLIGHT_PER_IP: u8 = 16;

/// Lock-free single-loop tracker bounding total and per-peer in-flight probe connections.
struct ProbeInflightTracker {
    ip_counts: Vec<(IpAddr, u8)>,
    inflight: JoinSet<IpAddr>,
}

impl ProbeInflightTracker {
    fn new() -> Self {
        Self {
            ip_counts: Vec::with_capacity(MAX_INFLIGHT_PROBES),
            inflight: JoinSet::new(),
        }
    }

    fn release_ip(&mut self, ip: IpAddr) {
        if let Some(pos) = self.ip_counts.iter().position(|(addr, _)| *addr == ip) {
            if self.ip_counts[pos].1 <= 1 {
                self.ip_counts.swap_remove(pos);
            } else {
                self.ip_counts[pos].1 -= 1;
            }
        }
    }

    fn try_reserve_ip(&mut self, ip: IpAddr) -> bool {
        if let Some((_, count)) = self.ip_counts.iter_mut().find(|(addr, _)| *addr == ip) {
            if *count >= MAX_INFLIGHT_PER_IP {
                return false;
            }
            *count += 1;
        } else {
            self.ip_counts.push((ip, 1));
        }
        true
    }

    async fn admit_and_spawn(
        &mut self,
        plugin: Arc<HealthProbePlugin>,
        stream: tokio::net::TcpStream,
        peer: SocketAddr,
        timeout_duration: Duration,
    ) {
        let ip = peer.ip();
        if !self.try_reserve_ip(ip) {
            drop(stream);
            return;
        }
        if self.inflight.len() >= MAX_INFLIGHT_PROBES
            && let Some(Ok(done_ip)) = self.inflight.join_next().await
        {
            self.release_ip(done_ip);
        }
        self.inflight.spawn(async move {
            let _ = tokio::time::timeout(
                timeout_duration,
                HealthProbePlugin::handle_connection(
                    &plugin.config,
                    &plugin.state,
                    &plugin.tokens,
                    stream,
                ),
            )
            .await;
            ip
        });
    }
}

/// Declarative configuration for [`HealthProbePlugin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthProbeConfig {
    /// Dedicated socket address for health check endpoints (e.g. `0.0.0.0:9091`).
    pub listen_addr: SocketAddr,
    /// HTTP URL path for Kubernetes liveness probes (e.g. `/livez`).
    pub liveness_path: String,
    /// HTTP URL path for Kubernetes readiness probes (e.g. `/readyz`).
    pub readiness_path: String,
    /// Background health assessment interval in milliseconds.
    pub check_interval_ms: u64,
    /// Hard connection execution timeout threshold in milliseconds (bounds slowloris).
    pub timeout_ms: u64,
}

impl Default for HealthProbeConfig {
    fn default() -> Self {
        Self {
            listen_addr: "0.0.0.0:9091".parse().unwrap(),
            liveness_path: "/healthz".to_string(),
            readiness_path: "/readyz".to_string(),
            check_interval_ms: 1000,
            timeout_ms: 500,
        }
    }
}

/// Standalone Control-Plane Health & Readiness Probe Plugin.
pub struct HealthProbePlugin {
    /// Unique identifier of this plugin instance.
    pub id: String,
    /// Declarative configuration.
    pub config: HealthProbeConfig,
    /// Lock-free atomic health and readiness state.
    pub state: HealthState,
    /// Pre-computed SWAR matching tokens.
    pub tokens: HealthProbeTokens,
    /// Optional traffic-worker watchdog heartbeats attached by `aurora-gateway`.
    heartbeats: OnceLock<Arc<WorkerHeartbeats>>,
}

impl HealthProbePlugin {
    /// Constructs a new health probe service with default configuration and state.
    pub fn new(id: impl Into<String>, listen_addr: SocketAddr) -> Self {
        Self::with_config(
            id,
            HealthProbeConfig {
                listen_addr,
                ..Default::default()
            },
        )
    }

    /// Constructs a new health probe service with full configuration and a fresh default state.
    pub fn with_config(id: impl Into<String>, config: HealthProbeConfig) -> Self {
        let tokens = HealthProbeTokens::from_paths(&config.liveness_path, &config.readiness_path);
        Self {
            id: id.into(),
            config,
            state: HealthState::new(),
            tokens,
            heartbeats: OnceLock::new(),
        }
    }

    /// Constructs a new health probe service with custom configuration and shared health state.
    pub fn with_state(
        id: impl Into<String>,
        config: HealthProbeConfig,
        state: HealthState,
    ) -> Self {
        let tokens = HealthProbeTokens::from_paths(&config.liveness_path, &config.readiness_path);
        Self {
            id: id.into(),
            config,
            state,
            tokens,
            heartbeats: OnceLock::new(),
        }
    }

    /// Deserializes and constructs an instance directly from a [`PluginConfig`].
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = super::validation::validate_health_probe_config(&config.id, &config.config)
            .map_err(|e| {
                PluginError::Config(format!(
                    "Invalid health_probe configuration for '{}': {e}",
                    config.id
                ))
            })?;

        let listen_addr = cfg.listen.parse::<SocketAddr>().map_err(|e| {
            PluginError::Config(format!(
                "Invalid listen address '{}' for plugin '{}': {e}",
                cfg.listen, config.id
            ))
        })?;

        Ok(Self::with_config(
            &config.id,
            HealthProbeConfig {
                listen_addr,
                liveness_path: cfg.liveness_path,
                readiness_path: cfg.readiness_path,
                check_interval_ms: cfg.check_interval_ms,
                timeout_ms: cfg.timeout_ms,
            },
        ))
    }

    /// Evaluates path against static wire responses (delegates to [`evaluate_path`]).
    #[inline(always)]
    pub fn evaluate_path(
        config: &HealthProbeConfig,
        state: &HealthState,
        path: &str,
    ) -> &'static [u8] {
        evaluate_path(config, state, path)
    }

    /// Evaluates raw request buffer using direct SWAR evaluation without indirect call overhead.
    #[inline(always)]
    pub fn evaluate_request(&self, req_buf: &[u8]) -> &'static [u8] {
        eval_probe_request(req_buf, &self.state, &self.tokens, &self.config)
    }

    /// Handles a single incoming probe connection using a 512B stack-allocated buffer.
    ///
    /// Loops reads until the HTTP request line terminator (`\n`) arrives, EOF, or the
    /// stack buffer fills so TCP-fragmented request lines are evaluated accurately.
    pub async fn handle_connection(
        config: &HealthProbeConfig,
        state: &HealthState,
        tokens: &HealthProbeTokens,
        mut stream: tokio::net::TcpStream,
    ) {
        let mut buf = [0u8; 512];
        let mut filled = 0usize;
        loop {
            match stream.read(&mut buf[filled..]).await {
                Ok(0) => {
                    if filled == 0 {
                        return;
                    }
                    break;
                }
                Ok(n) => {
                    filled += n;
                    if buf[..filled].contains(&b'\n') || filled == buf.len() {
                        break;
                    }
                }
                Err(_) => return,
            }
        }

        // `buf` is zero-initialised and `read` only writes `buf[..filled]`, so bytes past
        // `filled` are 0x00 and the fixed 16-byte head needs no length-dependent copy.
        let response = if tokens.can_use_swar {
            let head: &RequestHead = buf.first_chunk::<16>().expect("512-byte buffer");
            eval_swar(head, state, tokens)
        } else {
            eval_fallback(&buf[..filled], state, config)
        };
        let _ = stream.write_all(response).await;
    }
}

impl BackgroundPlugin for HealthProbePlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn plane(&self) -> BackgroundPlane {
        BackgroundPlane::Management
    }

    #[inline(always)]
    fn scope(&self) -> BackgroundScope {
        BackgroundScope::NodeSingleton
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        1
    }

    #[inline(always)]
    fn health_state(&self) -> Option<&HealthState> {
        Some(&self.state)
    }

    fn attach_worker_heartbeats(&self, heartbeats: Arc<WorkerHeartbeats>) {
        let _ = self.heartbeats.set(heartbeats);
    }

    fn mgmt_config_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.id.hash(&mut hasher);
        self.config.listen_addr.hash(&mut hasher);
        self.config.liveness_path.hash(&mut hasher);
        self.config.readiness_path.hash(&mut hasher);
        self.config.check_interval_ms.hash(&mut hasher);
        self.config.timeout_ms.hash(&mut hasher);
        hasher.finish()
    }

    fn spawn_task(
        self: Arc<Self>,
        handle: &crate::task::TaskHandle,
        shutdown: watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let weight = self.task_weight();
        let id = self.id.clone();
        Some(crate::task::spawn_task(
            handle,
            crate::task::Task {
                name: "health_probe",
                task_weight: weight,
                fut: async move {
                    if let Err(e) = Arc::clone(&self).execute(shutdown).await {
                        tracing::error!(plugin = %id, error = %e, "Health probe exited with error");
                    }
                },
            },
        ))
    }
}

impl HealthProbePlugin {
    /// Concrete monomorphized health probe & watchdog execution loop.
    pub async fn execute(
        self: Arc<Self>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), PluginError> {
        let listener = TcpListener::bind(self.config.listen_addr).await.map_err(|e| {
            PluginError::Config(format!(
                "Failed to bind health probe management socket for {}: {e}",
                self.config.listen_addr
            ))
        })?;

        tracing::info!(
            addr = %self.config.listen_addr,
            liveness = %self.config.liveness_path,
            readiness = %self.config.readiness_path,
            watchdog = self.heartbeats.get().is_some(),
            "Health & readiness probe service listening"
        );

        let timeout_duration = Duration::from_millis(self.config.timeout_ms);
        let mut tracker = ProbeInflightTracker::new();
        self.state.set_ready(true);

        let traffic_handles = crate::hook::traffic_runtime_handles();
        let auto_watchdog = self.heartbeats.get().is_none() && !traffic_handles.is_empty();
        if auto_watchdog {
            let hb = Arc::new(WorkerHeartbeats::new(traffic_handles.len()));
            hb.stamp_all(aurora_engine::clock::now_unix_nanos());
            let _ = self.heartbeats.set(hb);
        }

        let stall_ns = self
            .config
            .check_interval_ms
            .saturating_mul(2)
            .max(1000)
            .saturating_mul(1_000_000);
        let watchdog_period =
            Duration::from_millis((self.config.check_interval_ms / 4).clamp(50, 250));
        let mut watchdog_tick = tokio::time::interval(watchdog_period);
        watchdog_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        if let Some(hb) = self.heartbeats.get() {
            hb.stamp_all(aurora_engine::clock::now_unix_nanos());
        }

        loop {
            tokio::select! {
                res = listener.accept() => {
                    let (stream, peer) = match res {
                        Ok(conn) => conn,
                        Err(e) => {
                            tracing::warn!(error = %e, "Health probe accept error");
                            continue;
                        }
                    };
                    tracker
                        .admit_and_spawn(Arc::clone(&self), stream, peer, timeout_duration)
                        .await;
                }
                Some(res) = tracker.inflight.join_next(), if !tracker.inflight.is_empty() => {
                    if let Ok(done_ip) = res {
                        tracker.release_ip(done_ip);
                    }
                }
                _ = watchdog_tick.tick(), if self.heartbeats.get().is_some() => {
                    if let Some(hb) = self.heartbeats.get() {
                        let alive = hb.all_alive(aurora_engine::clock::now_unix_nanos(), stall_ns);
                        self.state.set_live(alive);
                        if auto_watchdog {
                            for (worker_id, slot) in traffic_handles.iter().enumerate() {
                                if let Some(rt_handle) = slot.get() {
                                    let hb_clone = Arc::clone(hb);
                                    rt_handle.spawn(async move {
                                        hb_clone.touch(
                                            worker_id,
                                            aurora_engine::clock::now_unix_nanos(),
                                        );
                                    });
                                }
                            }
                        }
                    }
                }
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        tracing::info!("Health probe received shutdown signal; entering draining state");
                        self.state.set_draining(true);
                        break;
                    }
                }
            }
        }

        // Active drain window: keep accepting probes so /readyz returns 503 Service Unavailable
        // instead of immediate connection refused before workers stop.
        let drain_sleep = tokio::time::sleep(Duration::from_millis(
            self.config.check_interval_ms.min(500),
        ));
        tokio::pin!(drain_sleep);
        loop {
            tokio::select! {
                _ = &mut drain_sleep => break,
                res = listener.accept() => {
                    match res {
                        Ok((stream, peer)) => {
                            tracker
                                .admit_and_spawn(Arc::clone(&self), stream, peer, timeout_duration)
                                .await;
                        }
                        Err(e) if matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::Interrupted
                        ) => continue,
                        Err(e) => {
                            tracing::warn!(error = %e, "Health probe drain accept error; ending drain loop");
                            break;
                        }
                    }
                }
                Some(res) = tracker.inflight.join_next(), if !tracker.inflight.is_empty() => {
                    if let Ok(done_ip) = res {
                        tracker.release_ip(done_ip);
                    }
                }
            }
        }

        tracker.inflight.shutdown().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::health_probe::response::{RESP_200, RESP_404};

    #[test]
    fn test_health_probe_from_config() {
        let json_cfg = serde_json::json!({
            "listen": "127.0.0.1:9095",
            "liveness_path": "/livez",
            "readiness_path": "/readyz",
            "check_interval_ms": 1000,
            "timeout_ms": 500
        });
        let config = PluginConfig {
            id: "health_probe".into(),
            kind: "health_probe".into(),
            config: json_cfg,
        };

        let plugin = HealthProbePlugin::from_config(&config).expect("valid config");
        assert_eq!(plugin.id, "health_probe");
        assert_eq!(
            plugin.config.listen_addr,
            "127.0.0.1:9095".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(plugin.config.liveness_path, "/livez");
        assert_eq!(plugin.config.readiness_path, "/readyz");
        assert_eq!(plugin.config.check_interval_ms, 1000);
        assert_eq!(plugin.config.timeout_ms, 500);
        assert!(plugin.tokens.can_use_swar);
    }

    #[test]
    fn test_health_probe_constructors() {
        let addr: SocketAddr = "127.0.0.1:9091".parse().unwrap();
        let plugin = HealthProbePlugin::new("probe_default", addr);
        assert_eq!(plugin.id, "probe_default");
        assert_eq!(plugin.config.listen_addr, addr);
        assert!(plugin.state.is_live());
        assert!(!plugin.state.is_ready());
        assert!(plugin.tokens.can_use_swar);

        let cfg = HealthProbeConfig::default();
        let state = HealthState::live_and_ready();
        let plugin2 = HealthProbePlugin::with_state("probe_ready", cfg, state);
        assert!(plugin2.state.is_ready());
    }

    #[test]
    fn test_health_probe_evaluate_request() {
        let cfg = HealthProbeConfig {
            liveness_path: "/livez".into(),
            readiness_path: "/readyz".into(),
            ..Default::default()
        };
        let state = HealthState::live_and_ready();
        let plugin = HealthProbePlugin::with_state("probe_test", cfg, state);

        let req_live = b"GET /livez HTTP/1.1\r\n\r\n";
        assert_eq!(plugin.evaluate_request(req_live), RESP_200);

        let req_ready = b"GET /readyz HTTP/1.1\r\n\r\n";
        assert_eq!(plugin.evaluate_request(req_ready), RESP_200);

        let req_unknown = b"GET /metrics HTTP/1.1\r\n\r\n";
        assert_eq!(plugin.evaluate_request(req_unknown), RESP_404);
    }

    #[tokio::test]
    async fn test_fragmented_probe_slowloris_isolation_and_drain_503() {
        // Bind ephemeral OS port first to guarantee collision-free test port.
        let probe_sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe_sock.local_addr().unwrap();
        drop(probe_sock);

        let cfg = HealthProbeConfig {
            listen_addr: addr,
            liveness_path: "/livez".into(),
            readiness_path: "/readyz".into(),
            check_interval_ms: 250,
            timeout_ms: 200,
        };
        let plugin = Arc::new(HealthProbePlugin::with_state(
            "hp_async_test",
            cfg,
            HealthState::live_and_ready(),
        ));
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(Arc::clone(&plugin).execute(rx));

        // Wait briefly for listener bind
        let mut stream_res = None;
        for _ in 0..40 {
            if let Ok(s) = tokio::net::TcpStream::connect(addr).await {
                stream_res = Some(s);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Hold a silent slowloris socket open without sending any bytes
        let _slowloris = stream_res.expect("probe listener did not bind in time");

        // Send a TCP-fragmented probe while slowloris is still stalling; must succeed immediately (< 200ms)
        let mut frag = tokio::net::TcpStream::connect(addr).await.unwrap();
        frag.write_all(b"GET ").await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        frag.write_all(b"/livez HTTP/1.1\r\n\r\n").await.unwrap();

        let mut resp = Vec::new();
        frag.read_to_end(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 200 OK"));

        // Signal shutdown and verify /readyz returns 503 during active drain window
        let _ = tx.send(true);
        tokio::time::sleep(Duration::from_millis(15)).await;
        let mut drain_probe = tokio::net::TcpStream::connect(addr).await.unwrap();
        drain_probe
            .write_all(b"GET /readyz HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut drain_resp = Vec::new();
        drain_probe.read_to_end(&mut drain_resp).await.unwrap();
        assert!(
            String::from_utf8_lossy(&drain_resp).starts_with("HTTP/1.1 503 Service Unavailable")
        );

        let _ = task.await;
    }

    #[test]
    fn test_per_ip_slowloris_cap_preserves_remaining_slots() {
        let mut tracker = ProbeInflightTracker::new();
        let attacker: IpAddr = "10.0.0.99".parse().unwrap();
        let kubelet: IpAddr = "127.0.0.1".parse().unwrap();

        for _ in 0..MAX_INFLIGHT_PER_IP {
            assert!(tracker.try_reserve_ip(attacker));
        }
        // Attacker hitting per-IP cap must be shed immediately while other IPs keep free slots.
        assert!(!tracker.try_reserve_ip(attacker));
        assert!(tracker.try_reserve_ip(kubelet));

        tracker.release_ip(attacker);
        assert!(tracker.try_reserve_ip(attacker));
    }

    #[tokio::test]
    async fn test_watchdog_heartbeats_detects_worker_stall() {
        let probe_sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe_sock.local_addr().unwrap();
        drop(probe_sock);

        let hb = Arc::new(WorkerHeartbeats::new(2));
        hb.stamp_all(aurora_engine::clock::now_unix_nanos());

        let cfg = HealthProbeConfig {
            listen_addr: addr,
            liveness_path: "/livez".into(),
            readiness_path: "/readyz".into(),
            check_interval_ms: 200,
            timeout_ms: 150,
        };
        let plugin = Arc::new(HealthProbePlugin::with_state(
            "hp_watchdog_test",
            cfg,
            HealthState::live_and_ready(),
        ));
        plugin.attach_worker_heartbeats(Arc::clone(&hb));

        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(Arc::clone(&plugin).execute(rx));

        // Wait until listener binds
        for _ in 0..40 {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Healthy heartbeats -> 200 OK
        hb.stamp_all(aurora_engine::clock::now_unix_nanos());
        let mut s1 = tokio::net::TcpStream::connect(addr).await.unwrap();
        s1.write_all(b"GET /livez HTTP/1.1\r\n\r\n").await.unwrap();
        let mut r1 = Vec::new();
        s1.read_to_end(&mut r1).await.unwrap();
        assert!(String::from_utf8_lossy(&r1).starts_with("HTTP/1.1 200 OK"));

        // Freeze worker 1 timestamp far in the past -> watchdog flips /livez to 503
        hb.touch(0, aurora_engine::clock::now_unix_nanos());
        hb.touch(1, 1);
        tokio::time::sleep(Duration::from_millis(90)).await;
        let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        s2.write_all(b"GET /livez HTTP/1.1\r\n\r\n").await.unwrap();
        let mut r2 = Vec::new();
        s2.read_to_end(&mut r2).await.unwrap();
        assert!(
            String::from_utf8_lossy(&r2).starts_with("HTTP/1.1 503 Service Unavailable"),
            "unexpected response while stalled: {}",
            String::from_utf8_lossy(&r2)
        );

        // Worker 1 recovers -> /livez flips back to 200 OK
        hb.stamp_all(aurora_engine::clock::now_unix_nanos());
        tokio::time::sleep(Duration::from_millis(90)).await;
        let mut s3 = tokio::net::TcpStream::connect(addr).await.unwrap();
        s3.write_all(b"GET /livez HTTP/1.1\r\n\r\n").await.unwrap();
        let mut r3 = Vec::new();
        s3.read_to_end(&mut r3).await.unwrap();
        assert!(String::from_utf8_lossy(&r3).starts_with("HTTP/1.1 200 OK"));

        let _ = tx.send(true);
        let _ = task.await;
    }
}
