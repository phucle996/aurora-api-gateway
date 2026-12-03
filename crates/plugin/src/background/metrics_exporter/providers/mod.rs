use std::sync::Arc;

use aurora_etp::{EtpInstance, EtpKind};
use aurora_observability::MetricsStore;

use crate::error::PluginError;

use super::config::{
    MetricsPushTargetConfig, OtlpMetricsPushConfig, PrometheusPullConfig, StatsdMetricsPushConfig,
};

mod otlp;
mod prometheus;
mod statsd;

use self::otlp::OtlpMetricsProvider;
use self::prometheus::PrometheusExporter;
use self::statsd::StatsdMetricsProvider;

#[derive(Clone)]
pub(super) enum EtpMetricsAttachment {
    Otlp {
        etp: Arc<EtpInstance>,
        config: OtlpMetricsPushConfig,
    },
    Statsd {
        etp: Arc<EtpInstance>,
        config: StatsdMetricsPushConfig,
    },
}

impl EtpMetricsAttachment {
    pub(super) fn from_etp_instance(
        plugin_id: &str,
        cfg: &MetricsPushTargetConfig,
        instance: &EtpInstance,
    ) -> Result<Self, PluginError> {
        if let Some(expected) = cfg
            .etp_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !expected.eq_ignore_ascii_case(instance.kind.as_str())
        {
            return Err(PluginError::Config(format!(
                "Metrics plugin '{plugin_id}' expected etp_kind '{expected}' for etp_id '{}', got '{}'",
                cfg.etp_id, instance.kind
            )));
        }

        match instance.kind {
            EtpKind::Otlp => Ok(Self::Otlp {
                etp: Arc::new(instance.clone()),
                config: cfg.resolve_otlp()?,
            }),
            EtpKind::Statsd => Ok(Self::Statsd {
                etp: Arc::new(instance.clone()),
                config: cfg.resolve_statsd()?,
            }),
            _ => Err(PluginError::Config(format!(
                "Metrics plugin '{plugin_id}' requires an 'otlp' or 'statsd' ETP for etp_id '{}', got '{}'",
                cfg.etp_id, instance.kind
            ))),
        }
    }
}

pub(super) enum MetricsProvider {
    Pull(Arc<PrometheusExporter>),
    Otlp(Box<OtlpMetricsProvider>),
    Statsd(Box<StatsdMetricsProvider>),
}

impl MetricsProvider {
    pub(super) fn from_pull(
        cfg: PrometheusPullConfig,
        store: Arc<MetricsStore>,
    ) -> Result<Self, PluginError> {
        Ok(Self::Pull(Arc::new(PrometheusExporter::new(cfg, store)?)))
    }

    pub(super) fn from_attachment(attachment: &EtpMetricsAttachment) -> Result<Self, PluginError> {
        match attachment {
            EtpMetricsAttachment::Otlp { etp, config } => Ok(Self::Otlp(Box::new(
                OtlpMetricsProvider::new(Arc::clone(etp), config)?,
            ))),
            EtpMetricsAttachment::Statsd { etp, config } => Ok(Self::Statsd(Box::new(
                StatsdMetricsProvider::new(Arc::clone(etp), config)?,
            ))),
        }
    }
}
