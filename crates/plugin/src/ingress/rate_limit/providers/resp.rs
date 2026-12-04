use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_etp::redis::crc16_slot;
use aurora_etp::resp::RespLease;
use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpError, EtpInstance, EtpKind, EtpLease};

use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::BakedWire;

const ASKING_CHUNK: &[u8] = b"*1\r\n$6\r\nASKING\r\n";
const SET_HEAD: &[u8] = b"*6\r\n$3\r\nSET\r\n$";
const SET_EX_AND_INCR_HEAD: &[u8] =
    b"\r\n$1\r\n0\r\n$2\r\nEX\r\n$2\r\n15\r\n$2\r\nNX\r\n*3\r\n$6\r\nINCRBY\r\n$";
const MAX_CLUSTER_REDIRECTS: usize = 2;

enum KeyRedirect {
    Moved { slot: u16, addr: String },
    Ask { addr: String },
}

enum SubItemOutcome {
    Done(ReconciledClusterTotal),
    Redirect {
        delta: DirtyKeyDelta,
        key: Vec<u8>,
        redirect: KeyRedirect,
    },
}

struct RespReader {
    buf: Vec<u8>,
}

impl RespReader {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    fn clear(&mut self) {
        self.buf.clear();
    }

    async fn read_line(&mut self, stream: &mut EtpStream) -> Result<String, EtpError> {
        loop {
            if let Some(pos) = self.buf.windows(2).position(|w| w == b"\r\n") {
                let line = String::from_utf8_lossy(&self.buf[..pos]).into_owned();
                self.buf.drain(..pos + 2);
                return Ok(line);
            }
            if self.buf.len() > 64 * 1024 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "RESP2 reply buffer exceeded 64 KiB",
                )));
            }
            let mut tmp = [0u8; 4096];
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "RESP2 server closed connection unexpectedly",
                )));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }
}

pub async fn push_and_read_totals(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[DirtyKeyDelta],
    io_timeout: Duration,
) -> Result<Vec<ReconciledClusterTotal>, EtpError> {
    if deltas.is_empty() {
        return Ok(Vec::new());
    }
    if etp.kind == EtpKind::Dragonfly {
        return push_dragonfly(etp, key_prefix, deltas, io_timeout).await;
    }
    if !etp.is_cluster() {
        return push_standalone(etp, key_prefix, deltas, io_timeout).await;
    }
    push_cluster(etp, key_prefix, deltas, io_timeout).await
}

fn into_resp_lease(lease: EtpLease) -> Result<RespLease, EtpError> {
    match lease {
        EtpLease::Redis(l)
        | EtpLease::Valkey(l)
        | EtpLease::AwsElastiCache(l)
        | EtpLease::GcpMemorystore(l) => Ok(l),
        other => other.into_redis(),
    }
}

fn effective_prefix(key_prefix: &str) -> &[u8] {
    if key_prefix.is_empty() {
        b"velda:rl:"
    } else {
        key_prefix.as_bytes()
    }
}

fn write_rl_key(prefix: &[u8], d: &DirtyKeyDelta, key_buf: &mut Vec<u8>) {
    let mut kw = BakedWire::cleared(key_buf, prefix.len() + 40);
    kw.push_chunk(prefix);
    kw.push_u64(u64::from(d.tier));
    kw.push_byte(b':');
    kw.push_hex16(d.key_hash);
    kw.push_byte(b':');
    kw.push_u64(d.window_epoch);
}

fn append_set_nx_incrby(w: &mut BakedWire<'_>, key: &[u8], delta: u64, with_asking: bool) {
    let mut d_buf = [0u8; 24];
    let d_len = fast_write_u64_slice(&mut d_buf, delta);
    let mut klen_buf = [0u8; 24];
    let klen_len = fast_write_u64_slice(&mut klen_buf, key.len() as u64);

    if with_asking {
        w.push_chunk(ASKING_CHUNK);
    }
    w.push_chunk(SET_HEAD);
    w.push_chunk(&klen_buf[..klen_len]);
    w.push_chunk(b"\r\n");
    w.push_chunk(key);
    if with_asking {
        w.push_chunk(b"\r\n$1\r\n0\r\n$2\r\nEX\r\n$2\r\n15\r\n$2\r\nNX\r\n");
        w.push_chunk(ASKING_CHUNK);
        w.push_chunk(b"*3\r\n$6\r\nINCRBY\r\n$");
    } else {
        w.push_chunk(SET_EX_AND_INCR_HEAD);
    }
    w.push_chunk(&klen_buf[..klen_len]);
    w.push_chunk(b"\r\n");
    w.push_chunk(key);
    w.push_chunk(b"\r\n$");
    w.push_u64(d_len as u64);
    w.push_chunk(b"\r\n");
    w.push_chunk(&d_buf[..d_len]);
    w.push_chunk(b"\r\n");
}

