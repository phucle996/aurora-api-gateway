use std::fmt::Write as _;
use std::str::FromStr;
use std::time::Duration;

use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpInstance, EtpKind, EtpLease};
use base64::prelude::*;
use ring::digest::{SHA256, digest};
use ring::hmac;

use super::crypto::{JwtAlgorithm, VerifierKey};
use super::store::{JwksKeyTable, KeyEntrySpec, MAX_JWKS_SLOTS};
use super::validation::is_safe_http_path;
use crate::error::PluginError;
use crate::wire_baked::{format_amz_timestamps_bytes, format_hex64};

const USER_AGENT: &str = "aurora/jwt-auth";
const MAX_RESP_BYTES: usize = 1024 * 1024;
const VAULT_DEFAULT_PATH: &str = "/v1/identity/oidc/.well-known/keys";

pub fn is_supported_jwt_etp(kind: EtpKind) -> bool {
    matches!(
        kind,
        EtpKind::Vault
            | EtpKind::AwsSecretsManager
            | EtpKind::S3
            | EtpKind::Keycloak
            | EtpKind::Hydra
            | EtpKind::Authelia
            | EtpKind::Okta
            | EtpKind::Auth0
            | EtpKind::EntraId
            | EtpKind::Cognito
            | EtpKind::Oidc
    )
}

pub struct FetchKeysParams<'a> {
    pub instance: &'a EtpInstance,
    pub path_override: Option<&'a str>,
    pub static_fallback: Option<KeyEntrySpec>,
    pub pinned_alg: Option<JwtAlgorithm>,
    pub boot_salt: &'a [u8; 32],
    pub timeout: Duration,
}

pub async fn fetch_etp_key_table(params: FetchKeysParams<'_>) -> Result<JwksKeyTable, PluginError> {
    let mut entries = match params.instance.kind {
        EtpKind::Vault => fetch_vault(&params).await?,
        EtpKind::S3 => fetch_s3(&params).await?,
        EtpKind::AwsSecretsManager => fetch_aws_secrets_manager(&params).await?,
        EtpKind::Auth0
        | EtpKind::Authelia
        | EtpKind::Cognito
        | EtpKind::EntraId
        | EtpKind::Hydra
        | EtpKind::Keycloak
        | EtpKind::Oidc
        | EtpKind::Okta => fetch_jwks_provider(&params).await?,
        other => {
            return Err(PluginError::Config(format!(
                "ETP '{}' kind '{}' is not a supported JWT key provider",
                params.instance.id, other
            )));
        }
    };

    if entries.is_empty() && params.static_fallback.is_none() {
        return Err(PluginError::Config(format!(
            "ETP '{}' returned zero usable JWT keys",
            params.instance.id
        )));
    }

    if let Some(fallback) = params.static_fallback
        && entries.len() < MAX_JWKS_SLOTS
    {
        entries.push(fallback);
    }

    JwksKeyTable::build_from_entries(&entries, 0, false, true, params.boot_salt)
}

struct JwksProviderMeta<'a> {
    host_header: &'a str,
    bearer_token: Option<&'a str>,
    custom_headers: &'a [(String, String)],
    default_path: &'static str,
}

fn extract_jwks_meta(lease: &EtpLease) -> Option<JwksProviderMeta<'_>> {
    match lease {
        EtpLease::Auth0(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/.well-known/jwks.json",
            })
        }
        EtpLease::Authelia(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/jwks.json",
            })
        }
        EtpLease::Cognito(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/.well-known/jwks.json",
            })
        }
        EtpLease::EntraId(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/common/discovery/v2.0/keys",
            })
        }
        EtpLease::Hydra(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/.well-known/jwks.json",
            })
        }
        EtpLease::Keycloak(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/realms/master/protocol/openid-connect/certs",
            })
        }
        EtpLease::Oidc(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/.well-known/jwks.json",
            })
        }
        EtpLease::Okta(l) => {
            let c = l.config();
            Some(JwksProviderMeta {
                host_header: &c.host_header,
                bearer_token: c.bearer_token.as_deref(),
                custom_headers: &c.custom_headers,
                default_path: "/oauth2/default/v1/keys",
            })
        }
        _ => None,
    }
}

fn lease_stream_mut(lease: &mut EtpLease) -> Option<&mut EtpStream> {
    match lease {
        EtpLease::Auth0(l) => Some(&mut **l),
        EtpLease::Authelia(l) => Some(&mut **l),
        EtpLease::Cognito(l) => Some(&mut **l),
        EtpLease::EntraId(l) => Some(&mut **l),
        EtpLease::Hydra(l) => Some(&mut **l),
        EtpLease::Keycloak(l) => Some(&mut **l),
        EtpLease::Oidc(l) => Some(&mut **l),
        EtpLease::Okta(l) => Some(&mut **l),
        EtpLease::Vault(l) => Some(&mut **l),
        EtpLease::S3(l) => Some(&mut **l),
        EtpLease::AwsSecretsManager(l) => Some(&mut **l),
        _ => None,
    }
}

