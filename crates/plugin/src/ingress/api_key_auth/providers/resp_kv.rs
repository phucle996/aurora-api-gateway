//! Unified RESP2 Single-Key Reader & Cluster Redirect Engine (`api_key_auth::providers::resp_kv`).
//!
//! ```text
//!   RESP Backends (Redis, Valkey, Dragonfly, AWS ElastiCache, GCP Memorystore)
//!        │
//!        ├─► Effective KV Key = `[etp_prefix:]<key_prefix>:<sha256_hex64>`
//!        ├─► Cluster Mode: `crc16_slot(key)` -> `acquire_for_slot(slot)`
//!        ├─► Wire Frame:   `*2\r\n$3\r\nGET\r\n$<len>\r\n<key>\r\n`
//!        └─► RESP2 Reply:
//!              ├─► `$-1\r\n`           ──► ColdOutcome::Unauthorized
//!              ├─► `$<n>\r\n<json>\r\n`──► eval_record_bytes(json)
//!              ├─► `-MOVED slot addr`  ──► report_moved + retry (max 2 redirects)
//!              └─► `-ASK slot addr`    ──► acquire_for_addr + ASKING + GET
//! ```

use std::io::{Error, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use aurora_etp::aws_elasticache::AwsElastiCacheLease;
use aurora_etp::dragonfly::DragonflyLease;
use aurora_etp::gcp_memorystore::GcpMemorystoreLease;
use aurora_etp::redis::{RedisLease, crc16_slot};
use aurora_etp::valkey::ValkeyLease;
use aurora_etp::{EtpError, EtpInstance, EtpKind, EtpLease};

use super::http::build_kv_full_key;
use super::record::eval_record_bytes;
use crate::ingress::api_key_auth::cache::ColdOutcome;

const MAX_CLUSTER_REDIRECTS: usize = 2;
const MAX_RESP_BULK_BYTES: usize = 512 * 1024;

enum RespLease {
    Redis(RedisLease),
    Valkey(ValkeyLease),
    Dragonfly(DragonflyLease),
    AwsElastiCache(AwsElastiCacheLease),
    GcpMemorystore(GcpMemorystoreLease),
}

impl RespLease {
    fn from_etp_lease(lease: EtpLease) -> Result<Self, EtpError> {
        match lease {
            EtpLease::Redis(l) => Ok(Self::Redis(l)),
            EtpLease::Valkey(l) => Ok(Self::Valkey(l)),
            EtpLease::Dragonfly(l) => Ok(Self::Dragonfly(l)),
            EtpLease::AwsElastiCache(l) => Ok(Self::AwsElastiCache(l)),
            EtpLease::GcpMemorystore(l) => Ok(Self::GcpMemorystore(l)),
            other => Err(EtpError::KindMismatch {
                id: other.id().to_string(),
                expected: "redis|valkey|dragonfly|aws_elasticache|gcp_memorystore",
                actual: other.kind().as_str(),
            }),
        }
    }

    async fn reconnect(&mut self) -> Result<(), EtpError> {
        match self {
            Self::Redis(l) => l.reconnect().await,
            Self::Valkey(l) => l.reconnect().await,
            Self::Dragonfly(l) => l.reconnect().await,
            Self::AwsElastiCache(l) => l.reconnect().await,
            Self::GcpMemorystore(l) => l.reconnect().await,
        }
    }

    fn recreate_in_background(&mut self) {
        match self {
            Self::Redis(l) => l.recreate_in_background(),
            Self::Valkey(l) => l.recreate_in_background(),
            Self::Dragonfly(l) => l.recreate_in_background(),
            Self::AwsElastiCache(l) => l.recreate_in_background(),
            Self::GcpMemorystore(l) => l.recreate_in_background(),
        }
    }
}

impl AsyncRead for RespLease {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Redis(l) => Pin::new(&mut **l).poll_read(cx, buf),
            Self::Valkey(l) => Pin::new(&mut **l).poll_read(cx, buf),
            Self::Dragonfly(l) => Pin::new(&mut **l).poll_read(cx, buf),
            Self::AwsElastiCache(l) => Pin::new(&mut **l).poll_read(cx, buf),
            Self::GcpMemorystore(l) => Pin::new(&mut **l).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for RespLease {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Redis(l) => Pin::new(&mut **l).poll_write(cx, buf),
            Self::Valkey(l) => Pin::new(&mut **l).poll_write(cx, buf),
            Self::Dragonfly(l) => Pin::new(&mut **l).poll_write(cx, buf),
            Self::AwsElastiCache(l) => Pin::new(&mut **l).poll_write(cx, buf),
            Self::GcpMemorystore(l) => Pin::new(&mut **l).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Redis(l) => Pin::new(&mut **l).poll_flush(cx),
            Self::Valkey(l) => Pin::new(&mut **l).poll_flush(cx),
            Self::Dragonfly(l) => Pin::new(&mut **l).poll_flush(cx),
            Self::AwsElastiCache(l) => Pin::new(&mut **l).poll_flush(cx),
            Self::GcpMemorystore(l) => Pin::new(&mut **l).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Redis(l) => Pin::new(&mut **l).poll_shutdown(cx),
            Self::Valkey(l) => Pin::new(&mut **l).poll_shutdown(cx),
            Self::Dragonfly(l) => Pin::new(&mut **l).poll_shutdown(cx),
            Self::AwsElastiCache(l) => Pin::new(&mut **l).poll_shutdown(cx),
            Self::GcpMemorystore(l) => Pin::new(&mut **l).poll_shutdown(cx),
        }
    }
}

