use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::{AsyncIngressOutcome, IngressEval, PreUpstreamPlugin};

pub mod validation {
    pub use super::{
        FaultHeaderMatchConfig, FaultInjectionAbortConfig, FaultInjectionConfig,
        FaultInjectionDelayConfig, FaultScopeConfig, validate_fault_injection_config,
    };
}

const KEY_OVERRIDE_DELAY: HeaderKey = HeaderKey::from_static("x-fault-delay-ms");
const KEY_OVERRIDE_ABORT: HeaderKey = HeaderKey::from_static("x-fault-abort-status");
const FLAG_ALLOW_OVERRIDE: u8 = 1 << 0;
const FLAG_DELAY_ENABLED: u8 = 1 << 1;
const FLAG_ABORT_ENABLED: u8 = 1 << 2;
const MAX_OVERRIDE_DELAY_CAP_MS: u64 = 60_000;

const fn default_max_override_delay_ms() -> u64 {
    5_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultHeaderMatchConfig {
    pub name: String,
    pub exact_match: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultScopeConfig {
    #[serde(default)]
    pub client_ips: Vec<String>,
    #[serde(default)]
    pub header_match: Option<FaultHeaderMatchConfig>,
    #[serde(default)]
    pub allow_header_override: bool,
    #[serde(default = "default_max_override_delay_ms")]
    pub max_override_delay_ms: u64,
}

impl Default for FaultScopeConfig {
    fn default() -> Self {
        Self {
            client_ips: Vec::new(),
            header_match: None,
            allow_header_override: false,
            max_override_delay_ms: default_max_override_delay_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultInjectionDelayConfig {
    pub enabled: bool,
    pub fixed_delay_ms: u64,
    pub percentage: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultInjectionAbortConfig {
    pub enabled: bool,
    pub http_status: u16,
    pub percentage: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultInjectionConfig {
    #[serde(default)]
    pub scope: FaultScopeConfig,
    pub delay: FaultInjectionDelayConfig,
    pub abort: FaultInjectionAbortConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpRangeMatcher {
    v4_ranges: Box<[(u32, u32)]>,
    v6_ranges: Box<[(u128, u128)]>,
}

impl IpRangeMatcher {
    pub fn parse(cidrs: &[String]) -> Result<Self, String> {
        let mut v4 = Vec::new();
        let mut v6 = Vec::new();
        for raw in cidrs {
            let s = raw.trim();
            if s.is_empty() {
                return Err("empty CIDR entry".to_string());
            }
            if let Some((ip_s, pfx_s)) = s.split_once('/') {
                let pfx: u32 = pfx_s
                    .parse()
                    .map_err(|_| format!("invalid CIDR prefix '{raw}'"))?;
                if let Ok(ip4) = ip_s.parse::<Ipv4Addr>() {
                    if pfx > 32 {
                        return Err(format!("IPv4 prefix > 32 in '{raw}'"));
                    }
                    let ip = u32::from(ip4);
                    let mask = if pfx == 0 { 0 } else { !0u32 << (32 - pfx) };
                    let start = ip & mask;
                    let end = start | !mask;
                    v4.push((start, end));
                } else if let Ok(ip6) = ip_s.parse::<Ipv6Addr>() {
                    if pfx > 128 {
                        return Err(format!("IPv6 prefix > 128 in '{raw}'"));
                    }
                    let ip = u128::from(ip6);
                    let mask = if pfx == 0 { 0 } else { !0u128 << (128 - pfx) };
                    let start = ip & mask;
                    let end = start | !mask;
                    v6.push((start, end));
                } else {
                    return Err(format!("invalid IP in CIDR '{raw}'"));
                }
            } else if let Ok(ip4) = s.parse::<Ipv4Addr>() {
                let ip = u32::from(ip4);
                v4.push((ip, ip));
            } else if let Ok(ip6) = s.parse::<Ipv6Addr>() {
                let ip = u128::from(ip6);
                v6.push((ip, ip));
            } else {
                return Err(format!("invalid IP '{raw}'"));
            }
        }
        Ok(Self {
            v4_ranges: merge_ranges_u32(v4).into_boxed_slice(),
            v6_ranges: merge_ranges_u128(v6).into_boxed_slice(),
        })
    }

    #[inline]
    pub fn contains(&self, ip_u128: u128) -> bool {
        if ip_u128 == 0 {
            return false;
        }
        let is_v4_mapped = (ip_u128 >> 32) == 0 || (ip_u128 >> 32) == 0xFFFF;
        if is_v4_mapped && !self.v4_ranges.is_empty() {
            let ip4 = ip_u128 as u32;
            let idx = self.v4_ranges.partition_point(|r| r.1 < ip4);
            if idx < self.v4_ranges.len() && self.v4_ranges[idx].0 <= ip4 {
                return true;
            }
        }
        if !self.v6_ranges.is_empty() {
            let idx = self.v6_ranges.partition_point(|r| r.1 < ip_u128);
            if idx < self.v6_ranges.len() && self.v6_ranges[idx].0 <= ip_u128 {
                return true;
            }
        }
        false
    }
}

fn merge_ranges_u32(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    if ranges.len() <= 1 {
        return ranges;
    }
    ranges.sort_unstable();
    let mut out = Vec::with_capacity(ranges.len());
    let mut cur = ranges[0];
    for &(s, e) in &ranges[1..] {
        if s <= cur.1.saturating_add(1) {
            cur.1 = cur.1.max(e);
        } else {
            out.push(cur);
            cur = (s, e);
        }
    }
    out.push(cur);
    out
}

fn merge_ranges_u128(mut ranges: Vec<(u128, u128)>) -> Vec<(u128, u128)> {
    if ranges.len() <= 1 {
        return ranges;
    }
    ranges.sort_unstable();
    let mut out = Vec::with_capacity(ranges.len());
    let mut cur = ranges[0];
    for &(s, e) in &ranges[1..] {
        if s <= cur.1.saturating_add(1) {
            cur.1 = cur.1.max(e);
        } else {
            out.push(cur);
            cur = (s, e);
        }
    }
    out.push(cur);
    out
}

#[derive(Debug, Clone)]
pub enum FaultHeaderMatchRule {
    Present(HeaderKey),
    Exact(HeaderKey, Box<[u8]>),
}

#[derive(Debug, Clone, Default)]
pub struct FaultCondition {
    pub ip_matcher: Option<IpRangeMatcher>,
    pub header_match: Option<FaultHeaderMatchRule>,
}

#[derive(Debug, Clone, Copy)]
pub struct FaultDelayConfig {
    pub fixed_delay_ms: u32,
    pub percentage: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct FaultAbortConfig {
    pub http_status: u16,
    pub percentage: u32,
}

pub fn validate_fault_injection_config(
    plugin_id: &str,
    raw_config: &Value,
) -> Result<FaultInjectionConfig, PluginError> {
    let mut cfg: FaultInjectionConfig = Deserialize::deserialize(raw_config).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid fault_injection config: {e}"
        ))
    })?;

    if cfg.delay.percentage > 100 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': delay.percentage ({}) must be in 0..=100",
            cfg.delay.percentage
        )));
    }
    if cfg.delay.enabled && (cfg.delay.fixed_delay_ms == 0 || cfg.delay.fixed_delay_ms > MAX_OVERRIDE_DELAY_CAP_MS) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': delay.fixed_delay_ms ({}) must be in 1..={MAX_OVERRIDE_DELAY_CAP_MS}",
            cfg.delay.fixed_delay_ms
        )));
    }
    if cfg.abort.percentage > 100 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': abort.percentage ({}) must be in 0..=100",
            cfg.abort.percentage
        )));
    }
    if cfg.abort.enabled && !(400..=599).contains(&cfg.abort.http_status) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': abort.http_status ({}) must be in 400..=599",
            cfg.abort.http_status
        )));
    }
    if cfg.scope.max_override_delay_ms == 0 || cfg.scope.max_override_delay_ms > MAX_OVERRIDE_DELAY_CAP_MS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': scope.max_override_delay_ms must be in 1..={MAX_OVERRIDE_DELAY_CAP_MS}"
        )));
    }
    if !cfg.scope.client_ips.is_empty() {
        IpRangeMatcher::parse(&cfg.scope.client_ips)
            .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}': {e}")))?;
    }
    if let Some(hm) = cfg.scope.header_match.as_mut() {
        hm.name = hm.name.trim().to_ascii_lowercase();
        if hm.name.is_empty()
            || !hm
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid scope.header_match.name '{}'",
                hm.name
            )));
        }
    }

    Ok(cfg)
}

