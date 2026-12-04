mod json;
mod proto;
mod wire;

pub use validation::validate_trace_exporter_config;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aurora_etp::otlp::OtlpProtocol;
use aurora_etp::{EtpInstance, EtpKind};
use aurora_observability::{TelemetryBatch, TelemetryRecord, TelemetryStore, global_telemetry_store};
use bytes::BytesMut;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;

use self::json::OtlpTraceJsonEnvelope;
use self::proto::OtlpTraceProtoEnvelope;
use self::wire::OtlpTracesWireTemplate;
use crate::background::{BackgroundPlugin, BackgroundScope};
use crate::capability::{Direction, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceExporterConfig {
    pub targets: Vec<TraceTargetConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceTargetConfig {
    pub etp_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etp_kind: Option<String>,
    #[serde(default = "default_service_name")]
    pub service_name: String,
    #[serde(default = "default_flush_interval")]
    pub flush_interval_ms: u64,
    #[serde(default = "default_max_batch_size")]
    pub max_batch_size: usize,
    #[serde(default = "default_request_timeout")]
    pub request_timeout_ms: u64,
}

fn default_service_name() -> String {
    "aurora-edge".to_string()
}

fn default_flush_interval() -> u64 {
    1000
}

fn default_max_batch_size() -> usize {
    1000
}

fn default_request_timeout() -> u64 {
    5000
}

impl Default for TraceTargetConfig {
    fn default() -> Self {
        Self {
            etp_id: String::new(),
            etp_kind: None,
            service_name: default_service_name(),
            flush_interval_ms: default_flush_interval(),
            max_batch_size: default_max_batch_size(),
            request_timeout_ms: default_request_timeout(),
        }
    }
}

pub mod validation {
    use serde_json::Value;

    use super::{TraceExporterConfig, TraceTargetConfig};
    use crate::error::PluginError;

    fn validate_trace_target(
        plugin_id: &str,
        idx: usize,
        cfg: &mut TraceTargetConfig,
    ) -> Result<(), PluginError> {
        let etp_id = cfg.etp_id.trim();
        if etp_id.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}' target[{idx}]: 'etp_id' cannot be empty"
            )));
        }
        if etp_id.len() != cfg.etp_id.len() {
            cfg.etp_id = etp_id.to_string();
        }

        if let Some(kind) = cfg.etp_kind.as_deref() {
            let trimmed = kind.trim();
            if !trimmed.eq_ignore_ascii_case("otlp") {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}' target[{idx}]: unsupported etp_kind '{trimmed}', expected 'otlp'"
                )));
            }
            cfg.etp_kind = Some("otlp".to_string());
        }

        let service = cfg.service_name.trim();
        if service.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}' target[{idx}]: 'service_name' cannot be empty"
            )));
        }
        if service.len() != cfg.service_name.len() {
            cfg.service_name = service.to_string();
        }

        if !(10..=60_000).contains(&cfg.flush_interval_ms) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}' target[{idx}]: flush_interval_ms ({}) must be in 10..=60_000",
                cfg.flush_interval_ms
            )));
        }
        if !(1..=10_000).contains(&cfg.max_batch_size) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}' target[{idx}]: max_batch_size ({}) must be in 1..=10_000",
                cfg.max_batch_size
            )));
        }
        if !(100..=60_000).contains(&cfg.request_timeout_ms) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}' target[{idx}]: request_timeout_ms ({}) must be in 100..=60_000",
                cfg.request_timeout_ms
            )));
        }
        Ok(())
    }

    pub fn validate_trace_exporter_config(
        plugin_id: &str,
        config_val: &Value,
    ) -> Result<TraceExporterConfig, PluginError> {
        let mut cfg: TraceExporterConfig =
            serde_json::from_value(config_val.clone()).map_err(|e| {
                PluginError::Config(format!(
                    "Plugin '{plugin_id}' has malformed trace_exporter config: {e}"
                ))
            })?;

        if cfg.targets.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}' (trace_exporter): 'targets' must contain at least one target"
            )));
        }

        for (idx, target) in cfg.targets.iter_mut().enumerate() {
            validate_trace_target(plugin_id, idx, target)?;
        }

        Ok(cfg)
    }
}

enum OtlpTraceEncoder {
    Json(OtlpTraceJsonEnvelope),
    Proto(OtlpTraceProtoEnvelope),
}

