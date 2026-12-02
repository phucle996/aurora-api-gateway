//! Weight-Aware & Multi-Worker LPT Background Plugin Coordinator (`aurora-plugin::coordinator`).
//!
//! ```text
//!   PluginTable (loaded plugins, task_weight > 0) ──► reconcile_plugin_tasks_for_worker(..., topology)
//!     ├── BackgroundScope::NodeSingleton (log_exporter, trace_exporter, metrics_exporter, health_probe)
//!     │     └─► sort (task_weight DESC, id ASC) ─► greedy LPT across 0..worker_count
//!     │           └─► kept ONLY when assigned owner == topology.worker_id
//!     └── BackgroundScope::PerWorker (worker-local background tasks)
//!           └─► kept on EVERY worker
//!                 │
//!                 ▼ (kept plugins routed by BackgroundPlane)
//!     ├── BackgroundPlane::Management ──► fingerprint diff ─► stop old ─► spawn_task(supervisor)
//!     └── BackgroundPlane::Shadow     ──► sort weight DESC   ─► select_lightest_handle(&shadow)
//! ```
//!
//! Flat data + functions (zero OOP coordinator objects). Keeps `aurora-gateway` completely
//! agnostic of plugin scheduling, weight packing, and reload lifecycles.

use std::time::Duration;
use tokio::sync::watch;

use crate::background::{BackgroundPlane, BackgroundScope};
use crate::factory::LoadedPlugin;
use crate::task::{TaskHandle, select_lightest_handle};

/// Worker identity and cluster width used to partition `NodeSingleton` background plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerTopology {
    pub worker_id: usize,
    pub worker_count: usize,
}

impl WorkerTopology {
    /// Single-worker topology owning all active background plugins.
    #[inline(always)]
    pub const fn single() -> Self {
        Self {
            worker_id: 0,
            worker_count: 1,
        }
    }

    /// Normalizes `worker_count` to at least `1` and wraps `worker_id` into `0..worker_count`.
    #[inline(always)]
    pub const fn new(worker_id: usize, worker_count: usize) -> Self {
        let normalized_count = if worker_count == 0 { 1 } else { worker_count };
        Self {
            worker_id: worker_id % normalized_count,
            worker_count: normalized_count,
        }
    }
}

/// Active task entry owned by [`PluginTaskState`].
pub struct RunningPluginTask {
    pub stop_tx: watch::Sender<bool>,
    pub join: tokio::task::JoinHandle<()>,
}

/// Flat container holding active plugin tasks across `Supervisor` and `Shadow` worker lanes.
pub struct PluginTaskState {
    pub supervisor_fp: Vec<(String, u64)>,
    pub supervisor_tasks: Vec<RunningPluginTask>,
    pub shadow_tasks: Vec<RunningPluginTask>,
}

/// Creates an empty [`PluginTaskState`] with no running tasks.
#[inline]
pub fn create_plugin_task_state() -> PluginTaskState {
    PluginTaskState {
        supervisor_fp: Vec::new(),
        supervisor_tasks: Vec::new(),
        shadow_tasks: Vec::new(),
    }
}

/// Reconciles active plugin tasks for a single-worker deployment (`WorkerTopology::single()`).
pub async fn reconcile_plugin_tasks(
    state: &mut PluginTaskState,
    plugins: &[LoadedPlugin],
    supervisor: &TaskHandle,
    shadow: &[TaskHandle],
) {
    reconcile_plugin_tasks_for_worker(
        state,
        plugins,
        supervisor,
        shadow,
        WorkerTopology::single(),
    )
    .await;
}

