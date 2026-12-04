use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse};
use aurora_etp::EtpInstance;
use http::{HeaderName, HeaderValue};

use super::config::{
    ApiMeteringConfig, CompiledTier, ExhaustedAction, compile_tiers, parse_metering_config,
};
use super::providers::validate_etp_instance;
use super::store::{CompiledDecision, MAX_HIERARCHY_LEVELS, ShardedMeteringState};
use super::sync::run_sync_loop;
use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;

const SWAR_K1: u64 = 0x517c_c1b7_2722_0a95;
const SWAR_K2: u64 = 0x9e37_79b9_7f4a_7c15;

const X_METERING_TIER: HeaderKey = HeaderKey::from_static("x-metering-tier");
const X_METERING_REMAINING: HeaderKey = HeaderKey::from_static("x-metering-remaining");
const X_METERING_WINDOW: HeaderKey = HeaderKey::from_static("x-metering-window");
const X_METERING_BALANCE: HeaderKey = HeaderKey::from_static("x-metering-balance");
const X_METERING_EXHAUSTED_WINDOW: HeaderKey =
    HeaderKey::from_static("x-metering-exhausted-window");
const CONTENT_LENGTH_KEY: HeaderKey = HeaderKey::from_static("content-length");
const RETRY_AFTER_KEY: HeaderKey = HeaderKey::from_static("retry-after");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountKeyChain {
    pub tagged_keys: [u64; MAX_HIERARCHY_LEVELS],
    pub raw_hashes: [u64; MAX_HIERARCHY_LEVELS],
    pub depth: usize,
}

#[inline(always)]
pub const fn pack_tagged_key(raw_hash: u64, has_child: bool) -> u64 {
    let m = raw_hash & 0x7FFF_FFFF_FFFF_FFFF;
    let h63 = if m == 0 { 1 } else { m };
    (h63 << 1) | (has_child as u64)
}

#[inline(always)]
fn swar_mix_bytes(mut acc: u64, level_idx: u8, bytes: &[u8]) -> u64 {
    acc ^= ((level_idx as u64) << 56) | (bytes.len() as u64);
    acc = acc.wrapping_mul(SWAR_K2);

    let (chunks, rem) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        acc = (acc.rotate_left(5) ^ word).wrapping_mul(SWAR_K1);
    }

    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        let word = u64::from_le_bytes(tail);
        acc = (acc.rotate_left(5) ^ word).wrapping_mul(SWAR_K1);
    }

    let mut z = acc ^ (acc >> 30);
    z = z.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z ^= z >> 27;
    z = z.wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[inline]
pub fn resolve_account_keys(
    req: &L7Request<'_>,
    account_headers: &[HeaderName],
) -> Option<AccountKeyChain> {
    let mut raw_hashes = [0u64; MAX_HIERARCHY_LEVELS];
    let mut tagged_keys = [0u64; MAX_HIERARCHY_LEVELS];
    let mut depth = 0usize;
    let mut chained_acc = SWAR_K2;

    for (idx, name) in account_headers.iter().enumerate() {
        if let Some(val) = req.headers.get(name.as_str()) {
            let trimmed = val.trim_ascii();
            if !trimmed.is_empty() {
                chained_acc = swar_mix_bytes(chained_acc, idx as u8, trimmed);
                raw_hashes[depth] = chained_acc.max(2);
                depth += 1;
                if depth == MAX_HIERARCHY_LEVELS {
                    break;
                }
            }
        }
    }

    if depth == 0 {
        return None;
    }

    for i in 0..depth {
        let has_child = i + 1 < depth;
        tagged_keys[i] = pack_tagged_key(raw_hashes[i], has_child);
    }

    Some(AccountKeyChain {
        tagged_keys,
        raw_hashes,
        depth,
    })
}

#[inline]
pub fn resolve_tier<'a>(
    req: &L7Request<'_>,
    tier_header: &HeaderName,
    tiers: &'a [CompiledTier],
    default_tier: &'a CompiledTier,
) -> &'a CompiledTier {
    let Some(val) = req.headers.get(tier_header.as_str()) else {
        return default_tier;
    };
    let trimmed = val.trim_ascii();
    if trimmed.is_empty() {
        return default_tier;
    }

    for tier in tiers {
        let name_bytes = tier.name.as_bytes();
        if name_bytes.len() == trimmed.len() && name_bytes.eq_ignore_ascii_case(trimmed) {
            return tier;
        }
    }
    default_tier
}

