use std::cmp::Reverse;

use serde::{Deserialize, Serialize};

use crate::error::PluginError;

use super::config::IpNetwork;
use super::engine::{merge_intervals_v4, merge_intervals_v6};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpFilterConfig {
    pub mode: String,
    pub allow_cidrs: Vec<String>,
    pub deny_cidrs: Vec<String>,
    pub client_ip_source: String,
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
}

pub fn canonicalize_cidr(cidr_str: &str) -> Result<String, String> {
    IpNetwork::from_cidr(cidr_str).map(|n| n.to_canonical_string())
}

pub fn validate_cidr(cidr_str: &str) -> Result<(), String> {
    IpNetwork::from_cidr(cidr_str).map(|_| ())
}

type ParsedCidrLists = (Vec<(u32, u32, String)>, Vec<(u128, u128, String)>);

fn parse_cidr_list(
    plugin_id: &str,
    field: &str,
    raw: &[String],
) -> Result<ParsedCidrLists, PluginError> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for entry in raw {
        let net = IpNetwork::from_cidr(entry).map_err(|e| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}': {field} contains invalid CIDR: {e}"
            ))
        })?;
        let canon = net.to_canonical_string();
        match net {
            IpNetwork::V4 { net, mask } => v4.push((net, net | !mask, canon)),
            IpNetwork::V6 { net, mask } => v6.push((net, net | !mask, canon)),
        }
    }
    Ok((v4, v6))
}

fn is_covered_v4(lo: u32, hi: u32, merged: &[(u32, u32)]) -> bool {
    let idx = merged.partition_point(|&(ms, _)| ms <= lo);
    idx > 0 && merged[idx - 1].1 >= hi
}

fn is_covered_v6(lo: u128, hi: u128, merged: &[(u128, u128)]) -> bool {
    let idx = merged.partition_point(|&(ms, _)| ms <= lo);
    idx > 0 && merged[idx - 1].1 >= hi
}

fn compact_v4(mut list: Vec<(u32, u32, String)>) -> Vec<String> {
    list.sort_unstable_by_key(|&(lo, hi, _)| (lo, Reverse(hi)));
    let mut out = Vec::with_capacity(list.len());
    let mut covered_end: Option<u32> = None;
    for (_, hi, canon) in list {
        if covered_end.is_none_or(|ce| hi > ce) {
            out.push(canon);
            covered_end = Some(hi);
        }
    }
    out
}

fn compact_v6(mut list: Vec<(u128, u128, String)>) -> Vec<String> {
    list.sort_unstable_by_key(|&(lo, hi, _)| (lo, Reverse(hi)));
    let mut out = Vec::with_capacity(list.len());
    let mut covered_end: Option<u128> = None;
    for (_, hi, canon) in list {
        if covered_end.is_none_or(|ce| hi > ce) {
            out.push(canon);
            covered_end = Some(hi);
        }
    }
    out
}

