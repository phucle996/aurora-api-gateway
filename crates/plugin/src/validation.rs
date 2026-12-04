//! Plugin Semantic Validation Dispatcher (`aurora-plugin::validation`).
//!
//! ```text
//!                         VELDA PLUGIN VALIDATION DISPATCHER
//!
//!         +-------------------------------------------------------------+
//!         |                  PluginConfig (Raw JSON)                    |
//!         +-------------------------------------------------------------+
//!                                        |
//!                                        v
//!         +-------------------------------------------------------------+
//!         |   Step 1: Compile-Time Plugin ID Verification               |
//!         |   - Trim whitespace on `plugin.id`                          |
//!         |   - Reject empty or unknown compiled-in plugin IDs          |
//!         +-------------------------------------------------------------+
//!                                        |
//!                                        v
//!         +-------------------------------------------------------------+
//!         |   Step 2: Modular Semantic Validation Dispatch              |
//!         |   Dispatches to module-local `validate_*_config` by ID:     |
//!         |   - Ingress: ip_filter, cors_preflight, resource_limit... |
//!         |   - Ingress: api_key, jwt_auth, rate_limit, csrf...    |
//!         |   - Egress: cors, security_headers, compression...   |
//!         |   - Background: health_probe, telemetry exporters           |
//!         +-------------------------------------------------------------+
//!                                        |
//!                                        v
//!         +-------------------------------------------------------------+
//!         |   Step 3: Normalized Config Serialization & Sync Ready      |
//!         |   Serialized back into `plugin.config` for runtime use      |
//!         +-------------------------------------------------------------+
//! ```
//!
//! # Architectural Invariants
//! - **Single Source of Truth**: Plugins own both their runtime behavior and validation logic.
//! - **Compile-Time Stage Binding**: Which stage a plugin runs in is fixed in Rust at compile time (`ingress`, `ingress`, `egress`, `background`).
//! - **Strict Declarative Contracts**: Zero silent fallbacks. Invalid configurations fail fast during sync.
//! - **Hot-Path Isolation**: Validation occurs strictly at sync / staging time, never on the serving hot path.

use crate::config::PluginConfig;
use crate::error::PluginError;

/// Returns `true` if `kind` is compiled into one of Aurora's plugin stage modules.
pub fn is_known_plugin_kind(kind: &str) -> bool {
    crate::ingress::owns_kind(kind)
        || crate::egress::owns_kind(kind)
        || crate::background::owns_kind(kind)
}

/// Returns the restricted protocol family for a known plugin kind, if any.
pub fn canonical_protocol_family_for_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "fault_injection" => Some("l7"),
        "cors_preflight" => Some("http"),
        "https_redirect" => Some("http"),
        "cors" => Some("http"),
        "http_cache_lookup" => Some("http"),
        "http_cache_store" => Some("http"),
        "response_header_mutation" => Some("http"),
        "response_compression" => Some("http"),
        "request_termination" => Some("http"),
        "url_rewrite" => Some("http"),
        "openai_token_quota" => Some("http"),
        "bot_detection" => Some("http"),
        "csrf" => Some("http"),
        "security_headers" => Some("http"),
        _ => None,
    }
}

#[inline]
fn trim_in_place(s: &mut String) {
    let trimmed_len = s.trim().len();
    if trimmed_len != s.len() {
        *s = s.trim().to_string();
    }
}