fn build_pipelined_wire(key_prefix: &str, deltas: &[DirtyKeyDelta], out: &mut Vec<u8>) {
    let prefix = effective_prefix(key_prefix);
    let mut key_buf = Vec::with_capacity(prefix.len() + 40);
    let mut w = BakedWire::cleared(out, deltas.len() * (prefix.len() * 2 + 128));
    for d in deltas {
        write_rl_key(prefix, d, &mut key_buf);
        append_set_nx_incrby(&mut w, &key_buf, d.delta, false);
    }
}

fn parse_redirect(line: &str) -> Option<KeyRedirect> {
    let body = line.strip_prefix('-')?;
    let mut parts = body.split_whitespace();
    let kind = parts.next()?;
    let slot = parts.next()?.parse::<u16>().ok()?;
    let addr = parts.next()?;
    if kind.eq_ignore_ascii_case("MOVED") {
        Some(KeyRedirect::Moved {
            slot,
            addr: addr.to_string(),
        })
    } else if kind.eq_ignore_ascii_case("ASK") {
        Some(KeyRedirect::Ask {
            addr: addr.to_string(),
        })
    } else {
        None
    }
}

fn parse_resp_int(reply: &str) -> Result<u64, EtpError> {
    reply
        .strip_prefix(':')
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Unexpected RESP2 INCRBY reply: {reply}"),
            ))
        })
}

async fn push_standalone(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[DirtyKeyDelta],
    io_timeout: Duration,
) -> Result<Vec<ReconciledClusterTotal>, EtpError> {
    let mut wire = Vec::with_capacity(deltas.len() * 144);
    build_pipelined_wire(key_prefix, deltas, &mut wire);
    let mut lease = into_resp_lease(etp.acquire().await?)?;
    let mut reader = RespReader::new();
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let res: Result<Result<Vec<ReconciledClusterTotal>, EtpError>, _> =
            tokio::time::timeout(io_timeout, async {
                lease.write_all(&wire).await?;
                lease.flush().await?;

                let mut out = Vec::with_capacity(deltas.len());
                for d in deltas {
                    let set_reply = reader.read_line(&mut lease).await?;
                    let incr_reply = reader.read_line(&mut lease).await?;
                    if let Some(KeyRedirect::Moved { slot, addr }) =
                        parse_redirect(&set_reply).or_else(|| parse_redirect(&incr_reply))
                    {
                        return Err(etp.report_moved(slot, &addr).unwrap_err());
                    }
                    if set_reply.starts_with('-') {
                        return Err(EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("RESP2 SET NX error: {set_reply}"),
                        )));
                    }
                    if incr_reply.starts_with('-') {
                        return Err(EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("RESP2 INCRBY error: {incr_reply}"),
                        )));
                    }
                    let total = parse_resp_int(&incr_reply)?;
                    out.push(ReconciledClusterTotal {
                        key_hash: d.key_hash,
                        tier: d.tier,
                        pushed_delta: d.delta,
                        window_epoch: d.window_epoch,
                        cluster_total: total,
                    });
                }
                Ok(out)
            })
            .await;

        match res {
            Ok(Ok(totals)) => return Ok(totals),
            Ok(Err(err)) => {
                reader.clear();
                if matches!(err, EtpError::Config(_)) {
                    lease.recreate_in_background();
                    return Err(err);
                }
                last_err = err;
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                return Err(last_err);
            }
            Err(_) => {
                reader.clear();
                lease.recreate_in_background();
                return Err(last_err);
            }
        }
    }

    Err(last_err)
}