pub struct ApiMeteringPlugin {
    pub id: String,
    pub config: ApiMeteringConfig,
    pub state: Arc<ShardedMeteringState>,
    pub etp: OnceLock<Arc<EtpInstance>>,
    compiled_tiers: Box<[CompiledTier]>,
    default_tier_idx: usize,
}

impl std::fmt::Debug for ApiMeteringPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiMeteringPlugin")
            .field("id", &self.id)
            .field("config", &self.config)
            .finish()
    }
}

impl ApiMeteringPlugin {
    pub fn new(id: impl Into<String>, config: ApiMeteringConfig) -> Self {
        let state = Arc::new(ShardedMeteringState::new());
        Self::with_shared_state(id, config, state)
    }

    pub fn with_shared_state(
        id: impl Into<String>,
        config: ApiMeteringConfig,
        state: Arc<ShardedMeteringState>,
    ) -> Self {
        let (compiled_tiers, default_tier_idx) = compile_tiers(&config);
        Self {
            id: id.into(),
            config,
            state,
            etp: OnceLock::new(),
            compiled_tiers,
            default_tier_idx,
        }
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let parsed = parse_metering_config(config)?;
        Ok(Self::new(config.id.clone(), parsed))
    }
}

impl PreUpstreamPlugin for ApiMeteringPlugin {
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        if self.config.etp_id.is_some() {
            self.config.task_weight.clamp(1, 100) as u8
        } else {
            0
        }
    }

    #[inline(always)]
    fn etp_id(&self) -> Option<&str> {
        self.config.etp_id.as_deref()
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        validate_etp_instance(&self.id, self.config.etp_id.as_deref(), instance)?;
        let _ = self.etp.set(Arc::new(instance.clone()));
        Ok(())
    }

    fn spawn_task(
        self: Arc<Self>,
        handle: &crate::task::TaskHandle,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let weight = self.task_weight();
        if weight == 0 {
            return None;
        }
        let etp_id = self.config.etp_id.as_deref()?;
        let Some(etp) = self.etp.get().cloned() else {
            tracing::error!(
                plugin = %self.id,
                etp_id = %etp_id,
                "api_metering plugin has no attached SoT ETP"
            );
            return None;
        };
        let state = Arc::clone(&self.state);
        let initial_balance = self.config.initial_balance_micro_credits;
        let sync_interval_ms = self.config.sync_interval_ms;
        let key_prefix = self.config.key_prefix.clone();
        Some(crate::task::spawn_task(
            handle,
            crate::task::Task {
                name: "api_metering_sync",
                task_weight: weight,
                fut: async move {
                    run_sync_loop(
                        etp,
                        state,
                        sync_interval_ms,
                        key_prefix,
                        initial_balance,
                        shutdown,
                    )
                    .await;
                },
            },
        ))
    }

    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Write)
    }

    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_L7
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        let Some(chain) = resolve_account_keys(req, &self.config.account_headers) else {
            return handle_missing_account(req);
        };
        let Some(default_tier) = self
            .compiled_tiers
            .get(self.default_tier_idx)
            .or_else(|| self.compiled_tiers.first())
        else {
            return Action::Continue;
        };
        let tier = resolve_tier(
            req,
            &self.config.tier_header,
            &self.compiled_tiers,
            default_tier,
        );

        let now_ns = if req.state.ingress_time_nanos != 0 {
            req.state.ingress_time_nanos
        } else if tier.has_token_bucket {
            aurora_engine::clock::now_unix_nanos()
        } else {
            aurora_engine::clock::coarse_sec().saturating_mul(1_000_000_000)
        };
        let now_sec = now_ns / 1_000_000_000;

        match self.state.evaluate_chain_compiled(
            &chain,
            tier,
            self.config.initial_balance_micro_credits,
            now_sec,
            now_ns,
        ) {
            CompiledDecision::Allowed {
                min_remaining,
                min_window_idx,
                balance_micro_credits,
            } => {
                if let Some(ref val) = tier.tier_header_val {
                    req.headers.insert(&X_METERING_TIER, val.as_bytes());
                }
                if let Some(w) = min_window_idx.and_then(|idx| tier.windows.get(idx)) {
                    req.headers.set_u64(&X_METERING_REMAINING, min_remaining);
                    if let Some(ref wv) = w.name_header_val {
                        req.headers.insert(&X_METERING_WINDOW, wv.as_bytes());
                    }
                }
                if balance_micro_credits >= 0 {
                    req.headers
                        .set_u64(&X_METERING_BALANCE, balance_micro_credits as u64);
                } else {
                    insert_negative_balance(req, balance_micro_credits);
                }
                Action::Continue
            }
            CompiledDecision::OverageAllowed { negative_balance } => {
                handle_overage_allowed(req, tier.tier_header_val.as_ref(), negative_balance)
            }
            CompiledDecision::Exhausted {
                action,
                window_idx,
                reset_seconds,
            } => handle_exhausted(req, action, tier, window_idx, reset_seconds),
        }
    }
}

