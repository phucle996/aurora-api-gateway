use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aurora_engine::HeaderKey;
use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpInstance, EtpKind, EtpLease};
use base64::prelude::*;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use tokio::sync::{Mutex as AsyncMutex, watch};

use super::cache::{ColdOutcome, IntrospectionCache, ProjectedClaims};
use crate::error::PluginError;

const USER_AGENT: &str = "aurora-gateway/oauth2-introspection";
const MAX_RESP_BYTES: usize = 64 * 1024;
const INFLIGHT_SHARDS: usize = 64;
const MAX_INFLIGHT_PER_SHARD: usize = 64;
const VAULT_DEFAULT_PATH: &str = "/v1/auth/token/lookup";
const VAULT_LOOKUP_SELF_PATH: &str = "/v1/auth/token/lookup-self";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Basic,
    Post,
    None,
}

impl AuthMethod {
    #[inline]
    pub fn from_validated(s: &str) -> Self {
        match s {
            "client_secret_post" => Self::Post,
            "none" => Self::None,
            _ => Self::Basic,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PrebakedClientAuth {
    pub basic_header_line: Option<Box<str>>,
    pub post_creds_suffix: Option<Box<str>>,
}

#[derive(Debug, Clone)]
pub struct IntrospectionCallParams {
    pub path_override: Option<Box<str>>,
    pub client_id: Option<Box<str>>,
    pub client_secret: Option<Box<str>>,
    pub auth_method: AuthMethod,
    pub token_type_hint: Option<Box<str>>,
    pub request_timeout: Duration,
    pub prebaked_auth: OnceLock<PrebakedClientAuth>,
}

impl IntrospectionCallParams {
    #[inline]
    fn prebaked_basic_header(&self) -> Option<&str> {
        self.prebaked_auth
            .get()
            .and_then(|a| a.basic_header_line.as_deref())
    }

    #[inline]
    fn prebaked_post_suffix(&self) -> Option<&str> {
        self.prebaked_auth
            .get()
            .and_then(|a| a.post_creds_suffix.as_deref())
    }
}

pub struct IntrospectCtx<'a> {
    pub etp: &'a EtpInstance,
    pub params: &'a IntrospectionCallParams,
    pub cache: &'a IntrospectionCache,
    pub claims_to_headers: &'a [(Box<str>, HeaderKey)],
    pub required_scopes: &'a [String],
    pub token: &'a str,
    pub fp: u128,
}

pub struct InFlightCoordinator {
    shards: [AsyncMutex<FxHashMap<u128, watch::Receiver<Option<ColdOutcome>>>>; INFLIGHT_SHARDS],
}

impl Default for InFlightCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl InFlightCoordinator {
    pub fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| AsyncMutex::new(FxHashMap::default())),
        }
    }

    pub async fn introspect_coalesced(&self, ctx: &IntrospectCtx<'_>) -> ColdOutcome {
        let shard = &self.shards[(ctx.fp as usize) & (INFLIGHT_SHARDS - 1)];
        let leader_tx = {
            let mut map = shard.lock().await;
            if let Some(existing_rx) = map.get(&ctx.fp) {
                let mut rx = existing_rx.clone();
                drop(map);
                loop {
                    if let Some(res) = rx.borrow().clone() {
                        return res;
                    }
                    if rx.changed().await.is_err() {
                        return ColdOutcome::Unavailable;
                    }
                }
            }
            if map.len() >= MAX_INFLIGHT_PER_SHARD {
                drop(map);
                return execute_introspect(ctx).await;
            }
            let (tx, rx) = watch::channel(None);
            map.insert(ctx.fp, rx);
            tx
        };

        let outcome = execute_introspect(ctx).await;
        let _ = leader_tx.send(Some(outcome.clone()));
        let mut map = shard.lock().await;
        map.remove(&ctx.fp);
        outcome
    }
}

#[inline]
pub fn is_supported_oauth2_etp(kind: EtpKind) -> bool {
    matches!(
        kind,
        EtpKind::Keycloak
            | EtpKind::Hydra
            | EtpKind::Authelia
            | EtpKind::Okta
            | EtpKind::Oidc
            | EtpKind::Auth0
            | EtpKind::EntraId
            | EtpKind::Cognito
            | EtpKind::Vault
    )
}

