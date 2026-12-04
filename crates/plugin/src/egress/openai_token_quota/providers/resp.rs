use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::redis::crc16_slot;
use aurora_etp::resp::RespLease;
use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpError, EtpInstance, EtpKind, EtpLease};
use tokio::task::JoinSet;

use super::{ProviderState, compute_lease_and_refund};
use crate::wire_baked::BakedWire;

const MAX_CLUSTER_REDIRECTS: usize = 2;
const MAX_RESP_BUF_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
enum LeaseRedirect {
    Moved { slot: u16, addr: String },
    Ask { addr: String },
}

enum LeaseLineReply {
    Int(i64),
    AskingOk,
    Moved { slot: u16, addr: String },
    Ask { addr: String },
    Err(String),
}

enum ShardItemOutcome {
    Leased {
        slot_idx: usize,
        leased: i64,
    },
    Redirect {
        slot_idx: usize,
        key: String,
        redirect: LeaseRedirect,
    },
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

fn encode_decrby_batch(
    batch: &[(usize, String)],
    batch_str: &str,
    with_asking: bool,
    out: &mut Vec<u8>,
) {
    let decr_prefix: &[u8] = if with_asking {
        b"*1\r\n$6\r\nASKING\r\n*3\r\n$6\r\nDECRBY\r\n$"
    } else {
        b"*3\r\n$6\r\nDECRBY\r\n$"
    };
    let mut batch_tail = Vec::with_capacity(24 + batch_str.len());
    {
        let mut tw = BakedWire::new(&mut batch_tail);
        tw.push_chunk(b"\r\n$");
        tw.push_u64(batch_str.len() as u64);
        tw.push_chunk(b"\r\n");
        tw.push_chunk(batch_str.as_bytes());
        tw.push_chunk(b"\r\n");
    }

    let mut w = BakedWire::cleared(
        out,
        batch.len() * (decr_prefix.len() + batch_tail.len() + 48),
    );
    for (_, key) in batch {
        w.push_chunk(decr_prefix);
        w.push_u64(key.len() as u64);
        w.push_chunk(b"\r\n");
        w.push_chunk(key.as_bytes());
        w.push_chunk(&batch_tail);
    }
}

fn encode_incrby_refunds(refunds: &[(String, i64)], with_asking: bool, out: &mut Vec<u8>) {
    let incr_prefix: &[u8] = if with_asking {
        b"*1\r\n$6\r\nASKING\r\n*3\r\n$6\r\nINCRBY\r\n$"
    } else {
        b"*3\r\n$6\r\nINCRBY\r\n$"
    };
    let mut w = BakedWire::cleared(out, refunds.len() * 96);
    let mut val_buf = Vec::with_capacity(24);
    for (key, refund) in refunds {
        {
            let mut vw = BakedWire::cleared(&mut val_buf, 24);
            vw.push_i64(*refund);
        }
        w.push_chunk(incr_prefix);
        w.push_u64(key.len() as u64);
        w.push_chunk(b"\r\n");
        w.push_chunk(key.as_bytes());
        w.push_chunk(b"\r\n$");
        w.push_u64(val_buf.len() as u64);
        w.push_chunk(b"\r\n");
        w.push_chunk(&val_buf);
        w.push_chunk(b"\r\n");
    }
}

fn parse_resp_line(line: &[u8]) -> Result<LeaseLineReply, String> {
    if line.starts_with(b"+") {
        return Ok(LeaseLineReply::AskingOk);
    }
    if let Some(num_bytes) = line.strip_prefix(b":") {
        let s = std::str::from_utf8(num_bytes).map_err(|e| format!("Non-UTF8 integer: {e}"))?;
        let val = s
            .parse::<i64>()
            .map_err(|e| format!("Invalid integer '{s}': {e}"))?;
        return Ok(LeaseLineReply::Int(val));
    }
    if let Some(err_bytes) = line.strip_prefix(b"-") {
        let err_str = std::str::from_utf8(err_bytes).unwrap_or("unknown error");
        let mut parts = err_str.split_whitespace();
        if let (Some(kind), Some(slot_s), Some(addr)) = (parts.next(), parts.next(), parts.next())
            && let Ok(slot) = slot_s.parse::<u16>()
        {
            if kind.eq_ignore_ascii_case("MOVED") {
                return Ok(LeaseLineReply::Moved {
                    slot,
                    addr: addr.to_string(),
                });
            }
            if kind.eq_ignore_ascii_case("ASK") {
                return Ok(LeaseLineReply::Ask {
                    addr: addr.to_string(),
                });
            }
        }
        return Ok(LeaseLineReply::Err(err_str.to_string()));
    }
    Err(format!("Unexpected RESP2 line prefix: {:?}", line.first()))
}

async fn write_and_read_replies(
    exec: &GroupExec<'_>,
    stream: &mut EtpStream,
    cmd_bytes: &[u8],
    expected_commands: usize,
    resp_buf: &mut Vec<u8>,
) -> Result<Vec<LeaseLineReply>, EtpError> {
    let total_lines = if exec.with_asking {
        expected_commands.saturating_mul(2)
    } else {
        expected_commands
    };

    tokio::time::timeout(exec.io_timeout, async {
        stream.write_all(cmd_bytes).await?;
        stream.flush().await?;

        let mut replies = Vec::with_capacity(expected_commands);
        let mut lines_read = 0usize;
        resp_buf.clear();
        let mut cursor = 0usize;
        let mut tmp = [0u8; 4096];

        while lines_read < total_lines {
            while let Some(rel_lf) = memchr::memchr(b'\n', &resp_buf[cursor..]) {
                let lf_pos = cursor + rel_lf;
                let line_end = if lf_pos > cursor && resp_buf[lf_pos - 1] == b'\r' {
                    lf_pos - 1
                } else {
                    lf_pos
                };
                let item = parse_resp_line(&resp_buf[cursor..line_end])
                    .map_err(|m| EtpError::Io(Error::new(ErrorKind::InvalidData, m)))?;
                cursor = lf_pos + 1;
                lines_read += 1;
                match item {
                    LeaseLineReply::AskingOk => {}
                    other => replies.push(other),
                }
                if lines_read >= total_lines {
                    break;
                }
            }
            if lines_read >= total_lines {
                break;
            }
            if cursor == resp_buf.len() {
                resp_buf.clear();
                cursor = 0;
            }
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "RESP2 server closed connection before batch completed",
                )));
            }
            resp_buf.extend_from_slice(&tmp[..n]);
            if resp_buf.len() - cursor > MAX_RESP_BUF_BYTES {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "RESP2 reply buffer exceeded 256 KiB",
                )));
            }
        }
        Ok(replies)
    })
    .await
    .map_err(|_| EtpError::Timeout {
        id: exec.etp.id.clone(),
        timeout_ms: u64::try_from(exec.io_timeout.as_millis()).unwrap_or(u64::MAX),
    })?
}