#[inline]
fn instance_key_prefix(instance: &EtpInstance) -> Option<&str> {
    let prefix = match instance.kind {
        EtpKind::Redis => instance.redis_config().ok()?.key_prefix.as_deref(),
        EtpKind::Valkey => instance.valkey_config().ok()?.key_prefix.as_deref(),
        EtpKind::Dragonfly => instance.dragonfly_config().ok()?.key_prefix.as_deref(),
        EtpKind::AwsElastiCache => instance.aws_elasticache_config().ok()?.key_prefix.as_deref(),
        EtpKind::GcpMemorystore => instance.gcp_memorystore_config().ok()?.key_prefix.as_deref(),
        _ => None,
    };
    prefix.map(str::trim).filter(|s| !s.is_empty())
}

enum RespReply {
    Nil,
    Bulk(Vec<u8>),
    Moved { slot: u16, addr: String },
    Ask { addr: String },
}

fn encode_resp_get(full_key: &[u8], asking: bool) -> Vec<u8> {
    let len_str = full_key.len().to_string();
    let mut wire = Vec::with_capacity(32 + full_key.len() + len_str.len());
    if asking {
        wire.extend_from_slice(b"*1\r\n$6\r\nASKING\r\n");
    }
    wire.extend_from_slice(b"*2\r\n$3\r\nGET\r\n$");
    wire.extend_from_slice(len_str.as_bytes());
    wire.extend_from_slice(b"\r\n");
    wire.extend_from_slice(full_key);
    wire.extend_from_slice(b"\r\n");
    wire
}

async fn read_crlf_line(stream: &mut RespLease) -> Result<String, EtpError> {
    let mut line = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "RESP EOF reading reply line",
            )));
        }
        line.push(byte[0]);
        if line.len() >= 2 && line[line.len() - 2] == b'\r' && line[line.len() - 1] == b'\n' {
            line.truncate(line.len() - 2);
            return Ok(String::from_utf8_lossy(&line).into_owned());
        }
        if line.len() > 8192 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "RESP reply header line exceeded 8 KiB",
            )));
        }
    }
}

async fn read_resp_get_reply(
    stream: &mut RespLease,
    expecting_asking: bool,
) -> Result<RespReply, EtpError> {
    if expecting_asking {
        let ask_ack = read_crlf_line(stream).await?;
        if ask_ack.starts_with('-') {
            return Err(EtpError::Io(Error::other(format!(
                "RESP ASKING failed: {ask_ack}"
            ))));
        }
    }

    let line = read_crlf_line(stream).await?;
    if let Some(err) = line.strip_prefix('-') {
        let mut parts = err.split_ascii_whitespace();
        let kind = parts.next().unwrap_or("");
        if kind.eq_ignore_ascii_case("MOVED")
            && let (Some(slot_s), Some(addr)) = (parts.next(), parts.next())
            && let Ok(slot) = slot_s.parse::<u16>()
        {
            return Ok(RespReply::Moved {
                slot,
                addr: addr.to_string(),
            });
        }
        if kind.eq_ignore_ascii_case("ASK")
            && let (Some(slot_s), Some(addr)) = (parts.next(), parts.next())
            && slot_s.parse::<u16>().is_ok()
        {
            return Ok(RespReply::Ask {
                addr: addr.to_string(),
            });
        }
        return Err(EtpError::Io(Error::other(format!(
            "RESP error reply: -{err}"
        ))));
    }

    if let Some(len_str) = line.strip_prefix('$') {
        let len: isize = len_str.trim().parse().map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Invalid RESP bulk length: {line}"),
            ))
        })?;
        if len < 0 {
            return Ok(RespReply::Nil);
        }
        let ulen = len as usize;
        if ulen > MAX_RESP_BULK_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "RESP bulk payload exceeded 512 KiB limit",
            )));
        }
        let mut payload = vec![0u8; ulen];
        if ulen > 0 {
            stream.read_exact(&mut payload).await?;
        }
        let mut crlf = [0u8; 2];
        stream.read_exact(&mut crlf).await?;
        return Ok(RespReply::Bulk(payload));
    }

    Err(EtpError::Io(Error::new(
        ErrorKind::InvalidData,
        format!("Unexpected RESP2 reply type for GET: {line}"),
    )))
}

