use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_etp::dragonfly::DragonflyLease;
use aurora_etp::redis::crc16_slot;
use aurora_etp::resp::RespLease;
use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpError, EtpInstance, EtpKind, EtpLease};

use super::{FlushReport, ProviderState};
use crate::wire_baked::BakedWire;

const MAX_RESP_BATCH: usize = 512;
const MAX_RESP_READ_BYTES: usize = 512 * 1024;
const MAX_CLUSTER_REDIRECTS: usize = 2;

enum StreamLease {
    Resp(RespLease),
    Dragonfly(DragonflyLease),
}

impl StreamLease {
    fn stream_mut(&mut self) -> &mut EtpStream {
        match self {
            Self::Resp(l) => l,
            Self::Dragonfly(l) => l,
        }
    }

    async fn reconnect(&mut self) -> Result<(), EtpError> {
        match self {
            Self::Resp(l) => l.reconnect().await,
            Self::Dragonfly(l) => l.reconnect().await,
        }
    }

    fn recreate_in_background(self) {
        match self {
            Self::Resp(mut l) => l.recreate_in_background(),
            Self::Dragonfly(mut l) => l.recreate_in_background(),
        }
    }
}

enum BatchReplyOutcome {
    Items(Vec<Result<i64, String>>),
    Moved { slot: u16, addr: String },
    Ask { addr: String },
}

enum ExchangeError {
    PreWrite(EtpError),
    PostWrite(EtpError),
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

fn encode_hincrby_batch(key: &str, deltas: &[(u64, i64)], with_asking: bool, out: &mut Vec<u8>) {
    let mut prefix = Vec::with_capacity(48 + key.len());
    {
        let mut pw = BakedWire::new(&mut prefix);
        if with_asking {
            pw.push_chunk(b"*1\r\n$6\r\nASKING\r\n");
        }
        pw.push_chunk(b"*4\r\n$7\r\nHINCRBY\r\n$");
        pw.push_u64(key.len() as u64);
        pw.push_chunk(b"\r\n");
        pw.push_chunk(key.as_bytes());
        pw.push_chunk(b"\r\n$");
    }

    let mut w = BakedWire::cleared(out, deltas.len() * (prefix.len() + 48));
    let mut field_buf = [0u8; 24];
    let mut delta_buf = Vec::with_capacity(24);
    for &(acc_hash, delta) in deltas {
        let flen = fast_write_u64_slice(&mut field_buf, acc_hash);
        {
            let mut dw = BakedWire::cleared(&mut delta_buf, 24);
            dw.push_i64(delta);
        }
        w.push_chunk(&prefix);
        w.push_u64(flen as u64);
        w.push_chunk(b"\r\n");
        w.push_chunk(&field_buf[..flen]);
        w.push_chunk(b"\r\n$");
        w.push_u64(delta_buf.len() as u64);
        w.push_chunk(b"\r\n");
        w.push_chunk(&delta_buf);
        w.push_chunk(b"\r\n");
    }
}

fn find_crlf(buf: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    while let Some(rel) = memchr::memchr(b'\r', &buf[pos..]) {
        let idx = pos + rel;
        if idx + 1 < buf.len() && buf[idx + 1] == b'\n' {
            return Some(idx);
        }
        pos = idx + 1;
    }
    None
}

enum ParsedLine {
    Int(i64),
    AskingOk,
    Moved { slot: u16, addr: String },
    Ask { addr: String },
    Err(String),
}

fn parse_resp_line(line: &[u8]) -> Result<ParsedLine, EtpError> {
    if line.starts_with(b"+") {
        return Ok(ParsedLine::AskingOk);
    }
    if let Some(num_bytes) = line.strip_prefix(b":") {
        let s = std::str::from_utf8(num_bytes).map_err(|e| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("RESP2 non-UTF8 integer: {e}"),
            ))
        })?;
        let val = s.parse::<i64>().map_err(|e| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("RESP2 invalid integer '{s}': {e}"),
            ))
        })?;
        return Ok(ParsedLine::Int(val));
    }
    if let Some(err_bytes) = line.strip_prefix(b"-") {
        let err_str = std::str::from_utf8(err_bytes).unwrap_or("unknown error");
        let mut parts = err_str.split_whitespace();
        if let (Some(kind), Some(slot_s), Some(addr)) = (parts.next(), parts.next(), parts.next())
            && let Ok(slot) = slot_s.parse::<u16>()
        {
            if kind.eq_ignore_ascii_case("MOVED") {
                return Ok(ParsedLine::Moved {
                    slot,
                    addr: addr.to_string(),
                });
            }
            if kind.eq_ignore_ascii_case("ASK") {
                return Ok(ParsedLine::Ask {
                    addr: addr.to_string(),
                });
            }
        }
        return Ok(ParsedLine::Err(err_str.to_string()));
    }

    Err(EtpError::Io(Error::new(
        ErrorKind::InvalidData,
        format!("Unexpected RESP2 reply prefix: {:?}", line.first()),
    )))
}

