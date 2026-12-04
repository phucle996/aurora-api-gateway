use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Error, ErrorKind};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use aurora_engine::HeaderKey;
use aurora_etp::aws_elasticache::AwsElastiCacheLease;
use aurora_etp::dragonfly::DragonflyLease;
use aurora_etp::gcp_memorystore::GcpMemorystoreLease;
use aurora_etp::mysql::MysqlStream;
use aurora_etp::postgres::PostgresStream;
use aurora_etp::redis::{RedisLease, crc16_slot};
use aurora_etp::valkey::ValkeyLease;
use aurora_etp::{EtpError, EtpInstance, EtpKind, EtpLease};
use base64::prelude::*;
use ring::hmac;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::broadcast;

use super::arena::{SharedInjectedHeaders, sha256_hex64};
use super::cache::{ApiKeyCache, ColdOutcome};
use super::validation::{is_forbidden_inject_header, is_valid_header_name, is_valid_header_value};
use crate::error::PluginError;
use crate::wire_baked::{PG_EXECUTE_SYNC_TAIL, format_amz_timestamps_bytes, format_hex64};

const MAX_CLUSTER_REDIRECTS: usize = 2;
const MAX_RESP_BULK_BYTES: usize = 512 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 512 * 1024;
const INFLIGHT_SHARDS: usize = 64;
const INFLIGHT_SHARD_MASK: usize = INFLIGHT_SHARDS - 1;

#[derive(Debug, Clone)]
pub(crate) struct ApiKeyCallParams {
    pub key_prefix: Box<str>,
    pub table_name: Box<str>,
    pub request_timeout: Duration,
}

pub(crate) fn validate_attached_etp(
    plugin_id: &str,
    instance: &EtpInstance,
) -> Result<(), PluginError> {
    match instance.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore
        | EtpKind::Upstash
        | EtpKind::DynamoDb
        | EtpKind::Postgres
        | EtpKind::MySql
        | EtpKind::Vault
        | EtpKind::AwsSecretsManager
        | EtpKind::S3 => Ok(()),
        _ => Err(PluginError::Config(format!(
            "Plugin '{plugin_id}' (api_key_auth) attached unsupported ETP '{}' of kind '{}'",
            instance.id, instance.kind
        ))),
    }
}

#[derive(Clone)]
struct BroadcastResult {
    outcome: ColdOutcome,
    key_exp: Option<u64>,
}

pub(crate) struct InFlightCoordinator {
    shards: [Mutex<FxHashMap<u128, broadcast::Sender<BroadcastResult>>>; INFLIGHT_SHARDS],
}

impl InFlightCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(FxHashMap::default())),
        }
    }

    fn enter(
        &self,
        fp: u128,
    ) -> Result<broadcast::Sender<BroadcastResult>, broadcast::Receiver<BroadcastResult>> {
        let mut guard = self.shards[(fp as usize) & INFLIGHT_SHARD_MASK]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = guard.get(&fp) {
            return Err(tx.subscribe());
        }
        let (tx, _rx) = broadcast::channel(1);
        guard.insert(fp, tx.clone());
        Ok(tx)
    }

    fn remove(&self, fp: u128) {
        let mut guard = self.shards[(fp as usize) & INFLIGHT_SHARD_MASK]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(&fp);
    }
}

struct InFlightGuard<'a> {
    coord: &'a InFlightCoordinator,
    fp: u128,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.coord.remove(self.fp);
    }
}

pub(crate) struct LookupCtx<'a> {
    pub etp: &'a EtpInstance,
    pub params: &'a ApiKeyCallParams,
    pub cache: &'a ApiKeyCache,
    pub coord: &'a InFlightCoordinator,
}

pub(crate) async fn lookup_coalesced(
    ctx: &LookupCtx<'_>,
    fp: u128,
    key_hex: &[u8; 64],
) -> (Option<u64>, ColdOutcome) {
    match ctx.coord.enter(fp) {
        Ok(tx) => {
            let _guard = InFlightGuard {
                coord: ctx.coord,
                fp,
            };
            let (exp, outcome) = lookup_api_key(ctx.etp, ctx.params, key_hex).await;
            commit_cold_outcome(ctx.cache, fp, exp, &outcome);
            let _ = tx.send(BroadcastResult {
                outcome: outcome.clone(),
                key_exp: exp,
            });
            (exp, outcome)
        }
        Err(mut rx) => match tokio::time::timeout(ctx.params.request_timeout, rx.recv()).await {
            Ok(Ok(res)) => (res.key_exp, res.outcome),
            _ => {
                let (exp, outcome) = lookup_api_key(ctx.etp, ctx.params, key_hex).await;
                commit_cold_outcome(ctx.cache, fp, exp, &outcome);
                (exp, outcome)
            }
        },
    }
}

pub(crate) fn commit_cold_outcome(
    cache: &ApiKeyCache,
    fp: u128,
    key_exp: Option<u64>,
    outcome: &ColdOutcome,
) {
    let now = aurora_engine::clock::coarse_sec();
    match outcome {
        ColdOutcome::Allow(hdrs) => {
            cache.insert_allow(fp, now, key_exp, 0, hdrs.as_deref(), true);
        }
        ColdOutcome::Unauthorized => {
            cache.insert_negative(fp, now);
        }
        ColdOutcome::Unavailable => {}
    }
}

