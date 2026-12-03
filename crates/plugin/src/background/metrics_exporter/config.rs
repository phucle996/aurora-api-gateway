use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::PluginError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsExporterConfig {
    pub targets: Vec<MetricsTargetConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum MetricsTargetConfig {
    Pull(PrometheusPullConfig),
    Push(MetricsPushTargetConfig),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrapeExporterConfig {
    pub timeout_ms: u64,
    pub max_concurrency: usize,
    pub max_buffer_size_kb: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlsExporterConfig {
    pub mode: String,
    pub cert_file: Option<String>,
    pub key_file: Option<String>,
    pub client_ca_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorsExporterConfig {
    pub enabled: bool,
    pub allow_origins: Vec<String>,
    pub allow_methods: Vec<String>,
    pub allow_headers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthExporterConfig {
    pub mode: String,
    pub token: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrometheusPullConfig {
    pub listen: String,
    pub path: String,
    pub protocol: String,
    pub scrape: ScrapeExporterConfig,
    pub tls: TlsExporterConfig,
    pub cors: CorsExporterConfig,
    pub auth: AuthExporterConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OtlpTemporality {
    #[default]
    Delta,
    Cumulative,
}

impl OtlpTemporality {
    #[inline]
    pub const fn as_otlp_proto_int(self) -> i32 {
        match self {
            Self::Delta => 1,
            Self::Cumulative => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsdDialect {
    DogStatsd,
    Standard,
}

impl FromStr for StatsdDialect {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dogstatsd" => Ok(Self::DogStatsd),
            "standard" => Ok(Self::Standard),
            other => Err(format!(
                "unknown statsd dialect '{other}' (expected 'dogstatsd' or 'standard')"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MetricsPushTargetConfig {
    pub etp_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etp_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporality: Option<OtlpTemporality>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialect: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_packet_size: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct OtlpMetricsPushConfig {
    pub etp_id: String,
    pub interval_secs: u64,
    pub request_timeout_ms: u64,
    pub service_name: String,
    pub temporality: OtlpTemporality,
}

#[derive(Debug, Clone)]
pub struct StatsdMetricsPushConfig {
    pub etp_id: String,
    pub interval_secs: u64,
    pub prefix: String,
    pub dialect: Option<StatsdDialect>,
    pub max_packet_size: usize,
}

impl MetricsPushTargetConfig {
    pub fn resolve_otlp(&self) -> Result<OtlpMetricsPushConfig, PluginError> {
        let interval_secs = self.interval_secs.unwrap_or(15);
        if !(1..=3600).contains(&interval_secs) {
            return Err(PluginError::Config(format!(
                "OTLP Metrics target '{}': interval_secs ({interval_secs}) must be in 1..=3600",
                self.etp_id
            )));
        }
        let request_timeout_ms = self.request_timeout_ms.unwrap_or(5000);
        if !(100..=60_000).contains(&request_timeout_ms) {
            return Err(PluginError::Config(format!(
                "OTLP Metrics target '{}': request_timeout_ms ({request_timeout_ms}) must be in 100..=60_000",
                self.etp_id
            )));
        }
        let service_name = self
            .service_name
            .clone()
            .unwrap_or_else(|| "aurora-edge".to_string());
        if service_name.trim().is_empty() {
            return Err(PluginError::Config(format!(
                "OTLP Metrics target '{}': service_name cannot be empty",
                self.etp_id
            )));
        }
        Ok(OtlpMetricsPushConfig {
            etp_id: self.etp_id.clone(),
            interval_secs,
            request_timeout_ms,
            service_name,
            temporality: self.temporality.unwrap_or_default(),
        })
    }

    pub fn resolve_statsd(&self) -> Result<StatsdMetricsPushConfig, PluginError> {
        let interval_secs = self.interval_secs.unwrap_or(2);
        if !(1..=3600).contains(&interval_secs) {
            return Err(PluginError::Config(format!(
                "StatsD target '{}': interval_secs ({interval_secs}) must be in 1..=3600",
                self.etp_id
            )));
        }
        let max_packet_size = self.max_packet_size.unwrap_or(1432);
        if !(256..=65507).contains(&max_packet_size) {
            return Err(PluginError::Config(format!(
                "StatsD target '{}': max_packet_size ({max_packet_size}) must be in 256..=65507",
                self.etp_id
            )));
        }
        let dialect = match self
            .dialect
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(raw.parse::<StatsdDialect>().map_err(PluginError::Config)?),
            None => None,
        };
        Ok(StatsdMetricsPushConfig {
            etp_id: self.etp_id.clone(),
            interval_secs,
            prefix: self.prefix.clone().unwrap_or_default(),
            dialect,
            max_packet_size,
        })
    }
}