/// Reconciles active plugin tasks for the worker identified by `topology`.
///
/// `NodeSingleton` plugins with `task_weight > 0` are partitioned deterministically across
/// `0..topology.worker_count` via greedy Longest Processing Time first (`task_weight DESC`,
/// `id ASC`, lowest-index tie-break) and spawned only on their assigned owner worker.
/// `PerWorker` plugins with `task_weight > 0` are scheduled on every worker.
pub async fn reconcile_plugin_tasks_for_worker(
    state: &mut PluginTaskState,
    plugins: &[LoadedPlugin],
    supervisor: &TaskHandle,
    shadow: &[TaskHandle],
    topology: WorkerTopology,
) {
    let topology = WorkerTopology::new(topology.worker_id, topology.worker_count);
    let mut desired_mgmt: Vec<&LoadedPlugin> = Vec::new();
    let mut desired_shadow: Vec<&LoadedPlugin> = Vec::new();
    let mut singletons: Vec<&LoadedPlugin> = Vec::new();

    for plugin in plugins {
        if plugin.task_weight() == 0 {
            continue;
        }
        match plugin.background_scope() {
            BackgroundScope::PerWorker => match plugin.background_plane() {
                BackgroundPlane::Management => desired_mgmt.push(plugin),
                BackgroundPlane::Shadow => desired_shadow.push(plugin),
            },
            BackgroundScope::NodeSingleton => singletons.push(plugin),
        }
    }

    if !singletons.is_empty() {
        singletons.sort_by(|a, b| {
            b.task_weight()
                .cmp(&a.task_weight())
                .then_with(|| a.id().cmp(b.id()))
        });
        let mut loads = vec![0u32; topology.worker_count];
        for plugin in singletons {
            let mut owner = 0usize;
            for (idx, &load) in loads.iter().enumerate().skip(1) {
                if load < loads[owner] {
                    owner = idx;
                }
            }
            loads[owner] += u32::from(plugin.task_weight());
            if owner == topology.worker_id {
                match plugin.background_plane() {
                    BackgroundPlane::Management => desired_mgmt.push(plugin),
                    BackgroundPlane::Shadow => desired_shadow.push(plugin),
                }
            }
        }
    }

    let next_mgmt_fp: Vec<(String, u64)> = desired_mgmt
        .iter()
        .map(|p| (p.id().to_string(), p.mgmt_config_fingerprint()))
        .collect();

    if next_mgmt_fp != state.supervisor_fp {
        stop_and_drain(&mut state.supervisor_tasks, Duration::from_secs(2)).await;
        for plugin in desired_mgmt {
            let (stop_tx, stop_rx) = watch::channel(false);
            if let Some(join) = plugin.clone().spawn_task(supervisor, stop_rx) {
                state
                    .supervisor_tasks
                    .push(RunningPluginTask { stop_tx, join });
            }
        }
        state.supervisor_fp = next_mgmt_fp;
    }

    stop_and_drain(&mut state.shadow_tasks, Duration::from_millis(650)).await;
    if shadow.is_empty() {
        return;
    }

    desired_shadow.sort_by(|a, b| {
        b.task_weight()
            .cmp(&a.task_weight())
            .then_with(|| a.id().cmp(b.id()))
    });
    for plugin in desired_shadow {
        if let Some(target) = select_lightest_handle(shadow) {
            let (stop_tx, stop_rx) = watch::channel(false);
            if let Some(join) = plugin.clone().spawn_task(target, stop_rx) {
                state.shadow_tasks.push(RunningPluginTask { stop_tx, join });
            }
        }
    }
}

/// Stops all active plugin tasks cleanly and awaits bounded drain.
pub async fn shutdown_plugin_tasks(state: &mut PluginTaskState) {
    stop_and_drain(&mut state.shadow_tasks, Duration::from_millis(650)).await;
    stop_and_drain(&mut state.supervisor_tasks, Duration::from_secs(2)).await;
    state.supervisor_fp.clear();
}

