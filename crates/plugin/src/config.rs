//! Declarative Plugin Configuration definition.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Upstream backend TLS configuration for background outbound HTTP/gRPC clients.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OutboundTlsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_pem: Option<String>,
    #[serde(default)]
    pub insecure_skip_verify: bool,
}

impl OutboundTlsConfig {
    /// Compiles this configuration into an `Arc<rustls::ClientConfig>` with the specified ALPN protocols.
    pub fn build_client_config(
        &self,
        alpn: &[&str],
    ) -> Result<Arc<rustls::ClientConfig>, aurora_engine::tls::TlsError> {
        aurora_engine::tls::ClientTlsConfig {
            alpn: alpn.iter().map(|s| s.to_string()).collect(),
            ca_pem: self.ca_pem.clone(),
            client_cert_pem: self.client_cert_pem.clone(),
            client_key_pem: self.client_key_pem.clone(),
            insecure_skip_verify: self.insecure_skip_verify,
            ..Default::default()
        }
        .build()
    }
}

/// Generic configuration container for a loaded plugin instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginConfig {
    /// Unique instance identifier referenced by `routes.json`.
    pub id: String,
    /// Canonical plugin kind handled by `aurora-plugin` stage registries (e.g., `"canary"`).
    pub kind: String,
    #[serde(with = "json_value_bincode")]
    pub config: serde_json::Value,
}

mod json_value_bincode {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S>(value: &serde_json::Value, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            value.serialize(serializer)
        } else {
            let json_str = value.to_string();
            serializer.serialize_str(&json_str)
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<serde_json::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            serde_json::Value::deserialize(deserializer)
        } else {
            let s = String::deserialize(deserializer)?;
            serde_json::from_str(&s).map_err(serde::de::Error::custom)
        }
    }
}