struct FlushFailure {
    shipped: usize,
    failed: usize,
    err: PluginError,
}

struct OtlpTraceProvider {
    etp: Arc<EtpInstance>,
    flush_interval_ms: u64,
    max_batch_size: usize,
    request_timeout: Duration,
    wire_template: OtlpTracesWireTemplate,
    encoder: OtlpTraceEncoder,
    head_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    resp_buf: Vec<u8>,
    grpc_buf: BytesMut,
}

impl OtlpTraceProvider {
    fn new(etp: Arc<EtpInstance>, cfg: &TraceTargetConfig) -> Result<Self, PluginError> {
        let etp_cfg = etp.otlp_config()?;
        let wire_template = wire::bake_wire_template(etp_cfg)?;
        let encoder = if matches!(etp_cfg.protocol, OtlpProtocol::HttpJson) {
            OtlpTraceEncoder::Json(OtlpTraceJsonEnvelope::new(&cfg.service_name))
        } else {
            OtlpTraceEncoder::Proto(OtlpTraceProtoEnvelope::new(&cfg.service_name))
        };
        let is_grpc = matches!(etp_cfg.protocol, OtlpProtocol::Grpc);
        Ok(Self {
            etp,
            flush_interval_ms: cfg.flush_interval_ms.max(10),
            max_batch_size: cfg.max_batch_size.max(1),
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            wire_template,
            encoder,
            head_buf: Vec::with_capacity(512),
            payload_buf: Vec::with_capacity(32 * 1024),
            resp_buf: Vec::with_capacity(1024),
            grpc_buf: BytesMut::with_capacity(if is_grpc { 32 * 1024 } else { 0 }),
        })
    }

    async fn flush_batches(&mut self, batches: &[TelemetryBatch]) -> Result<usize, FlushFailure> {
        let total_spans: usize = batches.iter().map(|b| b.len()).sum();
        if total_spans == 0 {
            return Ok(0);
        }

        let mut total_shipped = 0usize;
        let mut batch_idx = 0usize;
        let mut rec_offset = 0usize;
        let mut chunk: Vec<&[TelemetryRecord]> = Vec::with_capacity(batches.len().min(16));

        while fill_span_chunk(
            batches,
            &mut batch_idx,
            &mut rec_offset,
            self.max_batch_size,
            &mut chunk,
        ) {
            let span_count = match &mut self.encoder {
                OtlpTraceEncoder::Json(env) => env.format_spans(&chunk, &mut self.payload_buf),
                OtlpTraceEncoder::Proto(env) => env.format_spans(&chunk, &mut self.payload_buf),
            };
            if span_count == 0 {
                continue;
            }
            if let Err(err) = wire::push_traces(
                &self.etp,
                &self.wire_template,
                &mut self.head_buf,
                &self.payload_buf,
                &mut self.resp_buf,
                &mut self.grpc_buf,
                self.request_timeout,
            )
            .await
            {
                return Err(FlushFailure {
                    shipped: total_shipped,
                    failed: total_spans.saturating_sub(total_shipped),
                    err,
                });
            }
            total_shipped += span_count;
        }

        Ok(total_shipped)
    }
}

fn fill_span_chunk<'a>(
    batches: &'a [TelemetryBatch],
    batch_idx: &mut usize,
    rec_offset: &mut usize,
    max_spans: usize,
    out: &mut Vec<&'a [TelemetryRecord]>,
) -> bool {
    out.clear();
    let mut remaining = max_spans;
    while *batch_idx < batches.len() && remaining > 0 {
        let recs = batches[*batch_idx].as_ref();
        if *rec_offset >= recs.len() {
            *batch_idx += 1;
            *rec_offset = 0;
            continue;
        }
        let take = (recs.len() - *rec_offset).min(remaining);
        out.push(&recs[*rec_offset..*rec_offset + take]);
        *rec_offset += take;
        remaining -= take;
        if *rec_offset >= recs.len() {
            *batch_idx += 1;
            *rec_offset = 0;
        }
    }
    !out.is_empty()
}

struct TargetSlot {
    config: TraceTargetConfig,
    etp: OnceLock<Arc<EtpInstance>>,
}

pub struct TraceExporterPlugin {
    pub id: String,
    pub config: TraceExporterConfig,
    slots: Vec<TargetSlot>,
    pub telemetry_store: Arc<TelemetryStore>,
    pub shipped_spans: Arc<AtomicU64>,
    pub failed_spans: Arc<AtomicU64>,
}