pub fn validate_attached_etp(
    plugin_id: &str,
    etp: &EtpInstance,
    params: &IntrospectionCallParams,
) -> Result<(), PluginError> {
    if !is_supported_oauth2_etp(etp.kind) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}' cannot attach unsupported ETP '{}' of kind '{}'",
            etp.id, etp.kind
        )));
    }
    if params.auth_method == AuthMethod::None || etp.kind == EtpKind::Vault {
        return Ok(());
    }

    let (etp_cid, etp_csec): (Option<&str>, Option<&str>) = match etp.kind {
        EtpKind::Keycloak => {
            let c = etp.keycloak_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        EtpKind::Hydra => {
            let c = etp.hydra_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        EtpKind::Authelia => {
            let c = etp.authelia_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        EtpKind::Okta => {
            let c = etp.okta_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        EtpKind::Oidc => {
            let c = etp.oidc_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        EtpKind::Auth0 => {
            if params.path_override.is_none() {
                return Ok(());
            }
            let c = etp.auth0_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        EtpKind::EntraId => {
            if params.path_override.is_none() {
                return Ok(());
            }
            let c = etp.entra_id_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        EtpKind::Cognito => {
            if params.path_override.is_none() {
                return Ok(());
            }
            let c = etp.cognito_config()?;
            (c.client_id.as_deref(), c.client_secret.as_deref())
        }
        _ => unreachable!(),
    };

    let eff_cid = params
        .client_id
        .as_deref()
        .or(etp_cid)
        .filter(|s| !s.trim().is_empty());
    let eff_csec = params
        .client_secret
        .as_deref()
        .or(etp_csec)
        .filter(|s| !s.trim().is_empty());

    if eff_cid.is_none() || eff_csec.is_none() {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}' requires client_id and client_secret (in plugin config or ETP '{}') when auth_method != 'none'",
            etp.id
        )));
    }
    if let (Some(cid), Some(csec)) = (eff_cid, eff_csec) {
        let mut baked = PrebakedClientAuth::default();
        match params.auth_method {
            AuthMethod::Basic => {
                let b64 = BASE64_STANDARD.encode(format!("{cid}:{csec}").as_bytes());
                baked.basic_header_line = Some(format!("Authorization: Basic {b64}\r\n").into());
            }
            AuthMethod::Post => {
                let mut enc = String::with_capacity(28 + cid.len() * 2 + csec.len() * 2);
                enc.push_str("&client_id=");
                append_url_encoded(&mut enc, cid);
                enc.push_str("&client_secret=");
                append_url_encoded(&mut enc, csec);
                baked.post_creds_suffix = Some(enc.into());
            }
            AuthMethod::None => {}
        }
        let _ = params.prebaked_auth.set(baked);
    }
    Ok(())
}

pub async fn execute_introspect(ctx: &IntrospectCtx<'_>) -> ColdOutcome {
    match ctx.etp.kind {
        EtpKind::Vault => execute_vault(ctx).await,
        EtpKind::Auth0 | EtpKind::EntraId | EtpKind::Cognito => execute_oauth_or_userinfo(ctx).await,
        EtpKind::Keycloak | EtpKind::Hydra | EtpKind::Authelia | EtpKind::Okta | EtpKind::Oidc => {
            execute_rfc7662(ctx).await
        }
        _ => ColdOutcome::Unavailable,
    }
}

pub async fn revalidate_on_shadow(ctx: &IntrospectCtx<'_>) {
    let outcome = execute_introspect(ctx).await;
    if matches!(outcome, ColdOutcome::Unavailable) {
        ctx.cache.finish_revalidation(ctx.fp);
    }
}

struct OauthEtpMeta<'a> {
    host_header: &'a str,
    bearer_token: Option<&'a str>,
    client_id: Option<&'a str>,
    client_secret: Option<&'a str>,
    custom_headers: &'a [(String, String)],
    default_path: &'static str,
}

fn extract_oauth_meta(lease: &EtpLease) -> Option<OauthEtpMeta<'_>> {
    match lease {
        EtpLease::Keycloak(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/realms/master/protocol/openid-connect/token/introspect",
            })
        }
        EtpLease::Hydra(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/admin/oauth2/introspect",
            })
        }
        EtpLease::Authelia(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/api/oidc/introspection",
            })
        }
        EtpLease::Okta(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/oauth2/default/v1/introspect",
            })
        }
        EtpLease::Oidc(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/oauth2/introspect",
            })
        }
        EtpLease::Auth0(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/userinfo",
            })
        }
        EtpLease::EntraId(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/oidc/userinfo",
            })
        }
        EtpLease::Cognito(l) => {
            let c = l.config();
            Some(OauthEtpMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                client_id: c.client_id.as_deref(),
                client_secret: c.client_secret.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/oauth2/userInfo",
            })
        }
        _ => None,
    }
}

