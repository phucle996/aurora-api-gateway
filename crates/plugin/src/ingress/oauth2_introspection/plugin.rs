use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse, RewrittenUri};
use aurora_etp::EtpInstance;
use http::header::HeaderName;

use super::cache::{ColdOutcome, IntrospectionCache, LookupStatus, MAX_OAUTH2_TOKEN_BYTES};
use super::validation::Oauth2IntrospectionConfig;
use super::wire::{
    AuthMethod, InFlightCoordinator, IntrospectCtx, IntrospectionCallParams, revalidate_on_shadow,
    validate_attached_etp,
};
use crate::capability::{AccessLevel, Direction, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::{
    AsyncHeaderOp, AsyncIngressJob, AsyncIngressOutcome, IngressEval, PreUpstreamPlugin,
};

const KEY_AUTHORIZATION: HeaderKey = HeaderKey::from_static("authorization");
const KEY_COOKIE: HeaderKey = HeaderKey::from_static("cookie");
const WWW_AUTH_MISSING: &[u8] = b"Bearer realm=\"aurora\"";
const WWW_AUTH_INVALID: &[u8] = b"Bearer error=\"invalid_token\"";
const WWW_AUTH_SCOPE: &[u8] = b"Bearer error=\"insufficient_scope\"";
const CACHE_NO_STORE: &[u8] = b"no-store";

const FLAG_HIDE_CREDENTIALS: u8 = 1 << 0;
const FLAG_FAIL_OPEN: u8 = 1 << 1;
const FLAG_HAS_COOKIES: u8 = 1 << 2;
const FLAG_HAS_QUERY: u8 = 1 << 3;

#[derive(Clone, Copy)]
enum TokenSourceKind {
    Header(usize),
    Cookie(usize),
    Query(usize),
}

struct Oauth2Shared {
    cache: Arc<IntrospectionCache>,
    in_flight: InFlightCoordinator,
    attached_etp: OnceLock<EtpInstance>,
    call_params: IntrospectionCallParams,
    claims_to_headers: Box<[(Box<str>, HeaderKey)]>,
    required_scopes: Box<[String]>,
    token_headers: Box<[HeaderKey]>,
    token_cookies: Box<[Box<str>]>,
    token_query_params: Box<[Box<str>]>,
    flags: u8,
}

#[repr(C, align(64))]
pub struct Oauth2IntrospectionPlugin {
    cache: Arc<IntrospectionCache>,
    shared: Arc<Oauth2Shared>,
    all_claims_mask: u64,
    flags: u8,
    etp_id: Box<str>,
    pub id: String,
    pub config: Oauth2IntrospectionConfig,
}

impl Oauth2IntrospectionPlugin {
    pub fn new(
        id: impl Into<String>,
        config: Oauth2IntrospectionConfig,
    ) -> Result<Self, PluginError> {
        let id_str = id.into();

        let mut token_headers = Vec::with_capacity(config.token_headers.len());
        for h in &config.token_headers {
            let hname = HeaderName::from_str(h).map_err(|e| {
                PluginError::Config(format!(
                    "Invalid token_header '{h}' for plugin '{id_str}': {e}"
                ))
            })?;
            token_headers.push(HeaderKey::from_bytes(hname.as_str().as_bytes()));
        }

        let mut claims_to_headers = Vec::with_capacity(config.claims_to_headers.len());
        for mapping in &config.claims_to_headers {
            let hname = HeaderName::from_str(&mapping.header).map_err(|e| {
                PluginError::Config(format!(
                    "Invalid target header '{}' in claims_to_headers for plugin '{id_str}': {e}",
                    mapping.header
                ))
            })?;
            claims_to_headers.push((
                mapping.claim.clone().into_boxed_str(),
                HeaderKey::from_bytes(hname.as_str().as_bytes()),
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

        let mut flags = 0u8;
        if config.hide_credentials {
            flags |= FLAG_HIDE_CREDENTIALS;
        }
        if config.fallback_behavior == "allow" {
            flags |= FLAG_FAIL_OPEN;
        }
        if !config.token_cookies.is_empty() {
            flags |= FLAG_HAS_COOKIES;
        }
        if !config.token_query_params.is_empty() {
            flags |= FLAG_HAS_QUERY;
        }

        let call_params = IntrospectionCallParams {
            path_override: config
                .path
                .as_deref()
                .map(|s| s.to_string().into_boxed_str()),
            client_id: config
                .client_id
                .as_deref()
                .map(|s| s.to_string().into_boxed_str()),
            client_secret: config
                .client_secret
                .as_deref()
                .map(|s| s.to_string().into_boxed_str()),
            auth_method: AuthMethod::from_validated(&config.auth_method),
            token_type_hint: if config.token_type_hint == "none" {
                None
            } else {
                Some(config.token_type_hint.clone().into_boxed_str())
            },
            request_timeout: Duration::from_millis(config.request_timeout_ms),
            prebaked_auth: OnceLock::new(),
        };

        let cache = Arc::new(IntrospectionCache::new(
            config.cache_ttl_seconds,
            config.negative_cache_ttl_seconds,
        ));

        let shared = Arc::new(Oauth2Shared {
            cache: Arc::clone(&cache),
            in_flight: InFlightCoordinator::new(),
            attached_etp: OnceLock::new(),
            call_params,
            claims_to_headers: claims_to_headers.into_boxed_slice(),
            required_scopes: config.required_scopes.clone().into_boxed_slice(),
            token_headers: token_headers.into_boxed_slice(),
            token_cookies: config
                .token_cookies
                .iter()
                .map(|s| s.clone().into_boxed_str())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            token_query_params: config
                .token_query_params
                .iter()
                .map(|s| s.clone().into_boxed_str())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            flags,
        });

        Ok(Self {
            cache,
            shared,
            all_claims_mask,
            flags,
            etp_id: config.etp_id.clone().into_boxed_str(),
            id: id_str,
            config,
        })
    }

    pub fn with_etp(self, instance: &EtpInstance) -> Result<Self, PluginError> {
        self.attach_etp(instance)?;
        Ok(self)
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg =
            super::validation::validate_oauth2_introspection_config(&config.id, &config.config)?;
        Self::new(&config.id, cfg)
    }

    #[inline]
    pub fn cache(&self) -> &Arc<IntrospectionCache> {
        &self.cache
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
    fn reject_insufficient_scope(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"www-authenticate", WWW_AUTH_SCOPE);
        req.headers
            .insert_bypass_static(b"cache-control", CACHE_NO_STORE);
        Action::Respond(LocalResponse::from_static(
            403,
            br#"{"error":"forbidden"}"#,
        ))
    }

    #[cold]
    #[inline(never)]
    fn reject_upstream_error(req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"cache-control", CACHE_NO_STORE);
        Action::Respond(LocalResponse::from_static(
            502,
            br#"{"error":"upstream_error"}"#,
        ))
    }

    #[inline(always)]
    fn extract_token<'r>(&self, req: &'r L7Request<'_>) -> Option<(&'r str, TokenSourceKind)> {
        let headers = &self.shared.token_headers;
        let mut idx = 0usize;
        while idx < headers.len() {
            let key = &headers[idx];
            if let Some(val) = req.headers.get(key)
                && let Ok(s) = std::str::from_utf8(val)
            {
                let trimmed = s.trim_ascii();
                if let Some(tok) = parse_header_token(trimmed, key.as_bytes() == KEY_AUTHORIZATION.as_bytes()) {
                    return Some((tok, TokenSourceKind::Header(idx)));
                }
            }
            idx += 1;
        }
        if (self.flags & (FLAG_HAS_COOKIES | FLAG_HAS_QUERY)) != 0 {
            return self.extract_token_secondary(req);
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn extract_token_secondary<'r>(
        &self,
        req: &'r L7Request<'_>,
    ) -> Option<(&'r str, TokenSourceKind)> {
        if (self.flags & FLAG_HAS_COOKIES) != 0 {
            for val in req.headers.get_all(&KEY_COOKIE) {
                let Ok(cookie_str) = std::str::from_utf8(val) else {
                    continue;
                };
                for (ci, target) in self.shared.token_cookies.iter().enumerate() {
                    for pair in cookie_str.split(';') {
                        if let Some((k, v)) = pair.trim_ascii().split_once('=')
                            && k.trim_ascii() == target.as_ref()
                        {
                            let tok = v.trim_ascii();
                            if !tok.is_empty() {
                                return Some((tok, TokenSourceKind::Cookie(ci)));
                            }
                        }
                    }
                }
            }
        }

        if (self.flags & FLAG_HAS_QUERY) != 0
            && !req.query.is_empty()
            && let Ok(query_str) = std::str::from_utf8(req.query)
        {
            for (qi, target) in self.shared.token_query_params.iter().enumerate() {
                for pair in query_str.split('&') {
                    if let Some((k, v)) = pair.split_once('=')
                        && k == target.as_ref()
                    {
                        let tok = v.trim_ascii();
                        if !tok.is_empty() {
                            return Some((tok, TokenSourceKind::Query(qi)));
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
        let missing = self.all_claims_mask & !written_mask;
        let mut m = missing;
        while m != 0 {
            let idx = m.trailing_zeros() as usize;
            m &= m - 1;
            let key = &self.shared.claims_to_headers[idx].1;
            if req.headers.get(key).is_some() {
                req.headers.remove(key);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn strip_credential(&self, req: &mut L7Request<'_>, source: TokenSourceKind) {
        match source {
            TokenSourceKind::Header(idx) => {
                req.headers.remove(&self.shared.token_headers[idx]);
            }
            TokenSourceKind::Cookie(idx) => {
                let target = self.shared.token_cookies[idx].as_ref();
                let rebuilt = rebuild_cookie_without(req, target);
                match rebuilt {
                    Some(new_cookie) => req.headers.insert(&KEY_COOKIE, new_cookie.as_bytes()),
                    None => req.headers.remove(&KEY_COOKIE),
                }
            }
            TokenSourceKind::Query(idx) => {
                let target = self.shared.token_query_params[idx].as_ref();
                if let Some(rw) = rebuild_uri_without_param(req, target) {
                    req.rewrite_uri = Some(rw);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn handle_stale(
        &self,
        req: &mut L7Request<'_>,
        fp: u128,
        way: u8,
        written_mask: u64,
        source: TokenSourceKind,
    ) -> Action {
        if self.cache.try_claim_revalidation(fp, way)
            && let Some((token, _)) = self.extract_token(req)
        {
            self.dispatch_shadow_revalidation(token, fp);
        }
        if written_mask != self.all_claims_mask {
            self.strip_unwritten_claims(req, written_mask);
        }
        if (self.flags & FLAG_HIDE_CREDENTIALS) != 0 {
            self.strip_credential(req, source);
        }
        Action::Continue
    }

    #[cold]
    #[inline(never)]
    fn dispatch_shadow_revalidation(&self, token: &str, fp: u128) {
        if self.shared.attached_etp.get().is_none() {
            self.cache.finish_revalidation(fp);
            return;
        }
        let shared = Arc::clone(&self.shared);
        let token_owned = token.to_string();
        let task = crate::Task {
            name: "oauth2_revalidate",
            task_weight: 1,
            fut: async move {
                let Some(etp) = shared.attached_etp.get() else {
                    shared.cache.finish_revalidation(fp);
                    return;
                };
                let ctx = IntrospectCtx {
                    etp,
                    params: &shared.call_params,
                    cache: &shared.cache,
                    claims_to_headers: &shared.claims_to_headers,
                    required_scopes: &shared.required_scopes,
                    token: &token_owned,
                    fp,
                };
                revalidate_on_shadow(&ctx).await;
            },
        };
        if crate::hook::try_dispatch_shadow(task).is_err() {
            self.cache.finish_revalidation(fp);
        }
    }

    #[cold]
    #[inline(never)]
    fn build_suspend_job(
        &self,
        req: &L7Request<'_>,
        fp: u128,
        source: TokenSourceKind,
    ) -> AsyncIngressJob {
        let shared = Arc::clone(&self.shared);
        let token_owned: Box<str> = self
            .extract_token(req)
            .map(|(t, _)| t)
            .unwrap_or("")
            .into();

        let mut present_claim_mask = 0u64;
        for (i, (_, key)) in shared.claims_to_headers.iter().enumerate() {
            if req.headers.get(key).is_some() {
                present_claim_mask |= 1u64 << i;
            }
        }

        let (hide_header_op, hide_rewrite) = if (self.flags & FLAG_HIDE_CREDENTIALS) != 0 {
            match source {
                TokenSourceKind::Header(idx) => {
                    (Some(AsyncHeaderOp::Remove(shared.token_headers[idx].clone())), None)
                }
                TokenSourceKind::Cookie(idx) => {
                    let target = shared.token_cookies[idx].as_ref();
                    let op = match rebuild_cookie_without(req, target) {
                        Some(v) => AsyncHeaderOp::Set(KEY_COOKIE, v.into_bytes().into_boxed_slice()),
                        None => AsyncHeaderOp::Remove(KEY_COOKIE),
                    };
                    (Some(op), None)
                }
                TokenSourceKind::Query(idx) => {
                    let target = shared.token_query_params[idx].as_ref();
                    (None, rebuild_uri_without_param(req, target))
                }
            }
        } else {
            (None, None)
        };

        Box::pin(async move {
            let Some(etp) = shared.attached_etp.get() else {
                return resolve_unavailable(&shared, present_claim_mask);
            };
            let ctx = IntrospectCtx {
                etp,
                params: &shared.call_params,
                cache: &shared.cache,
                claims_to_headers: &shared.claims_to_headers,
                required_scopes: &shared.required_scopes,
                token: &token_owned,
                fp,
            };
            let outcome = shared.in_flight.introspect_coalesced(&ctx).await;
            match outcome {
                ColdOutcome::Allow(claims_opt) => {
                    let mut ops = Vec::with_capacity(shared.claims_to_headers.len() + 1);
                    if let Some(op) = hide_header_op {
                        ops.push(op);
                    }
                    let mut written_mask = 0u64;
                    if let Some(claims) = claims_opt {
                        for (idx, val) in claims.iter() {
                            let i = *idx as usize;
                            if i < shared.claims_to_headers.len() {
                                written_mask |= 1u64 << i;
                                ops.push(AsyncHeaderOp::Set(
                                    shared.claims_to_headers[i].1.clone(),
                                    val.clone(),
                                ));
                            }
                        }
                    }
                    let mut strip = present_claim_mask & !written_mask;
                    while strip != 0 {
                        let i = strip.trailing_zeros() as usize;
                        strip &= strip - 1;
                        ops.push(AsyncHeaderOp::Remove(shared.claims_to_headers[i].1.clone()));
                    }
                    AsyncIngressOutcome::Continue {
                        headers: ops,
                        rewrite_uri: hide_rewrite,
                    }
                }
                ColdOutcome::Forbidden => AsyncIngressOutcome::Respond {
                    response: LocalResponse::from_static(403, br#"{"error":"forbidden"}"#),
                    headers: vec![
                        (b"www-authenticate", WWW_AUTH_SCOPE),
                        (b"cache-control", CACHE_NO_STORE),
                    ],
                },
                ColdOutcome::Unauthorized => AsyncIngressOutcome::Respond {
                    response: LocalResponse::from_static(401, br#"{"error":"unauthorized"}"#),
                    headers: vec![
                        (b"www-authenticate", WWW_AUTH_INVALID),
                        (b"cache-control", CACHE_NO_STORE),
                    ],
                },
                ColdOutcome::Unavailable => resolve_unavailable(&shared, present_claim_mask),
            }
        })
    }
}

#[cold]
#[inline(never)]
fn resolve_unavailable(shared: &Oauth2Shared, present_claim_mask: u64) -> AsyncIngressOutcome {
    if (shared.flags & FLAG_FAIL_OPEN) != 0 {
        let mut ops = Vec::new();
        let mut strip = present_claim_mask;
        while strip != 0 {
            let i = strip.trailing_zeros() as usize;
            strip &= strip - 1;
            ops.push(AsyncHeaderOp::Remove(shared.claims_to_headers[i].1.clone()));
        }
        AsyncIngressOutcome::Continue {
            headers: ops,
            rewrite_uri: None,
        }
    } else {
        AsyncIngressOutcome::Respond {
            response: LocalResponse::from_static(502, br#"{"error":"upstream_error"}"#),
            headers: vec![(b"cache-control", CACHE_NO_STORE)],
        }
    }
}

#[inline(always)]
fn is_valid_token_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= MAX_OAUTH2_TOKEN_BYTES
        && bytes.iter().all(|&b| b.wrapping_sub(0x21) < 0x5e)
}

#[inline(always)]
fn parse_header_token(trimmed: &str, is_authorization_header: bool) -> Option<&str> {
    let b = trimmed.as_bytes();
    if b.len() > 7 && b[..7].eq_ignore_ascii_case(b"bearer ") {
        let rest = trimmed[7..].trim_ascii_start();
        return (!rest.is_empty()).then_some(rest);
    }
    if is_authorization_header {
        return None;
    }
    (!trimmed.is_empty()).then_some(trimmed)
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
            let p = pair.trim_ascii();
            if p.is_empty() {
                continue;
            }
            if let Some((k, _)) = p.split_once('=')
                && k.trim_ascii() == target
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

impl PreUpstreamPlugin for Oauth2IntrospectionPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn etp_id(&self) -> Option<&str> {
        Some(&self.etp_id)
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        validate_attached_etp(&self.id, instance, &self.shared.call_params)?;
        let _ = self.shared.attached_etp.set(instance.clone());
        Ok(())
    }

    #[inline]
    fn eval_ingress(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> IngressEval {
        let (fp, source) = {
            let Some((token, source)) = self.extract_token(req) else {
                return IngressEval::Done(Self::reject_missing_token(req));
            };
            if !is_valid_token_bytes(token.as_bytes()) {
                return IngressEval::Done(Self::reject_invalid_token(req));
            }
            (self.cache.token_to_u128(token), source)
        };
        if !self.cache.is_enabled() {
            return IngressEval::Suspend(self.build_suspend_job(req, fp, source));
        }

        let now = req.state.ingress_time_sec();
        let claims = &self.shared.claims_to_headers;
        let status = self.cache.lookup_and_apply(fp, now, |idx, val| {
            let i = idx as usize;
            if i < claims.len() {
                req.headers.insert(&claims[i].1, val);
            }
        });

        match status {
            LookupStatus::Hit { written_mask } => {
                if written_mask != self.all_claims_mask {
                    self.strip_unwritten_claims(req, written_mask);
                }
                if (self.flags & FLAG_HIDE_CREDENTIALS) != 0 {
                    if let TokenSourceKind::Header(idx) = source {
                        req.headers.remove(&self.shared.token_headers[idx]);
                    } else {
                        self.strip_credential(req, source);
                    }
                }
                IngressEval::Done(Action::Continue)
            }
            LookupStatus::Stale { written_mask, way } => {
                IngressEval::Done(self.handle_stale(req, fp, way, written_mask, source))
            }
            LookupStatus::Forbidden => IngressEval::Done(Self::reject_insufficient_scope(req)),
            LookupStatus::Unauthorized => IngressEval::Done(Self::reject_invalid_token(req)),
            LookupStatus::Miss => IngressEval::Suspend(self.build_suspend_job(req, fp, source)),
        }
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Action {
        match self.eval_ingress(req, targets) {
            IngressEval::Done(action) => action,
            IngressEval::Suspend(_) => {
                if (self.flags & FLAG_FAIL_OPEN) != 0 {
                    if self.all_claims_mask != 0 {
                        self.strip_unwritten_claims(req, 0);
                    }
                    Action::Continue
                } else {
                    Self::reject_upstream_error(req)
                }
            }
        }
    }

    #[inline]
    fn try_on_upstream_request(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Option<Action> {
        match self.eval_ingress(req, targets) {
            IngressEval::Done(action) => Some(action),
            IngressEval::Suspend(_) => None,
        }
    }

    fn on_upstream_request_async<'a, 'req: 'a>(
        &'a self,
        req: &'a mut L7Request<'req>,
        targets: &'a mut u32,
    ) -> Pin<Box<dyn Future<Output = Action> + Send + 'a>> {
        match self.eval_ingress(req, targets) {
            IngressEval::Done(action) => Box::pin(async move { action }),
            IngressEval::Suspend(job) => Box::pin(async move {
                let outcome = job.await;
                outcome.apply_to(req)
            }),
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

    #[inline(always)]
    fn direction(&self) -> Direction {
        Direction::Request
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingress::run_pre_upstream_plugins_async;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use aurora_etp::registry::build_instance;
    use aurora_etp::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_idp(body: &'static str, hits: Arc<AtomicUsize>) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let hits = Arc::clone(&hits);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        hits.fetch_add(1, Ordering::Relaxed);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        addr
    }

    fn keycloak_etp(addr: SocketAddr) -> EtpInstance {
        let entry = EtpEntryConfig {
            id: "kc".to_string(),
            kind: EtpKind::Keycloak,
            security: EtpTransportSecurity::Plain,
            tls: None,
            pool: EtpPoolSettings::default(),
            settings: serde_json::json!({
                "host": addr.ip().to_string(),
                "port": addr.port(),
                "client_id": "gw",
                "client_secret": "sec"
            }),
        };
        build_instance(&entry).unwrap()
    }

    fn test_config() -> Oauth2IntrospectionConfig {
        Oauth2IntrospectionConfig {
            etp_id: "kc".to_string(),
            path: None,
            client_id: None,
            client_secret: None,
            auth_method: "client_secret_basic".to_string(),
            token_headers: vec!["authorization".to_string()],
            token_cookies: vec!["sid".to_string()],
            token_query_params: vec!["access_token".to_string()],
            token_type_hint: "access_token".to_string(),
            cache_ttl_seconds: 60,
            negative_cache_ttl_seconds: 10,
            request_timeout_ms: 2000,
            required_scopes: vec!["read".to_string()],
            claims_to_headers: vec![
                super::super::ClaimToHeaderConfig {
                    claim: "sub".to_string(),
                    header: "x-user-id".to_string(),
                },
                super::super::ClaimToHeaderConfig {
                    claim: "tenant".to_string(),
                    header: "x-tenant".to_string(),
                },
            ],
            hide_credentials: true,
            fallback_behavior: "reject".to_string(),
        }
    }

    #[tokio::test]
    async fn introspect_cache_and_anti_spoof() {
        let hits = Arc::new(AtomicUsize::new(0));
        let addr = spawn_mock_idp(r#"{"active":true,"sub":"alice","scope":"read write"}"#, Arc::clone(&hits)).await;
        let plugin = Arc::new(
            Oauth2IntrospectionPlugin::new("oauth", test_config())
                .unwrap()
                .with_etp(&keycloak_etp(addr))
                .unwrap(),
        );
        let chain: Vec<Arc<dyn PreUpstreamPlugin>> = vec![plugin];

        let mut hdrs = HeaderView::new(&[]);
        hdrs.insert("authorization", b"Bearer tok-1");
        hdrs.insert("x-tenant", b"spoofed-admin");
        let mut req = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, hdrs, b"");
        let mut targets = 0u32;

        let act1 = run_pre_upstream_plugins_async(&chain, &mut req, &mut targets).await;
        assert!(act1.is_continue());
        assert_eq!(req.headers.get("x-user-id"), Some(b"alice".as_slice()));
        assert_eq!(req.headers.get("x-tenant"), None);
        assert_eq!(req.headers.get("authorization"), None);
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        let mut hdrs2 = HeaderView::new(&[]);
        hdrs2.insert("authorization", b"Bearer tok-1");
        hdrs2.insert("x-tenant", b"spoofed-again");
        let mut req2 = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, hdrs2, b"");
        let act2 = run_pre_upstream_plugins_async(&chain, &mut req2, &mut targets).await;
        assert!(act2.is_continue());
        assert_eq!(req2.headers.get("x-user-id"), Some(b"alice".as_slice()));
        assert_eq!(req2.headers.get("x-tenant"), None);
        assert_eq!(req2.headers.get("authorization"), None);
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn hide_cookie_and_query_credentials() {
        let hits = Arc::new(AtomicUsize::new(0));
        let addr = spawn_mock_idp(r#"{"active":true,"sub":"bob","scope":"read"}"#, Arc::clone(&hits)).await;
        let plugin = Arc::new(
            Oauth2IntrospectionPlugin::new("oauth", test_config())
                .unwrap()
                .with_etp(&keycloak_etp(addr))
                .unwrap(),
        );
        let chain: Vec<Arc<dyn PreUpstreamPlugin>> = vec![plugin];

        let mut hdrs = HeaderView::new(&[]);
        hdrs.insert("cookie", b"a=1; sid=tok-cookie; b=2");
        let mut req = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, hdrs, b"");
        let mut targets = 0u32;
        assert!(run_pre_upstream_plugins_async(&chain, &mut req, &mut targets).await.is_continue());
        assert_eq!(req.headers.get("cookie"), Some(b"a=1; b=2".as_slice()));

        let mut req_q = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, HeaderView::new(&[]), b"");
        req_q.query = b"foo=1&access_token=tok-query&bar=2";
        assert!(run_pre_upstream_plugins_async(&chain, &mut req_q, &mut targets).await.is_continue());
        let rw = req_q.rewrite_uri.expect("query param stripped");
        assert_eq!(rw.path(), b"/api");
        assert_eq!(rw.query(), b"foo=1&bar=2");
    }

    #[tokio::test]
    async fn reject_malformed_and_inactive() {
        let hits = Arc::new(AtomicUsize::new(0));
        let addr = spawn_mock_idp(r#"{"active":false}"#, Arc::clone(&hits)).await;
        let plugin = Arc::new(
            Oauth2IntrospectionPlugin::new("oauth", test_config())
                .unwrap()
                .with_etp(&keycloak_etp(addr))
                .unwrap(),
        );
        let chain: Vec<Arc<dyn PreUpstreamPlugin>> = vec![plugin];
        let mut targets = 0u32;

        let mut hdrs_bare = HeaderView::new(&[]);
        hdrs_bare.insert("authorization", b"Bearer ");
        let mut req_bare = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, hdrs_bare, b"");
        let act_bare = run_pre_upstream_plugins_async(&chain, &mut req_bare, &mut targets).await;
        assert!(matches!(act_bare, Action::Respond(r) if r.status == 401));
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let mut hdrs_bad = HeaderView::new(&[]);
        hdrs_bad.insert("authorization", b"Bearer dead-token");
        let mut req_bad = L7Request::new(HttpMethod::Get, b"/api", HttpVersion::Http11, hdrs_bad, b"");
        let act_bad = run_pre_upstream_plugins_async(&chain, &mut req_bad, &mut targets).await;
        assert!(matches!(act_bad, Action::Respond(r) if r.status == 401));
        assert_eq!(req_bad.headers.bypass_get("cache-control"), Some(b"no-store".as_slice()));
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }
}
