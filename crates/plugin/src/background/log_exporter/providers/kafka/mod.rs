//! Kafka Access Log Provider (`log_exporter::providers::kafka`).
//!
//! ```text
//!   Startup:
//!     prepare() ──► KafkaWireState::refresh_metadata() (non-fatal warn if broker offline)
//!
//!   Flush Tick:
//!     flush_batches(batches)
//!         ├─► chunk all records into slices <= max_batch_size (zero silent drop)
//!         '-- wire_state.produce_records(&records_buf) ──► sum shipped count
//! ```

pub mod compress;
pub mod format;
pub mod protocol;
pub mod wire;

use std::sync::Arc;

use aurora_etp::EtpInstance;
use aurora_observability::{TelemetryBatch, TelemetryRecord};

use crate::background::log_exporter::config::KafkaTargetConfig;
use crate::error::PluginError;

use self::wire::KafkaWireState;

pub struct KafkaLogProvider {
    pub etp_id: String,
    pub topic: String,
    pub flush_interval_ms: u64,
    pub max_batch_size: usize,
    wire_state: KafkaWireState,
    records_buf: Vec<TelemetryRecord>,
}

impl KafkaLogProvider {
    pub fn new(etp: Arc<EtpInstance>, cfg: &KafkaTargetConfig) -> Result<Self, PluginError> {
        let etp_id = etp.id.clone();
        let wire_state = KafkaWireState::new(etp, cfg)?;
        Ok(Self {
            etp_id,
            topic: cfg.topic.clone(),
            flush_interval_ms: cfg.flush_interval_ms.max(100),
            max_batch_size: cfg.max_batch_size,
            wire_state,
            records_buf: Vec::with_capacity(cfg.max_batch_size),
        })
    }

    pub fn name(&self) -> &'static str {
        "kafka"
    }

    pub async fn prepare(&mut self) -> Result<(), PluginError> {
        if let Err(e) = self.wire_state.refresh_metadata().await {
            tracing::warn!(
                etp_id = %self.etp_id,
                error = %e,
                topic = %self.topic,
                "Could not fetch Kafka topic metadata on startup (will retry during push)"
            );
        }
        Ok(())
    }

    pub async fn flush_batches(
        &mut self,
        batches: &[TelemetryBatch],
    ) -> Result<usize, PluginError> {
        let mut total_shipped = 0usize;
        self.records_buf.clear();

        for b in batches {
            let mut slice = b.as_ref();
            while !slice.is_empty() {
                let room = self.max_batch_size.saturating_sub(self.records_buf.len());
                if room == 0 {
                    total_shipped += self.wire_state.produce_records(&self.records_buf).await?;
                    self.records_buf.clear();
                    continue;
                }
                let take = room.min(slice.len());
                self.records_buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if self.records_buf.len() >= self.max_batch_size {
                    total_shipped += self.wire_state.produce_records(&self.records_buf).await?;
                    self.records_buf.clear();
                }
            }
        }

        if !self.records_buf.is_empty() {
            total_shipped += self.wire_state.produce_records(&self.records_buf).await?;
            self.records_buf.clear();
        }

        Ok(total_shipped)
    }
}
