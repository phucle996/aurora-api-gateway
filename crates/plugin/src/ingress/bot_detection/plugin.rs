use std::sync::Arc;
use std::time::Duration;

use aurora_engine::{Action, HeaderKey, HttpVersion, L7Request, LocalResponse};

use super::arena::{EscalationArena, monotonic_tick_100ms};
use super::compiler::{
    BOOL_IS_TLS, BOOL_TLS_HAS_ALPS, BOOL_TLS_HAS_CERT_COMPRESS, BOOL_TLS_HAS_GREASE,
    BOOL_TLS_HAS_SNI, BOOL_WIRE_NO_RFC7540, BOOL_WIRE_OBSERVED, BOOL_WIRE_ODD_SETTINGS,
    CompiledRuleSet, GRP_CIPHER_BKT_SHIFT, GRP_CONN_WIN_SHIFT, GRP_EXT_BKT_SHIFT,
    GRP_HTTP_VER_SHIFT, GRP_INIT_WIN_SHIFT, GRP_METHOD_SHIFT, GRP_PSEUDO_SHIFT,
    GRP_TLS_ALPN_SHIFT, GRP_TLS_VER_SHIFT, Ja4SetMatcher, compile_ruleset, pseudo_code_to_slot,
};
use super::config::{BotDetectionConfig, BotDetectionMode, parse_strict_bot_detection_config};
use super::traits::*;
use super::user_agent::{UaFamily, classify_user_agent};
use super::validation::validate_thresholds_and_escalation;
use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::{AsyncIngressOutcome, IngressEval, PreUpstreamPlugin};

const USER_AGENT_KEY: HeaderKey = HeaderKey::from_static("user-agent");

const _: () = assert!(BOOL_IS_TLS == 1 << 0);
const _: () = assert!(TLS_FLAG_HAS_SNI == 1 << 6 && BOOL_TLS_HAS_SNI == 1 << 1);
const _: () = assert!(TLS_FLAG_HAS_GREASE == 1 << 7 && BOOL_TLS_HAS_GREASE == 1 << 2);
const _: () = assert!(TLS_FLAG_HAS_CERT_COMPRESS == 1 << 9 && BOOL_TLS_HAS_CERT_COMPRESS == 1 << 3);
const _: () = assert!(TLS_FLAG_HAS_ALPS == 1 << 10 && BOOL_TLS_HAS_ALPS == 1 << 4);
const _: () = assert!(WIRE_FLAG_ODD_SETTINGS == 1 << 3 && BOOL_WIRE_ODD_SETTINGS == 1 << 5);
const _: () =
    assert!(WIRE_FLAG_NO_RFC7540_PRIORITIES == 1 << 4 && BOOL_WIRE_NO_RFC7540 == 1 << 6);
const _: () = assert!(WIRE_FLAG_OBSERVED == 1 << 5 && BOOL_WIRE_OBSERVED == 1 << 7);

enum BotDecision {
    Continue,
    Delay(u64),
    Block,
}

#[derive(Debug, Clone)]
pub struct BotDetectionPlugin {
    id: Box<str>,
    mode: BotDetectionMode,
    delay_score: Option<u8>,
    min_delay_ms: u64,
    max_delay_ms: u64,
    block_score: Option<u8>,
    strike_block_threshold: Option<u8>,
    rules: CompiledRuleSet,
    arena: Option<Arc<EscalationArena>>,
}

impl BotDetectionPlugin {
    pub fn from_bot_config(
        id: impl Into<String>,
        cfg: &BotDetectionConfig,
    ) -> Result<Self, PluginError> {
        let id = id.into();
        validate_thresholds_and_escalation(&id, cfg)?;
        let rules = compile_ruleset(&id, cfg)?;
        let arena = cfg
            .escalation
            .as_ref()
            .map(|esc| Arc::new(EscalationArena::new(esc)));
        let strike_block_threshold = cfg
            .escalation
            .as_ref()
            .and_then(|esc| esc.strike_block_threshold);
        Ok(Self {
            id: id.into_boxed_str(),
            mode: cfg.mode,
            delay_score: cfg.thresholds.delay_score,
            min_delay_ms: cfg.thresholds.min_delay_ms.unwrap_or(0),
            max_delay_ms: cfg.thresholds.max_delay_ms.unwrap_or(0),
            block_score: cfg.thresholds.block_score,
            strike_block_threshold,
            rules,
            arena,
        })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let parsed = parse_strict_bot_detection_config(&config.id, &config.config)?;
        Self::from_bot_config(config.id.clone(), &parsed)
    }

