pub mod response;
pub mod state;

pub use state::HealthState;

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;
use tokio::task::JoinSet;

use self::response::{
    HealthProbeTokens, eval_fallback, eval_probe_request, eval_swar_head, evaluate_path,
    get_wire_response,
};
use crate::background::{BackgroundPlane, BackgroundPlugin, BackgroundScope};
use crate::config::PluginConfig;
use crate::error::PluginError;

const MAX_INFLIGHT_PROBES: usize = 32;
const MAX_INFLIGHT_PER_IP: u8 = 16;
const PROBE_READ_BUF_BYTES: usize = 2048;

#[repr(C, align(64))]
#[derive(Debug)]
struct HeartbeatSlot(AtomicU64);

const _: () = assert!(std::mem::size_of::<HeartbeatSlot>() == 64);

#[derive(Debug)]
pub struct WorkerHeartbeats {
    slots: Box<[HeartbeatSlot]>,
}

impl WorkerHeartbeats {
    pub fn new(worker_count: usize) -> Self {
        let count = worker_count.max(1);
        let slots = (0..count)
            .map(|_| HeartbeatSlot(AtomicU64::new(0)))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { slots }
    }

    #[inline(always)]
    pub const fn worker_count(&self) -> usize {
        self.slots.len()
    }

    #[inline(always)]
    pub fn touch(&self, worker_id: usize, now_ns: u64) {
        if let Some(slot) = self.slots.get(worker_id) {
            slot.0.store(now_ns, Ordering::Relaxed);
        }
    }

    pub fn stamp_all(&self, now_ns: u64) {
        for slot in &self.slots {
            slot.0.store(now_ns, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn all_alive(&self, now_ns: u64, max_stall_ns: u64) -> bool {
        self.slots.iter().all(|slot| {
            let last = slot.0.load(Ordering::Relaxed);
            last != 0 && now_ns.saturating_sub(last) <= max_stall_ns
        })
    }
}

struct IpSlotTable {
    counts: Mutex<Vec<(IpAddr, u8)>>,
}

struct IpSlotGuard {
    table: Arc<IpSlotTable>,
    ip: IpAddr,
}

impl IpSlotTable {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            counts: Mutex::new(Vec::with_capacity(MAX_INFLIGHT_PROBES)),
        })
    }

    fn try_reserve(self: &Arc<Self>, ip: IpAddr) -> Option<IpSlotGuard> {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, count)) = counts.iter_mut().find(|(addr, _)| *addr == ip) {
            if *count >= MAX_INFLIGHT_PER_IP {
                return None;
            }
            *count += 1;
        } else {
            counts.push((ip, 1));
        }
        Some(IpSlotGuard {
            table: Arc::clone(self),
            ip,
        })
    }
}

impl Drop for IpSlotGuard {
    fn drop(&mut self) {
        let mut counts = self.table.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = counts.iter().position(|(addr, _)| *addr == self.ip) {
            if counts[pos].1 <= 1 {
                counts.swap_remove(pos);
            } else {
                counts[pos].1 -= 1;
            }
        }
    }
}

struct ProbeInflightTracker {
    slots: Arc<IpSlotTable>,
    inflight: JoinSet<()>,
}

impl ProbeInflightTracker {
    fn new() -> Self {
        Self {
            slots: IpSlotTable::new(),
            inflight: JoinSet::new(),
        }
    }

    fn admit_and_spawn(
        &mut self,
        plugin: Arc<HealthProbePlugin>,
        stream: tokio::net::TcpStream,
        peer: SocketAddr,
        timeout_duration: Duration,
    ) {
        while self.inflight.try_join_next().is_some() {}
        if self.inflight.len() >= MAX_INFLIGHT_PROBES {
            drop(stream);
            return;
        }
        let Some(guard) = self.slots.try_reserve(peer.ip()) else {
            drop(stream);
            return;
        };
        self.inflight.spawn(async move {
            let _guard = guard;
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
        });
    }
}

