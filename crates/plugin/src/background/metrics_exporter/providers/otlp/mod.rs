mod json;
mod proto;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::otlp::OtlpProtocol;
use aurora_observability::{MetricsSnapshot, MetricsStore};
use bytes::BytesMut;

use crate::background::metrics_exporter::config::{OtlpMetricsPushConfig, OtlpTemporality};
use crate::error::PluginError;

use self::json::OtlpJsonTemplate;
use self::proto::OtlpProtoTemplate;
use self::wire::OtlpMetricsWireTemplate;

enum OtlpMetricsEncoder {
    Json(OtlpJsonTemplate),
    Proto(Box<OtlpProtoTemplate>),
}

enum TemporalityState {
    Delta { prev: Box<MetricsSnapshot> },
    Cumulative { started_at_nanos: u64 },
}

pub(in crate::background::metrics_exporter) struct OtlpMetricsProvider {
    pub(in crate::background::metrics_exporter) etp: Arc<EtpInstance>,
    pub(in crate::background::metrics_exporter) interval: Duration,
    request_timeout: Duration,
    wire_template: OtlpMetricsWireTemplate,
    encoder: OtlpMetricsEncoder,
    head_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    resp_buf: Vec<u8>,
    grpc_buf: BytesMut,
    state: TemporalityState,
}

impl OtlpMetricsProvider {
    pub(super) fn new(etp: Arc<EtpInstance>, cfg: &OtlpMetricsPushConfig) -> Result<Self, PluginError> {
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
        let state = match cfg.temporality {
            OtlpTemporality::Delta => {
                let mut prev = Box::new(MetricsSnapshot::zero());
                prev.captured_at_nanos = started_at_nanos;
                TemporalityState::Delta { prev }
            }
            OtlpTemporality::Cumulative => TemporalityState::Cumulative { started_at_nanos },
        };
        let head_cap = if matches!(etp_cfg.protocol, OtlpProtocol::Grpc) { 0 } else { 512 };
        let resp_cap = if matches!(etp_cfg.protocol, OtlpProtocol::Grpc) { 0 } else { 1024 };
        Ok(Self {
            etp,
            interval: Duration::from_secs(cfg.interval_secs),
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            wire_template,
            encoder,
            head_buf: Vec::with_capacity(head_cap),
            payload_buf: Vec::with_capacity(32 * 1024),
            resp_buf: Vec::with_capacity(resp_cap),
            grpc_buf: BytesMut::new(),
            state,
        })
    }

    pub(in crate::background::metrics_exporter) async fn push_tick(
        &mut self,
        store: &MetricsStore,
    ) -> Result<(), PluginError> {
        let snapshot = store.snapshot();
        match &self.state {
            TemporalityState::Delta { prev } => {
                let delta = snapshot.delta_since(prev);
                let start_ns = prev.captured_at_nanos;
                self.encode_snapshot(&delta, start_ns);
            }
            TemporalityState::Cumulative { started_at_nanos } => {
                self.encode_snapshot(&snapshot, *started_at_nanos);
            }
        }

        wire::push_metrics(
            &self.etp,
            &self.wire_template,
            &mut self.head_buf,
            &self.payload_buf,
            &mut self.resp_buf,
            &mut self.grpc_buf,
            self.request_timeout,
        )
        .await?;

        if let TemporalityState::Delta { prev } = &mut self.state {
            **prev = snapshot;
        }
        Ok(())
    }

    fn encode_snapshot(&mut self, snapshot: &MetricsSnapshot, start_time_nanos: u64) {
        match &mut self.encoder {
            OtlpMetricsEncoder::Json(t) => {
                t.format_into(snapshot, start_time_nanos, &mut self.payload_buf)
            }
            OtlpMetricsEncoder::Proto(t) => {
                t.update_and_encode(snapshot, start_time_nanos, &mut self.payload_buf)
            }
        }
    }
}