struct GroupExec<'a> {
    etp: &'a Arc<EtpInstance>,
    group: &'a [(usize, String)],
    batch_i64: i64,
    batch_str: &'a str,
    with_asking: bool,
    io_timeout: Duration,
}

async fn execute_on_stream(
    exec: &GroupExec<'_>,
    stream: &mut EtpStream,
    cmd_buf: &mut Vec<u8>,
    resp_buf: &mut Vec<u8>,
) -> Result<(Vec<ShardItemOutcome>, bool), EtpError> {
    encode_decrby_batch(exec.group, exec.batch_str, exec.with_asking, cmd_buf);

    let replies =
        write_and_read_replies(exec, stream, cmd_buf, exec.group.len(), resp_buf).await?;

    let mut outcomes = Vec::with_capacity(exec.group.len());
    let mut refunds: Vec<(String, i64)> = Vec::new();

    for ((slot_idx, key), reply) in exec.group.iter().zip(replies) {
        match reply {
            LeaseLineReply::Int(after) => {
                let (leased, refund) = compute_lease_and_refund(after, exec.batch_i64);
                if refund > 0 {
                    refunds.push((key.clone(), refund));
                }
                outcomes.push(ShardItemOutcome::Leased {
                    slot_idx: *slot_idx,
                    leased,
                });
            }
            LeaseLineReply::Moved { slot, addr } => {
                if !exec.etp.is_cluster() {
                    return Err(exec.etp.report_moved(slot, &addr).unwrap_err());
                }
                outcomes.push(ShardItemOutcome::Redirect {
                    slot_idx: *slot_idx,
                    key: key.clone(),
                    redirect: LeaseRedirect::Moved { slot, addr },
                });
            }
            LeaseLineReply::Ask { addr } => {
                if !exec.etp.is_cluster() {
                    return Err(EtpError::Config(format!(
                        "RESP ETP '{}' received cluster -ASK {addr} while configured standalone",
                        exec.etp.id
                    )));
                }
                outcomes.push(ShardItemOutcome::Redirect {
                    slot_idx: *slot_idx,
                    key: key.clone(),
                    redirect: LeaseRedirect::Ask { addr },
                });
            }
            LeaseLineReply::Err(err_msg) => {
                tracing::warn!(key = %key, error = %err_msg, "RESP DECRBY item error");
                outcomes.push(ShardItemOutcome::Leased {
                    slot_idx: *slot_idx,
                    leased: 0,
                });
            }
            LeaseLineReply::AskingOk => {}
        }
    }

    let mut refund_failed = false;
    if !refunds.is_empty() {
        encode_incrby_refunds(&refunds, exec.with_asking, cmd_buf);
        if let Err(err) =
            write_and_read_replies(exec, stream, cmd_buf, refunds.len(), resp_buf).await
        {
            refund_failed = true;
            tracing::warn!(
                id = %exec.etp.id,
                error = %err,
                "Failed to flush compensating INCRBY refunds"
            );
        }
    }

    Ok((outcomes, refund_failed))
}

