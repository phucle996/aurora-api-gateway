use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::arena::ReadyAcquire;
use crate::error::EtpError;
use crate::pool::PoolCore;
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream};
use crate::vault::config::{VaultAuthConfig, VaultEtpConfig};
use crate::vault::lease::VaultLease;

const VAULT_TOKEN_RENEW_MARGIN_SECS: u64 = 10;
const MAX_VAULT_AUTH_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
struct CachedVaultToken {
    token: String,
    expires_coarse_sec: u64,
}

pub struct VaultEtp {
    pub config: VaultEtpConfig,
    blueprint: ColdConnectBlueprint,
    pub(crate) core: PoolCore<EtpStream>,
    session: Mutex<Option<CachedVaultToken>>,
}

impl fmt::Debug for VaultEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultEtp")
            .field("id", &self.config.id)
            .field("endpoint", &self.config.endpoint)
            .field("namespace", &self.config.namespace)
            .field("baseline_slots", &self.core.baseline_slots())
            .finish()
    }
}

impl VaultEtp {
    pub fn from_compiled(config: VaultEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: VaultEtpConfig) -> Result<Self, EtpError> {
        let tls_target = config
            .tls
            .as_ref()
            .map(|c| build_tls_target_for_host(&config.id, &config.host, c))
            .transpose()?;
        let core = PoolCore::new(&config.pool);
        let blueprint = ColdConnectBlueprint::new_with_seed(
            &config.id,
            &config.host,
            config.port,
            config.seed_ip,
            tls_target,
            core.connect_timeout(),
        );
        Ok(Self {
            config,
            blueprint,
            core,
            session: Mutex::new(None),
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_fresh(&self) -> Result<EtpStream, EtpError> {
        self.blueprint.connect_stream().await
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_fresh().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<VaultLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(VaultLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<VaultLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_fresh())
            .await?;
        Ok(VaultLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "Vault",
            |p| async move { p.connect_fresh().await },
        );
    }

    pub async fn resolve_token(&self) -> Result<Option<String>, EtpError> {
        match &self.config.auth {
            VaultAuthConfig::None => Ok(None),
            VaultAuthConfig::Token { token } => Ok(Some(token.clone())),
            VaultAuthConfig::AppRole {
                role_id,
                secret_id,
                auth_mount,
            } => {
                let mut guard = self.session.lock().await;
                let now = aurora_engine::clock::coarse_sec();
                if let Some(cached) = guard.as_ref()
                    && cached.expires_coarse_sec > now.saturating_add(VAULT_TOKEN_RENEW_MARGIN_SECS)
                {
                    return Ok(Some(cached.token.clone()));
                }

                let (token, lease_secs) =
                    self.login_approle(auth_mount, role_id, secret_id).await?;
                let expires_coarse_sec = if lease_secs == 0 {
                    u64::MAX
                } else {
                    now.saturating_add(lease_secs)
                };
                *guard = Some(CachedVaultToken {
                    token: token.clone(),
                    expires_coarse_sec,
                });
                Ok(Some(token))
            }
        }
    }

    pub async fn invalidate_token(&self) {
        let mut guard = self.session.lock().await;
        *guard = None;
    }

    async fn login_approle(
        &self,
        auth_mount: &str,
        role_id: &str,
        secret_id: &str,
    ) -> Result<(String, u64), EtpError> {
        let mut stream = self.connect_fresh().await?;
        let mount = auth_mount.trim_matches('/');
        let body = serde_json::json!({ "role_id": role_id, "secret_id": secret_id }).to_string();
        let ns_header = self
            .config
            .namespace
            .as_deref()
            .map(|ns| format!("X-Vault-Namespace: {ns}\r\n"))
            .unwrap_or_default();

        let req = format!(
            "POST /v1/auth/{mount}/login HTTP/1.1\r\nHost: {}\r\n{ns_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            self.config.host_header,
            body.len(),
            body
        );

        let timeout = Duration::from_millis(self.config.pool.connect_timeout_ms.max(1000));
        let raw_resp = tokio::time::timeout(timeout, async {
            stream.write_all(req.as_bytes()).await?;
            stream.flush().await?;
            let mut buf = Vec::with_capacity(2048);
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).await?;
                if n == 0 {
                    break;
                }
                if buf.len() + n > MAX_VAULT_AUTH_RESPONSE_BYTES {
                    return Err(EtpError::Config(
                        "Vault AppRole login response exceeded 256 KiB limit".into(),
                    ));
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Ok::<Vec<u8>, EtpError>(buf)
        })
        .await
        .map_err(|_| EtpError::Timeout {
            id: self.config.id.clone(),
            timeout_ms: self.config.pool.connect_timeout_ms,
        })??;

        let resp_str = std::str::from_utf8(&raw_resp)
            .map_err(|_| EtpError::Config("Vault AppRole login returned non-UTF8 HTTP".into()))?;
        let (head, raw_body) = resp_str.split_once("\r\n\r\n").ok_or_else(|| {
            EtpError::Config("Vault AppRole login returned malformed HTTP response".into())
        })?;
        let status_code: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if !(200..300).contains(&status_code) {
            return Err(EtpError::Config(format!(
                "Vault ETP '{}' AppRole login failed with HTTP {status_code}",
                self.config.id
            )));
        }

        let parsed: serde_json::Value = serde_json::from_str(raw_body.trim()).map_err(|e| {
            EtpError::Config(format!(
                "Vault ETP '{}' AppRole JSON decode error: {e}",
                self.config.id
            ))
        })?;
        let client_token = parsed
            .get("auth")
            .and_then(|a| a.get("client_token"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "Vault ETP '{}' AppRole response missing auth.client_token",
                    self.config.id
                ))
            })?;
        let lease_duration = parsed
            .get("auth")
            .and_then(|a| a.get("lease_duration"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        Ok((client_token.to_string(), lease_duration))
    }
}