pub(crate) fn revalidate_on_shadow(
    etp: EtpInstance,
    params: ApiKeyCallParams,
    cache: Arc<ApiKeyCache>,
    fp: u128,
    way: u8,
    key_hex: [u8; 64],
) {
    let cache_bg = Arc::clone(&cache);
    let dispatched = crate::try_dispatch_shadow(crate::Task {
        name: "api_key_auth_swr",
        task_weight: 0,
        fut: async move {
            let (exp, outcome) = lookup_api_key(&etp, &params, &key_hex).await;
            commit_cold_outcome(&cache_bg, fp, exp, &outcome);
            cache_bg.finish_revalidation(fp, way);
        },
    });
    if dispatched.is_err() {
        cache.finish_revalidation(fp, way);
    }
}

pub(crate) async fn lookup_api_key(
    instance: &EtpInstance,
    params: &ApiKeyCallParams,
    key_hex: &[u8; 64],
) -> (Option<u64>, ColdOutcome) {
    let timeout = params.request_timeout;
    match instance.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore => {
            lookup_resp(instance, &params.key_prefix, key_hex, timeout).await
        }
        EtpKind::Upstash => lookup_upstash(instance, &params.key_prefix, key_hex, timeout).await,
        EtpKind::Vault => lookup_vault(instance, &params.key_prefix, key_hex, timeout).await,
        EtpKind::S3 => lookup_s3(instance, &params.key_prefix, key_hex, timeout).await,
        EtpKind::DynamoDb => {
            lookup_dynamodb(
                instance,
                &params.key_prefix,
                &params.table_name,
                key_hex,
                timeout,
            )
            .await
        }
        EtpKind::AwsSecretsManager => {
            lookup_aws_secrets_manager(instance, &params.key_prefix, key_hex, timeout).await
        }
        EtpKind::Postgres => lookup_postgres(instance, &params.table_name, key_hex, timeout).await,
        EtpKind::MySql => lookup_mysql(instance, &params.table_name, key_hex, timeout).await,
        _ => (None, ColdOutcome::Unavailable),
    }
}

#[derive(Debug, Deserialize)]
struct ApiKeyJsonRecord {
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    revoked: Option<bool>,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    inject_headers: Option<HashMap<String, String>>,
}

fn eval_record_bytes(payload: &[u8], now_epoch: u64, provider: &str) -> (Option<u64>, ColdOutcome) {
    let trimmed = payload.trim_ascii();
    if trimmed.is_empty() || trimmed == b"null" {
        return (None, ColdOutcome::Unauthorized);
    }
    match serde_json::from_slice::<ApiKeyJsonRecord>(trimmed) {
        Ok(rec) => eval_parsed_record(rec, now_epoch),
        Err(e) => {
            tracing::warn!(
                target: "aurora_plugin::api_key_auth",
                provider,
                error = %e,
                "invalid API key JSON record"
            );
            (None, ColdOutcome::Unavailable)
        }
    }
}

fn eval_record_value(val: &Value, now_epoch: u64, provider: &str) -> (Option<u64>, ColdOutcome) {
    if val.is_null() {
        return (None, ColdOutcome::Unauthorized);
    }
    match ApiKeyJsonRecord::deserialize(val) {
        Ok(rec) => eval_parsed_record(rec, now_epoch),
        Err(e) => {
            tracing::warn!(
                target: "aurora_plugin::api_key_auth",
                provider,
                error = %e,
                "invalid API key JSON object"
            );
            (None, ColdOutcome::Unavailable)
        }
    }
}

fn eval_parsed_record(rec: ApiKeyJsonRecord, now_epoch: u64) -> (Option<u64>, ColdOutcome) {
    if rec.active == Some(false) || rec.revoked == Some(true) {
        return (None, ColdOutcome::Unauthorized);
    }
    let exp_opt = rec.expires_at.filter(|&e| e > 0);
    if let Some(exp) = exp_opt
        && now_epoch >= exp
    {
        return (None, ColdOutcome::Unauthorized);
    }
    let hdrs = rec.inject_headers.and_then(compile_runtime_headers);
    (exp_opt, ColdOutcome::Allow(hdrs))
}

fn compile_runtime_headers(map: HashMap<String, String>) -> Option<SharedInjectedHeaders> {
    if map.is_empty() {
        return None;
    }
    let mut sorted: Vec<(String, String)> = map.into_iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut pairs = Vec::with_capacity(sorted.len());
    for (k, v) in sorted {
        let lower = k.trim().to_ascii_lowercase();
        if !is_valid_header_name(&lower)
            || is_forbidden_inject_header(&lower)
            || !is_valid_header_value(&v)
        {
            continue;
        }
        pairs.push((
            HeaderKey::from_bytes(lower.as_bytes()),
            v.into_bytes().into_boxed_slice(),
        ));
    }
    (!pairs.is_empty()).then(|| Arc::from(pairs.into_boxed_slice()))
}

fn build_kv_full_key(
    etp_prefix: Option<&str>,
    key_prefix: &str,
    key_hex: &[u8; 64],
    sep: char,
) -> String {
    let hex_str = std::str::from_utf8(key_hex).unwrap_or("");
    let kp = key_prefix.trim_matches(sep);
    match etp_prefix.map(|s| s.trim_matches(sep)).filter(|s| !s.is_empty()) {
        Some(ep) => format!("{ep}{sep}{kp}{sep}{hex_str}"),
        None => format!("{kp}{sep}{hex_str}"),
    }
}

fn url_encode_segment(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() + 16);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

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

struct RespReader<'a> {
    stream: &'a mut RespLease,
    buf: [u8; 4096],
    pos: usize,
    filled: usize,
}

impl<'a> RespReader<'a> {
    fn new(stream: &'a mut RespLease) -> Self {
        Self {
            stream,
            buf: [0u8; 4096],
            pos: 0,
            filled: 0,
        }
    }