#[inline(always)]
fn pct_threshold(pct: u32) -> u32 {
    if pct == 0 {
        0
    } else if pct >= 100 {
        u32::MAX
    } else {
        (((pct as u64) << 32) / 100) as u32
    }
}

#[inline(always)]
fn parse_u32_ascii(bytes: &[u8]) -> Option<u32> {
    let b = bytes.trim_ascii();
    if b.is_empty() || b.len() > 10 {
        return None;
    }
    let mut v = 0u32;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((c - b'0') as u32)?;
    }
    Some(v)
}

#[inline(always)]
fn mix_u32(seed: u64, salt: u64) -> u32 {
    let mut x = seed ^ salt;
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    ((x ^ (x >> 31)) >> 32) as u32
}

fn build_abort_body(status: u16) -> Arc<[u8]> {
    Arc::from(format!(r#"{{"error":"fault_injected","status":{status}}}"#).into_bytes())
}

#[repr(C, align(64))]
pub struct FaultInjectionPlugin {
    delay_threshold: u32,
    abort_threshold: u32,
    delay_ms: u32,
    max_override_delay_ms: u32,
    abort_status: u16,
    flags: u8,
    abort_body: Arc<[u8]>,
    condition: FaultCondition,
    id: Box<str>,
}

impl FaultInjectionPlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_fault_injection_config(&config.id, &config.config)?;
        let ip_matcher = if cfg.scope.client_ips.is_empty() {
            None
        } else {
            Some(
                IpRangeMatcher::parse(&cfg.scope.client_ips)
                    .map_err(|e| PluginError::Config(format!("Plugin '{}': {e}", config.id)))?,
            )
        };
        let header_match = cfg.scope.header_match.map(|hm| {
            let key = HeaderKey::from_bytes(hm.name.as_bytes());
            match hm.exact_match {
                Some(val) => FaultHeaderMatchRule::Exact(key, val.into_bytes().into_boxed_slice()),
                None => FaultHeaderMatchRule::Present(key),
            }
        });
        let mut flags = 0u8;
        if cfg.scope.allow_header_override {
            flags |= FLAG_ALLOW_OVERRIDE;
        }
        if cfg.delay.enabled && cfg.delay.percentage > 0 {
            flags |= FLAG_DELAY_ENABLED;
        }
        if cfg.abort.enabled && cfg.abort.percentage > 0 {
            flags |= FLAG_ABORT_ENABLED;
        }

        let abort_status = if cfg.abort.enabled {
            cfg.abort.http_status
        } else {
            503
        };

        Ok(Self {
            delay_threshold: if cfg.delay.enabled {
                pct_threshold(cfg.delay.percentage)
            } else {
                0
            },
            abort_threshold: if cfg.abort.enabled {
                pct_threshold(cfg.abort.percentage)
            } else {
                0
            },
            delay_ms: cfg.delay.fixed_delay_ms as u32,
            max_override_delay_ms: cfg.scope.max_override_delay_ms as u32,
            abort_status,
            flags,
            abort_body: build_abort_body(abort_status),
            condition: FaultCondition {
                ip_matcher,
                header_match,
            },
            id: config.id.clone().into_boxed_str(),
        })
    }

    #[inline]
    fn matches_scope(&self, req: &L7Request<'_>) -> bool {
        if let Some(ref ipm) = self.condition.ip_matcher
            && !ipm.contains(req.state.client_ip)
        {
            return false;
        }
        if let Some(ref hm) = self.condition.header_match {
            match hm {
                FaultHeaderMatchRule::Present(k) => {
                    if !req.headers.contains_key(k) {
                        return false;
                    }
                }
                FaultHeaderMatchRule::Exact(k, expected) => {
                    let Some(val) = req.headers.get(k) else {
                        return false;
                    };
                    if val.trim_ascii() != expected.as_ref() {
                        return false;
                    }
                }
            }
        }
        true
    }

    #[inline]
    fn decide(&self, req: &mut L7Request<'_>) -> (u32, Option<u16>) {
        if self.flags == 0 {
            return (0, None);
        }

        let mut override_delay = None;
        let mut override_abort = None;
        if (self.flags & FLAG_ALLOW_OVERRIDE) != 0 {
            if let Some(raw) = req.headers.get(&KEY_OVERRIDE_DELAY) {
                if let Some(ms) = parse_u32_ascii(raw) {
                    override_delay = Some(ms.min(self.max_override_delay_ms));
                }
                req.headers.remove(&KEY_OVERRIDE_DELAY);
            }
            if let Some(raw) = req.headers.get(&KEY_OVERRIDE_ABORT) {
                if let Some(st) = parse_u32_ascii(raw)
                    && (400..=599).contains(&st)
                {
                    override_abort = Some(st as u16);
                }
                req.headers.remove(&KEY_OVERRIDE_ABORT);
            }
        }

        if !self.matches_scope(req) {
            return (0, None);
        }

        let seed = (req.state.request_id as u64) ^ req.state.ingress_time_nanos;
        let delay_ms = if let Some(ms) = override_delay {
            ms
        } else if (self.flags & FLAG_DELAY_ENABLED) != 0
            && (self.delay_threshold == u32::MAX
                || mix_u32(seed, 0x9E37_79B9_7F4A_7C15) < self.delay_threshold)
        {
            self.delay_ms
        } else {
            0
        };

        let abort_status = if let Some(st) = override_abort {
            Some(st)
        } else if (self.flags & FLAG_ABORT_ENABLED) != 0
            && (self.abort_threshold == u32::MAX
                || mix_u32(seed, 0xA076_1D64_78BD_642F) < self.abort_threshold)
        {
            Some(self.abort_status)
        } else {
            None
        };

        (delay_ms, abort_status)
    }

    #[cold]
    #[inline(never)]
    fn build_abort_response(&self, status: u16) -> LocalResponse {
        if status == self.abort_status {
            LocalResponse::from_shared(status, Arc::clone(&self.abort_body))
        } else {
            LocalResponse::from_shared(status, build_abort_body(status))
        }
    }
}