fn lease_stream_mut(lease: &mut EtpLease) -> Option<&mut EtpStream> {
    match lease {
        EtpLease::Keycloak(l) => Some(&mut **l),
        EtpLease::Hydra(l) => Some(&mut **l),
        EtpLease::Authelia(l) => Some(&mut **l),
        EtpLease::Okta(l) => Some(&mut **l),
        EtpLease::Oidc(l) => Some(&mut **l),
        EtpLease::Auth0(l) => Some(&mut **l),
        EtpLease::EntraId(l) => Some(&mut **l),
        EtpLease::Cognito(l) => Some(&mut **l),
        EtpLease::Vault(l) => Some(&mut **l),
        _ => None,
    }
}

fn resolve_path(override_path: Option<&str>, default_path: &str) -> String {
    let raw = override_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_path);
    if raw.starts_with('/') {
        raw.to_string()
    } else {
        format!("/{raw}")
    }
}

fn build_rfc7662_request(
    meta: &OauthEtpMeta<'_>,
    params: &IntrospectionCallParams,
    path: &str,
    token: &str,
) -> String {
    let eff_cid = params.client_id.as_deref().or(meta.client_id);
    let eff_csec = params.client_secret.as_deref().or(meta.client_secret);

    let mut body = String::with_capacity(64 + token.len());
    body.push_str("token=");
    append_url_encoded(&mut body, token);
    if let Some(hint) = params.token_type_hint.as_deref() {
        body.push_str("&token_type_hint=");
        body.push_str(hint);
    }
    if params.auth_method == AuthMethod::Post {
        if let Some(suffix) = params.prebaked_post_suffix() {
            body.push_str(suffix);
        } else if let (Some(cid), Some(csec)) = (eff_cid, eff_csec) {
            body.push_str("&client_id=");
            append_url_encoded(&mut body, cid);
            body.push_str("&client_secret=");
            append_url_encoded(&mut body, csec);
        }
    }

    let mut req = String::with_capacity(256 + path.len() + body.len());
    let _ = write!(
        req,
        "POST {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: keep-alive\r\n",
        meta.host_header,
        body.len()
    );
    match params.auth_method {
        AuthMethod::Basic => {
            if let Some(line) = params.prebaked_basic_header() {
                req.push_str(line);
            } else if let (Some(cid), Some(csec)) = (eff_cid, eff_csec) {
                let b64 = BASE64_STANDARD.encode(format!("{cid}:{csec}").as_bytes());
                let _ = write!(req, "Authorization: Basic {b64}\r\n");
            }
        }
        AuthMethod::None => {
            if let Some(tok) = meta.bearer_token {
                let _ = write!(req, "Authorization: Bearer {tok}\r\n");
            }
        }
        AuthMethod::Post => {}
    }
    for (k, v) in meta.custom_headers {
        let _ = write!(req, "{k}: {v}\r\n");
    }
    req.push_str("\r\n");
    req.push_str(&body);
    req
}

fn build_userinfo_request(meta: &OauthEtpMeta<'_>, path: &str, token: &str) -> String {
    let mut req = String::with_capacity(256 + path.len() + token.len());
    let _ = write!(
        req,
        "GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nAuthorization: Bearer {token}\r\nConnection: keep-alive\r\n",
        meta.host_header
    );
    for (k, v) in meta.custom_headers {
        let _ = write!(req, "{k}: {v}\r\n");
    }
    req.push_str("\r\n");
    req
}