/// Executes a RESP2 `GET` over cluster/standalone pools with redirect resolution & retry.
pub(crate) async fn lookup_resp(
    instance: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let label = instance.kind.as_str();
    let full_key = build_kv_full_key(instance_key_prefix(instance), key_prefix, key_hex, ':');
    let slot = crc16_slot(full_key.as_bytes());
    let plain_wire = encode_resp_get(full_key.as_bytes(), false);

    let mut target_ask_addr: Option<String> = None;

    for hop in 0..=MAX_CLUSTER_REDIRECTS {
        let (wire, asking) = if target_ask_addr.is_some() {
            (encode_resp_get(full_key.as_bytes(), true), true)
        } else {
            (plain_wire.clone(), false)
        };

        let lease_res = if let Some(ref addr) = target_ask_addr {
            if matches!(instance.kind, EtpKind::Dragonfly) {
                tokio::time::timeout(timeout, instance.acquire()).await
            } else {
                tokio::time::timeout(timeout, instance.acquire_for_addr(addr)).await
            }
        } else {
            tokio::time::timeout(timeout, instance.acquire_for_slot(slot)).await
        };

        let mut lease = match lease_res {
            Ok(Ok(l)) => match RespLease::from_etp_lease(l) {
                Ok(rl) => rl,
                Err(_) => return (None, ColdOutcome::Unavailable),
            },
            Ok(Err(e)) => {
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = label,
                    etp_id = %instance.id,
                    error = %e,
                    "RESP acquire failed"
                );
                return (None, ColdOutcome::Unavailable);
            }
            Err(_) => {
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = label,
                    etp_id = %instance.id,
                    "RESP acquire timed out"
                );
                return (None, ColdOutcome::Unavailable);
            }
        };

        for attempt in 0..2 {
            let io_res: Result<Result<RespReply, EtpError>, _> =
                tokio::time::timeout(timeout, async {
                    lease.write_all(&wire).await?;
                    lease.flush().await?;
                    read_resp_get_reply(&mut lease, asking).await
                })
                .await;

            match io_res {
                Ok(Ok(RespReply::Nil)) => {
                    return (None, ColdOutcome::Unauthorized);
                }
                Ok(Ok(RespReply::Bulk(payload))) => {
                    let now = aurora_engine::clock::coarse_sec();
                    return eval_record_bytes(&payload, now, label);
                }
                Ok(Ok(RespReply::Moved { slot: mslot, addr })) => {
                    if let Err(e) = instance.report_moved(mslot, &addr) {
                        tracing::warn!(
                            target: "velda_plugin::api_key_auth",
                            provider = label,
                            error = %e,
                            "RESP -MOVED handling error"
                        );
                        return (None, ColdOutcome::Unavailable);
                    }
                    target_ask_addr = None;
                    break;
                }
                Ok(Ok(RespReply::Ask { addr })) => {
                    target_ask_addr = Some(addr);
                    break;
                }
                Ok(Err(e)) => {
                    if attempt == 0 && lease.reconnect().await.is_ok() {
                        continue;
                    }
                    lease.recreate_in_background();
                    tracing::warn!(
                        target: "velda_plugin::api_key_auth",
                        provider = label,
                        etp_id = %instance.id,
                        error = %e,
                        "RESP lookup I/O failure"
                    );
                    return (None, ColdOutcome::Unavailable);
                }
                Err(_) => {
                    lease.recreate_in_background();
                    tracing::warn!(
                        target: "velda_plugin::api_key_auth",
                        provider = label,
                        etp_id = %instance.id,
                        hop,
                        "RESP GET request timed out"
                    );
                    return (None, ColdOutcome::Unavailable);
                }
            }
        }
    }

    (None, ColdOutcome::Unavailable)
}
