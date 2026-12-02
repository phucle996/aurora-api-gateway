//! OpenTelemetry OTLP Metrics Push Provider (`metrics_exporter::providers::otlp`).
//!
//! ```text
//!   OtlpMetricsProvider::push_tick(&store)
//!     |-- OtlpTemporality::Delta      -> snapshot.delta_since(&prev) -> encode_snapshot()
//!     '-- OtlpTemporality::Cumulative -> snapshot                     -> encode_snapshot()
//!                                                                           |
//!                                                                           v
//!                                                            wire::push_metrics() -> prev = snapshot
//! ```

pub mod json;
pub mod proto;
pub mod wire;

use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::otlp::{OtlpProtocol};
use aurora_observability::{MetricsSnapshot, MetricsStore};

use crate::background::metrics_exporter::config::{OtlpMetricsPushConfig, OtlpTemporality};
use crate::error::PluginError;

use self::json::OtlpJsonTemplate;
use self::proto::{OtlpProtoTemplate, format_otlp_metrics_proto_into};
use self::wire::OtlpMetricsWireTemplate;

enum OtlpMetricsEncoder {
    Json(OtlpJsonTemplate),
    Proto(Box<OtlpProtoTemplate>),
}

pub struct OtlpMetricsProvider {
    pub etp: Arc<EtpInstance>,
    pub interval: Duration,
    pub request_timeout: Duration,
    pub temporality: OtlpTemporality,
    started_at_nanos: u64,
    wire_template: OtlpMetricsWireTemplate,
    encoder: OtlpMetricsEncoder,
    head_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    resp_buf: Vec<u8>,
    prev_snapshot: MetricsSnapshot,
}

impl OtlpMetricsProvider {
    pub fn new(etp: Arc<EtpInstance>, cfg: &OtlpMetricsPushConfig) -> Result<Self, PluginError> {
        let etp_cfg = etp.otlp_config()?;
        let wire_template = wire::bake_wire_template(etp_cfg)?;
        let encoder = if matches!(etp_cfg.protocol, OtlpProtocol::HttpJson) {
            OtlpMetricsEncoder::Json(OtlpJsonTemplate::new(&cfg.service_name, cfg.temporality))
        } else {
            OtlpMetricsEncoder::Proto(Box::new(OtlpProtoTemplate::new(
                &cfg.service_name,
                cfg.temporality,
            )))
        };
        let started_at_nanos = aurora_engine::clock::now_unix_nanos();
        let mut prev_snapshot = MetricsSnapshot::zero();
        prev_snapshot.captured_at_nanos = started_at_nanos;
        Ok(Self {
            etp,
            interval: Duration::from_secs(cfg.interval_secs),
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            temporality: cfg.temporality,
            started_at_nanos,
            wire_template,
            encoder,
            head_buf: Vec::with_capacity(512),
            payload_buf: Vec::with_capacity(32 * 1024),
            resp_buf: Vec::with_capacity(1024),
            prev_snapshot,
        })
    }

    pub async fn push_tick(&mut self, store: &MetricsStore) -> Result<(), PluginError> {
        let snapshot = store.snapshot();
        match self.temporality {
            OtlpTemporality::Delta => {
                let delta = snapshot.delta_since(&self.prev_snapshot);
                let start_ns = if self.prev_snapshot.captured_at_nanos > 0 {
                    self.prev_snapshot.captured_at_nanos
                } else {
                    self.started_at_nanos
                };
                self.encode_snapshot(&delta, start_ns);
            }
            OtlpTemporality::Cumulative => {
                self.encode_snapshot(&snapshot, self.started_at_nanos);
            }
        }

        wire::push_metrics(
            &self.etp,
            &self.wire_template,
            &mut self.head_buf,
            &self.payload_buf,
            &mut self.resp_buf,
            self.request_timeout,
        )
        .await?;

        self.prev_snapshot = snapshot;
        Ok(())
    }

    fn encode_snapshot(&mut self, snapshot: &MetricsSnapshot, start_time_nanos: u64) {
        match &mut self.encoder {
            OtlpMetricsEncoder::Json(t) => {
                t.format_into(snapshot, start_time_nanos, &mut self.payload_buf)
            }
            OtlpMetricsEncoder::Proto(t) => {
                format_otlp_metrics_proto_into(t, snapshot, start_time_nanos, &mut self.payload_buf)
            }
        }
    }
}