async fn execute_rfc7662(ctx: &IntrospectCtx<'_>) -> ColdOutcome {
    let Ok(mut etp_lease) = ctx.etp.acquire().await else {
        return ColdOutcome::Unavailable;
    };
    let req = {
        let Some(meta) = extract_oauth_meta(&etp_lease) else {
            return ColdOutcome::Unavailable;
        };
        let path = resolve_path(ctx.params.path_override.as_deref(), meta.default_path);
        build_rfc7662_request(&meta, ctx.params, &path, ctx.token)
    };
    let Ok((status, payload)) =
        execute_http_with_retry(&mut etp_lease, req.as_bytes(), ctx.params.request_timeout).await
    else {
        return ColdOutcome::Unavailable;
    };
    evaluate_and_commit_rfc7662(ctx, status, &payload)
}

async fn execute_oauth_or_userinfo(ctx: &IntrospectCtx<'_>) -> ColdOutcome {
    let Ok(mut etp_lease) = ctx.etp.acquire().await else {
        return ColdOutcome::Unavailable;
    };
    let (req, use_rfc7662) = {
        let Some(meta) = extract_oauth_meta(&etp_lease) else {
            return ColdOutcome::Unavailable;
        };
        let path = resolve_path(ctx.params.path_override.as_deref(), meta.default_path);
        let eff_cid = ctx.params.client_id.as_deref().or(meta.client_id);
        let eff_csec = ctx.params.client_secret.as_deref().or(meta.client_secret);
        let rfc7662 = ctx.params.path_override.is_some()
            && ctx.params.auth_method != AuthMethod::None
            && eff_cid.is_some()
            && eff_csec.is_some();
        let req = if rfc7662 {
            build_rfc7662_request(&meta, ctx.params, &path, ctx.token)
        } else {
            build_userinfo_request(&meta, &path, ctx.token)
        };
        (req, rfc7662)
    };
    let Ok((status, payload)) =
        execute_http_with_retry(&mut etp_lease, req.as_bytes(), ctx.params.request_timeout).await
    else {
        return ColdOutcome::Unavailable;
    };
    if use_rfc7662 {
        evaluate_and_commit_rfc7662(ctx, status, &payload)
    } else {
        evaluate_and_commit_userinfo(ctx, status, &payload)
    }
}

async fn execute_vault(ctx: &IntrospectCtx<'_>) -> ColdOutcome {
    let path = resolve_path(ctx.params.path_override.as_deref(), VAULT_DEFAULT_PATH);
    let is_oidc = path.contains("oidc/introspect");
    let force_self = path.ends_with("lookup-self");

    for auth_attempt in 0..2 {
        let etp_token = if force_self {
            None
        } else {
            match ctx.etp.vault_resolve_token().await {
                Ok(t) => t,
                Err(_) => return ColdOutcome::Unavailable,
            }
        };

        let Ok(mut etp_lease) = ctx.etp.acquire().await else {
            return ColdOutcome::Unavailable;
        };
        let (req, used_svc) = {
            let Ok(vlease) = etp_lease.vault() else {
                return ColdOutcome::Unavailable;
            };
            let cfg = vlease.config();
            if is_oidc {
                let mut body = String::with_capacity(64 + ctx.token.len());
                body.push_str("token=");
                append_url_encoded(&mut body, ctx.token);
                if let Some(hint) = ctx.params.token_type_hint.as_deref() {
                    body.push_str("&token_type_hint=");
                    body.push_str(hint);
                }
                let mut r = format!(
                    "POST {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: keep-alive\r\n",
                    cfg.host_header,
                    body.len()
                );
                if let Some(ns) = cfg.namespace.as_deref() {
                    let _ = write!(r, "X-Vault-Namespace: {ns}\r\n");
                }
                if let Some(ref svc) = etp_token {
                    let _ = write!(r, "X-Vault-Token: {svc}\r\n");
                }
                r.push_str("\r\n");
                r.push_str(&body);
                (r, etp_token.is_some())
            } else if let Some(ref svc) = etp_token {
                let payload = serde_json::json!({ "token": ctx.token }).to_string();
                let mut r = format!(
                    "POST {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Vault-Token: {svc}\r\nConnection: keep-alive\r\n",
                    cfg.host_header,
                    payload.len()
                );
                if let Some(ns) = cfg.namespace.as_deref() {
                    let _ = write!(r, "X-Vault-Namespace: {ns}\r\n");
                }
                r.push_str("\r\n");
                r.push_str(&payload);
                (r, true)
            } else {
                let eff_path = if force_self {
                    path.as_str()
                } else {
                    VAULT_LOOKUP_SELF_PATH
                };
                let mut r = format!(
                    "GET {eff_path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nX-Vault-Token: {}\r\nConnection: keep-alive\r\n",
                    cfg.host_header, ctx.token
                );
                if let Some(ns) = cfg.namespace.as_deref() {
                    let _ = write!(r, "X-Vault-Namespace: {ns}\r\n");
                }
                r.push_str("\r\n");
                (r, false)
            }
        };

        let Ok((status, payload)) =
            execute_http_with_retry(&mut etp_lease, req.as_bytes(), ctx.params.request_timeout)
                .await
        else {
            return ColdOutcome::Unavailable;
        };

        if status == 403 && used_svc && auth_attempt == 0 {
            drop(etp_lease);
            let _ = ctx.etp.vault_invalidate_token().await;
            continue;
        }

        let now = aurora_engine::clock::coarse_sec();
        if status == 400 || status == 404 || (status == 403 && !used_svc) {
            ctx.cache.store_negative(ctx.fp, now, false);
            return ColdOutcome::Unauthorized;
        }
        if !(200..300).contains(&status) {
            return ColdOutcome::Unavailable;
        }
        if is_oidc {
            return evaluate_and_commit_rfc7662(ctx, status, &payload);
        }
        return evaluate_and_commit_vault_lookup(ctx, &payload, now);
    }

    ColdOutcome::Unavailable
}