async fn execute_resp_group(
    exec: &GroupExec<'_>,
    mut lease: RespLease,
    cmd_buf: &mut Vec<u8>,
    resp_buf: &mut Vec<u8>,
) -> Result<Vec<ShardItemOutcome>, EtpError> {
    match execute_on_stream(exec, &mut lease, cmd_buf, resp_buf).await {
        Ok((outcomes, refund_failed)) => {
            if refund_failed {
                lease.recreate_in_background();
            }
            Ok(outcomes)
        }
        Err(err) => {
            lease.recreate_in_background();
            Err(err)
        }
    }
}

pub(crate) async fn flush_batch(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    batch: &[(usize, String)],
    batch_i64: i64,
    io_timeout: Duration,
) -> Result<Vec<(usize, i64)>, EtpError> {
    let mut batch_buf = itoa::Buffer::new();
    let batch_str = batch_buf.format(batch_i64);

    if etp.kind == EtpKind::Dragonfly {
        let mut lease = etp.acquire().await?.into_dragonfly()?;
        let exec = GroupExec {
            etp,
            group: batch,
            batch_i64,
            batch_str,
            with_asking: false,
            io_timeout,
        };
        let outcomes = match execute_on_stream(&exec, &mut lease, &mut state.cmd_buf, &mut state.resp_buf).await {
            Ok((res, refund_failed)) => {
                if refund_failed {
                    lease.recreate_in_background();
                }
                res
            }
            Err(err) => {
                lease.recreate_in_background();
                return Err(err);
            }
        };
        return Ok(extract_leased(outcomes));
    }

    if !etp.is_cluster() {
        let lease = into_resp_lease(etp.acquire().await?)?;
        let exec = GroupExec {
            etp,
            group: batch,
            batch_i64,
            batch_str,
            with_asking: false,
            io_timeout,
        };
        let outcomes = execute_resp_group(&exec, lease, &mut state.cmd_buf, &mut state.resp_buf).await?;
        return Ok(extract_leased(outcomes));
    }

    flush_cluster(etp, state, batch, batch_i64, batch_str, io_timeout).await
}