async fn push_dragonfly(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[DirtyKeyDelta],
    io_timeout: Duration,
) -> Result<Vec<ReconciledClusterTotal>, EtpError> {
    let mut wire = Vec::with_capacity(deltas.len() * 144);
    build_pipelined_wire(key_prefix, deltas, &mut wire);
    let mut lease = etp.acquire().await?.into_dragonfly()?;
    let mut reader = RespReader::new();
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let res: Result<Result<Vec<ReconciledClusterTotal>, EtpError>, _> =
            tokio::time::timeout(io_timeout, async {
                lease.write_all(&wire).await?;
                lease.flush().await?;

                let mut out = Vec::with_capacity(deltas.len());
                for d in deltas {
                    let set_reply = reader.read_line(&mut lease).await?;
                    let incr_reply = reader.read_line(&mut lease).await?;
                    if set_reply.starts_with('-') {
                        return Err(EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("Dragonfly SET NX error: {set_reply}"),
                        )));
                    }
                    if incr_reply.starts_with('-') {
                        return Err(EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("Dragonfly INCRBY error: {incr_reply}"),
                        )));
                    }
                    let total = parse_resp_int(&incr_reply)?;
                    out.push(ReconciledClusterTotal {
                        key_hash: d.key_hash,
                        tier: d.tier,
                        pushed_delta: d.delta,
                        window_epoch: d.window_epoch,
                        cluster_total: total,
                    });
                }
                Ok(out)
            })
            .await;

        match res {
            Ok(Ok(totals)) => return Ok(totals),
            Ok(Err(err)) => {
                reader.clear();
                last_err = err;
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                return Err(last_err);
            }
            Err(_) => {
                reader.clear();
                lease.recreate_in_background();
                return Err(last_err);
            }
        }
    }

    Err(last_err)
}

async fn push_cluster(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[DirtyKeyDelta],
    io_timeout: Duration,
) -> Result<Vec<ReconciledClusterTotal>, EtpError> {
    etp.ensure_cluster_initialized().await?;

    let prefix = effective_prefix(key_prefix);
    let mut shard_groups: BTreeMap<usize, Vec<(Vec<u8>, DirtyKeyDelta)>> = BTreeMap::new();
    for &delta in deltas {
        let mut key_buf = Vec::with_capacity(prefix.len() + 40);
        write_rl_key(prefix, &delta, &mut key_buf);
        let slot = crc16_slot(&key_buf);
        let node_idx = etp.cluster_node_for_slot(slot).unwrap_or(0);
        shard_groups
            .entry(node_idx)
            .or_default()
            .push((key_buf, delta));
    }

    let mut out = Vec::with_capacity(deltas.len());
    let mut redirects = Vec::new();

    if shard_groups.len() <= 1 {
        if let Some((node_idx, group)) = shard_groups.into_iter().next() {
            for item in push_cluster_shard(etp, node_idx, group, io_timeout).await? {
                match item {
                    SubItemOutcome::Done(t) => out.push(t),
                    SubItemOutcome::Redirect {
                        delta,
                        key,
                        redirect,
                    } => redirects.push((delta, key, redirect)),
                }
            }
        }
    } else {
        let mut handles = Vec::with_capacity(shard_groups.len());
        for (node_idx, group) in shard_groups {
            let etp_c = Arc::clone(etp);
            handles.push(tokio::spawn(async move {
                push_cluster_shard(&etp_c, node_idx, group, io_timeout).await
            }));
        }
        for handle in handles {
            let sub = handle
                .await
                .map_err(|e| EtpError::Io(Error::other(format!("Cluster shard task join: {e}"))))??;
            for item in sub {
                match item {
                    SubItemOutcome::Done(t) => out.push(t),
                    SubItemOutcome::Redirect {
                        delta,
                        key,
                        redirect,
                    } => redirects.push((delta, key, redirect)),
                }
            }
        }
    }

    let mut redir_wire = Vec::with_capacity(256);
    for (delta, key, mut redirect) in redirects {
        let mut resolved = None;
        for _ in 0..MAX_CLUSTER_REDIRECTS {
            let (lease, send_asking) = match redirect {
                KeyRedirect::Moved { slot, ref addr } => {
                    let next_node = etp.report_moved(slot, addr)?;
                    (into_resp_lease(etp.acquire_for_node(next_node).await?)?, false)
                }
                KeyRedirect::Ask { ref addr } => {
                    (into_resp_lease(etp.acquire_for_addr(addr).await?)?, true)
                }
            };
            let ctx = RedirectExecCtx {
                etp_id: &etp.id,
                key: &key,
                delta,
                send_asking,
                io_timeout,
            };
            match execute_single_redirect(lease, &ctx, &mut redir_wire).await? {
                SubItemOutcome::Done(total) => {
                    resolved = Some(total);
                    break;
                }
                SubItemOutcome::Redirect { redirect: next, .. } => redirect = next,
            }
        }
        let final_total = resolved.ok_or_else(|| {
            EtpError::Io(Error::other(format!(
                "RESP2 Cluster '{}' exceeded max redirect hops ({MAX_CLUSTER_REDIRECTS})",
                etp.id
            )))
        })?;
        out.push(final_total);
    }

    Ok(out)
}

