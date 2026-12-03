use std::fmt;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::arena::ReadyAcquire;
use crate::config::EtpTransportSecurity;
use crate::error::EtpError;
use crate::nats::config::NatsEtpConfig;
use crate::nats::lease::NatsLease;
use crate::pool::PoolCore;
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream};

pub struct NatsEtp {
    pub config: NatsEtpConfig,
    blueprint: ColdConnectBlueprint,
    connect_frame: Box<[u8]>,
    pub(crate) core: PoolCore<EtpStream>,
}

impl fmt::Debug for NatsEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NatsEtp")
            .field("id", &self.config.id)
            .field("host", &self.config.host)
            .field("port", &self.config.port)
            .field("bucket", &self.config.bucket)
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl NatsEtp {
    pub fn from_compiled(config: NatsEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: NatsEtpConfig) -> Result<Self, EtpError> {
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
        let connect_frame = build_connect_ping_frame(&config).into_boxed_slice();

        Ok(Self {
            config,
            blueprint,
            connect_frame,
            core,
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_authenticated(&self) -> Result<EtpStream, EtpError> {
        let frame = &self.connect_frame;
        let id = &self.config.id;
        let connect_timeout = self.core.connect_timeout();
        let timeout_ms = u64::try_from(connect_timeout.as_millis()).unwrap_or(u64::MAX);

        let mut stream = match self.config.security {
            EtpTransportSecurity::Plain => {
                let mut stream = self.blueprint.connect_stream().await?;
                let info_line =
                    match tokio::time::timeout(connect_timeout, read_nats_line(&mut stream)).await {
                        Ok(res) => res?,
                        Err(_) => {
                            return Err(EtpError::Timeout {
                                id: id.clone(),
                                timeout_ms,
                            });
                        }
                    };
                if !info_line.starts_with("INFO ") {
                    return Err(EtpError::Config(format!(
                        "NATS '{id}' expected INFO greeting, got: {info_line}"
                    )));
                }
                stream
            }
            EtpTransportSecurity::StartTls => {
                let mut tcp = self.blueprint.connect_tcp().await?;
                let info_line =
                    match tokio::time::timeout(connect_timeout, read_nats_line(&mut tcp)).await {
                        Ok(res) => res?,
                        Err(_) => {
                            return Err(EtpError::Timeout {
                                id: id.clone(),
                                timeout_ms,
                            });
                        }
                    };
                if !info_line.starts_with("INFO ") {
                    return Err(EtpError::Config(format!(
                        "NATS '{id}' expected INFO greeting, got: {info_line}"
                    )));
                }
                self.blueprint.upgrade_tls(tcp).await?
            }
            other => {
                return Err(EtpError::Config(format!(
                    "NATS '{id}' unsupported transport security '{other}'"
                )));
            }
        };

        let handshake = async {
            stream.write_all(frame).await?;
            stream.flush().await?;

            loop {
                let line = read_nats_line(&mut stream).await?;
                if line == "PONG" {
                    return Ok(stream);
                }
                if line == "+OK" {
                    continue;
                }
                if let Some(err) = line.strip_prefix("-ERR") {
                    return Err(EtpError::Config(format!(
                        "NATS '{id}' handshake failed: {}",
                        err.trim()
                    )));
                }
            }
        };

        match tokio::time::timeout(connect_timeout, handshake).await {
            Ok(res) => res,
            Err(_) => Err(EtpError::Timeout {
                id: self.config.id.clone(),
                timeout_ms,
            }),
        }
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_authenticated().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<NatsLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(NatsLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<NatsLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_authenticated())
            .await?;
        Ok(NatsLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "NATS",
            |p| async move { p.connect_authenticated().await },
        );
    }
}

fn build_connect_ping_frame(config: &NatsEtpConfig) -> Vec<u8> {
    let mut payload = serde_json::Map::new();
    payload.insert("verbose".to_string(), serde_json::Value::Bool(false));
    payload.insert("pedantic".to_string(), serde_json::Value::Bool(false));
    payload.insert("headers".to_string(), serde_json::Value::Bool(true));
    payload.insert("no_responders".to_string(), serde_json::Value::Bool(true));
    payload.insert("protocol".to_string(), serde_json::Value::Number(1.into()));
    payload.insert(
        "lang".to_string(),
        serde_json::Value::String("rust".to_string()),
    );
    payload.insert(
        "version".to_string(),
        serde_json::Value::String("velda-etp".to_string()),
    );
    if let Some(ref token) = config.token {
        payload.insert(
            "auth_token".to_string(),
            serde_json::Value::String(token.clone()),
        );
    }
    if let Some(ref user) = config.username {
        payload.insert("user".to_string(), serde_json::Value::String(user.clone()));
    }
    if let Some(ref pass) = config.password {
        payload.insert("pass".to_string(), serde_json::Value::String(pass.clone()));
    }
    let json = serde_json::Value::Object(payload).to_string();
    format!("CONNECT {json}\r\nPING\r\n").into_bytes()
}

async fn read_nats_line<S: AsyncRead + Unpin>(stream: &mut S) -> Result<String, EtpError> {
    let mut buf = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            return Err(EtpError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "NATS closed connection before completing line",
            )));
        }
        buf.push(byte[0]);
        if buf.len() >= 2 && buf[buf.len() - 2] == b'\r' && buf[buf.len() - 1] == b'\n' {
            buf.truncate(buf.len() - 2);
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        if buf.len() > 64 * 1024 {
            return Err(EtpError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "NATS control line exceeded 64 KiB limit",
            )));
        }
    }
}