fn resolve_http_path(override_path: Option<&str>, default_path: &str) -> Result<String, PluginError> {
    let raw = override_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_path);
    if !is_safe_http_path(raw) {
        return Err(PluginError::Config(
            "ETP request path must not contain whitespace or control bytes".into(),
        ));
    }
    if raw.starts_with('/') {
        Ok(raw.to_string())
    } else {
        Ok(format!("/{raw}"))
    }
}

async fn fetch_jwks_provider(params: &FetchKeysParams<'_>) -> Result<Vec<KeyEntrySpec>, PluginError> {
    let id = &params.instance.id;
    let mut lease = params
        .instance
        .acquire()
        .await
        .map_err(|e| PluginError::Config(format!("ETP '{id}': {e}")))?;

    let (path, req) = {
        let meta = extract_jwks_meta(&lease).ok_or_else(|| {
            PluginError::Config(format!("ETP '{id}' lease kind mismatch"))
        })?;
        let path = resolve_http_path(params.path_override, meta.default_path)?;
        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nConnection: keep-alive\r\n",
            meta.host_header
        );
        if let Some(tok) = meta.bearer_token {
            let _ = write!(req, "Authorization: Bearer {tok}\r\n");
        }
        for (k, v) in meta.custom_headers {
            let _ = write!(req, "{k}: {v}\r\n");
        }
        req.push_str("\r\n");
        (path, req)
    };

    let (status, body) = execute_http_with_retry(&mut lease, req.as_bytes(), params.timeout, id).await?;
    if status != 200 {
        return Err(PluginError::Config(format!(
            "ETP '{id}' GET {path} returned HTTP {status}"
        )));
    }
    parse_jwks_bytes(&body, params.pinned_alg, id)
}

async fn fetch_vault(params: &FetchKeysParams<'_>) -> Result<Vec<KeyEntrySpec>, PluginError> {
    let id = &params.instance.id;
    let path = resolve_http_path(params.path_override, VAULT_DEFAULT_PATH)?;

    for attempt in 0..2 {
        let token = params
            .instance
            .vault_resolve_token()
            .await
            .map_err(|e| PluginError::Config(format!("Vault ETP '{id}' auth error: {e}")))?;
        let mut lease = params
            .instance
            .acquire()
            .await
            .map_err(|e| PluginError::Config(format!("Vault ETP '{id}' acquire error: {e}")))?;

        let req = {
            let vlease = lease
                .vault()
                .map_err(|e| PluginError::Config(format!("Vault ETP '{id}' lease error: {e}")))?;
            let cfg = vlease.config();
            let mut r = format!(
                "GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nConnection: keep-alive\r\n",
                cfg.host_header
            );
            if let Some(ns) = cfg.namespace.as_deref() {
                let _ = write!(r, "X-Vault-Namespace: {ns}\r\n");
            }
            if let Some(tok) = token {
                let _ = write!(r, "X-Vault-Token: {tok}\r\n");
            }
            r.push_str("\r\n");
            r
        };

        let (status, body) = execute_http_with_retry(&mut lease, req.as_bytes(), params.timeout, id).await?;
        drop(lease);

        if status == 403 && attempt == 0 {
            let _ = params.instance.vault_invalidate_token().await;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(PluginError::Config(format!(
                "Vault ETP '{id}' GET {path} returned HTTP {status}"
            )));
        }
        return decode_vault_json(&body, params.pinned_alg, id);
    }

    Err(PluginError::Config(format!(
        "Vault ETP '{id}' authentication failed after retry"
    )))
}

