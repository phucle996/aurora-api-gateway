//! Background Execution Stage Plugins (`BackgroundPlugin`).
//!
//! ```text
//!   Scheduling Planes:
//!   ├── BackgroundPlane::Shadow      ──► aurora-shadow-{i} (SCHED_IDLE)
//!   │     ├── log_exporter           ──► local streams + ETP log targets
//!   │     ├── metrics_exporter       ──► Prometheus pull scrape + ETP push targets
//!   │     └── trace_exporter         ──► ETP distributed span targets (OTLP)
//!   └── BackgroundPlane::Management  ──► aurora-supervisor (SCHED_OTHER, unpinned)
//!         └── health_probe           ──► local liveness / readiness HTTP endpoint + watchdog
//! ```
//!
//! # Strict Architectural Invariants
//! - **Background-Only**: Background plugins MUST NEVER bind or poll client traffic sockets.
//! - **Non-blocking Telemetry**: Telemetry is extracted via lock-free atomic snapshots
//!   (`MetricsStore::snapshot`) and SPSC record rings (`TelemetryStore`), guaranteeing zero write
//!   contention on Data Plane worker hot paths.

use std::sync::Arc;
use tokio::sync::watch;

use crate::capability::{Direction, PluginCapability, SupportedProtocols};
use crate::error::PluginError;
use crate::task::TaskHandle;

pub mod health_probe;
pub mod log_exporter;
pub mod metrics_exporter;
pub mod trace_exporter;

pub use crate::config::OutboundTlsConfig;
pub use health_probe::{HealthProbeConfig, HealthProbePlugin, HealthState};
pub use log_exporter::{LogExporterConfig, LogExporterPlugin};
pub use metrics_exporter::{MetricsExporterConfig, MetricsExporterPlugin};
pub use trace_exporter::{TraceExporterConfig, TraceExporterPlugin};

/// Host execution plane assigned to a background plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundPlane {
    /// Core-sharded shadow worker pool (`aurora-shadow-{i}`, `SCHED_IDLE`).
    #[default]
    Shadow,
    /// Dedicated process-level control/supervisor runtime (`aurora-supervisor`, `SCHED_OTHER`).
    Management,
}

/// Process ownership scope for background plugins under multi-worker deployments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundScope {
    /// Runs independently inside every worker process (e.g. thread/process-local telemetry).
    #[default]
    PerWorker,
    /// Must run on exactly one worker process across the node, assigned via greedy LPT.
    NodeSingleton,
}

/// Contract for plugins operating as background logistics or management services.
pub trait BackgroundPlugin: Send + Sync {
    /// Unique identifier of this background plugin instance.
    fn id(&self) -> &str;

    /// Spawns the monomorphized concrete service loop directly onto `handle`.
    fn spawn_task(
        self: Arc<Self>,
        handle: &TaskHandle,
        shutdown: watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>>;

    /// Execution plane hosting this plugin (`Shadow` by default).
    #[inline(always)]
    fn plane(&self) -> BackgroundPlane {
        BackgroundPlane::Shadow
    }

    /// Process ownership scope for multi-worker deployments (`PerWorker` by default).
    #[inline(always)]
    fn scope(&self) -> BackgroundScope {
        BackgroundScope::PerWorker
    }

    /// Declares the reverse-permission capabilities (always default None for background services).
    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::default()
    }

    /// Hardcoded network/application protocols supported by this plugin.
    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::empty()
    }

    /// Execution direction. Always [`Direction::Background`] for background plugins.
    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Background
    }

    /// Explicit scalar `u8` scheduling weight (`0` = disabled, `1..=100` = weighted daemon).
    fn task_weight(&self) -> u8;

    /// Returns all External Third-Party (`aurora-etp`) pool identifiers referenced by this
    /// background plugin (empty for local/pull-only background services).
    #[inline(always)]
    fn etp_ids(&self) -> Vec<&str> {
        Vec::new()
    }

    /// Attaches a resolved [`aurora_etp::EtpInstance`] from [`aurora_etp::EtpRegistry`] before
    /// background workers start.
    #[inline(always)]
    fn attach_etp(&self, _instance: &aurora_etp::EtpInstance) -> Result<(), PluginError> {
        Ok(())
    }

    /// Returns the shared [`HealthState`] handle when this plugin owns liveness/readiness reporting.
    #[inline(always)]
    fn health_state(&self) -> Option<&HealthState> {
        None
    }

    /// Attaches the process-wide traffic-worker watchdog heartbeats when supported by the plugin.
    #[inline(always)]
    fn attach_worker_heartbeats(&self, _heartbeats: Arc<aurora_engine::WorkerHeartbeats>) {}

    /// Stable configuration fingerprint used by management supervisors to detect changes cleanly.
    #[inline(always)]
    fn mgmt_config_fingerprint(&self) -> u64 {
        0
    }
}

/// Compile-time registry check for plugin kinds owned by the `background` stage.
#[inline]
pub fn owns_kind(kind: &str) -> bool {
    matches!(
        kind,
        "health_probe" | "log_exporter" | "metrics_exporter" | "trace_exporter"
    )
}

/// Sub-dispatcher: instantiates background plugin descriptors.
pub fn instantiate(
    config: &crate::config::PluginConfig,
) -> Result<Arc<dyn BackgroundPlugin>, PluginError> {
    match config.kind.as_str() {
        "health_probe" => {
            let probe = HealthProbePlugin::from_config(config)?;
            Ok(Arc::new(probe))
        }
        "log_exporter" => {
            let exporter = LogExporterPlugin::from_config(config)?;
            Ok(Arc::new(exporter))
        }
        "metrics_exporter" => {
            let exporter = MetricsExporterPlugin::from_config(config)?;
            Ok(Arc::new(exporter))
        }
        "trace_exporter" => {
            let exporter = TraceExporterPlugin::from_config(config)?;
            Ok(Arc::new(exporter))
        }
        other => Err(PluginError::Config(format!(
            "Unsupported background plugin kind '{other}' for plugin '{}'",
            config.id
        ))),
    }
}