impl TraceExporterPlugin {
    pub fn new(id: impl Into<String>, config: TraceExporterConfig) -> Result<Self, PluginError> {
        Self::with_store(id, config, Arc::clone(global_telemetry_store()))
    }

    pub fn with_store(
        id: impl Into<String>,
        config: TraceExporterConfig,
        telemetry_store: Arc<TelemetryStore>,
    ) -> Result<Self, PluginError> {
        let slots = config
            .targets
            .iter()
            .map(|t| TargetSlot {
                config: t.clone(),
                etp: OnceLock::new(),
            })
            .collect();

        Ok(Self {
            id: id.into(),
            config,
            slots,
            telemetry_store,
            shipped_spans: Arc::new(AtomicU64::new(0)),
            failed_spans: Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let validated =
            validation::validate_trace_exporter_config(&config.id, &config.config)?;
        Self::with_store(&config.id, validated, Arc::clone(global_telemetry_store()))
    }

    pub async fn execute(
        self: Arc<Self>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<(), PluginError> {
        let mut providers = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let etp = slot.etp.get().ok_or_else(|| {
                PluginError::Config(format!(
                    "Trace exporter plugin '{}' has no attached ETP for etp_id '{}'",
                    self.id, slot.config.etp_id
                ))
            })?;
            providers.push(OtlpTraceProvider::new(Arc::clone(etp), &slot.config)?);
        }

        if providers.len() == 1
            && let Some(provider) = providers.pop()
        {
            return run_trace_loop(
                self.id.clone(),
                provider,
                Arc::clone(&self.telemetry_store),
                Arc::clone(&self.shipped_spans),
                Arc::clone(&self.failed_spans),
                shutdown,
            )
            .await;
        }

        let mut set = JoinSet::new();
        for provider in providers {
            let plugin_id = self.id.clone();
            let store = Arc::clone(&self.telemetry_store);
            let shipped = Arc::clone(&self.shipped_spans);
            let failed = Arc::clone(&self.failed_spans);
            let rx = shutdown.clone();
            set.spawn(async move {
                run_trace_loop(plugin_id, provider, store, shipped, failed, rx).await
            });
        }

        while let Some(res) = set.join_next().await {
            res.map_err(|e| PluginError::Config(format!("Trace target task panicked: {e}")))??;
        }
        Ok(())
    }
}

impl BackgroundPlugin for TraceExporterPlugin {
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        50
    }

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Background
    }