    #[inline]
    pub fn evaluate_score(&self, req: &L7Request<'_>) -> u8 {
        let state = &req.state;
        let tls = state.tls_traits;
        let wire = state.wire_traits;

        let bool_bits: u8 = u8::from(state.is_tls)
            | ((((tls >> 6) & 0x3) as u8) << 1)
            | ((((tls >> 9) & 0x3) as u8) << 3)
            | ((((wire >> 3) & 0x7) as u8) << 5);

        let http_slot = match req.version {
            HttpVersion::Http11 => 1u32,
            HttpVersion::Http2 => 2,
            HttpVersion::Http3 => 3,
            HttpVersion::Unknown => 0,
        };
        let tls_ver_slot = ((tls & TLS_VER_MASK) as u32).min(3);
        let tls_alpn_slot = (((tls & TLS_ALPN_MASK) >> TLS_ALPN_SHIFT) as u32).min(4);
        let cipher_bkt_slot = ((tls & TLS_CIPHER_BUCKET_MASK) >> TLS_CIPHER_BUCKET_SHIFT) as u32;
        let ext_bkt_slot = ((tls & TLS_EXT_BUCKET_MASK) >> TLS_EXT_BUCKET_SHIFT) as u32;
        let method_slot = req.method as u32;

        let wire_group_bits = if (wire & WIRE_FLAG_OBSERVED) != 0 {
            let pseudo_slot = pseudo_code_to_slot((wire & WIRE_PSEUDO_ORDER_MASK) as u8);
            let init_win_slot = (((wire & WIRE_INIT_WIN_MASK) >> WIRE_INIT_WIN_SHIFT) as u32).min(8);
            let conn_win_slot = (((wire & WIRE_CONN_WIN_MASK) >> WIRE_CONN_WIN_SHIFT) as u32).min(5);
            (1u64 << (GRP_PSEUDO_SHIFT + pseudo_slot))
                | (1u64 << (GRP_INIT_WIN_SHIFT + init_win_slot))
                | (1u64 << (GRP_CONN_WIN_SHIFT + conn_win_slot))
        } else {
            0
        };

        let group_bit = (1u64 << (GRP_HTTP_VER_SHIFT + http_slot))
            | (1u64 << (GRP_TLS_VER_SHIFT + tls_ver_slot))
            | (1u64 << (GRP_TLS_ALPN_SHIFT + tls_alpn_slot))
            | (1u64 << (GRP_CIPHER_BKT_SHIFT + cipher_bkt_slot))
            | (1u64 << (GRP_EXT_BKT_SHIFT + ext_bkt_slot))
            | wire_group_bits
            | (1u64 << (GRP_METHOD_SHIFT + method_slot));

        let (ua_bit, ua_major) = if self.rules.needs_ua {
            let (fam, major) = req
                .headers
                .get(&USER_AGENT_KEY)
                .map(classify_user_agent)
                .unwrap_or((UaFamily::None, 0));
            (1u64 << (fam as u32), major)
        } else {
            (1u64, 0u16)
        };

        let mut hdr_bits = 0u64;
        for (idx, hk) in self.rules.header_keys.iter().enumerate() {
            if req.headers.get(hk).is_some() {
                hdr_bits |= 1u64 << idx;
            }
        }

        let r = &self.rules;
        let ja4 = state.ja4;
        let mut total_score: u8 = 0;

        for rule in &r.rules {
            let mut matched = ((bool_bits & rule.bool_mask) == rule.bool_val)
                & ((group_bit & rule.group_allow) == group_bit)
                & ((ua_bit & rule.ua_allow) == ua_bit)
                & (ua_major >= rule.ua_min)
                & (ua_major <= rule.ua_max)
                & ((hdr_bits & rule.hdr_mask) == rule.hdr_val);

            if matched
                && r.has_ja4_matchers
                && let Some(m) = r.ja4_matchers.get(rule.ja4_index as usize)
            {
                matched = ja4_matcher_allows(m, ja4);
            }

            if matched {
                total_score = total_score.saturating_add(rule.score).min(100);
                if self.mode == BotDetectionMode::Enforce
                    && let Some(block) = self.block_score
                    && total_score >= block
                {
                    return total_score;
                }
            }
        }

        total_score
    }