    async fn fill(&mut self) -> Result<(), EtpError> {
        self.pos = 0;
        self.filled = self.stream.read(&mut self.buf).await?;
        if self.filled == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "RESP EOF",
            )));
        }
        Ok(())
    }

    async fn read_line(&mut self) -> Result<Vec<u8>, EtpError> {
        let mut line = Vec::with_capacity(64);
        loop {
            if self.pos < self.filled {
                let avail = &self.buf[self.pos..self.filled];
                if let Some(lf) = avail.iter().position(|&b| b == b'\n') {
                    line.extend_from_slice(&avail[..=lf]);
                    self.pos += lf + 1;
                    if line.len() >= 2 && line[line.len() - 2] == b'\r' {
                        line.truncate(line.len() - 2);
                        return Ok(line);
                    }
                    return Err(EtpError::Io(Error::new(
                        ErrorKind::InvalidData,
                        "RESP malformed CRLF",
                    )));
                }
                line.extend_from_slice(avail);
                self.pos = self.filled;
                if line.len() > 8192 {
                    return Err(EtpError::Io(Error::new(
                        ErrorKind::InvalidData,
                        "RESP line > 8 KiB",
                    )));
                }
            }
            self.fill().await?;
        }
    }

    async fn read_exact_bytes(&mut self, dst: &mut [u8]) -> Result<(), EtpError> {
        let mut written = 0usize;
        while written < dst.len() {
            if self.pos < self.filled {
                let take = (self.filled - self.pos).min(dst.len() - written);
                dst[written..written + take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
                self.pos += take;
                written += take;
                continue;
            }
            let remaining = dst.len() - written;
            if remaining >= self.buf.len() {
                self.stream.read_exact(&mut dst[written..]).await?;
                return Ok(());
            }
            self.fill().await?;
        }
        Ok(())
    }
}

enum RespReply {
    Nil,
    Bulk(Vec<u8>),
    Moved { slot: u16, addr: String },
    Ask { addr: String },
}

fn encode_resp_get(full_key: &[u8], asking: bool) -> Vec<u8> {
    let mut len_buf = itoa::Buffer::new();
    let len_s = len_buf.format(full_key.len());
    let mut wire = Vec::with_capacity(48 + full_key.len());
    if asking {
        wire.extend_from_slice(b"*1\r\n$6\r\nASKING\r\n");
    }
    wire.extend_from_slice(b"*2\r\n$3\r\nGET\r\n$");
    wire.extend_from_slice(len_s.as_bytes());
    wire.extend_from_slice(b"\r\n");
    wire.extend_from_slice(full_key);
    wire.extend_from_slice(b"\r\n");
    wire
}

async fn read_resp_get_reply(
    stream: &mut RespLease,
    expecting_asking: bool,
) -> Result<RespReply, EtpError> {
    let mut reader = RespReader::new(stream);
    if expecting_asking {
        let ack = reader.read_line().await?;
        if ack.first() == Some(&b'-') {
            return Err(EtpError::Io(Error::other(format!(
                "RESP ASKING failed: {}",
                String::from_utf8_lossy(&ack)
            ))));
        }
    }

    let line = reader.read_line().await?;
    let line_str = std::str::from_utf8(&line)
        .map_err(|_| EtpError::Io(Error::new(ErrorKind::InvalidData, "RESP non-UTF8 line")))?;

    if let Some(err) = line_str.strip_prefix('-') {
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
        return Err(EtpError::Io(Error::other(format!("RESP error: -{err}"))));
    }

    if let Some(len_str) = line_str.strip_prefix('$') {
        let len: isize = len_str.trim().parse().map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("RESP invalid bulk len: {line_str}"),
            ))
        })?;
        if len < 0 {
            return Ok(RespReply::Nil);
        }
        let ulen = len as usize;
        if ulen > MAX_RESP_BULK_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "RESP bulk exceeded 512 KiB",
            )));
        }
        let mut payload = vec![0u8; ulen];
        if ulen > 0 {
            reader.read_exact_bytes(&mut payload).await?;
        }
        let mut crlf = [0u8; 2];
        reader.read_exact_bytes(&mut crlf).await?;
        return Ok(RespReply::Bulk(payload));
    }

    Err(EtpError::Io(Error::new(
        ErrorKind::InvalidData,
        format!("RESP unexpected reply: {line_str}"),
    )))
}

async fn lookup_resp(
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

    for _hop in 0..=MAX_CLUSTER_REDIRECTS {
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
            _ => return (None, ColdOutcome::Unavailable),
        };

        for attempt in 0..2 {
            let io_res = tokio::time::timeout(timeout, async {
                lease.write_all(&wire).await?;
                lease.flush().await?;
                read_resp_get_reply(&mut lease, asking).await
            })
            .await;

            match io_res {
                Ok(Ok(RespReply::Nil)) => return (None, ColdOutcome::Unauthorized),
                Ok(Ok(RespReply::Bulk(payload))) => {
                    return eval_record_bytes(&payload, aurora_engine::clock::coarse_sec(), label);
                }
                Ok(Ok(RespReply::Moved { slot: mslot, addr })) => {
                    if instance.report_moved(mslot, &addr).is_err() {
                        return (None, ColdOutcome::Unavailable);
                    }
                    target_ask_addr = None;
                    break;
                }
                Ok(Ok(RespReply::Ask { addr })) => {
                    target_ask_addr = Some(addr);
                    break;
                }
                Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
                Ok(Err(_)) | Err(_) => {
                    lease.recreate_in_background();
                    return (None, ColdOutcome::Unavailable);
                }
            }
        }
    }

    (None, ColdOutcome::Unavailable)
}