async fn stop_and_drain(tasks: &mut Vec<RunningPluginTask>, timeout: Duration) {
    if tasks.is_empty() {
        return;
    }
    let drained = std::mem::take(tasks);
    for entry in &drained {
        let _ = entry.stop_tx.send(true);
    }
    let _ = tokio::time::timeout(timeout, async move {
        for entry in drained {
            let _ = entry.join.await;
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::background::BackgroundPlugin;
    use crate::config::PluginConfig;
    use crate::factory::instantiate_plugin;
    use crate::task::{Task, create_task_handle, spawn_task, wait_tasks_idle};

    struct MockBgPlugin {
        id: String,
        plane: BackgroundPlane,
        scope: BackgroundScope,
        weight: u8,
        spawned_workers: Arc<Mutex<Vec<usize>>>,
        handle_to_worker: Arc<HashMap<usize, usize>>,
    }

    impl BackgroundPlugin for MockBgPlugin {
        fn id(&self) -> &str {
            &self.id
        }

        fn plane(&self) -> BackgroundPlane {
            self.plane
        }

        fn scope(&self) -> BackgroundScope {
            self.scope
        }

        fn task_weight(&self) -> u8 {
            self.weight
        }

        fn mgmt_config_fingerprint(&self) -> u64 {
            1
        }

        fn spawn_task(
            self: Arc<Self>,
            handle: &TaskHandle,
            mut shutdown: watch::Receiver<bool>,
        ) -> Option<tokio::task::JoinHandle<()>> {
            let key = Arc::as_ptr(&handle.load) as usize;
            let worker_id = *self
                .handle_to_worker
                .get(&key)
                .expect("spawned on registered worker handle");
            self.spawned_workers.lock().unwrap().push(worker_id);

            let weight = self.weight;
            Some(spawn_task(
                handle,
                Task {
                    name: "mock_bg",
                    task_weight: weight,
                    fut: async move {
                        while !*shutdown.borrow() {
                            if shutdown.changed().await.is_err() {
                                break;
                            }
                        }
                    },
                },
            ))
        }
    }

    fn pull_metrics_config(id: &str, listen: &str) -> PluginConfig {
        PluginConfig {
            id: id.into(),
            kind: "metrics_exporter".into(),
            config: serde_json::json!({
                "targets": [{
                    "mode": "pull",
                    "listen": listen,
                    "path": "/metrics",
                    "protocol": "http",
                    "scrape": { "timeout_ms": 5000, "max_concurrency": 16, "max_buffer_size_kb": 256 },
                    "tls": { "mode": "none", "cert_file": null, "key_file": null, "client_ca_file": null },
                    "cors": { "enabled": false, "allow_origins": [], "allow_methods": [], "allow_headers": [] },
                    "auth": { "mode": "none", "token": null, "username": null, "password": null }
                }]
            }),
        }
    }

    fn health_probe_config(id: &str, listen: &str) -> PluginConfig {
        PluginConfig {
            id: id.into(),
            kind: "health_probe".into(),
            config: serde_json::json!({
                "listen": listen,
                "liveness_path": "/livez",
                "readiness_path": "/readyz",
                "check_interval_ms": 100,
                "timeout_ms": 100
            }),
        }
    }

    fn local_log_exporter_config(id: &str) -> PluginConfig {
        PluginConfig {
            id: id.into(),
            kind: "log_exporter".into(),
            config: serde_json::json!({
                "targets": [{
                    "mode": "local",
                    "target": "stdout",
                    "format": "json",
                    "flush_interval_ms": 500,
                    "max_batch_size": 1000
                }]
            }),
        }
    }

    fn trace_exporter_config(id: &str) -> PluginConfig {
        PluginConfig {
            id: id.into(),
            kind: "trace_exporter".into(),
            config: serde_json::json!({
                "targets": [{
                    "etp_id": "otlp-main",
                    "service_name": "aurora-edge",
                    "flush_interval_ms": 500,
                    "max_batch_size": 256,
                    "request_timeout_ms": 5000
                }]
            }),
        }
    }

    #[test]
    fn test_worker_topology_normalization() {
        assert_eq!(
            WorkerTopology::single(),
            WorkerTopology {
                worker_id: 0,
                worker_count: 1
            }
        );
        assert_eq!(
            WorkerTopology::new(0, 0),
            WorkerTopology {
                worker_id: 0,
                worker_count: 1
            }
        );
        assert_eq!(
            WorkerTopology::new(5, 4),
            WorkerTopology {
                worker_id: 1,
                worker_count: 4
            }
        );
    }

    #[tokio::test]
    async fn test_lpt_multi_singleton_balance_tie_break_and_per_worker_replication() {
        let rt = tokio::runtime::Handle::current();
        let mut sups = Vec::with_capacity(4);
        let mut shadows = Vec::with_capacity(4);
        let mut handle_map = HashMap::new();
        for w in 0..4 {
            let sup = create_task_handle(rt.clone(), 64);
            let shd = create_task_handle(rt.clone(), 64);
            handle_map.insert(Arc::as_ptr(&sup.load) as usize, w);
            handle_map.insert(Arc::as_ptr(&shd.load) as usize, w);
            sups.push(sup);
            shadows.push(shd);
        }
        let handle_map = Arc::new(handle_map);

        let make_mock = |id: &str, plane: BackgroundPlane, scope: BackgroundScope, weight: u8| {
            let log = Arc::new(Mutex::new(Vec::new()));
            let plugin = LoadedPlugin::Background(Arc::new(MockBgPlugin {
                id: id.to_string(),
                plane,
                scope,
                weight,
                spawned_workers: Arc::clone(&log),
                handle_to_worker: Arc::clone(&handle_map),
            }));
            (plugin, log)
        };

        // Intentionally shuffled input order to prove deterministic (weight DESC, id ASC) LPT:
        //   alpha (50) -> w0 [50,  0,  0,  0]
        //   beta  (50) -> w1 [50, 50,  0,  0]  (tie on w=50 broken by "alpha" < "beta")
        //   gamma (30) -> w2 [50, 50, 30,  0]  (Management plane shares LPT load budget)
        //   delta (25) -> w3 [50, 50, 30, 25]
        //   epsilon(20)-> w3 [50, 50, 30, 45]
        //   zeta  (10) -> w2 [50, 50, 40, 45]
        let (beta, beta_workers) = make_mock("beta", BackgroundPlane::Shadow, BackgroundScope::NodeSingleton, 50);
        let (zeta, zeta_workers) = make_mock("zeta", BackgroundPlane::Shadow, BackgroundScope::NodeSingleton, 10);
        let (alpha, alpha_workers) = make_mock("alpha", BackgroundPlane::Shadow, BackgroundScope::NodeSingleton, 50);
        let (disabled, disabled_workers) = make_mock("disabled", BackgroundPlane::Shadow, BackgroundScope::NodeSingleton, 0);
        let (epsilon, epsilon_workers) = make_mock("epsilon", BackgroundPlane::Shadow, BackgroundScope::NodeSingleton, 20);
        let (delta, delta_workers) = make_mock("delta", BackgroundPlane::Shadow, BackgroundScope::NodeSingleton, 25);
        let (gamma, gamma_workers) = make_mock("gamma", BackgroundPlane::Management, BackgroundScope::NodeSingleton, 30);
        let (per_worker, per_worker_runs) = make_mock("per_worker", BackgroundPlane::Shadow, BackgroundScope::PerWorker, 15);

        let plugins = vec![beta, zeta, alpha, disabled, epsilon, delta, gamma, per_worker];
        let mut states = (0..4).map(|_| create_plugin_task_state()).collect::<Vec<_>>();

        for w in 0..4 {
            reconcile_plugin_tasks_for_worker(
                &mut states[w],
                &plugins,
                &sups[w],
                std::slice::from_ref(&shadows[w]),
                WorkerTopology::new(w, 4),
            )
            .await;
        }

        assert_eq!(*alpha_workers.lock().unwrap(), vec![0]);
        assert_eq!(*beta_workers.lock().unwrap(), vec![1]);
        assert_eq!(*gamma_workers.lock().unwrap(), vec![2]);
        assert_eq!(*delta_workers.lock().unwrap(), vec![3]);
        assert_eq!(*epsilon_workers.lock().unwrap(), vec![3]);
        assert_eq!(*zeta_workers.lock().unwrap(), vec![2]);
        assert!(disabled_workers.lock().unwrap().is_empty());
        assert_eq!(*per_worker_runs.lock().unwrap(), vec![0, 1, 2, 3]);

        // Verify exact per-worker weight balance (excluding the 15-weight PerWorker plugin).
        let worker_singleton_loads: Vec<u32> = [
            (&alpha_workers, 50u32),
            (&beta_workers, 50),
            (&gamma_workers, 30),
            (&delta_workers, 25),
            (&epsilon_workers, 20),
            (&zeta_workers, 10),
        ]
        .iter()
        .fold(vec![0u32; 4], |mut acc, (owners, weight)| {
            let owners = owners.lock().unwrap();
            assert_eq!(owners.len(), 1);
            acc[owners[0]] += *weight;
            acc
        });
        assert_eq!(worker_singleton_loads, vec![50, 50, 40, 45]);

        for mut state in states {
            shutdown_plugin_tasks(&mut state).await;
        }
        for w in 0..4 {
            wait_tasks_idle(&sups[w]).await;
            wait_tasks_idle(&shadows[w]).await;
        }
    }

    #[tokio::test]
    async fn test_lpt_real_plugins_all_four_singletons_distributed_1_per_core() {
        let metrics = instantiate_plugin(&pull_metrics_config("metrics", "127.0.0.1:0"), &[])
            .expect("valid metrics_exporter");
        let health = instantiate_plugin(&health_probe_config("health", "127.0.0.1:0"), &[])
            .expect("valid health_probe");
        let logs = instantiate_plugin(&local_log_exporter_config("logs"), &[])
            .expect("valid log_exporter");
        let traces = instantiate_plugin(&trace_exporter_config("traces"), &[])
            .expect("valid trace_exporter");

        assert_eq!(logs.background_scope(), BackgroundScope::NodeSingleton);
        assert_eq!(traces.background_scope(), BackgroundScope::NodeSingleton);
        assert_eq!(metrics.background_scope(), BackgroundScope::NodeSingleton);
        assert_eq!(health.background_scope(), BackgroundScope::NodeSingleton);

        // Shuffled input order; LPT sorts (weight DESC, id ASC):
        //   log_exporter     (w=80, Shadow)     -> worker 0
        //   trace_exporter   (w=50, Shadow)     -> worker 1
        //   metrics_exporter (w=40, Shadow)     -> worker 2
        //   health_probe     (w=1,  Management) -> worker 3
        let plugins = vec![health, logs, traces, metrics];
        let rt = tokio::runtime::Handle::current();
        let mut states = Vec::with_capacity(4);
        let mut sups = Vec::with_capacity(4);
        let mut shadows = Vec::with_capacity(4);

        for w in 0..4 {
            let mut state = create_plugin_task_state();
            let sup = create_task_handle(rt.clone(), 16);
            let shd = create_task_handle(rt.clone(), 16);
            reconcile_plugin_tasks_for_worker(
                &mut state,
                &plugins,
                &sup,
                std::slice::from_ref(&shd),
                WorkerTopology::new(w, 4),
            )
            .await;
            states.push(state);
            sups.push(sup);
            shadows.push(shd);
        }

        // Worker 0: log_exporter (Shadow)
        assert_eq!(states[0].shadow_tasks.len(), 1);
        assert_eq!(states[0].supervisor_tasks.len(), 0);

        // Worker 1: trace_exporter (Shadow)
        assert_eq!(states[1].shadow_tasks.len(), 1);
        assert_eq!(states[1].supervisor_tasks.len(), 0);

        // Worker 2: metrics_exporter (Shadow)
        assert_eq!(states[2].shadow_tasks.len(), 1);
        assert_eq!(states[2].supervisor_tasks.len(), 0);

        // Worker 3: health_probe (Management)
        assert_eq!(states[3].shadow_tasks.len(), 0);
        assert_eq!(states[3].supervisor_tasks.len(), 1);

        for mut state in states {
            shutdown_plugin_tasks(&mut state).await;
        }
        for w in 0..4 {
            wait_tasks_idle(&sups[w]).await;
            wait_tasks_idle(&shadows[w]).await;
        }
    }

    #[tokio::test]
    async fn test_live_4_worker_metrics_exporter_pull_single_bind() {
        let probe_sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe_sock.local_addr().unwrap();
        drop(probe_sock);

        let metrics = instantiate_plugin(
            &pull_metrics_config("metrics-singleton", &addr.to_string()),
            &[],
        )
        .expect("valid metrics_exporter");
        let plugins = vec![metrics];

        let rt = tokio::runtime::Handle::current();
        let mut s0 = create_plugin_task_state();
        let mut s1 = create_plugin_task_state();
        let mut s2 = create_plugin_task_state();
        let mut s3 = create_plugin_task_state();

        let sup0 = create_task_handle(rt.clone(), 16);
        let sup1 = create_task_handle(rt.clone(), 16);
        let sup2 = create_task_handle(rt.clone(), 16);
        let sup3 = create_task_handle(rt.clone(), 16);

        let shd0 = [create_task_handle(rt.clone(), 16)];
        let shd1 = [create_task_handle(rt.clone(), 16)];
        let shd2 = [create_task_handle(rt.clone(), 16)];
        let shd3 = [create_task_handle(rt.clone(), 16)];

        tokio::join!(
            reconcile_plugin_tasks_for_worker(&mut s0, &plugins, &sup0, &shd0, WorkerTopology::new(0, 4)),
            reconcile_plugin_tasks_for_worker(&mut s1, &plugins, &sup1, &shd1, WorkerTopology::new(1, 4)),
            reconcile_plugin_tasks_for_worker(&mut s2, &plugins, &sup2, &shd2, WorkerTopology::new(2, 4)),
            reconcile_plugin_tasks_for_worker(&mut s3, &plugins, &sup3, &shd3, WorkerTopology::new(3, 4)),
        );

        assert_eq!(s0.shadow_tasks.len(), 1);
        assert!(s1.shadow_tasks.is_empty());
        assert!(s2.shadow_tasks.is_empty());
        assert!(s3.shadow_tasks.is_empty());

        let mut stream = None;
        for _ in 0..40 {
            if let Ok(conn) = tokio::net::TcpStream::connect(addr).await {
                stream = Some(conn);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut stream = stream.expect("singleton metrics exporter did not bind in time");
        assert!(
            !s0.shadow_tasks[0].join.is_finished(),
            "metrics exporter task exited prematurely (possible EADDRINUSE or panic)"
        );

        stream
            .write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut raw_resp = Vec::new();
        stream.read_to_end(&mut raw_resp).await.unwrap();
        let resp_text = String::from_utf8_lossy(&raw_resp);
        assert!(
            resp_text.starts_with("HTTP/1.1 200 OK"),
            "expected 200 OK, got: {resp_text}"
        );
        assert!(
            resp_text.contains("aurora_http_requests_total"),
            "expected OpenMetrics payload, got: {resp_text}"
        );

        shutdown_plugin_tasks(&mut s0).await;
        shutdown_plugin_tasks(&mut s1).await;
        shutdown_plugin_tasks(&mut s2).await;
        shutdown_plugin_tasks(&mut s3).await;

        wait_tasks_idle(&shd0[0]).await;
        wait_tasks_idle(&shd1[0]).await;
        wait_tasks_idle(&shd2[0]).await;
        wait_tasks_idle(&shd3[0]).await;
    }
}
