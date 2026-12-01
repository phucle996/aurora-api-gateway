//! Pure ETP Provider Dispatcher (`oauth2_introspection::providers`).
//!
//! ```text
//!   inflight / shadow
//!        │
//!        ├─► execute(&IntrospectionCall)    ──► providers::<etp_kind>::execute()    (fetch -> parse -> cache)
//!        └─► revalidate(&IntrospectionCall) ──► providers::<etp_kind>::revalidate() (fetch -> parse -> cache)
//!
//!   Each provider subfolder (`providers/<name>/`) is isolated into:
//!     • `mod.rs`      -> Pure root export
//!     • `client.rs`   -> ETP StreamPool request/keep-alive HTTP execution
//!     • `response.rs` -> Provider JSON decode, claim/scope eval, and direct cache commit
//! ```

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::Duration;

use base64::prelude::*;
use aurora_engine::HeaderKey;
use aurora_etp::{EtpInstance, EtpKind};

use super::cache::{ColdOutcome, IntrospectionCache};
use crate::error::PluginError;

pub mod auth0;
pub mod authelia;
pub mod cognito;
pub mod entra_id;
pub mod hydra;
pub mod keycloak;
pub mod oidc;
pub mod okta;
pub mod vault;

/// Client authentication mode when contacting OAuth 2.0 endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Basic,
    Post,
    None,
}

impl AuthMethod {
    /// Parses validated normalized authentication method string.
    #[inline]
    pub fn from_validated(s: &str) -> Self {
        match s {
            "client_secret_post" => Self::Post,
            "none" => Self::None,
            _ => Self::Basic,
        }
    }
}

/// Pre-encoded client credentials baked once when wiring ETP credentials at boot/sync.
#[derive(Debug, Clone, Default)]
pub struct PrebakedClientAuth {
    pub basic_header_line: Option<Box<str>>,
    pub post_creds_suffix: Option<Box<str>>,
}

/// Immutable runtime parameters supplied by `Oauth2IntrospectionPlugin`.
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
    /// Returns the pre-baked `"Authorization: Basic <b64>\r\n"` header line when initialized.
    #[inline(always)]
    pub fn prebaked_basic_header(&self) -> Option<&str> {
        self.prebaked_auth
            .get()
            .and_then(|a| a.basic_header_line.as_deref())
    }

    /// Returns the pre-baked `"&client_id=...&client_secret=..."` form suffix when initialized.
    #[inline(always)]
    pub fn prebaked_post_suffix(&self) -> Option<&str> {
        self.prebaked_auth
            .get()
            .and_then(|a| a.post_creds_suffix.as_deref())
    }
}

/// Self-contained provider invocation context allowing each provider adapter to fetch,
/// parse, evaluate policies, and commit directly into `IntrospectionCache`.
pub struct IntrospectionCall<'a> {
    pub etp: &'a EtpInstance,
    pub params: &'a IntrospectionCallParams,
    pub cache: &'a IntrospectionCache,
    pub claims_to_headers: &'a [(Box<str>, HeaderKey)],
    pub required_scopes: &'a [String],
    pub token: &'a str,
    pub fp: u128,
    pub target_lane: usize,
}

/// Returns `true` when `kind` belongs to one of the supported OAuth2/Introspection ETP kinds.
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

/// Validates ETP backend compatibility and credential completeness at wiring time.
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

    if params.auth_method == AuthMethod::None {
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
        EtpKind::Vault => return Ok(()),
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

fn append_url_encoded(out: &mut String, input: &str) {
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

/// Dispatches a cold-miss introspection call to the target provider (fetches, parses, and caches).
pub async fn execute(call: &IntrospectionCall<'_>) -> (Option<u64>, ColdOutcome) {
    match call.etp.kind {
        EtpKind::Keycloak => keycloak::execute(call.etp, call).await,
        EtpKind::Hydra => hydra::execute(call.etp, call).await,
        EtpKind::Authelia => authelia::execute(call.etp, call).await,
        EtpKind::Okta => okta::execute(call.etp, call).await,
        EtpKind::Oidc => oidc::execute(call.etp, call).await,
        EtpKind::Auth0 => auth0::execute(call.etp, call).await,
        EtpKind::EntraId => entra_id::execute(call.etp, call).await,
        EtpKind::Cognito => cognito::execute(call.etp, call).await,
        EtpKind::Vault => vault::execute(call.etp, call).await,
        _ => (None, ColdOutcome::Unavailable),
    }
}

/// Dispatches a shadow stale-while-revalidate refresh to the target provider.
pub async fn revalidate(call: &IntrospectionCall<'_>) {
    match call.etp.kind {
        EtpKind::Keycloak => keycloak::revalidate(call.etp, call).await,
        EtpKind::Hydra => hydra::revalidate(call.etp, call).await,
        EtpKind::Authelia => authelia::revalidate(call.etp, call).await,
        EtpKind::Okta => okta::revalidate(call.etp, call).await,
        EtpKind::Oidc => oidc::revalidate(call.etp, call).await,
        EtpKind::Auth0 => auth0::revalidate(call.etp, call).await,
        EtpKind::EntraId => entra_id::revalidate(call.etp, call).await,
        EtpKind::Cognito => cognito::revalidate(call.etp, call).await,
        EtpKind::Vault => vault::revalidate(call.etp, call).await,
        _ => call
            .cache
            .finish_revalidation_on_lane(call.target_lane, call.fp),
    }
}