#[cold]
#[inline(never)]
fn handle_missing_account(req: &mut L7Request<'_>) -> Action {
    const BODY: &[u8] =
        br#"{"error":"bad_request","message":"Missing required tenant account header for API metering"}"#;

    req.headers
        .insert_bypass_static(b"content-type", b"application/json; charset=utf-8");
    req.headers
        .insert_bypass_static(b"cache-control", b"no-store");
    req.headers
        .insert_bypass_u64(&CONTENT_LENGTH_KEY, BODY.len() as u64);
    Action::Respond(LocalResponse::from_static(400, BODY))
}

#[cold]
#[inline(never)]
fn insert_negative_balance(req: &mut L7Request<'_>, balance_micro_credits: i64) {
    let mut itoa_buf = itoa::Buffer::new();
    let s = itoa_buf.format(balance_micro_credits);
    req.headers.insert(&X_METERING_BALANCE, s.as_bytes());
}

#[cold]
#[inline(never)]
fn handle_overage_allowed(
    req: &mut L7Request<'_>,
    tier_header_val: Option<&HeaderValue>,
    negative_balance: i64,
) -> Action {
    if let Some(val) = tier_header_val {
        req.headers.insert(&X_METERING_TIER, val.as_bytes());
    }
    req.headers.set_static(b"x-metering-overage", b"true");
    insert_negative_balance(req, negative_balance);
    Action::Continue
}

