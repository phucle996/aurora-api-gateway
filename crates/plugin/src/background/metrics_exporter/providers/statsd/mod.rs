//! StatsD / DogStatsD Push Metrics Provider (`metrics_exporter::providers::statsd`).

pub mod dialect;
pub mod wire;

use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::statsd::{StatsdFlavor};
use aurora_observability::{MetricsSnapshot, MetricsStore};

use crate::background::metrics_exporter::config::StatsdMetricsPushConfig;
use crate::error::PluginError;

use self::dialect::{StatsdDialect, format_statsd_snapshot};

pub struct StatsdMetricsProvider {
    pub etp: Arc<EtpInstance>,
    pub prefix: String,
    pub dialect: StatsdDialect,
    pub interval: Duration,
    pub max_packet_size: usize,
    buffers: wire::StatsdFlushBuffers,
    prev_snapshot: MetricsSnapshot,
}

impl StatsdMetricsProvider {
    pub fn new(etp: Arc<EtpInstance>, cfg: &StatsdMetricsPushConfig) -> Self {
        let etp_cfg = etp.statsd_config();
        let prefix = match cfg.prefix.trim() {
            "" => etp_cfg
                .as_ref()
                .ok()
                .and_then(|c| c.prefix.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("aurora")
                .to_string(),
            explicit => explicit.to_string(),
        };
        let dialect = match cfg.dialect {
            Some(d) => d,
            None => match etp_cfg.as_ref().map(|c| c.flavor).unwrap_or(StatsdFlavor::Standard) {
                StatsdFlavor::Standard => StatsdDialect::Standard,
                StatsdFlavor::DogStatsd => StatsdDialect::DogStatsd,
            },
        };

        let mut buffers = wire::StatsdFlushBuffers::with_max_packet_size(cfg.max_packet_size);
        let prev_snapshot = MetricsSnapshot::zero();
        let _ = format_statsd_snapshot(
            &prev_snapshot,
            &prefix,
            dialect,
            &mut buffers.packet,
            cfg.max_packet_size,
            &mut |_| {},
        );

        Self {
            etp,
            prefix,
            dialect,
            interval: Duration::from_secs(cfg.interval_secs),
            max_packet_size: cfg.max_packet_size,
            buffers,
            prev_snapshot,
        }
    }

    pub async fn push_tick(&mut self, store: &MetricsStore) -> Result<usize, PluginError> {
        let snapshot = store.snapshot();
        let delta = snapshot.delta_since(&self.prev_snapshot);

        let (_packets, metrics_sent) = wire::flush_snapshot(
            &self.etp,
            &self.prefix,
            self.dialect,
            self.max_packet_size,
            &delta,
            &mut self.buffers,
        )
        .await?;

        self.prev_snapshot = snapshot;
        Ok(metrics_sent)
    }
}