    #[inline(always)]
    fn scope(&self) -> BackgroundScope {
        BackgroundScope::NodeSingleton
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
        let mut ids = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let id = slot.config.etp_id.as_str();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        let mut matched = false;
        for slot in &self.slots {
            if slot.config.etp_id == instance.id {
                if instance.kind != EtpKind::Otlp {
                    return Err(PluginError::Config(format!(
                        "Trace plugin '{}' requires an 'otlp' ETP for etp_id '{}', got '{}'",
                        self.id, slot.config.etp_id, instance.kind
                    )));
                }
                let _ = slot.etp.set(Arc::new(instance.clone()));
                matched = true;
            }
        }
        if !matched {
            return Err(PluginError::Config(format!(
                "Trace exporter plugin '{}' received unexpected ETP '{}'",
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
                name: "trace_exporter",
                task_weight: weight,
                fut: async move {
                    if let Err(e) = Arc::clone(&self).execute(shutdown).await {
                        tracing::error!(plugin = %id, error = %e, "Trace exporter exited with error");
                    }
                },
            },
        ))
    }
}

async fn run_trace_loop(
    plugin_id: String,
    mut provider: OtlpTraceProvider,
    telemetry_store: Arc<TelemetryStore>,
    shipped_spans: Arc<AtomicU64>,
    failed_spans: Arc<AtomicU64>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), PluginError> {
    let subscriber = telemetry_store.subscribe(256);
    let mut interval = tokio::time::interval(Duration::from_millis(provider.flush_interval_ms));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut consecutive_failures: u32 = 0;
    let mut cooldown_until: Option<tokio::time::Instant> = None;

    loop {
        let is_shutting_down = tokio::select! {
            _ = interval.tick() => false,
            _ = subscriber.wait_for_batch_threshold() => false,
            res = shutdown.changed() => res.is_err() || *shutdown.borrow(),
        };

        if cooldown_until.is_some_and(|until| tokio::time::Instant::now() < until) {
            let _ = subscriber.drain_batches(64);
            tracing::debug!(
                plugin_id = %plugin_id,
                provider = "otlp",
                "Trace exporter in 30s cool-down; discarded batches to free RAM"
            );
        } else {
            if cooldown_until.is_some() {
                cooldown_until = None;
                consecutive_failures = 0;
            }

            let batches = subscriber.drain_batches(64);
            if !batches.is_empty() {
                let res = provider.flush_batches(&batches).await;
                drop(batches);

                match res {
                    Ok(shipped) => {
                        consecutive_failures = 0;
                        if shipped > 0 {
                            shipped_spans.fetch_add(shipped as u64, Ordering::Relaxed);
                        }
                    }
                    Err(failure) => {
                        consecutive_failures += 1;
                        if failure.shipped > 0 {
                            shipped_spans.fetch_add(failure.shipped as u64, Ordering::Relaxed);
                        }
                        if failure.failed > 0 {
                            failed_spans.fetch_add(failure.failed as u64, Ordering::Relaxed);
                        }
                        tracing::warn!(
                            plugin_id = %plugin_id,
                            provider = "otlp",
                            error = %failure.err,
                            failed_spans = failure.failed,
                            attempt = consecutive_failures,
                            "Failed to push trace spans payload"
                        );
                        if consecutive_failures <= 10 {
                            if !is_shutting_down {
                                let backoff_ms = (100u64
                                    .saturating_mul(1u64 << (consecutive_failures - 1).min(31)))
                                .min(2000);
                                let stopped = tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => false,
                                    res = shutdown.changed() => res.is_err() || *shutdown.borrow(),
                                };
                                if stopped {
                                    break;
                                }
                            }
                        } else {
                            cooldown_until =
                                Some(tokio::time::Instant::now() + Duration::from_secs(30));
                            consecutive_failures = 0;
                        }
                    }
                }
            }
        }

        if is_shutting_down {
            break;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_config() {
        let valid = json!({
            "targets": [{
                "etp_id": " otlp-main ",
                "etp_kind": "OTLP",
                "service_name": " aurora-edge ",
                "flush_interval_ms": 500,
                "max_batch_size": 256,
                "request_timeout_ms": 5000
            }]
        });
        let cfg = validate_trace_exporter_config("trace_exporter", &valid).unwrap();
        assert_eq!(cfg.targets[0].etp_id, "otlp-main");
        assert_eq!(cfg.targets[0].etp_kind.as_deref(), Some("otlp"));
        assert_eq!(cfg.targets[0].service_name, "aurora-edge");

        assert!(validate_trace_exporter_config("t", &json!({ "targets": [] })).is_err());
        assert!(
            validate_trace_exporter_config("t", &json!({ "targets": [{ "etp_id": "" }] })).is_err()
        );
        assert!(
            validate_trace_exporter_config(
                "t",
                &json!({ "targets": [{ "etp_id": "a", "etp_kind": "loki" }] })
            )
            .is_err()
        );
    }

    #[test]
    fn etp_ids_dedup_and_chunking() {
        let cfg = TraceExporterConfig {
            targets: vec![
                TraceTargetConfig {
                    etp_id: "otlp-a".into(),
                    ..Default::default()
                },
                TraceTargetConfig {
                    etp_id: "otlp-a".into(),
                    ..Default::default()
                },
                TraceTargetConfig {
                    etp_id: "otlp-b".into(),
                    ..Default::default()
                },
            ],
        };
        let plugin = TraceExporterPlugin::new("traces", cfg).unwrap();
        assert_eq!(plugin.etp_ids(), vec!["otlp-a", "otlp-b"]);

        let b1 = TelemetryBatch::from_arc(Arc::from([TelemetryRecord::zeroed(); 3]));
        let b2 = TelemetryBatch::from_arc(Arc::from([TelemetryRecord::zeroed(); 4]));
        let batches = [b1, b2];
        let mut bi = 0;
        let mut ro = 0;
        let mut chunk = Vec::new();
        let mut sizes = Vec::new();
        while fill_span_chunk(&batches, &mut bi, &mut ro, 2, &mut chunk) {
            sizes.push(chunk.iter().map(|s| s.len()).sum::<usize>());
        }
        assert_eq!(sizes, vec![2, 2, 2, 1]);
    }
}