async fn send_and_read_http1<S>(stream: &mut S, req: &[u8]) -> Result<(u16, bool, Vec<u8>), EtpError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream.write_all(req).await?;
    stream.flush().await?;

    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let (status, header_len, content_length, is_chunked, keep_alive) = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "HTTP EOF reading headers",
            )));
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > MAX_HTTP_BODY_BYTES + 16_384 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "HTTP header section too large",
            )));
        }
        let mut hdrs = [httparse::EMPTY_HEADER; 64];
        let mut parsed = httparse::Response::new(&mut hdrs);
        match parsed.parse(&raw) {
            Ok(httparse::Status::Complete(hlen)) => {
                let code = parsed.code.unwrap_or(500);
                let mut clen = None;
                let mut chunked = false;
                let mut ka = parsed.version != Some(0);
                for h in parsed.headers.iter() {
                    if h.name.eq_ignore_ascii_case("content-length") {
                        clen = std::str::from_utf8(h.value)
                            .ok()
                            .and_then(|s| s.trim().parse::<usize>().ok());
                    } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
                        chunked = std::str::from_utf8(h.value)
                            .map(|s| s.to_ascii_lowercase().contains("chunked"))
                            .unwrap_or(false);
                    } else if h.name.eq_ignore_ascii_case("connection")
                        && let Ok(v) = std::str::from_utf8(h.value)
                    {
                        if v.to_ascii_lowercase().contains("close") {
                            ka = false;
                        } else if v.to_ascii_lowercase().contains("keep-alive") {
                            ka = true;
                        }
                    }
                }
                break (code, hlen, clen, chunked, ka);
            }
            Ok(httparse::Status::Partial) => continue,
            Err(_) => {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "malformed HTTP response",
                )));
            }
        }
    };

    if is_chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&raw[header_len..])? {
                return Ok((status, keep_alive, decoded));
            }
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "HTTP EOF in chunked body",
                )));
            }
            raw.extend_from_slice(&chunk[..n]);
            if raw.len() > MAX_HTTP_BODY_BYTES + 16_384 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "HTTP chunked body exceeded limit",
                )));
            }
        }
    }

    if let Some(clen) = content_length {
        if clen > MAX_HTTP_BODY_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "HTTP Content-Length exceeded limit",
            )));
        }
        let target = header_len + clen;
        while raw.len() < target {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "HTTP EOF reading body",
                )));
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        return Ok((status, keep_alive, raw[header_len..target].to_vec()));
    }

    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > MAX_HTTP_BODY_BYTES + 16_384 {
            break;
        }
    }
    Ok((status, false, raw[header_len..].to_vec()))
}

fn try_decode_chunked(data: &[u8]) -> Result<Option<Vec<u8>>, EtpError> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    loop {
        let Some(crlf) = data[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let line = std::str::from_utf8(&data[pos..pos + crlf])
            .map_err(|_| EtpError::Io(Error::new(ErrorKind::InvalidData, "bad chunk len")))?;
        let hex_part = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| EtpError::Io(Error::new(ErrorKind::InvalidData, "bad chunk hex")))?;
        pos += crlf + 2;
        if size == 0 {
            if data[pos..].windows(2).any(|w| w == b"\r\n") {
                return Ok(Some(out));
            }
            return Ok(None);
        }
        if out.len() + size > MAX_HTTP_BODY_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "chunked body exceeded 512 KiB",
            )));
        }
        if data.len() < pos + size + 2 {
            return Ok(None);
        }
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size + 2;
    }
}

struct SigV4Request<'a> {
    service: &'a str,
    method: &'a str,
    uri: &'a str,
    canon_headers: &'a str,
    signed_headers: &'a str,
    payload_hash: &'a str,
    region: &'a str,
    secret_key: &'a str,
    date_short: &'a str,
    amz_date: &'a str,
}

fn hmac_sha256_32(key: &[u8], data: &[u8]) -> [u8; 32] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn sign_sigv4(req: &SigV4Request<'_>) -> (String, String) {
    let scope = format!(
        "{}/{}/{}/aws4_request",
        req.date_short, req.region, req.service
    );
    let canon_req = format!(
        "{}\n{}\n\n{}\n{}\n{}",
        req.method, req.uri, req.canon_headers, req.signed_headers, req.payload_hash
    );
    let canon_hash = sha256_hex64(canon_req.as_bytes());
    let canon_hash_str = std::str::from_utf8(&canon_hash).unwrap_or("");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        req.amz_date, scope, canon_hash_str
    );

    let mut k_secret = Vec::with_capacity(4 + req.secret_key.len());
    k_secret.extend_from_slice(b"AWS4");
    k_secret.extend_from_slice(req.secret_key.as_bytes());
    let k_date = hmac_sha256_32(&k_secret, req.date_short.as_bytes());
    let k_region = hmac_sha256_32(&k_date, req.region.as_bytes());
    let k_service = hmac_sha256_32(&k_region, req.service.as_bytes());
    let k_signing = hmac_sha256_32(&k_service, b"aws4_request");
    let sig_raw = hmac_sha256_32(&k_signing, string_to_sign.as_bytes());
    let mut sig_hex = [0u8; 64];
    format_hex64(&sig_raw, &mut sig_hex);
    (
        scope,
        String::from_utf8(sig_hex.to_vec()).unwrap_or_default(),
    )
}