async fn fetch_s3(params: &FetchKeysParams<'_>) -> Result<Vec<KeyEntrySpec>, PluginError> {
    let id = &params.instance.id;
    let raw_key = params
        .path_override
        .map(|s| s.trim().trim_start_matches('/'))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            PluginError::Config(format!(
                "jwt_auth using S3 ETP '{id}' requires 'path' (object key)"
            ))
        })?;
    if !is_safe_http_path(raw_key) {
        return Err(PluginError::Config(format!(
            "S3 ETP '{id}': object key contains unsafe characters"
        )));
    }

    let mut lease = params
        .instance
        .acquire()
        .await
        .map_err(|e| PluginError::Config(format!("S3 ETP '{id}' acquire error: {e}")))?;

    let (uri_path, req) = {
        let s3 = lease
            .s3()
            .map_err(|e| PluginError::Config(format!("S3 ETP '{id}' lease error: {e}")))?;
        let cfg = s3.config();
        let uri_path = if cfg.force_path_style && !cfg.bucket.is_empty() {
            format!("/{}/{}", cfg.bucket, raw_key)
        } else {
            format!("/{raw_key}")
        };
        let req = build_sigv4_request(&SigV4Params {
            method: "GET",
            canonical_uri: &uri_path,
            host_header: &cfg.host_header,
            service: "s3",
            region: &cfg.region,
            access_key_id: &cfg.access_key_id,
            secret_access_key: &cfg.secret_access_key,
            session_token: cfg.session_token.as_deref(),
            content_type: None,
            amz_target: None,
            include_content_sha256: true,
            payload: b"",
        });
        (uri_path, req)
    };

    let (status, body) = execute_http_with_retry(&mut lease, req.as_bytes(), params.timeout, id).await?;
    if !(200..300).contains(&status) {
        return Err(PluginError::Config(format!(
            "S3 ETP '{id}' GET {uri_path} returned HTTP {status}"
        )));
    }

    let val: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| PluginError::Config(format!("S3 ETP '{id}': bad JSON: {e}")))?;
    parse_jwks_or_secret_payload(&val, params.pinned_alg, id)
}

async fn fetch_aws_secrets_manager(
    params: &FetchKeysParams<'_>,
) -> Result<Vec<KeyEntrySpec>, PluginError> {
    let id = &params.instance.id;
    let secret_id = params
        .path_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            PluginError::Config(format!(
                "jwt_auth with AWS Secrets Manager ETP '{id}' requires 'path' (SecretId)"
            ))
        })?;

    let mut lease = params
        .instance
        .acquire()
        .await
        .map_err(|e| PluginError::Config(format!("AWS SM '{id}' acquire error: {e}")))?;

    let payload = serde_json::json!({ "SecretId": secret_id }).to_string();
    let req = {
        let sm = lease
            .aws_secrets_manager()
            .map_err(|e| PluginError::Config(format!("AWS SM '{id}' lease error: {e}")))?;
        let cfg = sm.config();
        build_sigv4_request(&SigV4Params {
            method: "POST",
            canonical_uri: "/",
            host_header: &cfg.host_header,
            service: "secretsmanager",
            region: &cfg.region,
            access_key_id: &cfg.access_key_id,
            secret_access_key: &cfg.secret_access_key,
            session_token: cfg.session_token.as_deref(),
            content_type: Some("application/x-amz-json-1.1"),
            amz_target: Some("secretsmanager.GetSecretValue"),
            include_content_sha256: false,
            payload: payload.as_bytes(),
        })
    };

    let (status, body) = execute_http_with_retry(&mut lease, req.as_bytes(), params.timeout, id).await?;
    if !(200..300).contains(&status) {
        return Err(PluginError::Config(format!(
            "AWS SM '{id}' returned HTTP {status}"
        )));
    }

    let root: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| PluginError::Config(format!("AWS SM '{id}': bad JSON: {e}")))?;
    let val = if let Some(s) = root.get("SecretString").and_then(|v| v.as_str()) {
        serde_json::from_str::<serde_json::Value>(s)
            .unwrap_or_else(|_| serde_json::json!({ "secret_key": s }))
    } else if let Some(b64) = root.get("SecretBinary").and_then(|v| v.as_str()) {
        let bytes = BASE64_STANDARD
            .decode(b64.trim())
            .map_err(|e| PluginError::Config(format!("AWS SM '{id}': b64 error: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| PluginError::Config(format!("AWS SM '{id}': binary JSON error: {e}")))?
    } else {
        return Err(PluginError::Config(format!(
            "AWS SM '{id}' missing SecretString/SecretBinary"
        )));
    };
    parse_jwks_or_secret_payload(&val, params.pinned_alg, id)
}

struct SigV4Params<'a> {
    method: &'a str,
    canonical_uri: &'a str,
    host_header: &'a str,
    service: &'a str,
    region: &'a str,
    access_key_id: &'a str,
    secret_access_key: &'a str,
    session_token: Option<&'a str>,
    content_type: Option<&'a str>,
    amz_target: Option<&'a str>,
    include_content_sha256: bool,
    payload: &'a [u8],
}

fn sha256_hex_buf(data: &[u8]) -> [u8; 64] {
    let d = digest(&SHA256, data);
    let mut out = [0u8; 64];
    format_hex64(d.as_ref().try_into().unwrap(), &mut out);
    out
}

fn hmac_sha256_bytes(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), msg);
    tag.as_ref().try_into().unwrap()
}