async fn execute_http_with_retry(
    lease: &mut EtpLease,
    req: &[u8],
    timeout: Duration,
) -> Result<(u16, Vec<u8>), ()> {
    for attempt in 0..2 {
        let Some(stream) = lease_stream_mut(lease) else {
            return Err(());
        };
        match send_and_read(stream, req, timeout).await {
            Ok((status, body, keep_alive)) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                return Ok((status, body));
            }
            Err(retryable) if retryable && attempt == 0 => {
                if lease.reconnect().await.is_err() {
                    return Err(());
                }
            }
            Err(_) => {
                lease.recreate_in_background();
                return Err(());
            }
        }
    }
    Err(())
}

async fn send_and_read(
    stream: &mut EtpStream,
    req: &[u8],
    timeout: Duration,
) -> Result<(u16, Vec<u8>, bool), bool> {
    tokio::time::timeout(timeout, stream.write_all(req))
        .await
        .map_err(|_| true)?
        .map_err(|_| true)?;
    tokio::time::timeout(timeout, stream.flush())
        .await
        .map_err(|_| true)?
        .map_err(|_| true)?;

    let mut raw = Vec::with_capacity(2048);
    let mut buf = [0u8; 4096];
    let mut headers_parsed = false;
    let mut status = 0u16;
    let mut body_start = 0usize;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut connection_close = false;

    loop {
        let n = tokio::time::timeout(timeout, stream.read(&mut buf))
            .await
            .map_err(|_| !headers_parsed && raw.is_empty())?
            .map_err(|_| !headers_parsed && raw.is_empty())?;

        if n == 0 {
            if !headers_parsed {
                return Err(raw.is_empty());
            }
            let body = decode_body_on_eof(&raw[body_start..], is_chunked, content_length)
                .ok_or(false)?;
            return Ok((status, body, false));
        }

        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_RESP_BYTES {
            return Err(false);
        }

        if !headers_parsed {
            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut parsed = httparse::Response::new(&mut headers);
            match parsed.parse(&raw) {
                Ok(httparse::Status::Complete(off)) => {
                    headers_parsed = true;
                    status = parsed.code.unwrap_or(500);
                    body_start = off;
                    for h in parsed.headers.iter() {
                        if h.name.eq_ignore_ascii_case("content-length")
                            && let Ok(s) = std::str::from_utf8(h.value)
                        {
                            let cl = s.trim().parse::<usize>().map_err(|_| false)?;
                            if cl > MAX_RESP_BYTES {
                                return Err(false);
                            }
                            content_length = Some(cl);
                        } else if h.name.eq_ignore_ascii_case("transfer-encoding")
                            && let Ok(s) = std::str::from_utf8(h.value)
                            && s.split(',')
                                .any(|t| t.trim().eq_ignore_ascii_case("chunked"))
                        {
                            is_chunked = true;
                        } else if h.name.eq_ignore_ascii_case("connection")
                            && let Ok(s) = std::str::from_utf8(h.value)
                            && s.trim().eq_ignore_ascii_case("close")
                        {
                            connection_close = true;
                        }
                    }
                }
                Ok(httparse::Status::Partial) => continue,
                Err(_) => return Err(false),
            }
        }

        let body_slice = &raw[body_start..];
        if is_chunked {
            match decode_chunked(body_slice) {
                ChunkDecode::Complete(decoded) => return Ok((status, decoded, !connection_close)),
                ChunkDecode::Incomplete => continue,
                ChunkDecode::Invalid => return Err(false),
            }
        } else if let Some(cl) = content_length {
            if body_slice.len() >= cl {
                return Ok((status, body_slice[..cl].to_vec(), !connection_close));
            }
        } else if status == 204 || status == 304 {
            return Ok((status, Vec::new(), !connection_close));
        }
    }
}