fn extract_leased(outcomes: Vec<ShardItemOutcome>) -> Vec<(usize, i64)> {
    outcomes
        .into_iter()
        .filter_map(|item| match item {
            ShardItemOutcome::Leased { slot_idx, leased } => Some((slot_idx, leased)),
            ShardItemOutcome::Redirect { .. } => None,
        })
        .collect()
}

async fn flush_cluster(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    batch: &[(usize, String)],
    batch_i64: i64,
    batch_str: &str,
    io_timeout: Duration,
) -> Result<Vec<(usize, i64)>, EtpError> {
    etp.ensure_cluster_initialized().await?;

    let mut shard_groups: BTreeMap<usize, Vec<(usize, String)>> = BTreeMap::new();
    for (slot_idx, key) in batch {
        let slot = crc16_slot(key.as_bytes());
        let node_idx = etp.cluster_node_for_slot(slot).unwrap_or(0);
        shard_groups
            .entry(node_idx)
            .or_default()
            .push((*slot_idx, key.clone()));
    }

    let mut gathered = Vec::with_capacity(batch.len());
    if shard_groups.len() <= 1 {
        if let Some((node_idx, group)) = shard_groups.into_iter().next() {
            let lease = into_resp_lease(etp.acquire_for_node(node_idx).await?)?;
            let exec = GroupExec {
                etp,
                group: &group,
                batch_i64,
                batch_str,
                with_asking: false,
                io_timeout,
            };
            gathered.extend(
                execute_resp_group(&exec, lease, &mut state.cmd_buf, &mut state.resp_buf).await?,
            );
        }
    } else {
        let mut set = JoinSet::new();
        for (node_idx, group) in shard_groups {
            let etp_c = Arc::clone(etp);
            let b_str = batch_str.to_string();
            set.spawn(async move {
                let lease = into_resp_lease(etp_c.acquire_for_node(node_idx).await?)?;
                let mut c_buf = Vec::with_capacity(1024);
                let mut r_buf = Vec::with_capacity(1024);
                let exec = GroupExec {
                    etp: &etp_c,
                    group: &group,
                    batch_i64,
                    batch_str: &b_str,
                    with_asking: false,
                    io_timeout,
                };
                execute_resp_group(&exec, lease, &mut c_buf, &mut r_buf).await
            });
        }
        while let Some(joined) = set.join_next().await {
            let sub = joined
                .map_err(|e| EtpError::Io(Error::other(format!("RESP shard task panicked: {e}"))))??;
            gathered.extend(sub);
        }
    }

    let mut final_outcomes = Vec::with_capacity(batch.len());
    let mut redirects = Vec::new();
    for item in gathered {
        match item {
            ShardItemOutcome::Leased { slot_idx, leased } => {
                final_outcomes.push((slot_idx, leased));
            }
            ShardItemOutcome::Redirect {
                slot_idx,
                key,
                redirect,
            } => redirects.push((slot_idx, key, redirect)),
        }
    }

    for (slot_idx, key, mut redirect) in redirects {
        let mut resolved = 0i64;
        for _ in 0..MAX_CLUSTER_REDIRECTS {
            let (lease_res, ask_flag) = match redirect {
                LeaseRedirect::Moved { slot, ref addr } => match etp.report_moved(slot, addr) {
                    Ok(next_idx) => (etp.acquire_for_node(next_idx).await, false),
                    Err(_) => break,
                },
                LeaseRedirect::Ask { ref addr } => (etp.acquire_for_addr(addr).await, true),
            };
            let Ok(lease) = lease_res.and_then(into_resp_lease) else {
                break;
            };
            let single = [(slot_idx, key.clone())];
            let exec = GroupExec {
                etp,
                group: &single,
                batch_i64,
                batch_str,
                with_asking: ask_flag,
                io_timeout,
            };
            match execute_resp_group(&exec, lease, &mut state.cmd_buf, &mut state.resp_buf).await {
                Ok(mut sub) => match sub.pop() {
                    Some(ShardItemOutcome::Leased { leased, .. }) => {
                        resolved = leased;
                        break;
                    }
                    Some(ShardItemOutcome::Redirect { redirect: next, .. }) => redirect = next,
                    None => break,
                },
                Err(_) => break,
            }
        }
        final_outcomes.push((slot_idx, resolved));
    }

    Ok(final_outcomes)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use aurora_etp::{EtpEntryConfig, EtpPoolSettings, EtpTransportSecurity};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn resp_cluster_redirect_and_refund() {
        let l0 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p0 = l0.local_addr().unwrap().port();
        let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p1 = l1.local_addr().unwrap().port();

        let partial_key = "aurora:plugin:openai_token_quota:tenant-partial";
        let partial_slot = crc16_slot(partial_key.as_bytes());
        let saw_refund = Arc::new(AtomicBool::new(false));
        let saw_refund_c = Arc::clone(&saw_refund);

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
                        let mut rest = wire.as_ref();
                        while let Some(pos) = rest.find("$6\r\nDECRBY\r\n") {
                            let after = &rest[pos + 12..];
                            let end = after.find("$6\r\nDECRBY\r\n").unwrap_or(after.len());
                            if after[..end].contains("tenant-partial") {
                                reply.push_str(&format!("-MOVED {partial_slot} 127.0.0.1:{p1}\r\n"));
                            } else {
                                reply.push_str(":500\r\n");
                            }
                            rest = &after[end..];
                        }
                        let _ = sock.write_all(reply.as_bytes()).await;
                    }
                });
            }
        });

        let srv1 = tokio::spawn(async move {
            let slots_resp =
                format!("*1\r\n*3\r\n:0\r\n:16383\r\n*2\r\n$9\r\n127.0.0.1\r\n:{p1}\r\n");
            while let Ok((mut sock, _)) = l1.accept().await {
                let slots_resp = slots_resp.clone();
                let saw_refund_c = Arc::clone(&saw_refund_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let wire = String::from_utf8_lossy(&buf[..n]);
                        if wire.contains("SLOTS") {
                            let _ = sock.write_all(slots_resp.as_bytes()).await;
                        } else if wire.contains("$6\r\nDECRBY\r\n") {
                            let _ = sock.write_all(b":-20\r\n").await;
                        } else if wire.contains("$6\r\nINCRBY\r\n") && wire.contains("$2\r\n20\r\n") {
                            saw_refund_c.store(true, Ordering::Release);
                            let _ = sock.write_all(b":0\r\n").await;
                        }
                    }
                });
            }
        });

        let entry = EtpEntryConfig {
            id: "redis-cluster-test".into(),
            kind: EtpKind::Redis,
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
        let etp = Arc::new(aurora_etp::registry::build_instance(&entry).unwrap());
        let mut state = ProviderState::new(&etp);
        let batch = vec![
            (0usize, "aurora:plugin:openai_token_quota:tenant-rich".to_string()),
            (1usize, partial_key.to_string()),
        ];

        let mut outcomes = flush_batch(&etp, &mut state, &batch, 50, Duration::from_secs(1))
            .await
            .unwrap();
        outcomes.sort_by_key(|&(idx, _)| idx);
        assert_eq!(outcomes, vec![(0, 50), (1, 30)]);
        assert!(saw_refund.load(Ordering::Acquire));

        srv0.abort();
        srv1.abort();
    }
}