impl PreUpstreamPlugin for FaultInjectionPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline]
    fn eval_ingress(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> IngressEval {
        let (delay_ms, abort_opt) = self.decide(req);
        if delay_ms == 0 {
            if let Some(status) = abort_opt {
                req.headers
                    .insert_bypass_static(b"x-aurora-fault", b"abort");
                req.headers
                    .insert_bypass_static(b"cache-control", b"no-store");
                return IngressEval::Done(Action::Respond(self.build_abort_response(status)));
            }
            return IngressEval::Done(Action::Continue);
        }

        let dur = Duration::from_millis(delay_ms as u64);
        let resp_opt = abort_opt.map(|st| self.build_abort_response(st));
        IngressEval::Suspend(Box::pin(async move {
            tokio::time::sleep(dur).await;
            match resp_opt {
                Some(response) => AsyncIngressOutcome::Respond {
                    response,
                    headers: vec![
                        (b"x-aurora-fault", b"abort"),
                        (b"cache-control", b"no-store"),
                    ],
                },
                None => AsyncIngressOutcome::Continue {
                    headers: Vec::new(),
                    rewrite_uri: None,
                },
            }
        }))
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        let (delay_ms, abort_opt) = self.decide(req);
        let next = if let Some(status) = abort_opt {
            req.headers
                .insert_bypass_static(b"x-aurora-fault", b"abort");
            req.headers
                .insert_bypass_static(b"cache-control", b"no-store");
            Action::Respond(self.build_abort_response(status))
        } else {
            Action::Continue
        };
        if delay_ms > 0 {
            Action::delay(Duration::from_millis(delay_ms as u64), next)
        } else {
            next
        }
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Write)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_L7
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    #[tokio::test]
    async fn abort_and_async_delay_eval_ingress() {
        let cfg = PluginConfig {
            id: "fi-1".into(),
            kind: "fault_injection".into(),
            config: json!({
                "scope": {
                    "client_ips": ["10.0.0.0/24"],
                    "allow_header_override": true,
                    "max_override_delay_ms": 50
                },
                "delay": {"enabled": true, "fixed_delay_ms": 5, "percentage": 100},
                "abort": {"enabled": true, "http_status": 503, "percentage": 100}
            }),
        };
        let plugin = FaultInjectionPlugin::from_config(&cfg).unwrap();
        let mut targets = 0u32;

        // Out-of-scope IP passes untouched (X-Real-IP cannot spoof).
        let mut hv_out = HeaderView::new(&[]);
        hv_out.insert("x-real-ip", b"10.0.0.5");
        let mut req_out = L7Request::new(HttpMethod::Get, b"/", HttpVersion::Http11, hv_out, b"");
        req_out.state.client_ip = u128::from(u32::from(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(matches!(
            plugin.eval_ingress(&mut req_out, &mut targets),
            IngressEval::Done(Action::Continue)
        ));

        // In-scope IP suspends non-blockingly and responds 503 with x-aurora-fault & no-store.
        let mut req_in = L7Request::new(
            HttpMethod::Get,
            b"/",
            HttpVersion::Http11,
            HeaderView::new(&[]),
            b"",
        );
        req_in.state.client_ip = u128::from(u32::from(Ipv4Addr::new(10, 0, 0, 9)));
        let job = match plugin.eval_ingress(&mut req_in, &mut targets) {
            IngressEval::Suspend(j) => j,
            IngressEval::Done(_) => panic!("expected Suspend for delay"),
        };
        let action = job.await.apply_to(&mut req_in);
        assert!(matches!(action, Action::Respond(r) if r.status == 503));
        assert_eq!(
            req_in.headers.bypass_get("x-aurora-fault"),
            Some(b"abort".as_slice())
        );
        assert_eq!(
            req_in.headers.bypass_get("cache-control"),
            Some(b"no-store".as_slice())
        );
    }
}