async fn push_cluster_shard(
    etp: &Arc<EtpInstance>,
    node_idx: usize,
    group: Vec<(Vec<u8>, DirtyKeyDelta)>,
    io_timeout: Duration,
) -> Result<Vec<SubItemOutcome>, EtpError> {
    let mut wire = Vec::with_capacity(group.len() * 144);
    {
        let mut w = BakedWire::new(&mut wire);
        for (key, d) in &group {
            append_set_nx_incrby(&mut w, key, d.delta, false);
        }
    }

    let mut lease = into_resp_lease(etp.acquire_for_node(node_idx).await?)?;
    let mut reader = RespReader::new();
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let res: Result<Result<Vec<SubItemOutcome>, EtpError>, _> =
            tokio::time::timeout(io_timeout, async {
                lease.write_all(&wire).await?;
                lease.flush().await?;

                let mut items = Vec::with_capacity(group.len());
                for (key, delta) in &group {
                    let set_reply = reader.read_line(&mut lease).await?;
                    let incr_reply = reader.read_line(&mut lease).await?;
                    if let Some(redir) =
                        parse_redirect(&set_reply).or_else(|| parse_redirect(&incr_reply))
                    {
                        items.push(SubItemOutcome::Redirect {
                            delta: *delta,
                            key: key.clone(),
                            redirect: redir,
                        });
                        continue;
                    }
                    if set_reply.starts_with('-') {
                        return Err(EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("RESP2 Cluster SET NX error: {set_reply}"),
                        )));
                    }
                    if incr_reply.starts_with('-') {
                        return Err(EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("RESP2 Cluster INCRBY error: {incr_reply}"),
                        )));
                    }
                    let total = parse_resp_int(&incr_reply)?;
                    items.push(SubItemOutcome::Done(ReconciledClusterTotal {
                        key_hash: delta.key_hash,
                        tier: delta.tier,
                        pushed_delta: delta.delta,
                        window_epoch: delta.window_epoch,
                        cluster_total: total,
                    }));
                }
                Ok(items)
            })
            .await;

        match res {
            Ok(Ok(items)) => return Ok(items),
            Ok(Err(err)) => {
                reader.clear();
                last_err = err;
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                return Err(last_err);
            }
            Err(_) => {
                reader.clear();
                lease.recreate_in_background();
                return Err(last_err);
            }
        }
    }

    Err(last_err)
}

struct RedirectExecCtx<'a> {
    etp_id: &'a str,
    key: &'a [u8],
    delta: DirtyKeyDelta,
    send_asking: bool,
    io_timeout: Duration,
}