#[cold]
#[inline(never)]
fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r#"\\"#),
            '\n' => out.push_str(r#"\n"#),
            '\r' => out.push_str(r#"\r"#),
            '\t' => out.push_str(r#"\t"#),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

#[cold]
#[inline(never)]
fn handle_exhausted(
    req: &mut L7Request<'_>,
    action: ExhaustedAction,
    tier: &CompiledTier,
    window_idx: Option<usize>,
    reset_seconds: u64,
) -> Action {
    match action {
        ExhaustedAction::Reject402 => {
            let window_str = window_idx
                .and_then(|idx| tier.windows.get(idx))
                .map(|w| w.cfg.name.as_str())
                .unwrap_or("credit_balance");

            let mut json_payload = String::with_capacity(140);
            json_payload.push_str(
                r#"{"error":"payment_required","message":"API tier quota or prepaid credit balance exhausted","tier":""#,
            );
            push_json_escaped(&mut json_payload, &tier.name);
            json_payload.push_str(r#"","window":""#);
            push_json_escaped(&mut json_payload, window_str);
            let _ = write!(json_payload, r#"","reset_seconds":{}}}"#, reset_seconds);

            let body_bytes = json_payload.into_bytes();
            let len = body_bytes.len();

            req.headers
                .insert_bypass_static(b"content-type", b"application/json; charset=utf-8");
            req.headers
                .insert_bypass_static(b"cache-control", b"no-store");
            req.headers
                .insert_bypass_u64(&CONTENT_LENGTH_KEY, len as u64);
            if let Some(ref tv) = tier.tier_header_val {
                req.headers.insert_bypass(&X_METERING_TIER, tv.as_bytes());
            }
            match window_idx.and_then(|idx| tier.windows.get(idx)) {
                Some(w) => {
                    if let Some(ref wv) = w.name_header_val {
                        req.headers
                            .insert_bypass(&X_METERING_EXHAUSTED_WINDOW, wv.as_bytes());
                    }
                }
                None => {
                    req.headers.insert_bypass_static(
                        b"x-metering-exhausted-window",
                        b"credit_balance",
                    );
                }
            }
            if reset_seconds > 0 {
                req.headers.insert_bypass_u64(&RETRY_AFTER_KEY, reset_seconds);
            }

            Action::Respond(LocalResponse::from_vec(402, body_bytes))
        }
        ExhaustedAction::Reject429 => {
            const BODY: &[u8] = br#"{"error":"rate_limited"}"#;
            req.headers
                .insert_bypass_static(b"content-type", b"application/json; charset=utf-8");
            req.headers
                .insert_bypass_static(b"cache-control", b"no-store");
            req.headers
                .insert_bypass_u64(&CONTENT_LENGTH_KEY, BODY.len() as u64);
            if reset_seconds > 0 {
                req.headers.insert_bypass_u64(&RETRY_AFTER_KEY, reset_seconds);
            }
            if let Some(ref tv) = tier.tier_header_val {
                req.headers.insert_bypass(&X_METERING_TIER, tv.as_bytes());
            }
            req.headers
                .insert_bypass_static(b"x-metering-exhausted", b"true");

            Action::Respond(LocalResponse::from_static(429, BODY))
        }
        ExhaustedAction::Passthrough => Action::Continue,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PluginConfig;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    fn make_req<'a>(
        tenant: Option<&str>,
        tier: Option<&str>,
        now_ns: u64,
    ) -> L7Request<'a> {
        let mut req = L7Request::new(
            HttpMethod::Get,
            b"/v1/chat",
            HttpVersion::Http11,
            HeaderView::default(),
            b"",
        );
        req.state.ingress_time_nanos = now_ns;
        if let Some(t) = tenant {
            req.headers
                .insert(HeaderKey::from_static("x-tenant-id"), t.as_bytes());
        }
        if let Some(p) = tier {
            req.headers
                .insert(HeaderKey::from_static("x-plan-tier"), p.as_bytes());
        }
        req
    }

    #[test]
    fn reject_400_402_429_emit_cache_control_no_store() {
        let cfg = PluginConfig {
            id: "meter".into(),
            kind: "api_metering".into(),
            config: json!({
                "initial_balance_micro_credits": 100,
                "tiers": {
                    "free": {
                        "cost_per_req_micro_credits": 100,
                        "exhausted_action": "reject_402",
                        "windows": [{"name": "cap", "window_seconds": 60, "limit": 1, "algorithm": "fixed_window"}]
                    },
                    "burst": {
                        "cost_per_req_micro_credits": 0,
                        "exhausted_action": "reject_429",
                        "windows": [{"name": "rps", "window_seconds": 60, "limit": 1, "algorithm": "sliding_window"}]
                    }
                }
            }),
        };
        let plugin = ApiMeteringPlugin::from_config(&cfg).unwrap();
        let mut targets = 0u32;
        let now_ns = 1_700_000_000u64 * 1_000_000_000;

        let mut req400 = make_req(None, None, now_ns);
        match plugin.on_upstream_request(&mut req400, &mut targets) {
            Action::Respond(resp) => assert_eq!(resp.status, 400),
            other => panic!("expected 400, got {other:?}"),
        }
        assert_eq!(req400.headers.bypass_get("cache-control"), Some(b"no-store".as_slice()));

        let mut req_ok = make_req(Some("t1"), Some("free"), now_ns);
        assert!(matches!(
            plugin.on_upstream_request(&mut req_ok, &mut targets),
            Action::Continue
        ));

        let mut req402 = make_req(Some("t1"), Some("free"), now_ns);
        match plugin.on_upstream_request(&mut req402, &mut targets) {
            Action::Respond(resp) => assert_eq!(resp.status, 402),
            other => panic!("expected 402, got {other:?}"),
        }
        assert_eq!(req402.headers.bypass_get("cache-control"), Some(b"no-store".as_slice()));

        let mut req_b1 = make_req(Some("t2"), Some("burst"), now_ns);
        assert!(matches!(
            plugin.on_upstream_request(&mut req_b1, &mut targets),
            Action::Continue
        ));

        let mut req429 = make_req(Some("t2"), Some("burst"), now_ns);
        match plugin.on_upstream_request(&mut req429, &mut targets) {
            Action::Respond(resp) => assert_eq!(resp.status, 429),
            other => panic!("expected 429, got {other:?}"),
        }
        assert_eq!(req429.headers.bypass_get("cache-control"), Some(b"no-store".as_slice()));
    }
}
