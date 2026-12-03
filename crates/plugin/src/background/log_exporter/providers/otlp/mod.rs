mod json;
mod proto;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::otlp::OtlpProtocol;
use aurora_observability::TelemetryBatch;
use bytes::BytesMut;

use crate::background::log_exporter::config::OtlpLogTargetConfig;
use crate::error::PluginError;

use self::json::{OtlpJsonEnvelope, format_otlp_records_json};
use self::proto::OtlpProtoWireEnvelope;
use self::wire::OtlpLogsWireTemplate;

pub(super) const OTLP_SCHEMA_URL: &[u8] = b"https://opentelemetry.io/schemas/1.26.0";

enum OtlpLogFormatter {
    Json(OtlpJsonEnvelope),
    Proto {
        envelope: OtlpProtoWireEnvelope,
        records_buf: Vec<u8>,
    },
}

pub(in crate::background::log_exporter) struct OtlpLogProvider {
    etp: Arc<EtpInstance>,
    pub(in crate::background::log_exporter) flush_interval_ms: u64,
    request_timeout: Duration,
    wire_template: OtlpLogsWireTemplate,
    formatter: OtlpLogFormatter,
    head_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    resp_buf: Vec<u8>,
    grpc_buf: BytesMut,
}

impl OtlpLogProvider {
    pub(in crate::background::log_exporter) fn new(
        etp: Arc<EtpInstance>,
        cfg: &OtlpLogTargetConfig,
    ) -> Result<Self, PluginError> {
        let etp_cfg = etp.otlp_config()?;
        let wire_template = wire::bake_wire_template(etp_cfg)?;
        let formatter = if matches!(etp_cfg.protocol, OtlpProtocol::HttpJson) {
            OtlpLogFormatter::Json(OtlpJsonEnvelope::new(&cfg.service_name))
        } else {
            OtlpLogFormatter::Proto {
                envelope: OtlpProtoWireEnvelope::new(&cfg.service_name),
                records_buf: Vec::with_capacity(32 * 1024),
            }
        };
        Ok(Self {
            etp,
            flush_interval_ms: cfg.flush_interval_ms.max(50),
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            wire_template,
            formatter,
            head_buf: Vec::with_capacity(512),
            payload_buf: Vec::with_capacity(32 * 1024),
            resp_buf: Vec::with_capacity(1024),
            grpc_buf: BytesMut::with_capacity(32 * 1024),
        })
    }

    pub(in crate::background::log_exporter) fn name(&self) -> &'static str {
        "otlp"
    }

    pub(in crate::background::log_exporter) async fn flush_batches(
        &mut self,
        batches: &[TelemetryBatch],
    ) -> Result<usize, PluginError> {
        let record_count = match &mut self.formatter {
            OtlpLogFormatter::Json(env) => {
                format_otlp_records_json(batches, env, &mut self.payload_buf)
            }
            OtlpLogFormatter::Proto {
                envelope,
                records_buf,
            } => envelope.format_records_wire(batches, records_buf, &mut self.payload_buf),
        };
        if record_count == 0 {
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