async fn execute_single_redirect(
    mut lease: RespLease,
    ctx: &RedirectExecCtx<'_>,
    wire_buf: &mut Vec<u8>,
) -> Result<SubItemOutcome, EtpError> {
    {
        let mut w = BakedWire::cleared(wire_buf, 192 + ctx.key.len() * 2);
        append_set_nx_incrby(&mut w, ctx.key, ctx.delta.delta, ctx.send_asking);
    }

    let mut reader = RespReader::new();
    let timeout_ms = u64::try_from(ctx.io_timeout.as_millis()).unwrap_or(u64::MAX);
    let res: Result<Result<SubItemOutcome, EtpError>, _> =
        tokio::time::timeout(ctx.io_timeout, async {
            lease.write_all(wire_buf).await?;
            lease.flush().await?;

            if ctx.send_asking {
                let ask1 = reader.read_line(&mut lease).await?;
                if ask1.starts_with('-') {
                    return Err(EtpError::Io(Error::other(format!("RESP2 ASKING error: {ask1}"))));
                }
            }
            let set_reply = reader.read_line(&mut lease).await?;
            if ctx.send_asking {
                let ask2 = reader.read_line(&mut lease).await?;
                if ask2.starts_with('-') {
                    return Err(EtpError::Io(Error::other(format!("RESP2 ASKING error: {ask2}"))));
                }
            }
            let incr_reply = reader.read_line(&mut lease).await?;

            if let Some(redir) = parse_redirect(&set_reply).or_else(|| parse_redirect(&incr_reply))
            {
                return Ok(SubItemOutcome::Redirect {
                    delta: ctx.delta,
                    key: ctx.key.to_vec(),
                    redirect: redir,
                });
            }
            if set_reply.starts_with('-') || incr_reply.starts_with('-') {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("RESP2 redirect error: {set_reply} / {incr_reply}"),
                )));
            }
            let total = parse_resp_int(&incr_reply)?;
            Ok(SubItemOutcome::Done(ReconciledClusterTotal {
                key_hash: ctx.delta.key_hash,
                tier: ctx.delta.tier,
                pushed_delta: ctx.delta.delta,
                window_epoch: ctx.delta.window_epoch,
                cluster_total: total,
            }))
        })
        .await;

    match res {
        Ok(Ok(outcome)) => Ok(outcome),
        Ok(Err(err)) => {
            lease.recreate_in_background();
            Err(err)
        }
        Err(_) => {
            lease.recreate_in_background();
            Err(EtpError::Timeout {
                id: ctx.etp_id.to_string(),
                timeout_ms,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_etp::{EtpEntryConfig, EtpPoolSettings, EtpTransportSecurity};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn resp_standalone_and_cluster_moved() {
        let l0 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p0 = l0.local_addr().unwrap().port();
        let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p1 = l1.local_addr().unwrap().port();

        let d_a = DirtyKeyDelta {
            key_hash: 0x1111,
            tier: 0,
            delta: 3,
            window_epoch: 100,
        };
        let d_b = DirtyKeyDelta {
            key_hash: 0x2222,
            tier: 0,
            delta: 4,
            window_epoch: 100,
        };
        let slot_b = crc16_slot(b"velda:rl:0:0000000000002222:100");

        let srv0 = tokio::spawn(async move {
            let slots_resp =
                format!("*1\r\n*3\r\n:0\r\n:16383\r\n*2\r\n$9\r\n127.0.0.1\r\n:{p0}\r\n");
            while let Ok((mut sock, _)) = l0.accept().await {
                let slots_resp = slots_resp.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let wire = String::from_utf8_lossy(&buf[..n]);
                        if wire.contains("SLOTS") {
                            let _ = sock.write_all(slots_resp.as_bytes()).await;
                            continue;
                        }
                        let mut reply = String::new();
                        let mut cursor = wire.as_ref();
                        while let Some(set_pos) = cursor.find("$3\r\nSET\r\n") {
                            let after_set = &cursor[set_pos..];
                            let incr_pos =
                                after_set.find("$6\r\nINCRBY\r\n").unwrap_or(after_set.len());
                            if after_set[..incr_pos].contains("0000000000002222") {
                                reply.push_str(&format!(
                                    "-MOVED {slot_b} 127.0.0.1:{p1}\r\n-MOVED {slot_b} 127.0.0.1:{p1}\r\n"
                                ));
                            } else {
                                reply.push_str("+OK\r\n:33\r\n");
                            }
                            cursor = &after_set[incr_pos.min(after_set.len())..];
                            if let Some(next_off) = cursor.find("$6\r\nINCRBY\r\n") {
                                cursor = &cursor[next_off + 12..];
                            }
                        }
                        let _ = sock.write_all(reply.as_bytes()).await;
                    }
                });
            }
        });

        let srv1 = tokio::spawn(async move {
            let slots_resp = format!(
                "*2\r\n*3\r\n:0\r\n:8191\r\n*2\r\n$9\r\n127.0.0.1\r\n:{p0}\r\n\
                 *3\r\n:8192\r\n:16383\r\n*2\r\n$9\r\n127.0.0.1\r\n:{p1}\r\n"
            );
            while let Ok((mut sock, _)) = l1.accept().await {
                let slots_resp = slots_resp.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let wire = String::from_utf8_lossy(&buf[..n]);
                        if wire.contains("SLOTS") {
                            let _ = sock.write_all(slots_resp.as_bytes()).await;
                        } else {
                            let _ = sock.write_all(b"+OK\r\n:77\r\n").await;
                        }
                    }
                });
            }
        });

        let entry = EtpEntryConfig {
            id: "valkey-cluster".into(),
            kind: EtpKind::Valkey,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings {
                pool_size: 2,
                connect_timeout_ms: 500,
                idle_timeout_ms: 5000,
            },
            tls: None,
            settings: serde_json::json!({
                "mode": "cluster",
                "seed_nodes": [format!("127.0.0.1:{p0}")]
            }),
        };
        let pool = Arc::new(aurora_etp::registry::build_instance(&entry).unwrap());
        let totals = push_and_read_totals(&pool, "velda:rl:", &[d_a, d_b], Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(totals.iter().find(|t| t.key_hash == 0x1111).unwrap().cluster_total, 33);
        assert_eq!(totals.iter().find(|t| t.key_hash == 0x2222).unwrap().cluster_total, 77);
        srv0.abort();
        srv1.abort();
    }
}
