use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aurora_engine::{Action, HeaderKey, L7Request, LocalResponse, RewrittenUri};
use aurora_etp::EtpInstance;

use super::arena::{LocalKeyStore, sha256_hex64};
use super::cache::{ApiKeyCache, ColdOutcome, LookupStatus};
use super::validation::{
    ApiKeyAuthConfig, ApiKeyMode, MAX_API_KEY_LEN, validate_api_key_auth_config,
};
use super::wire::{
    ApiKeyCallParams, InFlightCoordinator, LookupCtx, lookup_coalesced, revalidate_on_shadow,
    validate_attached_etp,
};
use crate::capability::{AccessLevel, Direction, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::{
    AsyncHeaderOp, AsyncIngressJob, AsyncIngressOutcome, IngressEval, PreUpstreamPlugin,
};

const WWW_AUTH_APIKEY: &[u8] = b"ApiKey realm=\"aurora\"";
const WWW_AUTH_BEARER: &[u8] = b"Bearer realm=\"aurora\"";
const CACHE_NO_STORE: &[u8] = b"no-store";

const FLAG_EXTERNAL: u8 = 1 << 0;
const FLAG_HIDE_CREDENTIALS: u8 = 1 << 1;
const FLAG_FAIL_OPEN: u8 = 1 << 2;
const FLAG_HAS_QUERY: u8 = 1 << 3;
const FLAG_USE_BEARER_REALM: u8 = 1 << 4;

#[derive(Clone, Copy)]
enum KeySource {
    Header,
    Query,
}

struct ApiKeyShared {
    cache: Arc<ApiKeyCache>,
    in_flight: InFlightCoordinator,
    attached_etp: OnceLock<EtpInstance>,
    call_params: ApiKeyCallParams,
    header_key: HeaderKey,
    flags: u8,
}

#[repr(C, align(64))]
pub struct ApiKeyAuthPlugin {
    cache: Arc<ApiKeyCache>,
    shared: Arc<ApiKeyShared>,
    local_store: Option<LocalKeyStore>,
    header_key: HeaderKey,
    strip_prefix: Option<Box<[u8]>>,
    query_param: Option<Box<[u8]>>,
    etp_id: Option<Box<str>>,
    all_managed_mask: u64,
    flags: u8,
    id: Box<str>,
}

impl ApiKeyAuthPlugin {
    pub fn new(id: impl Into<String>, config: ApiKeyAuthConfig) -> Result<Self, PluginError> {
        let id_str = id.into();
        let raw_val = serde_json::to_value(&config).map_err(|e| PluginError::Config(e.to_string()))?;
        let cfg = validate_api_key_auth_config(&id_str, &raw_val)?;
        Self::from_validated(id_str, cfg)
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_api_key_auth_config(&config.id, &config.config)?;
        Self::from_validated(config.id.clone(), cfg)
    }

    pub fn with_etp(self, instance: &EtpInstance) -> Result<Self, PluginError> {
        self.attach_etp(instance)?;
        Ok(self)
    }

    fn from_validated(id_str: String, cfg: ApiKeyAuthConfig) -> Result<Self, PluginError> {
        let header_key = HeaderKey::from_bytes(cfg.header_name.as_bytes());
        let strip_prefix = cfg
            .strip_prefix
            .as_deref()
            .map(|p| p.as_bytes().to_vec().into_boxed_slice());
        let query_param = cfg
            .query_param
            .as_deref()
            .map(|q| q.as_bytes().to_vec().into_boxed_slice());

        let is_external = cfg.mode == ApiKeyMode::External;
        let use_bearer = cfg.header_name == "authorization"
            && cfg
                .strip_prefix
                .as_deref()
                .is_some_and(|p| p.trim_start().len() >= 6 && p.trim_start()[..6].eq_ignore_ascii_case("bearer"));

        let mut flags = 0u8;
        if is_external {
            flags |= FLAG_EXTERNAL;
        }
        if cfg.hide_credentials {
            flags |= FLAG_HIDE_CREDENTIALS;
        }
        if cfg.fallback_behavior == "allow" {
            flags |= FLAG_FAIL_OPEN;
        }
        if query_param.is_some() {
            flags |= FLAG_HAS_QUERY;
        }
        if use_bearer {
            flags |= FLAG_USE_BEARER_REALM;
        }

        let (local_store, all_managed_mask) = if is_external {
            (None, 0)
        } else {
            let store = LocalKeyStore::compile(&cfg.keys);
            let mask = store.all_managed_mask();
            (Some(store), mask)
        };

        let cache = Arc::new(ApiKeyCache::new(
            cfg.cache_slots_per_core,
            cfg.cache_ttl_secs,
            cfg.negative_ttl_secs,
        ));
        let call_params = ApiKeyCallParams {
            key_prefix: cfg.key_prefix.into_boxed_str(),
            table_name: cfg.table_name.into_boxed_str(),
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
        };
        let shared = Arc::new(ApiKeyShared {
            cache: Arc::clone(&cache),
            in_flight: InFlightCoordinator::new(),
            attached_etp: OnceLock::new(),
            call_params,
            header_key: header_key.clone(),
            flags,
        });

        Ok(Self {
            cache,
            shared,
            local_store,
            header_key,
            strip_prefix,
            query_param,
            etp_id: cfg.etp_id.map(String::into_boxed_str),
            all_managed_mask,
            flags,
            id: id_str.into_boxed_str(),
        })
    }

    #[inline(always)]
    fn www_auth_header(flags: u8) -> &'static [u8] {
        if (flags & FLAG_USE_BEARER_REALM) != 0 {
            WWW_AUTH_BEARER
        } else {
            WWW_AUTH_APIKEY
        }
    }

    #[cold]
    #[inline(never)]
    fn reject_unauthorized(&self, req: &mut L7Request<'_>) -> Action {
        req.headers
            .insert_bypass_static(b"www-authenticate", Self::www_auth_header(self.flags));
        req.headers
            .insert_bypass_static(b"cache-control", CACHE_NO_STORE);
        Action::Respond(LocalResponse::from_static(
            401,
            br#"{"error":"unauthorized"}"#,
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
    fn extract_key<'a>(&self, req: &'a L7Request<'_>) -> Option<(&'a [u8], KeySource)> {
        if let Some(raw) = req.headers.get(&self.header_key) {
            let trimmed = raw.trim_ascii();
            let candidate = if let Some(prefix) = self.strip_prefix.as_deref() {
                if trimmed.len() <= prefix.len()
                    || !trimmed[..prefix.len()].eq_ignore_ascii_case(prefix)
                {
                    return None;
                }
                trimmed[prefix.len()..].trim_ascii()
            } else {
                trimmed
            };
            if !candidate.is_empty() && candidate.len() <= MAX_API_KEY_LEN {
                return Some((candidate, KeySource::Header));
            }
            return None;
        }
        if (self.flags & FLAG_HAS_QUERY) != 0
            && !req.query.is_empty()
            && let Some(param) = self.query_param.as_deref()
            && let Some(val) = extract_query_param(req.query, param)
            && !val.is_empty()
            && val.len() <= MAX_API_KEY_LEN
        {
            return Some((val, KeySource::Query));
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn strip_unwritten_managed(&self, req: &mut L7Request<'_>, written_mask: u64) {
        let Some(store) = self.local_store.as_ref() else {
            return;
        };
        let managed = store.managed_headers();
        for (i, hk) in managed.iter().enumerate() {
            let written = i < 64 && ((written_mask >> i) & 1) != 0;
            if !written && req.headers.contains_key(hk) {
                req.headers.remove(hk);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn strip_query_credential(&self, req: &mut L7Request<'_>) {
        if let Some(param) = self.query_param.as_deref()
            && let Some(rw) = build_stripped_query_uri(req.path, req.query, param)
        {
            req.rewrite_uri = Some(rw);
        }
    }

    #[inline(always)]
    fn apply_hide_credentials(&self, req: &mut L7Request<'_>, source: KeySource) {
        if (self.flags & FLAG_HIDE_CREDENTIALS) != 0 {
            match source {
                KeySource::Header => req.headers.remove(&self.header_key),
                KeySource::Query => self.strip_query_credential(req),
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn resolve_local_miss(
        &self,
        req: &mut L7Request<'_>,
        fp: u128,
        source: KeySource,
        now: u64,
    ) -> Action {
        let Some((key_bytes, _)) = self.extract_key(req) else {
            return self.reject_unauthorized(req);
        };
        let Some(store) = self.local_store.as_ref() else {
            return self.reject_unauthorized(req);
        };

        match store.lookup(key_bytes) {
            Some(matched) => {
                let exp_opt = (matched.expires_at > 0).then_some(matched.expires_at);
                if let Some(exp) = exp_opt
                    && now >= exp
                {
                    self.cache.insert_negative(fp, now);
                    return self.reject_unauthorized(req);
                }
                let written_mask = matched.written_mask;
                let hdrs = matched.headers;
                self.cache
                    .insert_allow(fp, now, exp_opt, written_mask, Some(hdrs), false);
                for (hk, val) in hdrs {
                    req.headers.insert(hk, val);
                }
                if written_mask != self.all_managed_mask {
                    self.strip_unwritten_managed(req, written_mask);
                }
                self.apply_hide_credentials(req, source);
                Action::Continue
            }
            None => {
                self.cache.insert_negative(fp, now);
                self.reject_unauthorized(req)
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
        source: KeySource,
    ) -> Action {
        if (self.flags & FLAG_EXTERNAL) != 0
            && self.cache.try_claim_revalidation(fp, way)
            && let Some(etp) = self.shared.attached_etp.get()
            && let Some((key_bytes, _)) = self.extract_key(req)
        {
            let key_hex = sha256_hex64(key_bytes);
            revalidate_on_shadow(
                etp.clone(),
                self.shared.call_params.clone(),
                Arc::clone(&self.cache),
                fp,
                way,
                key_hex,
            );
        }
        if written_mask != self.all_managed_mask {
            self.strip_unwritten_managed(req, written_mask);
        }
        self.apply_hide_credentials(req, source);
        Action::Continue
    }

    #[cold]
    #[inline(never)]
    fn build_suspend_job(
        &self,
        req: &L7Request<'_>,
        fp: u128,
        source: KeySource,
    ) -> AsyncIngressJob {
        let Some((key_bytes, _)) = self.extract_key(req) else {
            let www = Self::www_auth_header(self.flags);
            return Box::pin(async move {
                AsyncIngressOutcome::Respond {
                    response: LocalResponse::from_static(401, br#"{"error":"unauthorized"}"#),
                    headers: vec![
                        (b"www-authenticate", www),
                        (b"cache-control", CACHE_NO_STORE),
                    ],
                }
            });
        };
        let key_hex = sha256_hex64(key_bytes);
        let shared = Arc::clone(&self.shared);
        let rewrite_uri = if (self.flags & FLAG_HIDE_CREDENTIALS) != 0
            && matches!(source, KeySource::Query)
            && let Some(param) = self.query_param.as_deref()
        {
            build_stripped_query_uri(req.path, req.query, param)
        } else {
            None
        };

        Box::pin(async move {
            let www = Self::www_auth_header(shared.flags);
            let Some(etp) = shared.attached_etp.get() else {
                return unavailable_outcome(&shared, source, rewrite_uri);
            };
            let ctx = LookupCtx {
                etp,
                params: &shared.call_params,
                cache: &shared.cache,
                coord: &shared.in_flight,
            };
            let (_exp, outcome) = lookup_coalesced(&ctx, fp, &key_hex).await;
            match outcome {
                ColdOutcome::Allow(hdrs) => {
                    let mut ops = Vec::with_capacity(
                        hdrs.as_ref().map_or(0, |h| h.len()) + usize::from(matches!(source, KeySource::Header)),
                    );
                    if let Some(list) = hdrs {
                        for (hk, val) in list.iter() {
                            ops.push(AsyncHeaderOp::Set(hk.clone(), val.clone()));
                        }
                    }
                    if (shared.flags & FLAG_HIDE_CREDENTIALS) != 0 && matches!(source, KeySource::Header) {
                        ops.push(AsyncHeaderOp::Remove(shared.header_key.clone()));
                    }
                    AsyncIngressOutcome::Continue {
                        headers: ops,
                        rewrite_uri,
                    }
                }
                ColdOutcome::Unauthorized => AsyncIngressOutcome::Respond {
                    response: LocalResponse::from_static(401, br#"{"error":"unauthorized"}"#),
                    headers: vec![
                        (b"www-authenticate", www),
                        (b"cache-control", CACHE_NO_STORE),
                    ],
                },
                ColdOutcome::Unavailable => unavailable_outcome(&shared, source, rewrite_uri),
            }
        })
    }
}

fn unavailable_outcome(
    shared: &ApiKeyShared,
    source: KeySource,
    rewrite_uri: Option<RewrittenUri>,
) -> AsyncIngressOutcome {
    if (shared.flags & FLAG_FAIL_OPEN) != 0 {
        let mut ops = Vec::new();
        if (shared.flags & FLAG_HIDE_CREDENTIALS) != 0 && matches!(source, KeySource::Header) {
            ops.push(AsyncHeaderOp::Remove(shared.header_key.clone()));
        }
        AsyncIngressOutcome::Continue {
            headers: ops,
            rewrite_uri,
        }
    } else {
        AsyncIngressOutcome::Respond {
            response: LocalResponse::from_static(502, br#"{"error":"upstream_error"}"#),
            headers: vec![(b"cache-control", CACHE_NO_STORE)],
        }
    }
}

#[inline]
fn extract_query_param<'a>(query: &'a [u8], param: &[u8]) -> Option<&'a [u8]> {
    for part in query.split(|&b| b == b'&') {
        if let Some(eq) = part.iter().position(|&b| b == b'=')
            && &part[..eq] == param
        {
            return Some(&part[eq + 1..]);
        }
    }
    None
}

fn build_stripped_query_uri(path: &[u8], query: &[u8], param: &[u8]) -> Option<RewrittenUri> {
    if query.is_empty() {
        return None;
    }
    let mut new_query = Vec::with_capacity(query.len());
    let mut removed = false;
    for part in query.split(|&b| b == b'&') {
        let key = match part.iter().position(|&b| b == b'=') {
            Some(eq) => &part[..eq],
            None => part,
        };
        if key == param {
            removed = true;
            continue;
        }
        if !part.is_empty() {
            if !new_query.is_empty() {
                new_query.push(b'&');
            }
            new_query.extend_from_slice(part);
        }
    }
    if !removed {
        return None;
    }
    let clean_path = if path.is_empty() { b"/" } else { path };
    let mut bytes = Vec::with_capacity(clean_path.len() + new_query.len());
    bytes.extend_from_slice(clean_path);
    let path_len = bytes.len();
    bytes.extend_from_slice(&new_query);
    Some(RewrittenUri { bytes, path_len })
}

impl PreUpstreamPlugin for ApiKeyAuthPlugin {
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
        self.etp_id.as_deref()
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        validate_attached_etp(&self.id, instance)?;
        let _ = self.shared.attached_etp.set(instance.clone());
        Ok(())
    }

    #[inline]
    fn eval_ingress(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> IngressEval {
        let (fp, source) = {
            let Some((key_bytes, source)) = self.extract_key(req) else {
                return IngressEval::Done(self.reject_unauthorized(req));
            };
            (self.cache.key_to_u128(key_bytes), source)
        };

        let now = req.state.ingress_time_sec();
        let status = self.cache.lookup_and_apply(fp, now, |key, val| {
            req.headers.insert(key, val);
        });

        match status {
            LookupStatus::Hit { written_mask } => {
                if written_mask != self.all_managed_mask {
                    self.strip_unwritten_managed(req, written_mask);
                }
                self.apply_hide_credentials(req, source);
                IngressEval::Done(Action::Continue)
            }
            LookupStatus::Stale { written_mask, way } => {
                IngressEval::Done(self.handle_stale(req, fp, way, written_mask, source))
            }
            LookupStatus::Unauthorized => IngressEval::Done(self.reject_unauthorized(req)),
            LookupStatus::Miss => {
                if (self.flags & FLAG_EXTERNAL) == 0 {
                    IngressEval::Done(self.resolve_local_miss(req, fp, source, now))
                } else {
                    IngressEval::Suspend(self.build_suspend_job(req, fp, source))
                }
            }
        }
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, targets: &mut u32) -> Action {
        match self.eval_ingress(req, targets) {
            IngressEval::Done(action) => action,
            IngressEval::Suspend(_) => {
                if (self.flags & FLAG_FAIL_OPEN) != 0 {
                    if self.all_managed_mask != 0 {
                        self.strip_unwritten_managed(req, 0);
                    }
                    if let Some((_, source)) = self.extract_key(req) {
                        self.apply_hide_credentials(req, source);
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
    fn direction(&self) -> Direction {
        Direction::Request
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
    use aurora_etp::registry::build_instance;
    use aurora_etp::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn make_req<'a>(headers: HeaderView<'a>, path: &'a [u8], query: &'a [u8]) -> L7Request<'a> {
        let mut req = L7Request::new(HttpMethod::Get, path, HttpVersion::Http11, headers, b"");
        req.host = b"api.example.com";
        req.query = query;
        req
    }

    #[test]
    fn local_auth_anti_spoofing_and_hide_credentials() {
        let cfg = PluginConfig {
            id: "ak-1".into(),
            kind: "api_key_auth".into(),
            config: json!({
                "header_name": "x-api-key",
                "query_param": "api_key",
                "hide_credentials": true,
                "keys": [
                    {"key": "admin-key", "inject_headers": {"x-role": "admin", "x-tier": "pro"}},
                    {"key": "basic-key", "inject_headers": {"x-tier": "free"}}
                ]
            }),
        };
        let plugin = ApiKeyAuthPlugin::from_config(&cfg).unwrap();
        let mut targets = 0u32;

        for _ in 0..2 {
            let mut hv = HeaderView::new(&[]);
            hv.insert("x-api-key", b"basic-key");
            hv.insert("x-role", b"superadmin");
            let mut req = make_req(hv, b"/v1/data", b"");
            assert!(matches!(
                plugin.on_upstream_request(&mut req, &mut targets),
                Action::Continue
            ));
            assert_eq!(req.headers.get("x-tier"), Some(b"free".as_slice()));
            assert_eq!(req.headers.get("x-role"), None);
            assert_eq!(req.headers.get("x-api-key"), None);
        }

        let mut req_q = make_req(HeaderView::new(&[]), b"/v1/data", b"a=1&api_key=admin-key&b=2");
        assert!(matches!(
            plugin.on_upstream_request(&mut req_q, &mut targets),
            Action::Continue
        ));
        assert_eq!(req_q.headers.get("x-role"), Some(b"admin".as_slice()));
        let rw = req_q.rewrite_uri.as_ref().unwrap();
        assert_eq!(rw.path(), b"/v1/data");
        assert_eq!(rw.query(), b"a=1&b=2");

        let mut hv_bad = HeaderView::new(&[]);
        hv_bad.insert("x-api-key", b"wrong");
        let mut req_bad = make_req(hv_bad, b"/v1/data", b"");
        assert!(matches!(
            plugin.on_upstream_request(&mut req_bad, &mut targets),
            Action::Respond(r) if r.status == 401
        ));
    }

    #[tokio::test]
    async fn external_resp2_eval_ingress_suspend_and_cache_hit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_hex = std::str::from_utf8(&sha256_hex64(b"ext-secret-key"))
            .unwrap()
            .to_string();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let n = sock.read(&mut buf).await.unwrap();
            let wire = String::from_utf8_lossy(&buf[..n]);
            assert!(wire.contains(&format!("aurora:api_keys:{expected_hex}")));
            let body = r#"{"active":true,"inject_headers":{"x-tenant-id":"acme"}}"#;
            let resp = format!("${}\r\n{body}\r\n", body.len());
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let etp = build_instance(&EtpEntryConfig {
            id: "redis-ak".into(),
            kind: EtpKind::Redis,
            security: EtpTransportSecurity::Plain,
            tls: None,
            pool: EtpPoolSettings::default(),
            settings: json!({"host": "127.0.0.1", "port": port}),
        })
        .unwrap();

        let cfg = PluginConfig {
            id: "ak-ext".into(),
            kind: "api_key_auth".into(),
            config: json!({
                "mode": "external",
                "header_name": "x-api-key",
                "hide_credentials": true,
                "etp_id": "redis-ak"
            }),
        };
        let plugin = ApiKeyAuthPlugin::from_config(&cfg).unwrap().with_etp(&etp).unwrap();
        let mut targets = 0u32;

        let mut hv1 = HeaderView::new(&[]);
        hv1.insert("x-api-key", b"ext-secret-key");
        let mut req1 = make_req(hv1, b"/api", b"");
        let job = match plugin.eval_ingress(&mut req1, &mut targets) {
            IngressEval::Suspend(j) => j,
            IngressEval::Done(_) => panic!("expected Suspend on cold external miss"),
        };
        let outcome = job.await;
        assert!(matches!(outcome.apply_to(&mut req1), Action::Continue));
        assert_eq!(req1.headers.get("x-tenant-id"), Some(b"acme".as_slice()));
        assert_eq!(req1.headers.get("x-api-key"), None);
        server.await.unwrap();

        let mut hv2 = HeaderView::new(&[]);
        hv2.insert("x-api-key", b"ext-secret-key");
        let mut req2 = make_req(hv2, b"/api", b"");
        assert!(matches!(
            plugin.eval_ingress(&mut req2, &mut targets),
            IngressEval::Done(Action::Continue)
        ));
        assert_eq!(req2.headers.get("x-tenant-id"), Some(b"acme".as_slice()));
        assert_eq!(req2.headers.get("x-api-key"), None);
    }
}