fn build_sigv4_request(p: &SigV4Params<'_>) -> String {
    let now_sec = aurora_engine::clock::coarse_sec();
    let (date_bytes, amz_bytes) = format_amz_timestamps_bytes(now_sec);
    let date_short = std::str::from_utf8(&date_bytes).unwrap();
    let amz_date = std::str::from_utf8(&amz_bytes).unwrap();

    let payload_hex_buf = sha256_hex_buf(p.payload);
    let payload_hash = std::str::from_utf8(&payload_hex_buf).unwrap();

    let mut canon_hdrs = String::with_capacity(256);
    let mut signed_hdrs = String::with_capacity(96);
    let mut push_hdr = |name: &str, val: &str| {
        if !signed_hdrs.is_empty() {
            signed_hdrs.push(';');
        }
        signed_hdrs.push_str(name);
        let _ = writeln!(canon_hdrs, "{name}:{val}");
    };

    if let Some(ct) = p.content_type {
        push_hdr("content-type", ct);
    }
    push_hdr("host", p.host_header);
    if p.include_content_sha256 {
        push_hdr("x-amz-content-sha256", payload_hash);
    }
    push_hdr("x-amz-date", amz_date);
    if let Some(tok) = p.session_token {
        push_hdr("x-amz-security-token", tok);
    }
    if let Some(target) = p.amz_target {
        push_hdr("x-amz-target", target);
    }

    let canon = format!(
        "{}\n{}\n\n{canon_hdrs}\n{signed_hdrs}\n{payload_hash}",
        p.method, p.canonical_uri
    );
    let canon_hex_buf = sha256_hex_buf(canon.as_bytes());
    let canon_hash = std::str::from_utf8(&canon_hex_buf).unwrap();

    let scope = format!("{date_short}/{}/{}/aws4_request", p.region, p.service);
    let sts = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{canon_hash}");

    let k_secret = format!("AWS4{}", p.secret_access_key);
    let k_date = hmac_sha256_bytes(k_secret.as_bytes(), date_short.as_bytes());
    let k_region = hmac_sha256_bytes(&k_date, p.region.as_bytes());
    let k_service = hmac_sha256_bytes(&k_region, p.service.as_bytes());
    let k_sign = hmac_sha256_bytes(&k_service, b"aws4_request");
    let sig_bytes = hmac_sha256_bytes(&k_sign, sts.as_bytes());
    let mut sig_hex_buf = [0u8; 64];
    format_hex64(&sig_bytes, &mut sig_hex_buf);
    let sig = std::str::from_utf8(&sig_hex_buf).unwrap();

    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\n",
        p.method, p.canonical_uri, p.host_header
    );
    if let Some(ct) = p.content_type {
        let _ = write!(req, "Content-Type: {ct}\r\n");
    }
    if !p.payload.is_empty() {
        let _ = write!(req, "Content-Length: {}\r\n", p.payload.len());
    }
    if let Some(target) = p.amz_target {
        let _ = write!(req, "X-Amz-Target: {target}\r\n");
    }
    if p.include_content_sha256 {
        let _ = write!(req, "X-Amz-Content-SHA256: {payload_hash}\r\n");
    }
    let _ = write!(req, "X-Amz-Date: {amz_date}\r\n");
    if let Some(tok) = p.session_token {
        let _ = write!(req, "X-Amz-Security-Token: {tok}\r\n");
    }
    let _ = write!(
        req,
        "Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_hdrs}, Signature={sig}\r\nConnection: keep-alive\r\n\r\n",
        p.access_key_id
    );
    if let Ok(body_str) = std::str::from_utf8(p.payload) {
        req.push_str(body_str);
    }
    req
}

async fn execute_http_with_retry(
    lease: &mut EtpLease,
    req: &[u8],
    timeout: Duration,
    label: &str,
) -> Result<(u16, Vec<u8>), PluginError> {
    for attempt in 0..2 {
        let stream = lease_stream_mut(lease)
            .ok_or_else(|| PluginError::Config(format!("ETP '{label}': unsupported lease")))?;
        match send_and_read(stream, req, timeout, label).await {
            Ok((status, body, keep_alive)) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                return Ok((status, body));
            }
            Err((true, _)) if attempt == 0 => {
                lease.reconnect().await.map_err(|e| {
                    PluginError::Config(format!("ETP '{label}' reconnect failed: {e}"))
                })?;
            }
            Err((_, err)) => {
                lease.recreate_in_background();
                return Err(err);
            }
        }
    }
    Err(PluginError::Config(format!("ETP '{label}': HTTP retry exhausted")))
}