async fn exchange_chunk(
    lease: &mut StreamLease,
    etp_id: &str,
    cmd_buf: &[u8],
    deltas_len: usize,
    with_asking: bool,
    read_buf: &mut Vec<u8>,
    io_timeout: Duration,
) -> Result<BatchReplyOutcome, ExchangeError> {
    let expected_lines = if with_asking {
        deltas_len.saturating_mul(2)
    } else {
        deltas_len
    };
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);

    let mut written = false;
    for attempt in 0..2 {
        let write_res = tokio::time::timeout(io_timeout, async {
            let stream = lease.stream_mut();
            stream.write_all(cmd_buf).await?;
            stream.flush().await
        })
        .await;

        match write_res {
            Ok(Ok(())) => {
                written = true;
                break;
            }
            Ok(Err(EtpError::Io(io_err)))
                if attempt == 0
                    && matches!(
                        io_err.kind(),
                        ErrorKind::BrokenPipe
                            | ErrorKind::ConnectionReset
                            | ErrorKind::UnexpectedEof
                    ) =>
            {
                if let Err(rec_err) = lease.reconnect().await {
                    return Err(ExchangeError::PreWrite(rec_err));
                }
            }
            Ok(Err(err)) => return Err(ExchangeError::PreWrite(err)),
            Err(_) => {
                return Err(ExchangeError::PostWrite(EtpError::Timeout {
                    id: etp_id.to_string(),
                    timeout_ms,
                }));
            }
        }
    }

    if !written {
        return Err(ExchangeError::PreWrite(EtpError::Timeout {
            id: etp_id.to_string(),
            timeout_ms,
        }));
    }

    let read_res = tokio::time::timeout(io_timeout, async {
        read_buf.clear();
        let mut cursor = 0usize;
        let mut items = Vec::with_capacity(deltas_len);
        let mut redirect: Option<BatchReplyOutcome> = None;
        let mut lines_read = 0usize;
        let mut scratch = [0u8; 4096];
        let stream = lease.stream_mut();

        while lines_read < expected_lines {
            while let Some(line_end) = find_crlf(read_buf, cursor) {
                let parsed = parse_resp_line(&read_buf[cursor..line_end])?;
                cursor = line_end + 2;
                lines_read += 1;
                match parsed {
                    ParsedLine::AskingOk => {}
                    ParsedLine::Int(v) => items.push(Ok(v)),
                    ParsedLine::Moved { slot, addr } => {
                        if redirect.is_none() {
                            redirect = Some(BatchReplyOutcome::Moved { slot, addr });
                        }
                    }
                    ParsedLine::Ask { addr } => {
                        if redirect.is_none() {
                            redirect = Some(BatchReplyOutcome::Ask { addr });
                        }
                    }
                    ParsedLine::Err(msg) => items.push(Err(msg)),
                }
                if lines_read >= expected_lines {
                    break;
                }
            }

            if lines_read >= expected_lines {
                break;
            }

            if cursor == read_buf.len() {
                read_buf.clear();
                cursor = 0;
            }
            let n = stream.read(&mut scratch).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "RESP2 peer closed connection before batch completed",
                )));
            }
            read_buf.extend_from_slice(&scratch[..n]);
            if read_buf.len().saturating_sub(cursor) > MAX_RESP_READ_BYTES {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "RESP2 response exceeded 512 KiB cap",
                )));
            }
        }

        if let Some(redir) = redirect {
            Ok(redir)
        } else {
            Ok(BatchReplyOutcome::Items(items))
        }
    })
    .await;

    match read_res {
        Ok(Ok(outcome)) => Ok(outcome),
        Ok(Err(err)) => Err(ExchangeError::PostWrite(err)),
        Err(_) => Err(ExchangeError::PostWrite(EtpError::Timeout {
            id: etp_id.to_string(),
            timeout_ms,
        })),
    }
}