async fn lookup_upstash(
    etp: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        _ => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.upstash() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();
    let full_key = build_kv_full_key(cfg.key_prefix.as_deref(), key_prefix, key_hex, ':');
    let encoded_key = url_encode_segment(&full_key);
    let base = cfg.base_path.trim_end_matches('/');
    let req = format!(
        "GET {base}/get/{encoded_key} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: keep-alive\r\n\r\n",
        cfg.host_header, cfg.token
    );

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await
        {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if !(200..300).contains(&status) {
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(val) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let res = &val["result"];
                let now = aurora_engine::clock::coarse_sec();
                if res.is_null() {
                    return (None, ColdOutcome::Unauthorized);
                }
                if let Some(s) = res.as_str() {
                    return eval_record_bytes(s.as_bytes(), now, "upstash");
                }
                if res.is_object() {
                    return eval_record_value(res, now, "upstash");
                }
                return (None, ColdOutcome::Unavailable);
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }
    (None, ColdOutcome::Unavailable)
}

async fn lookup_vault(
    vault: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let rel_path = build_kv_full_key(None, key_prefix, key_hex, '/');
    let path = if rel_path.starts_with("v1/") {
        format!("/{rel_path}")
    } else {
        format!("/v1/{rel_path}")
    };

    for attempt in 0..2 {
        let token_opt = match tokio::time::timeout(timeout, vault.vault_resolve_token()).await {
            Ok(Ok(t)) => t,
            _ => return (None, ColdOutcome::Unavailable),
        };
        let mut etp_lease = match tokio::time::timeout(timeout, vault.acquire()).await {
            Ok(Ok(l)) => l,
            _ => return (None, ColdOutcome::Unavailable),
        };
        let Ok(lease) = etp_lease.vault() else {
            return (None, ColdOutcome::Unavailable);
        };
        let cfg = lease.config();

        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: keep-alive\r\n",
            cfg.host_header
        );
        if let Some(ref tok) = token_opt {
            let _ = write!(req, "X-Vault-Token: {tok}\r\n");
        }
        if let Some(ns) = cfg.namespace.as_deref() {
            let _ = write!(req, "X-Vault-Namespace: {ns}\r\n");
        }
        req.push_str("\r\n");

        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await
        {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if status == 404 {
                    return (None, ColdOutcome::Unauthorized);
                }
                if status == 403 && attempt == 0 {
                    drop(etp_lease);
                    let _ = vault.vault_invalidate_token().await;
                    continue;
                }
                if !(200..300).contains(&status) {
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(root) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let inner = if root["data"]["data"].is_object() {
                    &root["data"]["data"]
                } else if root["data"].is_object() {
                    &root["data"]
                } else {
                    &root
                };
                return eval_record_value(inner, aurora_engine::clock::coarse_sec(), "vault");
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }
    (None, ColdOutcome::Unavailable)
}

async fn lookup_s3(
    s3: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, s3.acquire()).await {
        Ok(Ok(l)) => l,
        _ => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.s3() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();

    let rel_key = build_kv_full_key(None, key_prefix, key_hex, '/');
    let uri_path = if cfg.force_path_style && !cfg.bucket.is_empty() {
        format!("/{}/{rel_key}", cfg.bucket)
    } else {
        format!("/{rel_key}")
    };

    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let (date_short_b, amz_date_b) = format_amz_timestamps_bytes(aurora_engine::clock::coarse_sec());
    let date_short = std::str::from_utf8(&date_short_b).unwrap_or("");
    let amz_date = std::str::from_utf8(&amz_date_b).unwrap_or("");

    let token_canon = cfg
        .session_token
        .as_deref()
        .map(|t| format!("x-amz-security-token:{t}\n"))
        .unwrap_or_default();
    let signed_headers = if cfg.session_token.is_some() {
        "host;x-amz-content-sha256;x-amz-date;x-amz-security-token"
    } else {
        "host;x-amz-content-sha256;x-amz-date"
    };
    let canon_headers = format!(
        "host:{}\nx-amz-content-sha256:{EMPTY_SHA256}\nx-amz-date:{amz_date}\n{token_canon}",
        cfg.host_header
    );
    let (scope, sig) = sign_sigv4(&SigV4Request {
        service: "s3",
        method: "GET",
        uri: &uri_path,
        canon_headers: &canon_headers,
        signed_headers,
        payload_hash: EMPTY_SHA256,
        region: &cfg.region,
        secret_key: &cfg.secret_access_key,
        date_short,
        amz_date,
    });
    let sec_hdr = cfg
        .session_token
        .as_deref()
        .map(|t| format!("X-Amz-Security-Token: {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "GET {uri_path} HTTP/1.1\r\nHost: {}\r\nX-Amz-Content-SHA256: {EMPTY_SHA256}\r\nX-Amz-Date: {amz_date}\r\n{sec_hdr}Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}\r\nConnection: keep-alive\r\n\r\n",
        cfg.host_header, cfg.access_key_id
    );

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await
        {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if status == 404 {
                    return (None, ColdOutcome::Unauthorized);
                }
                if !(200..300).contains(&status) {
                    return (None, ColdOutcome::Unavailable);
                }
                return eval_record_bytes(&body, aurora_engine::clock::coarse_sec(), "s3");
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }
    (None, ColdOutcome::Unavailable)
}

async fn lookup_dynamodb(
    etp: &EtpInstance,
    key_prefix: &str,
    table_name: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        _ => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.dynamodb() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();

    let pk = build_kv_full_key(None, key_prefix, key_hex, ':');
    let payload = serde_json::json!({
        "TableName": table_name,
        "Key": { "pk": { "S": pk } }
    })
    .to_string();
    let payload_hash_b = sha256_hex64(payload.as_bytes());
    let payload_hash = std::str::from_utf8(&payload_hash_b).unwrap_or("");
    let (date_short_b, amz_date_b) = format_amz_timestamps_bytes(aurora_engine::clock::coarse_sec());
    let date_short = std::str::from_utf8(&date_short_b).unwrap_or("");
    let amz_date = std::str::from_utf8(&amz_date_b).unwrap_or("");

    let token_canon = cfg
        .session_token
        .as_deref()
        .map(|t| format!("x-amz-security-token:{t}\n"))
        .unwrap_or_default();
    let signed_headers = if cfg.session_token.is_some() {
        "content-type;host;x-amz-date;x-amz-security-token;x-amz-target"
    } else {
        "content-type;host;x-amz-date;x-amz-target"
    };
    let canon_headers = format!(
        "content-type:application/x-amz-json-1.0\nhost:{}\nx-amz-date:{amz_date}\n{token_canon}x-amz-target:DynamoDB_20120810.GetItem\n",
        cfg.host_header
    );
    let (scope, sig) = sign_sigv4(&SigV4Request {
        service: "dynamodb",
        method: "POST",
        uri: "/",
        canon_headers: &canon_headers,
        signed_headers,
        payload_hash,
        region: &cfg.region,
        secret_key: &cfg.secret_access_key,
        date_short,
        amz_date,
    });
    let sec_hdr = cfg
        .session_token
        .as_deref()
        .map(|t| format!("X-Amz-Security-Token: {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-amz-json-1.0\r\nContent-Length: {}\r\nX-Amz-Target: DynamoDB_20120810.GetItem\r\nX-Amz-Date: {amz_date}\r\n{sec_hdr}Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}\r\nConnection: keep-alive\r\n\r\n{payload}",
        cfg.host_header,
        payload.len(),
        cfg.access_key_id
    );

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await
        {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if !(200..300).contains(&status) {
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(root) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let item = &root["Item"];
                if !item.is_object() {
                    return (None, ColdOutcome::Unauthorized);
                }
                let now = aurora_engine::clock::coarse_sec();
                if let Some(payload_str) = item["payload"]["S"].as_str() {
                    return eval_record_bytes(payload_str.as_bytes(), now, "dynamodb");
                }
                return eval_dynamodb_native_item(item, now);
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }
    (None, ColdOutcome::Unavailable)
}

fn eval_dynamodb_native_item(item: &Value, now_epoch: u64) -> (Option<u64>, ColdOutcome) {
    if item["active"]["BOOL"].as_bool() == Some(false)
        || item["revoked"]["BOOL"].as_bool() == Some(true)
    {
        return (None, ColdOutcome::Unauthorized);
    }
    let exp_opt = item["expires_at"]["N"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&e| e > 0);
    if let Some(exp) = exp_opt
        && now_epoch >= exp
    {
        return (None, ColdOutcome::Unauthorized);
    }
    let mut hdr_map = HashMap::new();
    if let Some(attrs) = item["inject_headers"]["M"].as_object() {
        for (k, v) in attrs {
            if let Some(s) = v["S"].as_str() {
                hdr_map.insert(k.clone(), s.to_string());
            }
        }
    }
    (exp_opt, ColdOutcome::Allow(compile_runtime_headers(hdr_map)))
}

async fn lookup_aws_secrets_manager(
    aws: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let mut etp_lease = match tokio::time::timeout(timeout, aws.acquire()).await {
        Ok(Ok(l)) => l,
        _ => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.aws_secrets_manager() else {
        return (None, ColdOutcome::Unavailable);
    };
    let cfg = lease.config();

    let secret_id = build_kv_full_key(None, key_prefix, key_hex, '/');
    let payload = serde_json::json!({ "SecretId": secret_id }).to_string();
    let payload_hash_b = sha256_hex64(payload.as_bytes());
    let payload_hash = std::str::from_utf8(&payload_hash_b).unwrap_or("");
    let (date_short_b, amz_date_b) = format_amz_timestamps_bytes(aurora_engine::clock::coarse_sec());
    let date_short = std::str::from_utf8(&date_short_b).unwrap_or("");
    let amz_date = std::str::from_utf8(&amz_date_b).unwrap_or("");

    let token_canon = cfg
        .session_token
        .as_deref()
        .map(|t| format!("x-amz-security-token:{t}\n"))
        .unwrap_or_default();
    let signed_headers = if cfg.session_token.is_some() {
        "content-type;host;x-amz-date;x-amz-security-token;x-amz-target"
    } else {
        "content-type;host;x-amz-date;x-amz-target"
    };
    let canon_headers = format!(
        "content-type:application/x-amz-json-1.1\nhost:{}\nx-amz-date:{amz_date}\n{token_canon}x-amz-target:secretsmanager.GetSecretValue\n",
        cfg.host_header
    );
    let (scope, sig) = sign_sigv4(&SigV4Request {
        service: "secretsmanager",
        method: "POST",
        uri: "/",
        canon_headers: &canon_headers,
        signed_headers,
        payload_hash,
        region: &cfg.region,
        secret_key: &cfg.secret_access_key,
        date_short,
        amz_date,
    });
    let sec_hdr = cfg
        .session_token
        .as_deref()
        .map(|t| format!("X-Amz-Security-Token: {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-amz-json-1.1\r\nContent-Length: {}\r\nX-Amz-Target: secretsmanager.GetSecretValue\r\nX-Amz-Date: {amz_date}\r\n{sec_hdr}Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}\r\nConnection: keep-alive\r\n\r\n{payload}",
        cfg.host_header,
        payload.len(),
        cfg.access_key_id
    );

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, send_and_read_http1(&mut **lease, req.as_bytes())).await
        {
            Ok(Ok((status, keep_alive, body))) => {
                if !keep_alive {
                    lease.recreate_in_background();
                }
                if status == 400
                    && String::from_utf8_lossy(&body).contains("ResourceNotFoundException")
                {
                    return (None, ColdOutcome::Unauthorized);
                }
                if !(200..300).contains(&status) {
                    return (None, ColdOutcome::Unavailable);
                }
                let Ok(root) = serde_json::from_slice::<Value>(&body) else {
                    return (None, ColdOutcome::Unavailable);
                };
                let now = aurora_engine::clock::coarse_sec();
                if let Some(s) = root["SecretString"].as_str() {
                    return eval_record_bytes(s.as_bytes(), now, "aws_secrets_manager");
                }
                if let Some(b64) = root["SecretBinary"].as_str()
                    && let Ok(decoded) = BASE64_STANDARD.decode(b64.as_bytes())
                {
                    return eval_record_bytes(&decoded, now, "aws_secrets_manager");
                }
                return (None, ColdOutcome::Unavailable);
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }
    (None, ColdOutcome::Unavailable)
}

fn quote_sql_ident(ident: &str, quote: char) -> String {
    match ident.split_once('.') {
        Some((s, t)) => format!("{quote}{s}{quote}.{quote}{t}{quote}"),
        None => format!("{quote}{ident}{quote}"),
    }
}

fn encode_pg_1rtt_lookup(table_name: &str, key_hex: &[u8; 64]) -> Vec<u8> {
    let qtable = quote_sql_ident(table_name, '"');
    let sql = format!("SELECT payload::text FROM {qtable} WHERE key_hash = $1 LIMIT 1");
    let sql_bytes = sql.as_bytes();
    let parse_len = 4 + 1 + sql_bytes.len() + 1 + 2;
    let bind_len = 4 + 1 + 1 + 2 + 2 + 4 + 64 + 2;

    let mut wire = Vec::with_capacity(1 + parse_len + 1 + bind_len + PG_EXECUTE_SYNC_TAIL.len());
    wire.push(b'P');
    wire.extend_from_slice(&(parse_len as u32).to_be_bytes());
    wire.push(0);
    wire.extend_from_slice(sql_bytes);
    wire.push(0);
    wire.extend_from_slice(&0i16.to_be_bytes());

    wire.push(b'B');
    wire.extend_from_slice(&(bind_len as u32).to_be_bytes());
    wire.extend_from_slice(&[0, 0, 0, 0]);
    wire.extend_from_slice(&1i16.to_be_bytes());
    wire.extend_from_slice(&(key_hex.len() as i32).to_be_bytes());
    wire.extend_from_slice(key_hex);
    wire.extend_from_slice(&0i16.to_be_bytes());

    wire.extend_from_slice(&PG_EXECUTE_SYNC_TAIL);
    wire
}

async fn read_pg_lookup_until_ready(
    stream: &mut PostgresStream,
) -> Result<Option<Vec<u8>>, EtpError> {
    let mut hdr = [0u8; 5];
    let mut row_payload: Option<Vec<u8>> = None;
    let mut pg_err: Option<String> = None;

    loop {
        stream.read_exact(&mut hdr).await?;
        let msg_type = hdr[0];
        let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
        if !(4..=4 * 1024 * 1024).contains(&len) {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Postgres invalid message length {len}"),
            )));
        }
        let body_len = (len as usize) - 4;
        let mut body = vec![0u8; body_len];
        if body_len > 0 {
            stream.read_exact(&mut body).await?;
        }
        match msg_type {
            b'D' if row_payload.is_none() && body.len() >= 6 => {
                let col_len = i32::from_be_bytes([body[2], body[3], body[4], body[5]]);
                if col_len > 0 && body.len() >= 6 + (col_len as usize) {
                    row_payload = Some(body[6..6 + (col_len as usize)].to_vec());
                }
            }
            b'E' => pg_err = Some(String::from_utf8_lossy(&body).into_owned()),
            b'Z' => break,
            _ => {}
        }
    }

    if let Some(err) = pg_err {
        return Err(EtpError::Io(Error::other(format!("Postgres error: {err}"))));
    }
    Ok(row_payload)
}

async fn lookup_postgres(
    etp: &EtpInstance,
    table_name: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let wire = encode_pg_1rtt_lookup(table_name, key_hex);
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        _ => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.postgres() else {
        return (None, ColdOutcome::Unavailable);
    };

    for attempt in 0..2 {
        let io_res = tokio::time::timeout(timeout, async {
            lease.write_all(&wire).await?;
            lease.flush().await?;
            read_pg_lookup_until_ready(lease).await
        })
        .await;

        match io_res {
            Ok(Ok(None)) => return (None, ColdOutcome::Unauthorized),
            Ok(Ok(Some(payload))) => {
                return eval_record_bytes(&payload, aurora_engine::clock::coarse_sec(), "postgres");
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }
    (None, ColdOutcome::Unavailable)
}

async fn read_mysql_pkt(stream: &mut MysqlStream) -> Result<Vec<u8>, EtpError> {
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr).await?;
    let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
    if len > 4 * 1024 * 1024 {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            format!("MySQL packet too large: {len}"),
        )));
    }
    let mut body = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut body).await?;
    }
    Ok(body)
}