async fn send_and_read(
    stream: &mut EtpStream,
    req: &[u8],
    timeout: Duration,
    label: &str,
) -> Result<(u16, Vec<u8>, bool), (bool, PluginError)> {
    tokio::time::timeout(timeout, stream.write_all(req))
        .await
        .map_err(|_| (true, PluginError::Config(format!("ETP '{label}': write timeout"))))?
        .map_err(|e| (true, PluginError::Config(format!("ETP '{label}': write error: {e}"))))?;
    tokio::time::timeout(timeout, stream.flush())
        .await
        .map_err(|_| (true, PluginError::Config(format!("ETP '{label}': flush timeout"))))?
        .map_err(|e| (true, PluginError::Config(format!("ETP '{label}': flush error: {e}"))))?;

    let mut raw = Vec::with_capacity(8192);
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
            .map_err(|_| {
                (
                    !headers_parsed && raw.is_empty(),
                    PluginError::Config(format!("ETP '{label}': read timeout")),
                )
            })?
            .map_err(|e| {
                (
                    !headers_parsed && raw.is_empty(),
                    PluginError::Config(format!("ETP '{label}': read error: {e}")),
                )
            })?;

        if n == 0 {
            if !headers_parsed {
                return Err((
                    raw.is_empty(),
                    PluginError::Config(format!("ETP '{label}': unexpected EOF")),
                ));
            }
            let body = decode_body_on_eof(&raw[body_start..], is_chunked, content_length)
                .ok_or_else(|| {
                    (false, PluginError::Config(format!("ETP '{label}': truncated body")))
                })?;
            return Ok((status, body, false));
        }

        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_RESP_BYTES {
            return Err((
                false,
                PluginError::Config(format!("ETP '{label}': response exceeded 1 MiB")),
            ));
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
                            let cl = s.trim().parse::<usize>().map_err(|_| {
                                (
                                    false,
                                    PluginError::Config(format!("ETP '{label}': invalid Content-Length")),
                                )
                            })?;
                            if cl > MAX_RESP_BYTES {
                                return Err((
                                    false,
                                    PluginError::Config(format!("ETP '{label}': Content-Length > 1 MiB")),
                                ));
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
                Err(e) => {
                    return Err((
                        false,
                        PluginError::Config(format!("ETP '{label}': HTTP parse error: {e}")),
                    ));
                }
            }
        }

        let body_slice = &raw[body_start..];
        if is_chunked {
            match decode_chunked(body_slice) {
                ChunkDecode::Complete(decoded) => return Ok((status, decoded, !connection_close)),
                ChunkDecode::Incomplete => continue,
                ChunkDecode::Invalid => {
                    return Err((
                        false,
                        PluginError::Config(format!("ETP '{label}': invalid chunked encoding")),
                    ));
                }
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

fn decode_chunked(mut cur: &[u8]) -> ChunkDecode {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = cur.windows(2).position(|w| w == b"\r\n") else {
            return ChunkDecode::Incomplete;
        };
        let Ok(line) = std::str::from_utf8(&cur[..crlf]) else {
            return ChunkDecode::Invalid;
        };
        let hex = line.split(';').next().unwrap_or("").trim();
        let Ok(sz) = usize::from_str_radix(hex, 16) else {
            return ChunkDecode::Invalid;
        };
        cur = &cur[crlf + 2..];
        if sz == 0 {
            if cur.starts_with(b"\r\n") || cur.windows(4).any(|w| w == b"\r\n\r\n") {
                return ChunkDecode::Complete(out);
            }
            return ChunkDecode::Incomplete;
        }
        if cur.len() < sz + 2 {
            return ChunkDecode::Incomplete;
        }
        if &cur[sz..sz + 2] != b"\r\n" {
            return ChunkDecode::Invalid;
        }
        out.extend_from_slice(&cur[..sz]);
        cur = &cur[sz + 2..];
    }
}

fn decode_body_on_eof(
    body: &[u8],
    is_chunked: bool,
    content_length: Option<usize>,
) -> Option<Vec<u8>> {
    if is_chunked {
        return match decode_chunked(body) {
            ChunkDecode::Complete(v) => Some(v),
            _ => None,
        };
    }
    if let Some(cl) = content_length {
        return (body.len() >= cl).then(|| body[..cl].to_vec());
    }
    Some(body.to_vec())
}

fn decode_vault_json(
    body: &[u8],
    pinned_alg: Option<JwtAlgorithm>,
    label: &str,
) -> Result<Vec<KeyEntrySpec>, PluginError> {
    let root: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| PluginError::Config(format!("Vault '{label}': JSON error: {e}")))?;

    if root.get("keys").and_then(|v| v.as_array()).is_some() {
        return parse_jwks_value(&root, pinned_alg, label);
    }

    let Some(data) = root.get("data") else {
        return parse_jwks_or_secret_payload(&root, pinned_alg, label);
    };

    if let Some(transit_type) = data.get("type").and_then(|v| v.as_str())
        && let Some(keys_map) = data.get("keys").and_then(|v| v.as_object())
    {
        let alg = match transit_type.to_ascii_lowercase().as_str() {
            "ed25519" => JwtAlgorithm::EdDSA,
            "ecdsa-p256" => JwtAlgorithm::ES256,
            "ecdsa-p384" => JwtAlgorithm::ES384,
            t if t.starts_with("rsa-") => pinned_alg
                .filter(|a| a.is_rsa())
                .unwrap_or(JwtAlgorithm::RS256),
            other => JwtAlgorithm::from_str(other)?,
        };
        if let Some(allowed) = pinned_alg
            && alg != allowed
        {
            return Err(PluginError::Config(format!(
                "Vault '{label}': transit key algorithm '{}' disallowed by pinned '{}'",
                alg.as_str(),
                allowed.as_str()
            )));
        }
        let mut versions: Vec<(u64, &str, &str)> = keys_map
            .iter()
            .filter_map(|(ver, item)| {
                let pem = item.get("public_key")?.as_str()?;
                let kid = item
                    .get("kid")
                    .and_then(|v| v.as_str())
                    .unwrap_or(ver.as_str());
                Some((ver.parse::<u64>().unwrap_or(0), kid, pem))
            })
            .collect();
        versions.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut out = Vec::with_capacity(versions.len().min(MAX_JWKS_SLOTS));
        for (_, kid, pem) in versions.into_iter().take(MAX_JWKS_SLOTS) {
            out.push(KeyEntrySpec {
                raw_kid: Some(kid.to_string().into_boxed_str()),
                alg,
                key: VerifierKey::new(alg, None, Some(pem))?,
            });
        }
        return Ok(out);
    }

    if let Some(inner) = data.get("data").filter(|v| v.is_object()) {
        return parse_jwks_or_secret_payload(inner, pinned_alg, label);
    }
    parse_jwks_or_secret_payload(data, pinned_alg, label)
}

fn parse_jwks_or_secret_payload(
    val: &serde_json::Value,
    pinned_alg: Option<JwtAlgorithm>,
    label: &str,
) -> Result<Vec<KeyEntrySpec>, PluginError> {
    if val.get("keys").and_then(|v| v.as_array()).is_some() {
        return parse_jwks_value(val, pinned_alg, label);
    }
    if val.get("kty").is_some() {
        return Ok(vec![parse_jwk(val, pinned_alg)?]);
    }
    Ok(vec![parse_secret_entry(val, pinned_alg, label)?])
}

fn parse_secret_entry(
    val: &serde_json::Value,
    pinned_alg: Option<JwtAlgorithm>,
    label: &str,
) -> Result<KeyEntrySpec, PluginError> {
    let alg = if let Some(a) = val.get("alg").and_then(|v| v.as_str()) {
        JwtAlgorithm::from_str(a)?
    } else if let Some(p) = pinned_alg {
        p
    } else {
        return Err(PluginError::Config(format!(
            "ETP '{label}': secret payload requires explicit 'alg'"
        )));
    };
    if let Some(allowed) = pinned_alg
        && alg != allowed
    {
        return Err(PluginError::Config(format!(
            "ETP '{label}': key algorithm '{}' disallowed by pinned '{}'",
            alg.as_str(),
            allowed.as_str()
        )));
    }
    let kid = val
        .get("kid")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string().into_boxed_str());
    let secret = val.get("secret_key").and_then(|v| v.as_str());
    let pem = val
        .get("public_key_pem")
        .or_else(|| val.get("public_key"))
        .and_then(|v| v.as_str());
    Ok(KeyEntrySpec {
        raw_kid: kid,
        alg,
        key: VerifierKey::new(alg, secret, pem)?,
    })
}