    #[inline]
    fn compute_base_delay_ms(&self, score: u8) -> u64 {
        let Some(ds) = self.delay_score else {
            return 0;
        };
        if score < ds || self.min_delay_ms == 0 {
            return 0;
        }
        let top = self.block_score.unwrap_or(100);
        if top <= ds || self.max_delay_ms <= self.min_delay_ms {
            return self.min_delay_ms;
        }
        let span = (top - ds) as u64;
        let delta = ((score - ds) as u64).min(span);
        self.min_delay_ms + ((self.max_delay_ms - self.min_delay_ms) * delta) / span
    }

    #[inline]
    fn decide_at_tick(&self, req: &L7Request<'_>, now_tick_100ms: u64) -> BotDecision {
        let score = self.evaluate_score(req);

        if self.mode == BotDetectionMode::Monitor {
            return BotDecision::Continue;
        }

        if let Some(block) = self.block_score
            && score >= block
        {
            return BotDecision::Block;
        }

        let suspicious = self.delay_score.is_some_and(|ds| score >= ds);
        let base_delay = self.compute_base_delay_ms(score);

        if let Some(ref arena) = self.arena {
            let (strike, active) = arena.observe(
                req.state.client_ip,
                req.state.ja4,
                suspicious,
                now_tick_100ms,
            );
            if !suspicious && !active {
                return BotDecision::Continue;
            }
            if let Some(sb) = self.strike_block_threshold
                && strike >= sb
            {
                return BotDecision::Block;
            }
            let effective_ms = if suspicious {
                base_delay
                    .checked_shl((strike.min(4)) as u32)
                    .unwrap_or(self.max_delay_ms)
                    .min(self.max_delay_ms)
            } else {
                self.min_delay_ms
                    .checked_shl(((strike.saturating_sub(1)).min(4)) as u32)
                    .unwrap_or(self.max_delay_ms)
                    .min(self.max_delay_ms)
            };
            if effective_ms > 0 {
                return BotDecision::Delay(effective_ms);
            }
        } else if base_delay > 0 {
            return BotDecision::Delay(base_delay);
        }

        BotDecision::Continue
    }

    #[cold]
    #[inline(never)]
    fn reject_bot(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"cache-control", b"no-store");
        Action::Respond(LocalResponse::from_static(
            403,
            br#"{"error":"bot_blocked"}"#,
        ))
    }

    pub(crate) fn evaluate_at_tick(&self, req: &mut L7Request<'_>, now_tick_100ms: u64) -> Action {
        match self.decide_at_tick(req, now_tick_100ms) {
            BotDecision::Continue => Action::Continue,
            BotDecision::Delay(ms) => Action::delay(Duration::from_millis(ms), Action::Continue),
            BotDecision::Block => Self::reject_bot(req),
        }
    }
}

#[inline]
fn ja4_matcher_allows(m: &Ja4SetMatcher, ja4: u64) -> bool {
    if !m.ja4_in.is_empty() && m.ja4_in.binary_search(&ja4).is_err() {
        return false;
    }
    if !m.ja4_not_in.is_empty() && m.ja4_not_in.binary_search(&ja4).is_ok() {
        return false;
    }
    true
}

