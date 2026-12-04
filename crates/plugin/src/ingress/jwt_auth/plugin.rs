use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse, RewrittenUri};
use aurora_etp::EtpInstance;
use http::header::HeaderName;
use tokio::sync::{Notify, watch};

use super::cache::{CacheHitKind, JwtCache, is_plausible_jwt_shape};
use super::claims::ClaimPath;
use super::crypto::{JwtAlgorithm, JwtValidationPolicy, JwtVerifyError, VerifierKey, verify_jwt};
use super::store::{JwksKeyTable, JwksStore, KeyEntrySpec};
use super::validation::{JwtTokenSourceConfig, MODE_EXTERNAL, MODE_INTERNAL};
use super::wire::{FetchKeysParams, fetch_etp_key_table, is_supported_jwt_etp};
use crate::capability::{AccessLevel, Direction, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;

const KEY_COOKIE: HeaderKey = HeaderKey::from_static("cookie");
const WWW_AUTH_MISSING: &[u8] = b"Bearer realm=\"aurora\"";
const WWW_AUTH_INVALID: &[u8] = b"Bearer error=\"invalid_token\"";
const CACHE_NO_STORE: &[u8] = b"no-store";
const UNKNOWN_KID_RESYNC_COOLDOWN_SECS: u64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    Header { key: HeaderKey, prefix: Box<str> },
    Cookie { name: Box<str> },
    Query { param: Box<str> },
}

#[repr(C, align(64))]
pub struct JwtAuthPlugin {
    pub cache: JwtCache,
    pub key_store: Arc<JwksStore>,
    all_claims_mask: u64,
    pub mode_bit: u8,
    pub hide_credentials: bool,
    pub validate_exp: bool,
    pub clock_skew_secs: u64,
    pub token_sources: Box<[TokenSource]>,
    pub claims_to_headers: Box<[(ClaimPath, HeaderKey)]>,
    pub assert_claims: Box<[(ClaimPath, Box<str>)]>,
    pub issuer: Option<Box<str>>,
    pub audience: Option<Box<str>>,
    pub default_alg: Option<JwtAlgorithm>,
    pub preserve_static_key: bool,
    pub static_fallback: Option<KeyEntrySpec>,
    pub etp_id: Option<Box<str>>,
    pub etp_path: Option<Box<str>>,
    attached_etp: OnceLock<EtpInstance>,
    pub refresh_interval_secs: u64,
    pub request_timeout_secs: u64,
    pub task_weight: u32,
    unknown_kid_notify: Notify,
    last_demand_sync_sec: AtomicU64,
    pub id: String,
}