enum ChunkDecode {
    Complete(Vec<u8>),
    Incomplete,
    Invalid,
}

fn decode_chunked(src: &[u8]) -> ChunkDecode {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(rel_crlf) = src[pos..].windows(2).position(|w| w == b"\r\n") else {
            return ChunkDecode::Incomplete;
        };
        let line = &src[pos..pos + rel_crlf];
        let hex_part = match line.iter().position(|&b| b == b';') {
            Some(semi) => &line[..semi],
            None => line,
        };
        let Ok(hex_str) = std::str::from_utf8(hex_part) else {
            return ChunkDecode::Invalid;
        };
        let Ok(chunk_len) = usize::from_str_radix(hex_str.trim(), 16) else {
            return ChunkDecode::Invalid;
        };
        pos += rel_crlf + 2;

        if chunk_len == 0 {
            if src[pos..].starts_with(b"\r\n") || src[pos..].windows(4).any(|w| w == b"\r\n\r\n") {
                return ChunkDecode::Complete(out);
            }
            return ChunkDecode::Incomplete;
        }
        if out.len().saturating_add(chunk_len) > MAX_RESP_BYTES {
            return ChunkDecode::Invalid;
        }
        if pos + chunk_len + 2 > src.len() {
            return ChunkDecode::Incomplete;
        }
        if &src[pos + chunk_len..pos + chunk_len + 2] != b"\r\n" {
            return ChunkDecode::Invalid;
        }
        out.extend_from_slice(&src[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
}

fn decode_body_on_eof(
    body_slice: &[u8],
    is_chunked: bool,
    content_length: Option<usize>,
) -> Option<Vec<u8>> {
    if is_chunked {
        match decode_chunked(body_slice) {
            ChunkDecode::Complete(v) => Some(v),
            _ => None,
        }
    } else if let Some(cl) = content_length {
        (body_slice.len() >= cl).then(|| body_slice[..cl].to_vec())
    } else {
        Some(body_slice.to_vec())
    }
}

#[derive(Deserialize)]
struct Rfc7662Standard {
    active: bool,
    #[serde(default)]
    exp: Option<serde_json::Value>,
    #[serde(default)]
    nbf: Option<serde_json::Value>,
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

fn evaluate_and_commit_rfc7662(ctx: &IntrospectCtx<'_>, status: u16, payload: &[u8]) -> ColdOutcome {
    if !(200..300).contains(&status) {
        return ColdOutcome::Unavailable;
    }
    let now = aurora_engine::clock::coarse_sec();
    let needs_extra = ctx
        .claims_to_headers
        .iter()
        .any(|(c, _)| !matches!(c.as_ref(), "sub" | "client_id" | "scope"));

    if !needs_extra {
        let Ok(p) = serde_json::from_slice::<Rfc7662Standard>(payload) else {
            return ColdOutcome::Unavailable;
        };
        if !p.active {
            ctx.cache.store_negative(ctx.fp, now, false);
            return ColdOutcome::Unauthorized;
        }
        let exp = parse_unix_sec(p.exp.as_ref());
        let nbf = parse_unix_sec(p.nbf.as_ref());
        if exp.is_some_and(|e| e <= now) || nbf.is_some_and(|n| n > now) {
            ctx.cache.store_negative(ctx.fp, now, false);
            return ColdOutcome::Unauthorized;
        }
        if !check_scopes(p.scope.as_deref(), ctx.required_scopes) {
            ctx.cache.store_negative(ctx.fp, now, true);
            return ColdOutcome::Forbidden;
        }
        let claims = project_standard_claims(
            ctx.claims_to_headers,
            p.sub.as_deref(),
            p.client_id.as_deref(),
            p.scope.as_deref(),
        );
        ctx.cache.store_positive(ctx.fp, now, exp, claims.as_ref());
        return ColdOutcome::Allow(claims);
    }

    let Ok(val) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return ColdOutcome::Unavailable;
    };
    let Some(obj) = val.as_object() else {
        return ColdOutcome::Unavailable;
    };
    if obj.get("active").and_then(|v| v.as_bool()) != Some(true) {
        ctx.cache.store_negative(ctx.fp, now, false);
        return ColdOutcome::Unauthorized;
    }
    let exp = parse_unix_sec(obj.get("exp"));
    let nbf = parse_unix_sec(obj.get("nbf"));
    if exp.is_some_and(|e| e <= now) || nbf.is_some_and(|n| n > now) {
        ctx.cache.store_negative(ctx.fp, now, false);
        return ColdOutcome::Unauthorized;
    }
    let scope = obj.get("scope").and_then(|v| v.as_str());
    if !check_scopes(scope, ctx.required_scopes) {
        ctx.cache.store_negative(ctx.fp, now, true);
        return ColdOutcome::Forbidden;
    }
    let claims = project_json_claims(ctx.claims_to_headers, &val);
    ctx.cache.store_positive(ctx.fp, now, exp, claims.as_ref());
    ColdOutcome::Allow(claims)
}

fn evaluate_and_commit_userinfo(
    ctx: &IntrospectCtx<'_>,
    status: u16,
    payload: &[u8],
) -> ColdOutcome {
    let now = aurora_engine::clock::coarse_sec();
    if status == 401 {
        ctx.cache.store_negative(ctx.fp, now, false);
        return ColdOutcome::Unauthorized;
    }
    if status == 403 {
        ctx.cache.store_negative(ctx.fp, now, true);
        return ColdOutcome::Forbidden;
    }
    if !(200..300).contains(&status) {
        return ColdOutcome::Unavailable;
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return ColdOutcome::Unavailable;
    };
    let Some(obj) = val.as_object() else {
        return ColdOutcome::Unavailable;
    };
    let exp = parse_unix_sec(obj.get("exp"));
    let nbf = parse_unix_sec(obj.get("nbf"));
    if exp.is_some_and(|e| e <= now) || nbf.is_some_and(|n| n > now) {
        ctx.cache.store_negative(ctx.fp, now, false);
        return ColdOutcome::Unauthorized;
    }
    let scope = obj.get("scope").and_then(|v| v.as_str());
    if !check_scopes(scope, ctx.required_scopes) {
        ctx.cache.store_negative(ctx.fp, now, true);
        return ColdOutcome::Forbidden;
    }
    let claims = project_json_claims(ctx.claims_to_headers, &val);
    ctx.cache.store_positive(ctx.fp, now, exp, claims.as_ref());
    ColdOutcome::Allow(claims)
}

fn evaluate_and_commit_vault_lookup(
    ctx: &IntrospectCtx<'_>,
    payload: &[u8],
    now: u64,
) -> ColdOutcome {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return ColdOutcome::Unavailable;
    };
    let Some(data) = val.get("data").and_then(|d| d.as_object()) else {
        return ColdOutcome::Unavailable;
    };

    let sub = data
        .get("entity_id")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| data.get("display_name").and_then(|s| s.as_str()));
    let scope_owned = data.get("policies").and_then(|p| p.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    });
    let scope = scope_owned.as_deref().filter(|s| !s.is_empty());
    let exp = data
        .get("ttl")
        .and_then(|t| t.as_u64())
        .filter(|&ttl| ttl > 0)
        .map(|ttl| now.saturating_add(ttl));

    if !check_scopes(scope, ctx.required_scopes) {
        ctx.cache.store_negative(ctx.fp, now, true);
        return ColdOutcome::Forbidden;
    }

    let data_val = val.get("data").unwrap_or(&val);
    let claims = if ctx.claims_to_headers.is_empty() {
        None
    } else {
        let mut out = Vec::with_capacity(ctx.claims_to_headers.len());
        for (i, (claim_path, _)) in ctx.claims_to_headers.iter().enumerate() {
            let resolved = match claim_path.as_ref() {
                "sub" => sub.map(str::to_string),
                "scope" => scope.map(str::to_string),
                other => resolve_json_path(data_val, other),
            };
            if let Some(s) = resolved
                && is_safe_header_value(s.as_bytes())
            {
                out.push((i as u8, s.into_bytes().into_boxed_slice()));
            }
        }
        (!out.is_empty()).then(|| Arc::from(out.into_boxed_slice()))
    };

    ctx.cache.store_positive(ctx.fp, now, exp, claims.as_ref());
    ColdOutcome::Allow(claims)
}