impl PreUpstreamPlugin for BotDetectionPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline]
    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        self.evaluate_at_tick(req, monotonic_tick_100ms())
    }

    #[inline]
    fn eval_ingress(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> IngressEval {
        match self.decide_at_tick(req, monotonic_tick_100ms()) {
            BotDecision::Continue => IngressEval::Done(Action::Continue),
            BotDecision::Block => IngressEval::Done(Self::reject_bot(req)),
            BotDecision::Delay(effective_ms) => IngressEval::Suspend(Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(effective_ms)).await;
                AsyncIngressOutcome::Continue {
                    headers: Vec::new(),
                    rewrite_uri: None,
                }
            })),
        }
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::new(AccessLevel::Read, AccessLevel::None)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{HeaderView, HttpMethod};
    use serde_json::json;

    fn strict_rule_json(id: &str, score: u8, ua_family: Option<&str>) -> serde_json::Value {
        json!({
            "id": id,
            "score": score,
            "when": {
                "is_tls": true,
                "http_version_in": ["h2"],
                "method_in": null,
                "tls_version_in": ["tls1.3"],
                "tls_alpn_in": null,
                "tls_alpn_not": null,
                "tls_has_sni": true,
                "tls_has_grease": false,
                "tls_has_cert_compress": null,
                "tls_has_alps": null,
                "tls_cipher_bucket_in": null,
                "tls_ext_bucket_in": null,
                "wire_pseudo_order_in": null,
                "wire_pseudo_order_not_in": null,
                "wire_odd_settings": null,
                "wire_no_rfc7540_priorities": null,
                "wire_init_window_in": null,
                "wire_conn_window_in": null,
                "ua_family_in": ua_family.map(|u| vec![u]),
                "ua_family_not_in": null,
                "ua_min_major": 110,
                "ua_max_major": null,
                "headers_present": null,
                "headers_absent": null,
                "ja4_in": null,
                "ja4_not_in": null
            }
        })
    }

    fn make_chrome_req(ip: u128, ja4: u64, tls_traits: u16, wire_traits: u16) -> L7Request<'static> {
        let mut hdrs = HeaderView::empty();
        hdrs.insert(
            "user-agent",
            b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36",
        );
        hdrs.insert("sec-fetch-site", b"same-origin");
        hdrs.insert("sec-fetch-mode", b"cors");
        hdrs.insert("accept-language", b"en-US,en;q=0.9");
        let mut req = L7Request::new(HttpMethod::Post, b"/login", HttpVersion::Http2, hdrs, &[]);
        req.state.client_ip = ip;
        req.state.is_tls = true;
        req.state.ja4 = ja4;
        req.state.tls_traits = tls_traits;
        req.state.wire_traits = wire_traits;
        req
    }

    #[test]
    fn wire_unobserved_guard_and_rule_fusion() {
        let preset_plugin = BotDetectionPlugin::from_config(&PluginConfig {
            id: "bot-preset".into(),
            kind: "bot_detection".into(),
            config: json!({
                "mode": "enforce",
                "preset": "strict_browser",
                "thresholds": {
                    "delay_score": 30,
                    "min_delay_ms": 100,
                    "max_delay_ms": 1000,
                    "block_score": 90
                },
                "escalation": null,
                "rules": []
            }),
        })
        .unwrap();

        let good_tls = TLS_VER_13
            | (TLS_ALPN_H2 << TLS_ALPN_SHIFT)
            | TLS_FLAG_HAS_SNI
            | TLS_FLAG_HAS_GREASE
            | TLS_FLAG_HAS_CERT_COMPRESS
            | (2 << TLS_CIPHER_BUCKET_SHIFT)
            | (3 << TLS_EXT_BUCKET_SHIFT);

        let unobserved = make_chrome_req(0x0a00_0001, 0x1111, good_tls, 0);
        assert_eq!(preset_plugin.evaluate_score(&unobserved), 0);

        let observed_bad =
            make_chrome_req(0x0a00_0001, 0x1111, good_tls, WIRE_FLAG_OBSERVED | WIRE_PSEUDO_MSAP);
        assert_eq!(preset_plugin.evaluate_score(&observed_bad), 60);

        let fused = BotDetectionPlugin::from_config(&PluginConfig {
            id: "bot-fused".into(),
            kind: "bot_detection".into(),
            config: json!({
                "mode": "enforce",
                "preset": "none",
                "thresholds": {
                    "delay_score": 50,
                    "min_delay_ms": 100,
                    "max_delay_ms": 1000,
                    "block_score": 90
                },
                "escalation": null,
                "rules": [
                    strict_rule_json("dup-a", 25, Some("chrome")),
                    strict_rule_json("dup-b", 30, Some("chrome"))
                ]
            }),
        })
        .unwrap();
        let no_grease_tls = TLS_VER_13 | (TLS_ALPN_H2 << TLS_ALPN_SHIFT) | TLS_FLAG_HAS_SNI;
        let bot_req = make_chrome_req(0x0a00_0001, 0x1111, no_grease_tls, WIRE_FLAG_OBSERVED);
        assert_eq!(fused.evaluate_score(&bot_req), 55);
    }

    #[test]
    fn escalation_and_async_tarpit() {
        let plugin = BotDetectionPlugin::from_config(&PluginConfig {
            id: "bot-esc".into(),
            kind: "bot_detection".into(),
            config: json!({
                "mode": "enforce",
                "preset": "none",
                "thresholds": {
                    "delay_score": 50,
                    "min_delay_ms": 100,
                    "max_delay_ms": 1500,
                    "block_score": null
                },
                "escalation": {
                    "window_secs": 30,
                    "decay_secs": 10,
                    "max_entries": 512,
                    "strike_block_threshold": 4
                },
                "rules": [strict_rule_json("no-grease", 50, Some("chrome"))]
            }),
        })
        .unwrap();

        let good_tls = TLS_VER_13
            | (TLS_ALPN_H2 << TLS_ALPN_SHIFT)
            | TLS_FLAG_HAS_SNI
            | TLS_FLAG_HAS_GREASE;
        let bad_tls = TLS_VER_13 | (TLS_ALPN_H2 << TLS_ALPN_SHIFT) | TLS_FLAG_HAS_SNI;

        let mut bot = make_chrome_req(0x0a00_0002, 0x1234, bad_tls, WIRE_FLAG_OBSERVED);
        let mut clean = make_chrome_req(0x0a00_0003, 0x1234, good_tls, WIRE_FLAG_OBSERVED);
        assert!(matches!(plugin.evaluate_at_tick(&mut clean, 1000), Action::Continue));
        assert!(matches!(
            plugin.evaluate_at_tick(&mut bot, 1001),
            Action::Delay { duration, .. } if duration == Duration::from_millis(100)
        ));
        assert!(matches!(
            plugin.evaluate_at_tick(&mut bot, 1003),
            Action::Delay { duration, .. } if duration == Duration::from_millis(200)
        ));
        assert!(matches!(
            plugin.evaluate_at_tick(&mut bot, 1005),
            Action::Delay { duration, .. } if duration == Duration::from_millis(400)
        ));
        let mut sneaky = make_chrome_req(0x0a00_0002, 0x1234, good_tls, WIRE_FLAG_OBSERVED);
        assert!(matches!(
            plugin.evaluate_at_tick(&mut sneaky, 1006),
            Action::Delay { duration, .. } if duration == Duration::from_millis(200)
        ));
        assert!(matches!(
            plugin.evaluate_at_tick(&mut bot, 1008),
            Action::Delay { duration, .. } if duration == Duration::from_millis(800)
        ));
        let blocked = plugin.evaluate_at_tick(&mut bot, 1009);
        assert!(matches!(blocked, Action::Respond(r) if r.status == 403));
        assert_eq!(bot.headers.bypass_get("cache-control"), Some(b"no-store".as_slice()));

        assert!(matches!(
            plugin.evaluate_at_tick(&mut bot, 1400),
            Action::Delay { duration, .. } if duration == Duration::from_millis(100)
        ));

        let mut async_req = make_chrome_req(0x0a00_0009, 0x9999, bad_tls, WIRE_FLAG_OBSERVED);
        let mut targets = 0u32;
        assert!(matches!(
            plugin.eval_ingress(&mut async_req, &mut targets),
            IngressEval::Suspend(_)
        ));
    }
}