fn read_lenenc_int(buf: &[u8], pos: usize) -> Option<(usize, usize)> {
    let first = *buf.get(pos)?;
    match first {
        0..=250 => Some((first as usize, pos + 1)),
        0xFC => {
            let b = buf.get(pos + 1..pos + 3)?;
            Some((u16::from_le_bytes([b[0], b[1]]) as usize, pos + 3))
        }
        0xFD => {
            let b = buf.get(pos + 1..pos + 4)?;
            Some((
                (b[0] as usize) | ((b[1] as usize) << 8) | ((b[2] as usize) << 16),
                pos + 4,
            ))
        }
        0xFE => {
            let b = buf.get(pos + 1..pos + 9)?;
            Some((u64::from_le_bytes(b.try_into().ok()?) as usize, pos + 9))
        }
        _ => None,
    }
}

async fn execute_mysql_select_one(
    stream: &mut MysqlStream,
    sql_bytes: &[u8],
) -> Result<Option<Vec<u8>>, EtpError> {
    let len = (1 + sql_bytes.len()) as u32;
    let mut pkt = Vec::with_capacity(5 + sql_bytes.len());
    pkt.push((len & 0xFF) as u8);
    pkt.push(((len >> 8) & 0xFF) as u8);
    pkt.push(((len >> 16) & 0xFF) as u8);
    pkt.push(0);
    pkt.push(0x03);
    pkt.extend_from_slice(sql_bytes);
    stream.write_all(&pkt).await?;
    stream.flush().await?;

    let first = read_mysql_pkt(stream).await?;
    if first.is_empty() {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            "MySQL empty COM_QUERY response",
        )));
    }
    match first[0] {
        0x00 => Ok(None),
        0xFF => Err(EtpError::Io(Error::other(format!(
            "MySQL query error: {}",
            String::from_utf8_lossy(&first[3.min(first.len())..])
        )))),
        col_count => {
            for _ in 0..(col_count as usize) {
                let _ = read_mysql_pkt(stream).await?;
            }
            let mut result: Option<Vec<u8>> = None;
            let mut next = read_mysql_pkt(stream).await?;
            let deprecated_eof = !(next.first() == Some(&0xFE) && next.len() < 9);
            if !deprecated_eof {
                next = read_mysql_pkt(stream).await?;
            }
            loop {
                if next.first() == Some(&0xFE) && next.len() < 9 {
                    break;
                }
                if next.first() == Some(&0xFF) {
                    return Err(EtpError::Io(Error::other("MySQL row ERR packet")));
                }
                if result.is_none()
                    && next.first() != Some(&0xFB)
                    && let Some((vlen, vstart)) = read_lenenc_int(&next, 0)
                    && let Some(val_bytes) = next.get(vstart..vstart + vlen)
                {
                    result = Some(val_bytes.to_vec());
                }
                next = read_mysql_pkt(stream).await?;
            }
            Ok(result)
        }
    }
}

