mod json;
mod proto;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::loki::LokiProtocol;
use aurora_observability::TelemetryBatch;
use bytes::BytesMut;

use crate::background::log_exporter::config::LokiTargetConfig;
use crate::error::PluginError;

use self::json::LokiJsonFormatter;
use self::proto::LokiProtoFormatter;
use self::wire::LokiWireTemplate;

enum LokiFormatter {
    Json(LokiJsonFormatter),
    Proto(LokiProtoFormatter),
}

pub(in crate::background::log_exporter) struct LokiLogProvider {
    pub(in crate::background::log_exporter) etp: Arc<EtpInstance>,
    flush_interval_ms: u64,
    request_timeout: Duration,
    wire_template: LokiWireTemplate,
    formatter: LokiFormatter,
    head_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    resp_buf: Vec<u8>,
    grpc_buf: BytesMut,
}

impl LokiLogProvider {
    pub(in crate::background::log_exporter) fn new(
        etp: Arc<EtpInstance>,
        cfg: &LokiTargetConfig,
    ) -> Result<Self, PluginError> {
        let etp_cfg = etp.loki_config()?;
        let wire_template = wire::bake_wire_template(etp_cfg)?;
        let (formatter, head_cap, resp_cap) = match etp_cfg.protocol {
            LokiProtocol::Http => (
                LokiFormatter::Json(LokiJsonFormatter::new(&cfg.service_name, &cfg.labels)),
                512,
                1024,
            ),
            LokiProtocol::Grpc => (
                LokiFormatter::Proto(LokiProtoFormatter::new(&cfg.service_name, &cfg.labels)),
                0,
                0,
            ),
        };
        Ok(Self {
            etp,
            flush_interval_ms: cfg.flush_interval_ms,
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            wire_template,
            formatter,
            head_buf: Vec::with_capacity(head_cap),
            payload_buf: Vec::with_capacity(32 * 1024),
            resp_buf: Vec::with_capacity(resp_cap),
            grpc_buf: BytesMut::new(),
        })
    }

    pub(in crate::background::log_exporter) fn flush_interval_ms(&self) -> u64 {
        self.flush_interval_ms
    }

    pub(in crate::background::log_exporter) async fn flush_batches(
        &mut self,
        batches: &[TelemetryBatch],
    ) -> Result<usize, PluginError> {
        let record_count = match &mut self.formatter {
            LokiFormatter::Json(f) => f.format_batches(batches, &mut self.payload_buf),
            LokiFormatter::Proto(f) => f.format_batches(batches, &mut self.payload_buf),
        };
        if record_count == 0 || self.payload_buf.is_empty() {
            return Ok(0);
        }

        wire::push_logs(
            &self.etp,
            &self.wire_template,
            &mut self.head_buf,
            &self.payload_buf,
            &mut self.resp_buf,
            &mut self.grpc_buf,
            self.request_timeout,
        )
        .await?;

        Ok(record_count)
    }
}