/// Validates and normalizes a single plugin configuration in place.
pub fn validate_plugin_config(plugin: &mut PluginConfig) -> Result<(), PluginError> {
    trim_in_place(&mut plugin.id);
    trim_in_place(&mut plugin.kind);

    if plugin.id.is_empty() {
        return Err(PluginError::Config("Plugin ID cannot be empty".into()));
    }

    if plugin.kind.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{}' kind cannot be empty",
            plugin.id
        )));
    }

    if !is_known_plugin_kind(&plugin.kind) {
        return Err(PluginError::Config(format!(
            "Unknown plugin kind '{}' for plugin '{}'",
            plugin.kind, plugin.id
        )));
    }

    // Modular semantic validation dispatched per plugin kind
    match plugin.kind.as_str() {
        "ip_filter" => {
            let normalized = crate::ingress::ip_filter::validation::validate_ip_filter_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "cors_preflight" => {
            let normalized =
                crate::ingress::cors_preflight::validation::validate_cors_preflight_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "resource_limit" => {
            let normalized = crate::ingress::resource_limit::validate_resource_limit_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "waf_lite" => {
            let normalized = crate::ingress::waf_lite::validate_waf_lite_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "method_filter" => {
            let normalized =
                crate::ingress::method_filter::validate_method_filter_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "https_redirect" => {
            let normalized =
                crate::ingress::https_redirect::validate_https_redirect_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "api_key_auth" => {
            let normalized =
                crate::ingress::api_key_auth::validation::validate_api_key_auth_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "api_metering" => {
            let normalized =
                crate::ingress::api_metering::validate_api_metering_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "jwt_auth" => {
            let normalized = crate::ingress::jwt_auth::validation::validate_jwt_auth_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "rate_limit" => {
            let normalized =
                crate::ingress::rate_limit::validate_rate_limit_config(
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "canary" => {
            let normalized = crate::ingress::canary::validate_canary_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "request_mirror" => {
            let normalized = crate::ingress::request_mirror::validate_request_mirror_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "url_rewrite" => {
            let normalized =
                crate::ingress::url_rewrite::validate_url_rewrite_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "fault_injection" => {
            let normalized =
                crate::ingress::fault_injection::validation::validate_fault_injection_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "request_termination" => {
            let normalized =
                crate::ingress::request_termination::validate_request_termination_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "header_mutation" => {
            let normalized =
                crate::ingress::header_mutation::validate_header_mutation_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "hmac_auth" => {
            let normalized = crate::ingress::hmac_auth::validation::validate_hmac_auth_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "oauth2_introspection" => {
            let normalized = crate::ingress::oauth2_introspection::validation::validate_oauth2_introspection_config(&plugin.id, &plugin.config)?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "http_cache_lookup" => {
            let normalized = crate::ingress::http_cache_lookup::validation::validate_http_cache_lookup_config(&plugin.id, &plugin.config)?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "csrf" => {
            let normalized = crate::ingress::csrf::validation::validate_csrf_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "ja4_filter" => {
            let normalized = crate::ingress::ja4_filter::validate_ja4_filter_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "bot_detection" => {
            plugin.config =
                crate::ingress::bot_detection::validation::validate_bot_detection_config(
                    &plugin.id,
                    &plugin.config,
                )?;
        }
        "security_headers" => {
            let normalized = crate::egress::security_headers::validation::validate_security_headers_config(&plugin.id, &plugin.config)?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "openai_token_quota" => {
            let normalized = crate::egress::openai_token_quota::validation::validate_openai_token_quota_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "cors" => {
            let normalized = crate::egress::cors::validation::validate_cors_response_config(
                &plugin.id,
                &plugin.config,
            )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "http_cache_store" => {
            let normalized = crate::egress::http_cache_store::validation::validate_http_cache_store_config(&plugin.id, &plugin.config)?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "response_header_mutation" => {
            let normalized = crate::egress::response_header_mutation::validation::validate_response_header_mutation_config(&plugin.id, &plugin.config)?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "response_compression" => {
            let normalized = crate::egress::response_compression::validation::validate_response_compression_config(&plugin.id, &plugin.config)?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "health_probe" => {
            let normalized =
                crate::background::health_probe::validation::validate_health_probe_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "log_exporter" => {
            let normalized =
                crate::background::log_exporter::validation::validate_log_exporter_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "metrics_exporter" => {
            let normalized =
                crate::background::metrics_exporter::validation::validate_metrics_exporter_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        "trace_exporter" => {
            let normalized =
                crate::background::trace_exporter::validation::validate_trace_exporter_config(
                    &plugin.id,
                    &plugin.config,
                )?;
            plugin.config =
                serde_json::to_value(normalized).map_err(|e| PluginError::Config(e.to_string()))?;
        }
        _ => {}
    }

    Ok(())
}

fn record_zone_policy(
    zone_raw: &str,
    max_memory_mb: usize,
    key_headers: &[String],
    owner: &'static str,
    zone_budgets: &mut std::collections::HashMap<String, usize>,
    zone_key_headers: &mut std::collections::HashMap<String, (&'static str, Vec<String>)>,
) -> Result<(), PluginError> {
    let zone = zone_raw.trim().to_string();
    let entry = zone_budgets.entry(zone.clone()).or_insert(0);
    *entry = (*entry).max(max_memory_mb);

    let mut norm_keys: Vec<String> = key_headers
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    norm_keys.sort_unstable();
    norm_keys.dedup();

    match zone_key_headers.get(&zone) {
        Some((prev_owner, prev_keys)) if *prev_keys != norm_keys => {
            return Err(PluginError::Config(format!(
                "HTTP cache zone '{zone}' has mismatched key_headers between {prev_owner} ({prev_keys:?}) and {owner} ({norm_keys:?})"
            )));
        }
        None => {
            zone_key_headers.insert(zone, (owner, norm_keys));
        }
        _ => {}
    }
    Ok(())
}

/// Enforces cross-plugin invariants and dependencies across all active plugins.
pub fn validate_plugin_dependencies(plugins: &[PluginConfig]) -> Result<(), PluginError> {
    let mut zone_budgets: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut zone_key_headers: std::collections::HashMap<String, (&'static str, Vec<String>)> =
        std::collections::HashMap::new();

    for plugin in plugins.iter() {
        if plugin.kind == "http_cache_lookup" {
            if let Ok(cfg) = serde_json::from_value::<
                crate::ingress::http_cache_lookup::validation::HttpCacheLookupConfig,
            >(plugin.config.clone())
            {
                record_zone_policy(
                    &cfg.zone,
                    cfg.max_memory_mb,
                    &cfg.key_headers,
                    "http_cache_lookup",
                    &mut zone_budgets,
                    &mut zone_key_headers,
                )?;
            }
        } else if plugin.kind == "http_cache_store"
            && let Ok(cfg) = serde_json::from_value::<
                crate::egress::http_cache_store::validation::HttpCacheStoreConfig,
            >(plugin.config.clone())
        {
            record_zone_policy(
                &cfg.zone,
                cfg.max_memory_mb,
                &cfg.key_headers,
                "http_cache_store",
                &mut zone_budgets,
                &mut zone_key_headers,
            )?;
        }
    }

    let total_cache_mb: usize = zone_budgets
        .values()
        .copied()
        .fold(0usize, usize::saturating_add);
    let max_cache_mb = crate::http_cache::max_cache_memory_mb();
    if total_cache_mb > max_cache_mb {
        return Err(PluginError::Config(format!(
            "Aggregate HTTP cache memory budget across zones ({total_cache_mb} MB) exceeds ceiling {max_cache_mb} MB ({}% of system memory)",
            crate::http_cache::CACHE_MEMORY_CEILING_PERCENT
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cache_pair(
        zone_a: &str,
        keys_a: Vec<&str>,
        zone_b: &str,
        keys_b: Vec<&str>,
    ) -> Vec<PluginConfig> {
        vec![
            PluginConfig {
                id: "cache-lookup-main".into(),
                kind: "http_cache_lookup".into(),
                config: json!({
                    "zone": zone_a,
                    "cacheable_methods": ["GET"],
                    "bypass_authenticated_requests": true,
                    "key_headers": keys_a,
                    "preferred_encodings": ["zstd"],
                    "max_memory_mb": 32,
                    "default_ttl_secs": 300
                }),
            },
            PluginConfig {
                id: "cache-store-main".into(),
                kind: "http_cache_store".into(),
                config: json!({
                    "zone": zone_b,
                    "cacheable_methods": ["GET"],
                    "cacheable_status": [200],
                    "max_payload_bytes": 1024,
                    "default_ttl_secs": 300,
                    "respect_cache_control": true,
                    "bypass_authenticated_requests": true,
                    "key_headers": keys_b,
                    "async_precompression": false,
                    "max_memory_mb": 32
                }),
            },
        ]
    }

    #[test]
    fn test_same_zone_key_headers_parity_enforced() {
        // Order/case differences normalize cleanly and pass.
        let matching = cache_pair(
            "api",
            vec!["X-User-ID", "X-Tenant-ID"],
            "api",
            vec!["x-tenant-id", "x-user-id"],
        );
        assert!(validate_plugin_dependencies(&matching).is_ok());

        // Mismatched key_headers on same zone must fail dependency check.
        let mismatched = cache_pair("api", vec!["x-tenant-id"], "api", vec![]);
        let err = validate_plugin_dependencies(&mismatched).unwrap_err();
        assert!(err.to_string().contains("mismatched key_headers"));

        // Different zones remain independent.
        let distinct_zones = cache_pair("api_a", vec!["x-tenant-id"], "api_b", vec![]);
        assert!(validate_plugin_dependencies(&distinct_zones).is_ok());
    }

    #[test]
    fn test_bot_detection_restricted_to_http_while_ja4_allows_http_and_grpc() {
        assert_eq!(
            canonical_protocol_family_for_kind("bot_detection"),
            Some("http")
        );
        assert_eq!(canonical_protocol_family_for_kind("ja4_filter"), None);
    }
}