pub fn validate_ip_filter_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<IpFilterConfig, PluginError> {
    let mut cfg: IpFilterConfig = serde_json::from_value(config_val.clone()).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has malformed or incomplete ip_filter config: {e}"
        ))
    })?;

    let mode_lower = cfg.mode.trim().to_ascii_lowercase();
    match mode_lower.as_str() {
        "allow" | "deny" => cfg.mode = mode_lower,
        other => {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid mode '{other}' (expected 'allow' or 'deny')"
            )));
        }
    }

    let source_lower = cfg.client_ip_source.trim().to_ascii_lowercase();
    cfg.client_ip_source = match source_lower.as_str() {
        "peer_ip" | "peer-ip" => "peer_ip",
        "x_forwarded_for" | "x-forwarded-for" => "x_forwarded_for",
        "x_real_ip" | "x-real-ip" | "real_ip" => "x_real_ip",
        other => {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid client_ip_source '{other}' (expected 'peer_ip', 'x_forwarded_for', or 'x_real_ip')"
            )));
        }
    }
    .to_string();

    let (allow_v4, allow_v6) = parse_cidr_list(plugin_id, "allow_cidrs", &cfg.allow_cidrs)?;
    let (deny_v4, deny_v6) = parse_cidr_list(plugin_id, "deny_cidrs", &cfg.deny_cidrs)?;
    let (trusted_v4, trusted_v6) =
        parse_cidr_list(plugin_id, "trusted_proxies", &cfg.trusted_proxies)?;

    let is_allow_mode = cfg.mode == "allow";
    if is_allow_mode && allow_v4.is_empty() && allow_v6.is_empty() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': mode is 'allow' but allow_cidrs is empty (would reject 100% of traffic)"
        )));
    }

    let mut deny_v4_keys: Vec<(u32, u32)> = deny_v4.iter().map(|&(lo, hi, _)| (lo, hi)).collect();
    deny_v4_keys.sort_unstable();
    deny_v4_keys.dedup();
    for &(lo, hi, ref s) in &allow_v4 {
        if deny_v4_keys.binary_search(&(lo, hi)).is_ok() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': contradictory configuration: rule '{s}' is declared in both allow_cidrs and deny_cidrs"
            )));
        }
    }

    let mut deny_v6_keys: Vec<(u128, u128)> = deny_v6.iter().map(|&(lo, hi, _)| (lo, hi)).collect();
    deny_v6_keys.sort_unstable();
    deny_v6_keys.dedup();
    for &(lo, hi, ref s) in &allow_v6 {
        if deny_v6_keys.binary_search(&(lo, hi)).is_ok() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': contradictory configuration: rule '{s}' is declared in both allow_cidrs and deny_cidrs"
            )));
        }
    }

    if is_allow_mode {
        let merged_deny_v4 = merge_intervals_v4(deny_v4_keys);
        for &(lo, hi, ref s) in &allow_v4 {
            if is_covered_v4(lo, hi, &merged_deny_v4) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': shadowed rule in 'allow' mode: allow_cidr '{s}' is completely shadowed by deny_cidrs"
                )));
            }
        }
        let merged_deny_v6 = merge_intervals_v6(deny_v6_keys);
        for &(lo, hi, ref s) in &allow_v6 {
            if is_covered_v6(lo, hi, &merged_deny_v6) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': shadowed rule in 'allow' mode: allow_cidr '{s}' is completely shadowed by deny_cidrs"
                )));
            }
        }
    } else {
        let allow_v4_keys: Vec<(u32, u32)> = allow_v4.iter().map(|&(lo, hi, _)| (lo, hi)).collect();
        let merged_allow_v4 = merge_intervals_v4(allow_v4_keys);
        for &(lo, hi, ref s) in &deny_v4 {
            if is_covered_v4(lo, hi, &merged_allow_v4) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': shadowed rule in 'deny' mode: deny_cidr '{s}' is completely shadowed by allow_cidrs"
                )));
            }
        }
        let allow_v6_keys: Vec<(u128, u128)> =
            allow_v6.iter().map(|&(lo, hi, _)| (lo, hi)).collect();
        let merged_allow_v6 = merge_intervals_v6(allow_v6_keys);
        for &(lo, hi, ref s) in &deny_v6 {
            if is_covered_v6(lo, hi, &merged_allow_v6) {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': shadowed rule in 'deny' mode: deny_cidr '{s}' is completely shadowed by allow_cidrs"
                )));
            }
        }
    }

    let mut out_allow = compact_v4(allow_v4);
    out_allow.extend(compact_v6(allow_v6));
    cfg.allow_cidrs = out_allow;

    let mut out_deny = compact_v4(deny_v4);
    out_deny.extend(compact_v6(deny_v6));
    cfg.deny_cidrs = out_deny;

    let mut out_trusted = compact_v4(trusted_v4);
    out_trusted.extend(compact_v6(trusted_v6));
    cfg.trusted_proxies = out_trusted;

    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_config() {
        let valid = json!({
            "mode": "allow",
            "allow_cidrs": ["10.0.0.0/8", "10.1.2.0/24", "::1"],
            "deny_cidrs": ["64:ff9b::10.99.0.0/112", "::ffff:0:10.99.1.5"],
            "client_ip_source": "peer_ip",
            "trusted_proxies": ["10.0.0.1"]
        });
        let cfg = validate_ip_filter_config("ip1", &valid).unwrap();
        assert_eq!(cfg.client_ip_source, "peer_ip");
        assert_eq!(cfg.allow_cidrs, vec!["10.0.0.0/8", "::1/128"]);
        assert_eq!(cfg.deny_cidrs, vec!["10.99.0.0/16"]);
        assert_eq!(cfg.trusted_proxies, vec!["10.0.0.1/32"]);

        for invalid in [
            json!({"mode": "allow", "allow_cidrs": ["none"], "deny_cidrs": [], "client_ip_source": "peer_ip"}),
            json!({"mode": "allow", "allow_cidrs": [], "deny_cidrs": [], "client_ip_source": "peer_ip"}),
            json!({"mode": "allow", "allow_cidrs": ["10.0.0.0/8"], "deny_cidrs": ["10.0.0.0/8"], "client_ip_source": "peer_ip"}),
            json!({"mode": "allow", "allow_cidrs": ["10.99.0.0/16"], "deny_cidrs": ["10.0.0.0/8"], "client_ip_source": "peer_ip"}),
            json!({"mode": "deny", "allow_cidrs": ["203.0.113.0/24"], "deny_cidrs": ["203.0.113.5/32"], "client_ip_source": "x_real_ip"}),
            json!({"mode": "deny", "allow_cidrs": [], "deny_cidrs": ["10.0.0.1"], "client_ip_source": "peer_ip", "unknown": 1}),
        ] {
            assert!(validate_ip_filter_config("ip_bad", &invalid).is_err());
        }
    }
}