async fn lookup_mysql(
    etp: &EtpInstance,
    table_name: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let qtable = quote_sql_ident(table_name, '`');
    let hex_str = std::str::from_utf8(key_hex).unwrap_or("");
    let sql = format!("SELECT payload FROM {qtable} WHERE key_hash = '{hex_str}' LIMIT 1");
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        _ => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.mysql() else {
        return (None, ColdOutcome::Unavailable);
    };

    for attempt in 0..2 {
        match tokio::time::timeout(timeout, execute_mysql_select_one(lease, sql.as_bytes())).await {
            Ok(Ok(None)) => return (None, ColdOutcome::Unauthorized),
            Ok(Ok(Some(payload))) => {
                return eval_record_bytes(&payload, aurora_engine::clock::coarse_sec(), "mysql");
            }
            Ok(Err(_)) if attempt == 0 && lease.reconnect().await.is_ok() => continue,
            Ok(Err(_)) | Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }
    (None, ColdOutcome::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigv4_date_matches_wire() {
        let (date_short_b, amz_date_b) = format_amz_timestamps_bytes(1_700_000_000);
        let date_short = std::str::from_utf8(&date_short_b).unwrap();
        let amz_date = std::str::from_utf8(&amz_date_b).unwrap();
        assert_eq!(date_short.len(), 8);
        assert_eq!(amz_date.len(), 16);
        assert!(amz_date.starts_with(date_short));
        assert!(amz_date.ends_with('Z'));

        let canon = format!("host:s3.local\nx-amz-date:{amz_date}\n");
        let (scope, sig) = sign_sigv4(&SigV4Request {
            service: "s3",
            method: "GET",
            uri: "/k",
            canon_headers: &canon,
            signed_headers: "host;x-amz-date",
            payload_hash: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            region: "us-east-1",
            secret_key: "secret",
            date_short,
            amz_date,
        });
        assert_eq!(scope, format!("{date_short}/us-east-1/s3/aws4_request"));
        assert_eq!(sig.len(), 64);
    }

    #[test]
    fn eval_record_filters_hop_by_hop() {
        let now = 2_000;
        let (exp, out) = eval_record_bytes(
            br#"{"active":true,"expires_at":2500,"inject_headers":{"X-Tenant":"acme","Host":"evil"}}"#,
            now,
            "test",
        );
        assert_eq!(exp, Some(2500));
        let ColdOutcome::Allow(Some(hdrs)) = out else {
            panic!("expected Allow");
        };
        assert_eq!(hdrs.len(), 1);
        assert_eq!(hdrs[0].0.as_bytes(), b"x-tenant");
        assert_eq!(&*hdrs[0].1, b"acme");
    }
}