pub(crate) async fn flush_deltas(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[(u64, i64)],
    state: &mut ProviderState,
    io_timeout: Duration,
) -> FlushReport {
    let key = format!("{key_prefix}:metering:consumed");
    let mut report = FlushReport::with_capacity(deltas.len());
    let is_cluster = etp.kind != EtpKind::Dragonfly && etp.is_cluster();
    let key_slot = if is_cluster {
        crc16_slot(key.as_bytes())
    } else {
        0
    };

    let chunks: Vec<&[(u64, i64)]> = deltas.chunks(MAX_RESP_BATCH).collect();
    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        let mut lease = match acquire_initial_lease(etp, is_cluster, key_slot).await {
            Ok(l) => l,
            Err(err) => {
                for remaining in &chunks[chunk_idx..] {
                    report.retryable.extend_from_slice(remaining);
                }
                report.error = Some(err);
                return report;
            }
        };

        let mut with_asking = false;
        let max_hops = if is_cluster { MAX_CLUSTER_REDIRECTS } else { 0 };
        let mut chunk_done = false;

        for hop in 0..=max_hops {
            encode_hincrby_batch(&key, chunk, with_asking, &mut state.cmd_buf);
            match exchange_chunk(
                &mut lease,
                &etp.id,
                &state.cmd_buf,
                chunk.len(),
                with_asking,
                &mut state.read_buf,
                io_timeout,
            )
            .await
            {
                Ok(BatchReplyOutcome::Items(items)) => {
                    for (i, item) in items.into_iter().enumerate() {
                        let (acc_hash, delta) = chunk[i];
                        match item {
                            Ok(val) => report.committed.push((acc_hash, val)),
                            Err(msg) => {
                                report.retryable.push((acc_hash, delta));
                                if report.error.is_none() {
                                    report.error = Some(EtpError::Io(Error::new(
                                        ErrorKind::InvalidData,
                                        format!("RESP2 HINCRBY error: {msg}"),
                                    )));
                                }
                            }
                        }
                    }
                    chunk_done = true;
                    break;
                }
                Ok(BatchReplyOutcome::Moved { slot, addr }) => {
                    if !is_cluster {
                        let err = etp.report_moved(slot, &addr).unwrap_err();
                        report.retryable.extend_from_slice(chunk);
                        for remaining in &chunks[chunk_idx + 1..] {
                            report.retryable.extend_from_slice(remaining);
                        }
                        report.error = Some(err);
                        return report;
                    }
                    if hop == max_hops {
                        break;
                    }
                    match etp.report_moved(slot, &addr) {
                        Ok(next_node) => match etp.acquire_for_node(next_node).await {
                            Ok(l) => match into_resp_lease(l) {
                                Ok(rl) => {
                                    lease = StreamLease::Resp(rl);
                                    with_asking = false;
                                }
                                Err(err) => {
                                    report.retryable.extend_from_slice(chunk);
                                    for remaining in &chunks[chunk_idx + 1..] {
                                        report.retryable.extend_from_slice(remaining);
                                    }
                                    report.error = Some(err);
                                    return report;
                                }
                            },
                            Err(err) => {
                                report.retryable.extend_from_slice(chunk);
                                for remaining in &chunks[chunk_idx + 1..] {
                                    report.retryable.extend_from_slice(remaining);
                                }
                                report.error = Some(err);
                                return report;
                            }
                        },
                        Err(err) => {
                            report.retryable.extend_from_slice(chunk);
                            for remaining in &chunks[chunk_idx + 1..] {
                                report.retryable.extend_from_slice(remaining);
                            }
                            report.error = Some(err);
                            return report;
                        }
                    }
                }
                Ok(BatchReplyOutcome::Ask { addr }) => {
                    if !is_cluster {
                        report.retryable.extend_from_slice(chunk);
                        for remaining in &chunks[chunk_idx + 1..] {
                            report.retryable.extend_from_slice(remaining);
                        }
                        report.error = Some(EtpError::Config(format!(
                            "RESP2 ETP '{}' received -ASK {addr} while mode='standalone'",
                            etp.id
                        )));
                        return report;
                    }
                    if hop == max_hops {
                        break;
                    }
                    match etp.acquire_for_addr(&addr).await.and_then(into_resp_lease) {
                        Ok(rl) => {
                            lease = StreamLease::Resp(rl);
                            with_asking = true;
                        }
                        Err(err) => {
                            report.retryable.extend_from_slice(chunk);
                            for remaining in &chunks[chunk_idx + 1..] {
                                report.retryable.extend_from_slice(remaining);
                            }
                            report.error = Some(err);
                            return report;
                        }
                    }
                }
                Err(ExchangeError::PreWrite(err)) => {
                    lease.recreate_in_background();
                    report.retryable.extend_from_slice(chunk);
                    for remaining in &chunks[chunk_idx + 1..] {
                        report.retryable.extend_from_slice(remaining);
                    }
                    report.error = Some(err);
                    return report;
                }
                Err(ExchangeError::PostWrite(err)) => {
                    lease.recreate_in_background();
                    report.ambiguous.extend_from_slice(chunk);
                    for remaining in &chunks[chunk_idx + 1..] {
                        report.retryable.extend_from_slice(remaining);
                    }
                    report.error = Some(err);
                    return report;
                }
            }
        }

        if !chunk_done {
            report.retryable.extend_from_slice(chunk);
            for remaining in &chunks[chunk_idx + 1..] {
                report.retryable.extend_from_slice(remaining);
            }
            report.error = Some(EtpError::Io(Error::other(format!(
                "RESP2 Cluster '{}' exceeded max redirect hops ({MAX_CLUSTER_REDIRECTS})",
                etp.id
            ))));
            return report;
        }
    }

    report
}

