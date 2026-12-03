pub(crate) mod dialect;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::statsd::StatsdFlavor;
use aurora_observability::{MetricsSnapshot, MetricsStore};

use crate::background::metrics_exporter::config::{StatsdDialect, StatsdMetricsPushConfig};
use crate::error::PluginError;

use self::dialect::StatsdTemplate;

pub(in crate::background::metrics_exporter) struct StatsdMetricsProvider {
    pub(in crate::background::metrics_exporter) etp: Arc<EtpInstance>,
    pub(in crate::background::metrics_exporter) interval: Duration,
    max_packet_size: usize,
    template: StatsdTemplate,
    buffers: wire::StatsdFlushBuffers,
    prev_snapshot: MetricsSnapshot,
}

impl StatsdMetricsProvider {
    pub(super) fn new(
        etp: Arc<EtpInstance>,
        cfg: &StatsdMetricsPushConfig,
    ) -> Result<Self, PluginError> {
        let etp_cfg = etp
            .statsd_config()
            .map_err(|e| PluginError::Config(format!("Invalid StatsD ETP config: {e}")))?;
        let prefix = match cfg.prefix.trim() {
            "" => etp_cfg
                .prefix
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("aurora"),
            explicit => explicit,
        };
        let dialect = match cfg.dialect {
            Some(d) => d,
            None => match etp_cfg.flavor {
                StatsdFlavor::Standard => StatsdDialect::Standard,
                StatsdFlavor::DogStatsd => StatsdDialect::DogStatsd,
            },
        };

        let template = StatsdTemplate::new(dialect, prefix);
        let buffers = wire::StatsdFlushBuffers::with_max_packet_size(cfg.max_packet_size);

        Ok(Self {
            etp,
            interval: Duration::from_secs(cfg.interval_secs),
            max_packet_size: cfg.max_packet_size,
            template,
            buffers,
            prev_snapshot: MetricsSnapshot::zero(),
        })
    }

    pub(in crate::background::metrics_exporter) async fn push_tick(
        &mut self,
        store: &MetricsStore,
    ) -> Result<usize, PluginError> {
        let snapshot = store.snapshot();
        let delta = snapshot.delta_since(&self.prev_snapshot);

        let (_packets, metrics_sent) = wire::flush_snapshot(
            &self.etp,
            &self.template,
            self.max_packet_size,
            &delta,
            &mut self.buffers,
        )
        .await?;

        self.prev_snapshot = snapshot;
        Ok(metrics_sent)
    }
}