impl JwtAuthPlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = super::validation::validate_jwt_auth_config(&config.id, &config.config).map_err(
            |e| {
                PluginError::Config(format!(
                    "Invalid jwt_auth configuration for '{}': {e}",
                    config.id
                ))
            },
        )?;

        let negative_ttl = if cfg.cache_ttl_secs == 0 {
            0
        } else {
            10.min(cfg.cache_ttl_secs)
        };
        let cache = JwtCache::new(cfg.cache_ttl_secs, negative_ttl);

        let mode_bit = cfg.mode_bit();
        let default_alg = match cfg.algorithm.as_deref() {
            Some(a) => Some(JwtAlgorithm::from_str(a)?),
            None => None,
        };

        let static_spec = if cfg.secret_key.is_some() || cfg.public_key_pem.is_some() {
            let alg = default_alg
                .ok_or_else(|| PluginError::Config("Static key requires 'algorithm'".into()))?;
            let key = VerifierKey::new(
                alg,
                cfg.secret_key.as_deref(),
                cfg.public_key_pem.as_deref(),
            )?;
            Some(KeyEntrySpec {
                raw_kid: None,
                alg,
                key,
            })
        } else {
            None
        };

        let initial_table = if let Some(spec) = static_spec.as_ref() {
            JwksKeyTable::build_from_entries(
                std::slice::from_ref(spec),
                0,
                true,
                mode_bit == MODE_EXTERNAL,
                cache.boot_salt(),
            )?
        } else {
            JwksKeyTable::build_from_entries(
                &[],
                0,
                false,
                mode_bit == MODE_EXTERNAL,
                cache.boot_salt(),
            )?
        };
        let static_fallback = if cfg.preserve_static_key {
            static_spec
        } else {
            None
        };
        let key_store = Arc::new(JwksStore::new(initial_table));

        let mut token_sources = Vec::with_capacity(cfg.token_sources.len());
        for src in &cfg.token_sources {
            match src {
                JwtTokenSourceConfig::Header { name, prefix } => {
                    let hname = HeaderName::from_str(name).map_err(|e| {
                        PluginError::Config(format!(
                            "Invalid header name '{name}' for plugin '{}': {e}",
                            config.id
                        ))
                    })?;
                    token_sources.push(TokenSource::Header {
                        key: HeaderKey::from_bytes(hname.as_str().as_bytes()),
                        prefix: prefix.clone().unwrap_or_default().into_boxed_str(),
                    });
                }
                JwtTokenSourceConfig::Cookie { name } => {
                    token_sources.push(TokenSource::Cookie {
                        name: name.clone().into_boxed_str(),
                    });
                }
                JwtTokenSourceConfig::Query { param } => {
                    token_sources.push(TokenSource::Query {
                        param: param.clone().into_boxed_str(),
                    });
                }
            }
        }

        let mut claim_entries: Vec<(&String, &String)> = cfg.claims_to_headers.iter().collect();
        claim_entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let mut claims_to_headers = Vec::with_capacity(claim_entries.len());
        for (claim_path, hdr_str) in claim_entries {
            let hdr_name = HeaderName::from_str(hdr_str).map_err(|e| {
                PluginError::Config(format!(
                    "Invalid target header name '{hdr_str}' for plugin '{}': {e}",
                    config.id
                ))
            })?;
            claims_to_headers.push((
                ClaimPath::compile(claim_path),
                HeaderKey::from_bytes(hdr_name.as_str().as_bytes()),
            ));
        }

        let n_claims = claims_to_headers.len();
        let all_claims_mask = if n_claims == 0 {
            0
        } else if n_claims >= 64 {
            u64::MAX
        } else {
            (1u64 << n_claims) - 1
        };

        let mut assert_claims = Vec::with_capacity(cfg.assert_claims.len());
        for (claim_path, val_str) in &cfg.assert_claims {
            assert_claims.push((
                ClaimPath::compile(claim_path),
                val_str.clone().into_boxed_str(),
            ));
        }

        Ok(Self {
            cache,
            key_store,
            all_claims_mask,
            mode_bit,
            hide_credentials: cfg.hide_credentials,
            validate_exp: cfg.validate_exp,
            clock_skew_secs: cfg.clock_skew_secs,
            token_sources: token_sources.into_boxed_slice(),
            claims_to_headers: claims_to_headers.into_boxed_slice(),
            assert_claims: assert_claims.into_boxed_slice(),
            issuer: cfg.issuer.map(String::into_boxed_str),
            audience: cfg.audience.map(String::into_boxed_str),
            default_alg,
            preserve_static_key: cfg.preserve_static_key,
            static_fallback,
            etp_id: cfg.etp_id.map(String::into_boxed_str),
            etp_path: cfg.path.map(String::into_boxed_str),
            attached_etp: OnceLock::new(),
            refresh_interval_secs: cfg.refresh_interval_secs,
            request_timeout_secs: cfg.request_timeout_secs,
            task_weight: if mode_bit == MODE_EXTERNAL {
                cfg.task_weight
            } else {
                0
            },
            unknown_kid_notify: Notify::new(),
            last_demand_sync_sec: AtomicU64::new(0),
            id: config.id.clone(),
        })
    }

    #[inline]
    fn maybe_trigger_unknown_kid_sync(&self, now_sec: u64) {
        if self.mode_bit != MODE_EXTERNAL || self.task_weight == 0 {
            return;
        }
        let prev = self.last_demand_sync_sec.load(Ordering::Relaxed);
        if prev != 0 && now_sec.saturating_sub(prev) < UNKNOWN_KID_RESYNC_COOLDOWN_SECS {
            return;
        }
        let next_stamp = now_sec.max(1);
        if self
            .last_demand_sync_sec
            .compare_exchange(prev, next_stamp, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            self.unknown_kid_notify.notify_one();
        }
    }

    pub async fn sync_keys_once(&self) -> Result<bool, PluginError> {
        let etp = self.attached_etp.get().ok_or_else(|| {
            PluginError::Config(format!(
                "Plugin '{}' (jwt_auth) has no wired ETP instance for etp_id '{}'",
                self.id,
                self.etp_id.as_deref().unwrap_or("")
            ))
        })?;

        let table = fetch_etp_key_table(FetchKeysParams {
            instance: etp,
            path_override: self.etp_path.as_deref(),
            static_fallback: self.static_fallback.clone(),
            pinned_alg: self.default_alg,
            boot_salt: self.cache.boot_salt(),
            timeout: Duration::from_secs(self.request_timeout_secs.max(1)),
        })
        .await?;

        let primary_alg = JwtAlgorithm::from_u4(table.alg_u4(table.dir.primary_slot as usize))
            .map(|a| a.as_str())
            .unwrap_or("unknown");
        let slot_count = table.dir.valid_mask.count_ones();
        let changed = self.key_store.update(table);
        if changed {
            tracing::info!(
                plugin_id = %self.id,
                etp_id = %etp.id,
                etp_kind = %etp.kind,
                active_slots = slot_count,
                primary_alg = %primary_alg,
                "Updated JwksStore keys from ETP provider"
            );
        }
        Ok(changed)
    }

    #[inline]
    fn extract_token<'a>(&self, req: &'a L7Request<'_>) -> Option<(&'a str, usize)> {
        for (src_idx, src) in self.token_sources.iter().enumerate() {
            match src {
                TokenSource::Header { key, prefix } => {
                    if let Some(hdr_val) = req.headers.get(key)
                        && let Ok(raw_str) = std::str::from_utf8(hdr_val)
                    {
                        let trimmed = raw_str.trim();
                        let token = if prefix.is_empty() {
                            trimmed
                        } else if let Some(rest) = strip_prefix_ascii_ci(trimmed, prefix.as_ref()) {
                            rest.trim()
                        } else {
                            continue;
                        };
                        if !token.is_empty() {
                            return Some((token, src_idx));
                        }
                    }
                }
                TokenSource::Cookie { name } => {
                    for hdr_val in req.headers.get_all(&KEY_COOKIE) {
                        if let Ok(cookie_header) = std::str::from_utf8(hdr_val) {
                            for pair in cookie_header.split(';') {
                                if let Some((k, v)) = pair.trim().split_once('=')
                                    && k.trim() == name.as_ref()
                                {
                                    let val = v.trim();
                                    if !val.is_empty() {
                                        return Some((val, src_idx));
                                    }
                                }
                            }
                        }
                    }
                }
                TokenSource::Query { param } => {
                    let cur_query = req
                        .rewrite_uri
                        .as_ref()
                        .map_or(req.query, RewrittenUri::query);
                    if !cur_query.is_empty()
                        && let Ok(query) = std::str::from_utf8(cur_query)
                    {
                        for pair in query.split('&') {
                            if let Some((k, v)) = pair.split_once('=')
                                && k == param.as_ref()
                                && !v.is_empty()
                            {
                                return Some((v, src_idx));
                            }
                        }
                    }
                }
            }
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn strip_unwritten_claims(&self, req: &mut L7Request<'_>, written_mask: u64) {
        let mut missing = self.all_claims_mask & !written_mask;
        while missing != 0 {
            let idx = missing.trailing_zeros() as usize;
            missing &= missing - 1;
            let key = &self.claims_to_headers[idx].1;
            if req.headers.get(key).is_some() {
                req.headers.remove(key);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn strip_credential(&self, req: &mut L7Request<'_>, src_idx: usize) {
        match &self.token_sources[src_idx] {
            TokenSource::Header { key, .. } => {
                req.headers.remove(key);
            }
            TokenSource::Cookie { name } => match rebuild_cookie_without(req, name.as_ref()) {
                Some(rebuilt) => req.headers.insert(&KEY_COOKIE, rebuilt.as_bytes()),
                None => req.headers.remove(&KEY_COOKIE),
            },
            TokenSource::Query { param } => {
                if let Some(rw) = rebuild_uri_without_param(req, param.as_ref()) {
                    req.rewrite_uri = Some(rw);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn reject_missing_token(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"www-authenticate", WWW_AUTH_MISSING);
        req.headers
            .insert_bypass_static(b"cache-control", CACHE_NO_STORE);
        Action::Respond(LocalResponse::from_static(
            401,
            br#"{"error":"unauthorized"}"#,
        ))
    }

    #[cold]
    #[inline(never)]
    fn reject_invalid_token(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"www-authenticate", WWW_AUTH_INVALID);
        req.headers
            .insert_bypass_static(b"cache-control", CACHE_NO_STORE);
        Action::Respond(LocalResponse::from_static(
            401,
            br#"{"error":"unauthorized"}"#,
        ))
    }

    #[cold]
    #[inline(never)]
    fn reject_forbidden(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"cache-control", CACHE_NO_STORE);
        Action::Respond(LocalResponse::from_static(
            403,
            br#"{"error":"forbidden"}"#,
        ))
    }

    #[inline(never)]
    fn verify_and_apply(
        &self,
        req: &mut L7Request<'_>,
        fp_opt: Option<(u128, usize)>,
        now: u64,
        table: &JwksKeyTable,
    ) -> Action {
        let Some((token_str, src_idx)) = self.extract_token(req) else {
            return Self::reject_missing_token(req);
        };
        if fp_opt.is_none() && !is_plausible_jwt_shape(token_str) {
            return Self::reject_invalid_token(req);
        }

        let policy = JwtValidationPolicy {
            boot_salt: self.cache.boot_salt(),
            key_table: table,
            validate_exp: self.validate_exp,
            clock_skew_secs: self.clock_skew_secs,
            expected_issuer: self.issuer.as_deref(),
            expected_audience: self.audience.as_deref(),
            claims_to_headers: &self.claims_to_headers,
            assert_claims: &self.assert_claims,
        };

        let result = verify_jwt(token_str, &policy, now);
        match result {
            Ok(verified) => {
                let mut written_mask = 0u64;
                if let Some(claims) = verified.projected_claims.as_deref() {
                    for (idx, val) in claims {
                        let i = *idx as usize;
                        if i < self.claims_to_headers.len() {
                            written_mask |= 1u64 << i;
                            req.headers.insert(&self.claims_to_headers[i].1, val);
                        }
                    }
                }
                if written_mask != self.all_claims_mask {
                    self.strip_unwritten_claims(req, written_mask);
                }
                if self.hide_credentials {
                    let hide_idx = fp_opt.map_or(src_idx, |(_, idx)| idx);
                    self.strip_credential(req, hide_idx);
                }
                if let Some((fp, _)) = fp_opt {
                    self.cache.store_positive(
                        fp,
                        now,
                        verified.exp_epoch_secs,
                        verified.key_tag,
                        verified.projected_claims.as_ref(),
                    );
                }
                Action::Continue
            }
            Err(JwtVerifyError::ClaimAssertionFailed) => {
                if let Some((fp, _)) = fp_opt {
                    self.cache
                        .store_negative(fp, now, true, table.dir.table_version_tag);
                }
                Self::reject_forbidden(req)
            }
            Err(JwtVerifyError::NoActiveKeys) => {
                self.maybe_trigger_unknown_kid_sync(now);
                Self::reject_invalid_token(req)
            }
            Err(JwtVerifyError::TokenNotBefore) => Self::reject_invalid_token(req),
            Err(err) => {
                if err == JwtVerifyError::UnknownKid {
                    self.maybe_trigger_unknown_kid_sync(now);
                }
                if let Some((fp, _)) = fp_opt {
                    self.cache
                        .store_negative(fp, now, false, table.dir.table_version_tag);
                }
                Self::reject_invalid_token(req)
            }
        }
    }
}

#[inline(always)]
fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let sb = s.as_bytes();
    let pb = prefix.as_bytes();
    if sb.len() >= pb.len() && sb[..pb.len()].eq_ignore_ascii_case(pb) {
        Some(&s[pb.len()..])
    } else {
        None
    }
}

#[cold]
#[inline(never)]
fn rebuild_cookie_without(req: &L7Request<'_>, target: &str) -> Option<String> {
    let mut kept = String::new();
    for val in req.headers.get_all(&KEY_COOKIE) {
        let Ok(cookie_str) = std::str::from_utf8(val) else {
            continue;
        };
        for pair in cookie_str.split(';') {
            let p = pair.trim();
            if p.is_empty() {
                continue;
            }
            if let Some((k, _)) = p.split_once('=')
                && k.trim() == target
            {
                continue;
            }
            if !kept.is_empty() {
                kept.push_str("; ");
            }
            kept.push_str(p);
        }
    }
    (!kept.is_empty()).then_some(kept)
}

#[cold]
#[inline(never)]
fn rebuild_uri_without_param(req: &L7Request<'_>, target: &str) -> Option<RewrittenUri> {
    let cur_path = req
        .rewrite_uri
        .as_ref()
        .map_or(req.path, RewrittenUri::path);
    let cur_query = req
        .rewrite_uri
        .as_ref()
        .map_or(req.query, RewrittenUri::query);
    if cur_query.is_empty() {
        return None;
    }
    let Ok(qstr) = std::str::from_utf8(cur_query) else {
        return None;
    };
    let mut bytes = Vec::with_capacity(cur_path.len() + cur_query.len());
    bytes.extend_from_slice(cur_path);
    let path_len = bytes.len();
    let mut first = true;
    for pair in qstr.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, _)) = pair.split_once('=')
            && k == target
        {
            continue;
        }
        if !first {
            bytes.push(b'&');
        }
        first = false;
        bytes.extend_from_slice(pair.as_bytes());
    }
    Some(RewrittenUri { bytes, path_len })
}

impl PreUpstreamPlugin for JwtAuthPlugin {
    #[inline]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        if self.mode_bit == MODE_EXTERNAL {
            self.task_weight.min(100) as u8
        } else {
            0
        }
    }

    #[inline(always)]
    fn etp_id(&self) -> Option<&str> {
        if self.mode_bit == MODE_EXTERNAL {
            self.etp_id.as_deref()
        } else {
            None
        }
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        if self.mode_bit == MODE_INTERNAL {
            return Ok(());
        }
        if !is_supported_jwt_etp(instance.kind) {
            return Err(PluginError::Config(format!(
                "Plugin '{}' (jwt_auth) does not support ETP kind '{}' for etp_id '{}'",
                self.id, instance.kind, instance.id
            )));
        }
        let _ = self.attached_etp.set(instance.clone());
        Ok(())
    }

    fn spawn_task(
        self: Arc<Self>,
        handle: &crate::task::TaskHandle,
        mut shutdown: watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let weight = self.task_weight();
        if self.mode_bit != MODE_EXTERNAL || weight == 0 {
            return None;
        }
        Some(crate::task::spawn_task(
            handle,
            crate::task::Task {
                name: "jwt_auth_key_rotation",
                task_weight: weight,
                fut: async move {
                    if let Err(err) = self.sync_keys_once().await {
                        tracing::warn!(
                            plugin_id = %self.id,
                            error = %err,
                            "Initial jwt_auth ETP key fetch failed"
                        );
                    }

                    let mut next_sync_sec = aurora_engine::clock::coarse_sec()
                        .saturating_add(self.refresh_interval_secs);

                    loop {
                        tokio::select! {
                            biased;
                            changed = shutdown.changed() => {
                                if changed.is_err() || *shutdown.borrow() {
                                    return;
                                }
                            }
                            _ = self.unknown_kid_notify.notified() => {
                                if let Err(err) = self.sync_keys_once().await {
                                    tracing::warn!(
                                        plugin_id = %self.id,
                                        error = %err,
                                        "On-demand jwt_auth ETP key sync failed"
                                    );
                                }
                                next_sync_sec = aurora_engine::clock::coarse_sec()
                                    .saturating_add(self.refresh_interval_secs);
                            }
                            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                                let now_sec = aurora_engine::clock::coarse_sec();
                                if now_sec >= next_sync_sec {
                                    if let Err(err) = self.sync_keys_once().await {
                                        tracing::warn!(
                                            plugin_id = %self.id,
                                            error = %err,
                                            "Periodic jwt_auth ETP key rotation failed"
                                        );
                                    }
                                    next_sync_sec = aurora_engine::clock::coarse_sec()
                                        .saturating_add(self.refresh_interval_secs);
                                }
                            }
                        }
                    }
                },
            },
        ))
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        let now = req.state.ingress_time_sec();
        let table = self.key_store.load();

        if self.cache.is_enabled() {
            let (fp, src_idx) = {
                let Some((token, idx)) = self.extract_token(req) else {
                    return Self::reject_missing_token(req);
                };
                if !is_plausible_jwt_shape(token) {
                    return Self::reject_invalid_token(req);
                }
                (self.cache.token_to_u128(token), idx)
            };

            let claims = &self.claims_to_headers;
            match self.cache.lookup_and_apply(fp, now, &table, |idx, val| {
                let i = idx as usize;
                if i < claims.len() {
                    req.headers.insert(&claims[i].1, val);
                }
            }) {
                CacheHitKind::Positive { written_mask } => {
                    if written_mask != self.all_claims_mask {
                        self.strip_unwritten_claims(req, written_mask);
                    }
                    if self.hide_credentials {
                        if let TokenSource::Header { key, .. } = &self.token_sources[src_idx] {
                            req.headers.remove(key);
                        } else {
                            self.strip_credential(req, src_idx);
                        }
                    }
                    return Action::Continue;
                }
                CacheHitKind::Unauthorized => return Self::reject_invalid_token(req),
                CacheHitKind::Forbidden => return Self::reject_forbidden(req),
                CacheHitKind::Miss => {
                    return self.verify_and_apply(req, Some((fp, src_idx)), now, &table);
                }
            }
        }

        self.verify_and_apply(req, None, now, &table)
    }

    #[inline]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Write)
    }

    #[inline]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_L7
    }

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Request
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use aurora_etp::registry::build_registry;
    use aurora_etp::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};
    use base64::prelude::*;
    use ring::hmac;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sign_hs(alg: JwtAlgorithm, kid: Option<&str>, secret: &str, payload: &str) -> String {
        let header = match kid {
            Some(k) => format!(r#"{{"alg":"{}","typ":"JWT","kid":"{k}"}}"#, alg.as_str()),
            None => format!(r#"{{"alg":"{}","typ":"JWT"}}"#, alg.as_str()),
        };
        let h = BASE64_URL_SAFE_NO_PAD.encode(header.as_bytes());
        let p = BASE64_URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let input = format!("{h}.{p}");
        let ring_alg = match alg {
            JwtAlgorithm::HS256 => hmac::HMAC_SHA256,
            JwtAlgorithm::HS384 => hmac::HMAC_SHA384,
            JwtAlgorithm::HS512 => hmac::HMAC_SHA512,
            _ => unreachable!(),
        };
        let sig = hmac::sign(&hmac::Key::new(ring_alg, secret.as_bytes()), input.as_bytes());
        format!("{input}.{}", BASE64_URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    #[test]
    fn internal_auth_spoofing_hide_and_nbf() {
        let cfg = PluginConfig {
            id: "jwt".into(),
            kind: "jwt_auth".into(),
            config: serde_json::json!({
                "mode": "internal",
                "algorithm": "HS256",
                "secret_key": "my-secret",
                "token_sources": [
                    { "type": "header", "name": "authorization", "prefix": "Bearer " },
                    { "type": "cookie", "name": "jwt" },
                    { "type": "query", "param": "token" }
                ],
                "validate_exp": true,
                "clock_skew_secs": 0,
                "claims_to_headers": { "sub": "x-sub", "role": "x-role" },
                "assert_claims": {},
                "cache_ttl_secs": 300,
                "hide_credentials": true
            }),
        };
        let plugin = JwtAuthPlugin::from_config(&cfg).unwrap();
        let mut up = 0;

        let tok = sign_hs(
            JwtAlgorithm::HS256,
            None,
            "my-secret",
            r#"{"sub":"u1","exp":2000000000}"#,
        );
        for _ in 0..2 {
            let mut h = HeaderView::empty();
            h.insert("authorization", format!("bearer {tok}").as_bytes());
            h.insert("x-role", b"spoofed-admin");
            let mut req = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, h, &[]);
            req.state.ingress_time_nanos = 1_700_000_000 * 1_000_000_000;
            assert!(matches!(
                plugin.on_upstream_request(&mut req, &mut up),
                Action::Continue
            ));
            assert_eq!(req.headers.get("x-sub"), Some(&b"u1"[..]));
            assert_eq!(req.headers.get("x-role"), None);
            assert_eq!(req.headers.get("authorization"), None);
        }

        let mut h_cookie = HeaderView::empty();
        h_cookie.insert("cookie", format!("a=1; jwt={tok}; b=2").as_bytes());
        let mut req_c = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, h_cookie, &[]);
        req_c.state.ingress_time_nanos = 1_700_000_000 * 1_000_000_000;
        assert!(matches!(
            plugin.on_upstream_request(&mut req_c, &mut up),
            Action::Continue
        ));
        assert_eq!(req_c.headers.get("cookie"), Some(&b"a=1; b=2"[..]));

        let query = format!("foo=1&token={tok}&bar=2");
        let mut req_q = L7Request::new(
            HttpMethod::Get,
            b"/api",
            HttpVersion::Http11,
            HeaderView::empty(),
            &[],
        );
        req_q.query = query.as_bytes();
        req_q.state.ingress_time_nanos = 1_700_000_000 * 1_000_000_000;
        assert!(matches!(
            plugin.on_upstream_request(&mut req_q, &mut up),
            Action::Continue
        ));
        assert_eq!(req_q.rewrite_uri.as_ref().unwrap().query(), b"foo=1&bar=2");

        let future_tok = sign_hs(
            JwtAlgorithm::HS256,
            None,
            "my-secret",
            r#"{"sub":"u2","nbf":1700000010,"exp":2000000000}"#,
        );
        let mut h_early = HeaderView::empty();
        h_early.insert("authorization", format!("Bearer {future_tok}").as_bytes());
        let mut req_early =
            L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, h_early, &[]);
        req_early.state.ingress_time_nanos = 1_700_000_000 * 1_000_000_000;
        assert!(matches!(
            plugin.on_upstream_request(&mut req_early, &mut up),
            Action::Respond(r) if r.status == 401
        ));
        assert_eq!(
            req_early.headers.bypass_get("cache-control"),
            Some(&b"no-store"[..])
        );
        assert_eq!(
            req_early.headers.bypass_get("www-authenticate"),
            Some(&b"Bearer error=\"invalid_token\""[..])
        );

        let mut h_ready = HeaderView::empty();
        h_ready.insert("authorization", format!("Bearer {future_tok}").as_bytes());
        let mut req_ready =
            L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, h_ready, &[]);
        req_ready.state.ingress_time_nanos = 1_700_000_010 * 1_000_000_000;
        assert!(matches!(
            plugin.on_upstream_request(&mut req_ready, &mut up),
            Action::Continue
        ));
    }

    #[tokio::test]
    async fn external_vault_sync_and_rotation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = s.read(&mut buf).await;
                    let body = serde_json::json!({
                        "data": { "data": { "kid": "v1", "alg": "HS512", "secret_key": "vault-hs512-secret" } }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                    let _ = s.flush().await;
                });
            }
        });

        let etp_reg = build_registry(&[EtpEntryConfig {
            id: "vault-jwt".into(),
            kind: EtpKind::Vault,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings {
                pool_size: 1,
                connect_timeout_ms: 2000,
                idle_timeout_ms: 30_000,
            },
            tls: None,
            settings: serde_json::json!({ "host": "127.0.0.1", "port": port, "token": "root" }),
        }])
        .unwrap();

        let cfg = PluginConfig {
            id: "jwt".into(),
            kind: "jwt_auth".into(),
            config: serde_json::json!({
                "mode": "external",
                "etp_id": "vault-jwt",
                "path": "/v1/secret/data/jwt",
                "token_sources": [{ "type": "header", "name": "authorization", "prefix": "Bearer " }],
                "validate_exp": true,
                "clock_skew_secs": 60,
                "claims_to_headers": { "sub": "x-user" },
                "assert_claims": {},
                "cache_ttl_secs": 300
            }),
        };
        let plugin = JwtAuthPlugin::from_config(&cfg).unwrap();
        plugin
            .attach_etp(etp_reg.entries.get("vault-jwt").unwrap())
            .unwrap();
        assert!(plugin.sync_keys_once().await.unwrap());

        let tok = sign_hs(
            JwtAlgorithm::HS512,
            Some("v1"),
            "vault-hs512-secret",
            r#"{"sub":"alice","exp":2000000000}"#,
        );
        let mut h = HeaderView::empty();
        h.insert("authorization", format!("Bearer {tok}").as_bytes());
        let mut req = L7Request::new(HttpMethod::Get, b"/v1", HttpVersion::Http11, h, &[]);
        req.state.ingress_time_nanos = 1_700_000_000 * 1_000_000_000;
        let mut up = 0;
        assert!(matches!(
            plugin.on_upstream_request(&mut req, &mut up),
            Action::Continue
        ));
        assert_eq!(req.headers.get("x-user"), Some(&b"alice"[..]));

        srv.abort();
    }
}