fn deserialize_socket_addr<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<SocketAddr, D::Error> {
    let raw = String::deserialize(deserializer)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(serde::de::Error::custom("listen address cannot be empty"));
    }
    trimmed.parse::<SocketAddr>().map_err(|_| {
        serde::de::Error::custom(format!(
            "listen address '{trimmed}' is not a valid SocketAddr (expected IP:PORT, e.g. 0.0.0.0:9091)"
        ))
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthProbeConfig {
    #[serde(rename = "listen", deserialize_with = "deserialize_socket_addr")]
    pub listen_addr: SocketAddr,
    pub liveness_path: String,
    pub readiness_path: String,
    pub check_interval_ms: u64,
    pub timeout_ms: u64,
}

impl Default for HealthProbeConfig {
    fn default() -> Self {
        Self {
            listen_addr: SocketAddr::from(([0, 0, 0, 0], 9091)),
            liveness_path: "/healthz".to_string(),
            readiness_path: "/readyz".to_string(),
            check_interval_ms: 1000,
            timeout_ms: 500,
        }
    }
}

pub mod validation {
    pub use super::HealthProbeConfig;
    use crate::error::PluginError;

    pub fn validate_health_probe_config(
        plugin_id: &str,
        config_val: &serde_json::Value,
    ) -> Result<HealthProbeConfig, PluginError> {
        let cfg: HealthProbeConfig = serde_json::from_value(config_val.clone()).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}' has malformed or incomplete health_probe config: {e}"
            ))
        })?;

        let liveness = cfg.liveness_path.trim();
        if !liveness.starts_with('/') || liveness.contains(char::is_whitespace) || liveness.contains('?') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': liveness_path '{}' must start with '/' and contain no whitespace or '?'",
                cfg.liveness_path
            )));
        }
        let readiness = cfg.readiness_path.trim();
        if !readiness.starts_with('/') || readiness.contains(char::is_whitespace) || readiness.contains('?') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': readiness_path '{}' must start with '/' and contain no whitespace or '?'",
                cfg.readiness_path
            )));
        }
        if liveness == readiness {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': liveness_path and readiness_path must be distinct (found '{liveness}')"
            )));
        }
        if !(100..=60_000).contains(&cfg.check_interval_ms) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': check_interval_ms ({}) must be between 100 and 60,000ms",
                cfg.check_interval_ms
            )));
        }
        if !(100..=30_000).contains(&cfg.timeout_ms) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': timeout_ms ({}) must be between 100 and 30,000ms",
                cfg.timeout_ms
            )));
        }
        if cfg.timeout_ms > cfg.check_interval_ms {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': timeout_ms ({}) cannot exceed check_interval_ms ({})",
                cfg.timeout_ms, cfg.check_interval_ms
            )));
        }

        Ok(HealthProbeConfig {
            listen_addr: cfg.listen_addr,
            liveness_path: liveness.to_string(),
            readiness_path: readiness.to_string(),
            check_interval_ms: cfg.check_interval_ms,
            timeout_ms: cfg.timeout_ms,
        })
    }
}

pub struct HealthProbePlugin {
    pub id: String,
    pub config: HealthProbeConfig,
    pub state: HealthState,
    tokens: HealthProbeTokens,
    heartbeats: OnceLock<Arc<WorkerHeartbeats>>,
}

