//! Lock-free Vault/OpenBao ETP connection pool (`VaultEtp`) backed by [`EtpPageArena<VaultStream>`].
//!
//! ```text
//!   VaultEtp::acquire()        ──► VaultLease (&mut VaultStream)
//!   VaultEtp::resolve_token()  ──► StaticToken | cached AppRole token (coarse_sec())
//!                                    └─► miss/expired -> one-shot blueprint dial -> POST /v1/auth/{mount}/login
//! ```

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Semaphore};

use crate::arena::{ArenaSlot, EtpPageArena, ReadyAcquire};
use crate::error::EtpError;
use crate::vault::config::{VaultAuthConfig, VaultEtpConfig};
use crate::vault::connect::{ColdConnectBlueprint, VaultStream};
use crate::vault::lease::VaultLease;

const _: () = assert!(std::mem::size_of::<ArenaSlot<VaultStream>>() == 64);

const VAULT_TOKEN_RENEW_MARGIN_SECS: u64 = 10;
const MAX_VAULT_AUTH_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
struct CachedVaultToken {
    token: String,
    expires_coarse_sec: u64,
}

/// Bounded connection pool & AppRole token manager for Vault / OpenBao.
pub struct VaultEtp {
    pub config: VaultEtpConfig,
    pub blueprint: ColdConnectBlueprint,
    pub arena: EtpPageArena<VaultStream>,
    pub semaphore: Semaphore,
    pub connect_timeout: Duration,
    pub idle_timeout_secs: u64,
    session: Mutex<Option<CachedVaultToken>>,
}

impl fmt::Debug for VaultEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultEtp")
            .field("id", &self.config.id)
            .field("endpoint", &self.config.endpoint)
            .field("namespace", &self.config.namespace)
            .field("baseline_slots", &self.arena.baseline_slots)
            .finish()
    }
}

impl VaultEtp {

    /// Constructs a pool directly from a precompiled config (zero JSON/PEM parsing).
    pub fn from_compiled(config: VaultEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: VaultEtpConfig) -> Result<Self, EtpError> {
        let tls_target = config.tls.as_ref().map(|c| crate::tls::build_tls_target_for_host(&config.id, &config.host, c)).transpose()?;
        let connect_timeout = Duration::from_millis(config.pool.connect_timeout_ms.max(1));
        let idle_timeout_secs = config.pool.idle_timeout_ms.div_ceil(1000);
        let blueprint = ColdConnectBlueprint::new_with_seed(
            &config.id,
            &config.host,
            config.port,
            config.seed_ip,
            tls_target,
            connect_timeout,
        );
        let arena = EtpPageArena::new(config.pool.pool_size);
        let semaphore = Semaphore::new(arena.total_slots);
        Ok(Self {
            config,
            blueprint,
            arena,
            semaphore,
            connect_timeout,
            idle_timeout_secs,
            session: Mutex::new(None),
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_fresh(&self) -> Result<VaultStream, EtpError> {
        self.blueprint.connect_stream().await
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        if count == 0 {
            return Ok(());
        }
        let needed = count
            .min(self.arena.baseline_slots)
            .saturating_sub(self.arena.baseline_active_count());
        if needed == 0 {
            return Ok(());
        }

        let mut permits = Vec::with_capacity(needed);
        let mut guards = Vec::with_capacity(needed);
        for _ in 0..needed {
            let Ok(permit) = self.semaphore.try_acquire() else {
                break;
            };
            let Some(guard) = self.arena.claim_empty_slot(false) else {
                drop(permit);
                break;
            };
            permits.push(permit);
            guards.push(Some(guard));
        }
        if guards.is_empty() {
            return Ok(());
        }

        let mut set = tokio::task::JoinSet::new();
        for idx in 0..guards.len() {
            let pool = Arc::clone(self);
            set.spawn(async move { (idx, pool.connect_fresh().await) });
        }

        let mut first_err: Option<EtpError> = None;
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((idx, Ok(conn))) => {
                    if let Some(guard) = guards[idx].take() {
                        guard.commit_warm(conn);
                    }
                }
                Ok((idx, Err(err))) => {
                    guards[idx].take();
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
                Err(join_err) => {
                    if first_err.is_none() {
                        first_err = Some(EtpError::Io(std::io::Error::other(format!(
                            "ETP warm task panicked: {join_err}"
                        ))));
                    }
                }
            }
        }
        drop(guards);
        drop(permits);

        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<VaultLease> {
        let permit = self.semaphore.try_acquire().ok()?;
        match self.arena.try_acquire_ready_slot(self.idle_timeout_secs) {
            ReadyAcquire::Hit(slot_idx) => {
                permit.forget();
                Some(VaultLease::new(Arc::clone(self), slot_idx))
            }
            ReadyAcquire::Empty { discarded } => {
                drop(permit);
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
        self.acquire_slow().await
    }

    #[cold]
    #[inline(never)]
    async fn acquire_slow(self: &Arc<Self>) -> Result<VaultLease, EtpError> {
        let permit =
            match tokio::time::timeout(self.connect_timeout, self.semaphore.acquire()).await {
                Ok(Ok(permit)) => permit,
                _ => {
                    return Err(EtpError::PoolExhausted {
                        id: self.config.id.clone(),
                    });
                }
            };

        if let ReadyAcquire::Hit(slot_idx) =
            self.arena.try_acquire_ready_slot(self.idle_timeout_secs)
        {
            permit.forget();
            return Ok(VaultLease::new(Arc::clone(self), slot_idx));
        }

        let Some(guard) = self.arena.claim_empty_slot(true) else {
            return Err(EtpError::PoolExhausted {
                id: self.config.id.clone(),
            });
        };

        let stream = self.connect_fresh().await?;
        let slot_idx = guard.commit_leased(stream);
        permit.forget();
        Ok(VaultLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        if !self.arena.try_begin_replenish() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.arena.abort_replenish();
            return;
        };
        let weak = Arc::downgrade(self);
        handle.spawn(async move {
            loop {
                let Some(pool) = weak.upgrade() else {
                    break;
                };
                pool.arena.clear_replenish_pending();
                let deficit = pool
                    .arena
                    .baseline_slots
                    .saturating_sub(pool.arena.baseline_active_count());
                for _ in 0..deficit {
                    let Ok(permit) = pool.semaphore.try_acquire() else {
                        break;
                    };
                    let Some(guard) = pool.arena.claim_empty_slot(false) else {
                        drop(permit);
                        break;
                    };
                    match pool.connect_fresh().await {
                        Ok(stream) => {
                            guard.commit_warm(stream);
                            drop(permit);
                        }
                        Err(err) => {
                            drop(guard);
                            drop(permit);
                            tracing::warn!(id = %pool.config.id, error = %err, "Vault ETP background replenishment failed");
                            pool.arena.abort_replenish();
                            return;
                        }
                    }
                }
                if pool.arena.try_finish_replenish() {
                    break;
                }
            }
        });
    }

    /// Resolves active `X-Vault-Token`, performing AppRole login when absent or nearing expiry.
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

    /// Invalidates cached AppRole token so the next `resolve_token()` re-authenticates.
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