pub(crate) fn parse_jwks_bytes(
    body: &[u8],
    pinned_alg: Option<JwtAlgorithm>,
    label: &str,
) -> Result<Vec<KeyEntrySpec>, PluginError> {
    let root: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| PluginError::Config(format!("ETP '{label}': JSON {e}")))?;
    parse_jwks_value(&root, pinned_alg, label)
}

fn parse_jwks_value(
    root: &serde_json::Value,
    pinned_alg: Option<JwtAlgorithm>,
    label: &str,
) -> Result<Vec<KeyEntrySpec>, PluginError> {
    let arr = root
        .get("keys")
        .and_then(|v| v.as_array())
        .ok_or_else(|| PluginError::Config(format!("ETP '{label}': missing 'keys'")))?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_JWKS_SLOTS));
    for item in arr {
        if out.len() >= MAX_JWKS_SLOTS {
            break;
        }
        match parse_jwk(item, pinned_alg) {
            Ok(spec) => out.push(spec),
            Err(err) => {
                tracing::warn!(provider = %label, kid = ?item.get("kid"), error = %err, "Skipping JWK entry");
            }
        }
    }
    Ok(out)
}

pub(crate) fn parse_jwk(
    v: &serde_json::Value,
    pinned_alg: Option<JwtAlgorithm>,
) -> Result<KeyEntrySpec, PluginError> {
    if let Some(use_val) = v.get("use")
        && use_val.as_str() != Some("sig")
    {
        return Err(PluginError::Config("JWK 'use' must be 'sig'".into()));
    }
    if let Some(ops_val) = v.get("key_ops") {
        let ops = ops_val
            .as_array()
            .ok_or_else(|| PluginError::Config("JWK 'key_ops' must be an array".into()))?;
        if !ops.iter().any(|op| op.as_str() == Some("verify")) {
            return Err(PluginError::Config(
                "JWK 'key_ops' does not permit 'verify'".into(),
            ));
        }
    }

    let kid = v
        .get("kid")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string().into_boxed_str());
    let kty = v
        .get("kty")
        .and_then(|x| x.as_str())
        .ok_or_else(|| PluginError::Config("JWK missing 'kty'".into()))?;
    let decl = v
        .get("alg")
        .and_then(|x| x.as_str())
        .map(JwtAlgorithm::from_str)
        .transpose()?;

    let (alg, key) = match kty.to_ascii_uppercase().as_str() {
        "RSA" => {
            let n_raw = b64url(
                v.get("n")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| PluginError::Config("RSA JWK missing 'n'".into()))?,
            )?;
            let e_raw = b64url(
                v.get("e")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| PluginError::Config("RSA JWK missing 'e'".into()))?,
            )?;
            let (n, e) = (trim0(&n_raw), trim0(&e_raw));
            if n.len() < 256 {
                return Err(PluginError::Config("RSA key < 2048 bits".into()));
            }
            let alg = decl.unwrap_or_else(|| {
                pinned_alg
                    .filter(|a| a.is_rsa())
                    .unwrap_or(JwtAlgorithm::RS256)
            });
            if !alg.is_rsa() {
                return Err(PluginError::Config("RSA JWK algorithm mismatch".into()));
            }
            (
                alg,
                VerifierKey::Rsa {
                    public_key_der: encode_pkcs1_rsa(n, e),
                    expected_sig_len: n.len(),
                },
            )
        }
        "EC" => {
            let crv = v
                .get("crv")
                .and_then(|x| x.as_str())
                .ok_or_else(|| PluginError::Config("EC JWK missing 'crv'".into()))?;
            let (alg, clen, slen) = match crv {
                "P-256" => (JwtAlgorithm::ES256, 32, 64),
                "P-384" => (JwtAlgorithm::ES384, 48, 96),
                o => return Err(PluginError::Config(format!("Unsupported EC curve '{o}'"))),
            };
            if decl.is_some_and(|a| a != alg) {
                return Err(PluginError::Config("EC JWK algorithm mismatch".into()));
            }
            let x = b64url(
                v.get("x")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| PluginError::Config("EC JWK missing 'x'".into()))?,
            )?;
            let y = b64url(
                v.get("y")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| PluginError::Config("EC JWK missing 'y'".into()))?,
            )?;
            if x.len() != clen || y.len() != clen {
                return Err(PluginError::Config("EC coordinate length mismatch".into()));
            }
            let mut pt = Vec::with_capacity(1 + clen * 2);
            pt.push(0x04);
            pt.extend_from_slice(&x);
            pt.extend_from_slice(&y);
            (
                alg,
                VerifierKey::Ecdsa {
                    public_key_raw: pt,
                    expected_sig_len: slen,
                },
            )
        }
        "OKP" => {
            if v.get("crv").and_then(|x| x.as_str()) != Some("Ed25519") {
                return Err(PluginError::Config("Unsupported OKP curve".into()));
            }
            if decl.is_some_and(|a| a != JwtAlgorithm::EdDSA) {
                return Err(PluginError::Config("OKP JWK algorithm mismatch".into()));
            }
            let raw: [u8; 32] = b64url(
                v.get("x")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| PluginError::Config("OKP JWK missing 'x'".into()))?,
            )?
            .try_into()
            .map_err(|_| PluginError::Config("Ed25519 public key must be 32 bytes".into()))?;
            (
                JwtAlgorithm::EdDSA,
                VerifierKey::Ed25519 {
                    public_key_raw: raw,
                },
            )
        }
        "OCT" => {
            let allowed_hs = pinned_alg.filter(|a| a.is_symmetric()).ok_or_else(|| {
                PluginError::Config(
                    "Symmetric 'oct' JWK rejected unless 'algorithm' is pinned to HS256/HS384/HS512"
                        .into(),
                )
            })?;
            let alg = decl.unwrap_or(allowed_hs);
            if alg != allowed_hs {
                return Err(PluginError::Config("OCT JWK algorithm mismatch".into()));
            }
            let raw = b64url(
                v.get("k")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| PluginError::Config("OCT JWK missing 'k'".into()))?,
            )?;
            (alg, VerifierKey::from_hmac_bytes(alg, &raw)?)
        }
        other => return Err(PluginError::Config(format!("Unsupported JWK kty '{other}'"))),
    };

    if let Some(allowed) = pinned_alg
        && alg != allowed
    {
        return Err(PluginError::Config(format!(
            "JWK algorithm '{}' disallowed by pinned '{}'",
            alg.as_str(),
            allowed.as_str()
        )));
    }

    Ok(KeyEntrySpec {
        raw_kid: kid,
        alg,
        key,
    })
}