#[inline]
pub fn check_scopes(granted_opt: Option<&str>, required: &[String]) -> bool {
    if required.is_empty() {
        return true;
    }
    let Some(granted) = granted_opt.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    for req in required {
        if !granted.split_ascii_whitespace().any(|t| t == req.as_str()) {
            return false;
        }
    }
    true
}

fn parse_unix_sec(val: Option<&serde_json::Value>) -> Option<u64> {
    match val? {
        serde_json::Value::Number(n) => n.as_u64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f as u64)
        }),
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn project_standard_claims(
    rules: &[(Box<str>, HeaderKey)],
    sub: Option<&str>,
    client_id: Option<&str>,
    scope: Option<&str>,
) -> Option<ProjectedClaims> {
    if rules.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(rules.len());
    for (i, (claim, _)) in rules.iter().enumerate() {
        let val = match claim.as_ref() {
            "sub" => sub,
            "client_id" => client_id,
            "scope" => scope,
            _ => None,
        };
        if let Some(s) = val
            && is_safe_header_value(s.as_bytes())
        {
            out.push((i as u8, s.as_bytes().to_vec().into_boxed_slice()));
        }
    }
    (!out.is_empty()).then(|| Arc::from(out.into_boxed_slice()))
}

fn project_json_claims(
    rules: &[(Box<str>, HeaderKey)],
    root: &serde_json::Value,
) -> Option<ProjectedClaims> {
    if rules.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(rules.len());
    for (i, (claim_path, _)) in rules.iter().enumerate() {
        if let Some(s) = resolve_json_path(root, claim_path)
            && is_safe_header_value(s.as_bytes())
        {
            out.push((i as u8, s.into_bytes().into_boxed_slice()));
        }
    }
    (!out.is_empty()).then(|| Arc::from(out.into_boxed_slice()))
}

fn resolve_json_path(root: &serde_json::Value, path: &str) -> Option<String> {
    let mut cur = root;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    match cur {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Array(arr) => {
            let mut joined = String::new();
            for item in arr {
                let s = item.as_str()?;
                if !joined.is_empty() {
                    joined.push(',');
                }
                joined.push_str(s);
            }
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

#[inline]
fn is_safe_header_value(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= 4096
        && !bytes.iter().any(|&b| b == b'\r' || b == b'\n' || b == 0)
}

fn append_url_encoded(out: &mut String, input: &str) {
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_matching() {
        let req = vec!["read".to_string(), "orders:write".to_string()];
        assert!(check_scopes(Some("orders:write read profile"), &req));
        assert!(!check_scopes(Some("reader orders:write"), &req));
        assert!(!check_scopes(None, &req));
        assert!(check_scopes(None, &[]));
    }

    #[test]
    fn chunked_decode() {
        let wire = b"7\r\n{\"a\":1}\r\n0\r\n\r\n";
        match decode_chunked(wire) {
            ChunkDecode::Complete(v) => assert_eq!(v, br#"{"a":1}"#),
            _ => panic!("expected complete chunked body"),
        }
    }
}