impl HealthProbePlugin {
    pub fn new(id: impl Into<String>, listen_addr: SocketAddr) -> Self {
        Self::with_config(
            id,
            HealthProbeConfig {
                listen_addr,
                ..Default::default()
            },
        )
    }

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

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validation::validate_health_probe_config(&config.id, &config.config)?;
        Ok(Self::with_config(&config.id, cfg))
    }

    #[inline(always)]
    pub fn evaluate_path(
        config: &HealthProbeConfig,
        state: &HealthState,
        path: &str,
    ) -> &'static [u8] {
        evaluate_path(config, state, path)
    }

    #[inline(always)]
    pub fn evaluate_request(&self, req_buf: &[u8]) -> &'static [u8] {
        eval_probe_request(req_buf, &self.state, &self.tokens, &self.config)
    }

    pub async fn handle_connection(
        config: &HealthProbeConfig,
        state: &HealthState,
        tokens: &HealthProbeTokens,
        mut stream: tokio::net::TcpStream,
    ) {
        let mut buf = [0u8; PROBE_READ_BUF_BYTES];
        let mut filled = 0usize;
        // QUIRK: Drain through `\r\n\r\n` and call `shutdown()` before drop so Go/Kubelet HTTP
        // clients never receive a TCP RST from unread kernel recv-buffer bytes.
        loop {
            match stream.read(&mut buf[filled..]).await {
                Ok(0) => {
                    if filled == 0 {
                        return;
                    }
                    break;
                }
                Ok(n) => {
                    let scan_start = filled.saturating_sub(3);
                    filled += n;
                    if buf[scan_start..filled]
                        .windows(4)
                        .any(|w| w == b"\r\n\r\n")
                        || filled == buf.len()
                    {
                        break;
                    }
                }
                Err(_) => return,
            }
        }

        let response = if tokens.can_use_swar {
            let offset = if buf[..filled].starts_with(b"GET ") {
                Some(4)
            } else if buf[..filled].starts_with(b"HEAD ") {
                Some(5)
            } else {
                None
            };
            match offset {
                Some(off) => {
                    let head: &[u8; 16] = buf[off..off + 16].try_into().expect("2048B buffer");
                    eval_swar_head(head, state, tokens)
                }
                None => get_wire_response(2),
            }
        } else {
            eval_fallback(&buf[..filled], state, config)
        };

        if stream.write_all(response).await.is_ok() {
            let _ = stream.shutdown().await;
        }
    }

    pub async fn execute(
        self: Arc<Self>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), PluginError> {
        let Some(listener) =
            crate::background::bind::bind_reloadable_listener(self.config.listen_addr, &mut shutdown)
                .await
                .map_err(|e| {
                    PluginError::Config(format!(
                        "Failed to bind health probe management socket for {}: {e}",
                        self.config.listen_addr
                    ))
                })?
        else {
            return Ok(());
        };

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
                    tracker.admit_and_spawn(Arc::clone(&self), stream, peer, timeout_duration);
                }
                Some(_) = tracker.inflight.join_next(), if !tracker.inflight.is_empty() => {}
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
                res = shutdown.changed() => {
                    if res.is_err() || *shutdown.borrow() {
                        tracing::info!("Health probe received shutdown signal; entering draining state");
                        self.state.set_draining(true);
                        break;
                    }
                }
            }
        }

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
                            tracker.admit_and_spawn(Arc::clone(&self), stream, peer, timeout_duration);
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
                Some(_) = tracker.inflight.join_next(), if !tracker.inflight.is_empty() => {}
            }
        }

        tracker.inflight.shutdown().await;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_config() {
        let valid = json!({
            "listen": "127.0.0.1:9095",
            "liveness_path": "/livez",
            "readiness_path": "/readyz",
            "check_interval_ms": 1000,
            "timeout_ms": 500
        });
        let cfg = validation::validate_health_probe_config("hp", &valid).unwrap();
        assert_eq!(cfg.listen_addr, "127.0.0.1:9095".parse::<SocketAddr>().unwrap());
        let roundtrip = serde_json::to_value(&cfg).unwrap();
        assert_eq!(roundtrip["listen"], "127.0.0.1:9095");

        let unknown = json!({
            "listen": "127.0.0.1:9095",
            "liveness_path": "/livez",
            "readiness_path": "/readyz",
            "check_interval_ms": 1000,
            "timeout_ms": 500,
            "extra": true
        });
        assert!(validation::validate_health_probe_config("hp", &unknown).is_err());

        let bad_timeout = json!({
            "listen": "127.0.0.1:9095",
            "liveness_path": "/livez",
            "readiness_path": "/readyz",
            "check_interval_ms": 500,
            "timeout_ms": 600
        });
        assert!(validation::validate_health_probe_config("hp", &bad_timeout).is_err());

        let same_path = json!({
            "listen": "127.0.0.1:9095",
            "liveness_path": "/healthz",
            "readiness_path": "/healthz",
            "check_interval_ms": 1000,
            "timeout_ms": 500
        });
        assert!(validation::validate_health_probe_config("hp", &same_path).is_err());
    }

    #[test]
    fn ip_slot_guard_raii() {
        let table = IpSlotTable::new();
        let attacker: IpAddr = "10.0.0.99".parse().unwrap();
        let kubelet: IpAddr = "127.0.0.1".parse().unwrap();

        let mut guards = Vec::new();
        for _ in 0..MAX_INFLIGHT_PER_IP {
            guards.push(table.try_reserve(attacker).unwrap());
        }
        assert!(table.try_reserve(attacker).is_none());
        let _k = table.try_reserve(kubelet).unwrap();

        guards.pop();
        assert!(table.try_reserve(attacker).is_some());
    }

    #[tokio::test]
    async fn execute_probe_watchdog_and_drain() {
        let probe_sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe_sock.local_addr().unwrap();
        drop(probe_sock);

        let hb = Arc::new(WorkerHeartbeats::new(2));
        hb.stamp_all(aurora_engine::clock::now_unix_nanos());

        let plugin = Arc::new(HealthProbePlugin::with_state(
            "hp_test",
            HealthProbeConfig {
                listen_addr: addr,
                liveness_path: "/livez".into(),
                readiness_path: "/readyz".into(),
                check_interval_ms: 200,
                timeout_ms: 150,
            },
            HealthState::live_and_ready(),
        ));
        plugin.attach_worker_heartbeats(Arc::clone(&hb));

        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(Arc::clone(&plugin).execute(rx));

        let mut slowloris = None;
        for _ in 0..40 {
            if let Ok(s) = tokio::net::TcpStream::connect(addr).await {
                slowloris = Some(s);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _stalled = slowloris.expect("listener bound");

        let mut frag = tokio::net::TcpStream::connect(addr).await.unwrap();
        frag.write_all(b"HEAD ").await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        frag.write_all(b"/livez?verbose HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = Vec::new();
        frag.read_to_end(&mut resp).await.unwrap();
        assert_eq!(resp, response::RESP_200);

        hb.touch(0, aurora_engine::clock::now_unix_nanos());
        hb.touch(1, 1);
        tokio::time::sleep(Duration::from_millis(90)).await;
        let mut stalled_check = tokio::net::TcpStream::connect(addr).await.unwrap();
        stalled_check
            .write_all(b"GET /livez HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut stalled_resp = Vec::new();
        stalled_check.read_to_end(&mut stalled_resp).await.unwrap();
        assert_eq!(stalled_resp, response::RESP_503);

        hb.stamp_all(aurora_engine::clock::now_unix_nanos());
        let _ = tx.send(true);
        tokio::time::sleep(Duration::from_millis(15)).await;
        let mut drain_probe = tokio::net::TcpStream::connect(addr).await.unwrap();
        drain_probe
            .write_all(b"GET /readyz HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut drain_resp = Vec::new();
        drain_probe.read_to_end(&mut drain_resp).await.unwrap();
        assert_eq!(drain_resp, response::RESP_503);

        let _ = task.await;
    }
}