fn b64url(s: &str) -> Result<Vec<u8>, PluginError> {
    BASE64_URL_SAFE_NO_PAD
        .decode(s.trim().trim_end_matches('='))
        .map_err(|e| PluginError::Config(format!("base64url decode error: {e}")))
}

fn trim0(mut b: &[u8]) -> &[u8] {
    while b.len() > 1 && b[0] == 0 {
        b = &b[1..];
    }
    b
}

fn encode_der_len(len: usize, out: &mut Vec<u8>) {
    if len < 128 {
        out.push(len as u8);
    } else if len < 256 {
        out.extend_from_slice(&[0x81, len as u8]);
    } else {
        out.extend_from_slice(&[0x82, (len >> 8) as u8, (len & 0xff) as u8]);
    }
}

fn encode_pkcs1_rsa(n: &[u8], e: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(n.len() + e.len() + 16);
    for part in [n, e] {
        let t = trim0(part);
        let pad = !t.is_empty() && (t[0] & 0x80) != 0;
        body.push(0x02);
        encode_der_len(t.len() + usize::from(pad), &mut body);
        if pad {
            body.push(0);
        }
        body.extend_from_slice(t);
    }
    let mut der = Vec::with_capacity(body.len() + 8);
    der.push(0x30);
    encode_der_len(body.len(), &mut der);
    der.extend_from_slice(&body);
    der
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jwk_security_hardening() {
        let oct = json!({
            "kty": "oct",
            "kid": "sym-1",
            "alg": "HS256",
            "k": BASE64_URL_SAFE_NO_PAD.encode(b"symmetric-secret")
        });
        assert!(parse_jwk(&oct, None).is_err());
        assert!(parse_jwk(&oct, Some(JwtAlgorithm::RS256)).is_err());
        assert!(parse_jwk(&oct, Some(JwtAlgorithm::HS256)).is_ok());

        let ed = json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "kid": "ed-1",
            "use": "sig",
            "key_ops": ["verify"],
            "x": BASE64_URL_SAFE_NO_PAD.encode([7u8; 32])
        });
        assert!(parse_jwk(&ed, None).is_ok());
        assert!(parse_jwk(&ed, Some(JwtAlgorithm::RS256)).is_err());

        let mut enc_only = ed.clone();
        enc_only["use"] = json!("enc");
        assert!(parse_jwk(&enc_only, None).is_err());

        let mut sign_only = ed;
        sign_only["key_ops"] = json!(["sign"]);
        assert!(parse_jwk(&sign_only, None).is_err());
    }

    #[test]
    fn sigv4_request_format() {
        let req = build_sigv4_request(&SigV4Params {
            method: "GET",
            canonical_uri: "/bucket/jwks.json",
            host_header: "s3.us-east-1.amazonaws.com",
            service: "s3",
            region: "us-east-1",
            access_key_id: "AKIAEXAMPLE",
            secret_access_key: "secret",
            session_token: None,
            content_type: None,
            amz_target: None,
            include_content_sha256: true,
            payload: b"",
        });
        assert!(req.starts_with("GET /bucket/jwks.json HTTP/1.1\r\n"));
        assert!(req.contains("User-Agent: aurora/jwt-auth\r\n"));
        assert!(req.contains("Authorization: AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/"));
        assert!(req.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
    }
}
