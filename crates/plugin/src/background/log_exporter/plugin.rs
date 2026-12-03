use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_observability::{TelemetryStore, global_telemetry_store};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::config::{EtpLogTargetConfig, LocalLogTargetConfig, LogExporterConfig, LogTargetConfig};
use super::providers::{EtpLogAttachment, LogProvider};
use crate::background::BackgroundPlugin;
use crate::capability::{Direction, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;

enum TargetSlot {
    Local(LocalLogTargetConfig),
    Etp {
        config: Box<EtpLogTargetConfig>,
        attachment: OnceLock<EtpLogAttachment>,
    },
}

pub struct LogExporterPlugin {
    pub id: String,
    slots: Vec<TargetSlot>,
    pub telemetry_store: Arc<TelemetryStore>,
}

impl LogExporterPlugin {
    pub fn new(id: impl Into<String>, config: LogExporterConfig) -> Result<Self, PluginError> {
        Self::with_store(id, config, Arc::clone(global_telemetry_store()))
    }

    pub fn with_store(
        id: impl Into<String>,
        config: LogExporterConfig,
        telemetry_store: Arc<TelemetryStore>,
    ) -> Result<Self, PluginError> {
        let slots = config
            .targets
            .into_iter()
            .map(|t| match t {
                LogTargetConfig::Local(local) => TargetSlot::Local(local),
                LogTargetConfig::Etp(etp) => TargetSlot::Etp {
                    config: etp,
                    attachment: OnceLock::new(),
                },
            })
            .collect();

        Ok(Self {
            id: id.into(),
            slots,
            telemetry_store,
        })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let validated =
            super::validation::validate_log_exporter_config(&config.id, &config.config)?;
        Self::with_store(&config.id, validated, Arc::clone(global_telemetry_store()))
    }
}

impl BackgroundPlugin for LogExporterPlugin {
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        80
    }

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Background
    }

    #[inline(always)]
    fn scope(&self) -> crate::background::BackgroundScope {
        crate::background::BackgroundScope::NodeSingleton
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::default()
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::empty()
    }

    fn etp_ids(&self) -> Vec<&str> {
        self.slots
            .iter()
            .filter_map(|slot| match slot {
                TargetSlot::Local(_) => None,
                TargetSlot::Etp { config, .. } => Some(config.etp_id.as_str()),
            })
            .collect()
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        let mut matched = false;
        for slot in &self.slots {
            if let TargetSlot::Etp { config, attachment } = slot
                && config.etp_id == instance.id
            {
                let built = EtpLogAttachment::from_etp_instance(&self.id, config, instance)?;
                let _ = attachment.set(built);
                matched = true;
            }
        }
        if !matched {
            return Err(PluginError::Config(format!(
                "Log exporter plugin '{}' received unexpected ETP '{}'",
                self.id, instance.id
            )));
        }
        Ok(())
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
                name: "log_exporter",
                task_weight: weight,
                fut: async move {
                    if let Err(e) = Arc::clone(&self).execute(shutdown).await {
                        tracing::error!(plugin = %id, error = %e, "Log exporter exited with error");
                    }
                },
            },
        ))
    }
}

impl LogExporterPlugin {
    pub async fn execute(
        self: Arc<Self>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<(), PluginError> {
        let mut providers = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let provider = match slot {
                TargetSlot::Local(cfg) => LogProvider::from_local(cfg.clone()),
                TargetSlot::Etp { config, attachment } => {
                    let attached = attachment.get().ok_or_else(|| {
                        PluginError::Config(format!(
                            "Log exporter plugin '{}' has no attached ETP for etp_id '{}'",
                            self.id, config.etp_id
                        ))
                    })?;
                    LogProvider::from_attachment(attached)?
                }
            };
            providers.push(provider);
        }

        if providers.len() == 1
            && let Some(provider) = providers.pop()
        {
            return run_target_loop(
                self.id.clone(),
                provider,
                Arc::clone(&self.telemetry_store),
                shutdown,
            )
            .await;
        }

        let mut set = JoinSet::new();
        for provider in providers {
            let plugin_id = self.id.clone();
            let store = Arc::clone(&self.telemetry_store);
            let rx = shutdown.clone();
            set.spawn(async move { run_target_loop(plugin_id, provider, store, rx).await });
        }

        while let Some(res) = set.join_next().await {
            res.map_err(|e| PluginError::Config(format!("Log target task panicked: {e}")))??;
        }
        Ok(())
    }
}

async fn run_target_loop(
    plugin_id: String,
    mut provider: LogProvider,
    telemetry_store: Arc<TelemetryStore>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), PluginError> {
    provider.prepare().await?;

    let target_name = provider.name();
    let max_batches = provider.max_drain_batches();
    let subscriber = telemetry_store.subscribe(max_batches.max(256));
    let mut interval = tokio::time::interval(Duration::from_millis(provider.flush_interval_ms()));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut consecutive_failures: u32 = 0;
    let mut cooldown_until: Option<tokio::time::Instant> = None;

    loop {
        let is_shutting_down = tokio::select! {
            _ = interval.tick() => false,
            _ = subscriber.wait_for_batch_threshold() => false,
            _ = shutdown.changed() => *shutdown.borrow(),
        };

        if cooldown_until.is_some_and(|until| tokio::time::Instant::now() < until) {
            let _ = subscriber.drain_batches(max_batches);
            tracing::debug!(
                plugin_id = %plugin_id,
                provider = %target_name,
                "Log provider in 30s cool-down; discarded batches to protect memory"
            );
        } else {
            if cooldown_until.is_some() {
                cooldown_until = None;
                consecutive_failures = 0;
                tracing::info!(
                    plugin_id = %plugin_id,
                    provider = %target_name,
                    "Log provider cool-down ended; resuming exports"
                );
            }

            let batches = subscriber.drain_batches(max_batches);
            if !batches.is_empty() {
                match provider.flush_batches(&batches).await {
                    Ok(_) => {
                        consecutive_failures = 0;
                    }
                    Err(e) => {
                        consecutive_failures += 1;
                        tracing::warn!(
                            plugin_id = %plugin_id,
                            provider = %target_name,
                            error = %e,
                            attempt = consecutive_failures,
                            "Failed to export log batch"
                        );
                        if consecutive_failures > 10 {
                            tracing::warn!(
                                plugin_id = %plugin_id,
                                provider = %target_name,
                                "Log provider failed 10 consecutive times; entering 30s cool-down"
                            );
                            cooldown_until =
                                Some(tokio::time::Instant::now() + Duration::from_secs(30));
                            consecutive_failures = 0;
                        } else if provider.uses_exponential_backoff() && !is_shutting_down {
                            let backoff_ms = (100u64
                                .saturating_mul(1u64 << (consecutive_failures - 1).min(31)))
                            .min(2000);
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                        }
                    }
                }
            }
        }

        if is_shutting_down {
            tracing::info!(
                plugin_id = %plugin_id,
                provider = %target_name,
                "Log target shutting down"
            );
            break;
        }
    }

    Ok(())
}