async fn acquire_initial_lease(
    etp: &Arc<EtpInstance>,
    is_cluster: bool,
    key_slot: u16,
) -> Result<StreamLease, EtpError> {
    if etp.kind == EtpKind::Dragonfly {
        return Ok(StreamLease::Dragonfly(etp.acquire().await?.into_dragonfly()?));
    }
    let raw = if is_cluster {
        etp.acquire_for_slot(key_slot).await?
    } else {
        etp.acquire().await?
    };
    Ok(StreamLease::Resp(into_resp_lease(raw)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingress::api_metering::config::{
        CompiledTier, ExhaustedAction, QuotaAlgorithm, QuotaWindowConfig, TierConfig,
    };
    use crate::ingress::api_metering::store::ShardedMeteringState;
    use crate::ingress::api_metering::sync::run_sync_loop;
    use aurora_etp::{EtpEntryConfig, EtpPoolSettings, EtpTransportSecurity};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::watch;

    #[tokio::test]
    async fn resp_cluster_moved_err_and_shutdown_drain() {
        let l0 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p0 = l0.local_addr().unwrap().port();
        let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p1 = l1.local_addr().unwrap().port();

        let key = "aurora:metering:consumed";
        let key_slot = crc16_slot(key.as_bytes());

        let srv0 = tokio::spawn(async move {
            let slots_resp =
                format!("*1\r\n*3\r\n:0\r\n:16383\r\n*2\r\n$9\r\n127.0.0.1\r\n:{p0}\r\n");
            while let Ok((mut sock, _)) = l0.accept().await {
                let slots_resp = slots_resp.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let wire = String::from_utf8_lossy(&buf[..n]);
                        if wire.contains("SLOTS") {
                            let _ = sock.write_all(slots_resp.as_bytes()).await;
                        } else {
                            let count = wire.matches("HINCRBY").count();
                            let reply =
                                format!("-MOVED {key_slot} 127.0.0.1:{p1}\r\n").repeat(count);
                            let _ = sock.write_all(reply.as_bytes()).await;
                        }
                    }
                });
            }
        });

        let srv1 = tokio::spawn(async move {
            let slots_resp =
                format!("*1\r\n*3\r\n:0\r\n:16383\r\n*2\r\n$9\r\n127.0.0.1\r\n:{p1}\r\n");
            while let Ok((mut sock, _)) = l1.accept().await {
                let slots_resp = slots_resp.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let wire = String::from_utf8_lossy(&buf[..n]);
                        if wire.contains("SLOTS") {
                            let _ = sock.write_all(slots_resp.as_bytes()).await;
                        } else if wire.contains("9999") {
                            let _ = sock.write_all(b"-WRONGTYPE invalid hash\r\n").await;
                        } else {
                            let _ = sock.write_all(b":42\r\n:84\r\n").await;
                        }
                    }
                });
            }
        });

        let entry = EtpEntryConfig {
            id: "redis-meter-cluster".into(),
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
        let mut pstate = ProviderState::new();

        let rep = flush_deltas(
            &etp,
            "aurora",
            &[(1001, 10), (1002, 20)],
            &mut pstate,
            Duration::from_secs(2),
        )
        .await;
        assert!(rep.error.is_none());
        assert_eq!(rep.committed, vec![(1001, 42), (1002, 84)]);

        let err_rep = flush_deltas(
            &etp,
            "aurora",
            &[(9999, 10)],
            &mut pstate,
            Duration::from_secs(2),
        )
        .await;
        assert!(err_rep.error.is_some());
        assert!(err_rep.committed.is_empty());
        assert_eq!(err_rep.retryable, vec![(9999, 10)]);

        let mstate = Arc::new(ShardedMeteringState::new());
        let tier = CompiledTier::compile(&TierConfig {
            name: "paid".into(),
            windows: vec![QuotaWindowConfig {
                name: "w".into(),
                window_seconds: 3600,
                limit: 100,
                algorithm: QuotaAlgorithm::FixedWindow,
            }],
            cost_per_req_micro_credits: 10,
            exhausted_action: ExhaustedAction::Reject402,
            grace_enabled: false,
            grace_requests: None,
        });
        let _ = mstate.evaluate_compiled(1001, &tier, 1000, 1000, 0);
        let _ = mstate.evaluate_compiled(1002, &tier, 1000, 1000, 0);

        let (tx, rx) = watch::channel(true);
        run_sync_loop(
            Arc::clone(&etp),
            Arc::clone(&mstate),
            5000,
            "aurora".into(),
            1000,
            rx,
        )
        .await;
        drop(tx);
        assert!(mstate.collect_deltas().is_empty());

        srv0.abort();
        srv1.abort();
    }
}
