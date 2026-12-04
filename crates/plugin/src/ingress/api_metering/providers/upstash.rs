use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::{EtpError, EtpInstance};

use super::{FlushReport, ProviderState, read_http1_response};
use crate::wire_baked::{BakedWire, json_escape_bytes};

const MAX_UPSTASH_BATCH: usize = 512;

pub(crate) async fn flush_deltas(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[(u64, i64)],
    state: &mut ProviderState,
    io_timeout: Duration,
) -> FlushReport {
    let key = format!("{key_prefix}:metering:consumed");
    let escaped_key = json_escape_bytes(&key);
    let mut cmd_prefix = Vec::with_capacity(14 + escaped_key.len());
    {
        let mut pw = BakedWire::new(&mut cmd_prefix);
        pw.push_chunk(br#"["HINCRBY",""#);
        pw.push_chunk(&escaped_key);
        pw.push_chunk(br#"",""#);
    }

    let mut report = FlushReport::with_capacity(deltas.len());
    let mut body_buf = Vec::with_capacity(4096);
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);
    let chunks: Vec<&[(u64, i64)]> = deltas.chunks(MAX_UPSTASH_BATCH).collect();

    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        {
            let mut bw =
                BakedWire::cleared(&mut body_buf, 4 + chunk.len() * (cmd_prefix.len() + 36));
            bw.push_byte(b'[');
            for (i, &(acc_hash, delta)) in chunk.iter().enumerate() {
                if i > 0 {
                    bw.push_byte(b',');
                }
                bw.push_chunk(&cmd_prefix);
                bw.push_u64(acc_hash);
                bw.push_chunk(br#"","#);
                bw.push_i64(delta);
                bw.push_byte(b']');
            }
            bw.push_byte(b']');
        }

        let mut lease = match etp.acquire().await.and_then(|l| l.into_upstash()) {
            Ok(l) => l,
            Err(err) => {
                for rem in &chunks[chunk_idx..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(err);
                return report;
            }
        };

        let cfg = lease.config().clone();
        {
            let mut rw = BakedWire::cleared(&mut state.cmd_buf, 192 + body_buf.len());
            rw.push_chunk(b"POST ");
            rw.push_chunk(cfg.base_path.as_bytes());
            rw.push_chunk(b"/pipeline HTTP/1.1\r\nHost: ");
            rw.push_chunk(cfg.host_header.as_bytes());
            rw.push_chunk(b"\r\nAuthorization: Bearer ");
            rw.push_chunk(cfg.token.as_bytes());
            rw.push_chunk(
                b"\r\nContent-Type: application/json\r\nConnection: keep-alive\r\nContent-Length: ",
            );
            rw.push_u64(body_buf.len() as u64);
            rw.push_chunk(b"\r\n\r\n");
            rw.push_chunk(&body_buf);
        }

        let mut written = false;
        let mut pre_err: Option<EtpError> = None;
        for attempt in 0..2 {
            let write_res = tokio::time::timeout(io_timeout, async {
                lease.write_all(&state.cmd_buf).await?;
                lease.flush().await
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
                        pre_err = Some(rec_err);
                        break;
                    }
                }
                Ok(Err(err)) => {
                    pre_err = Some(err);
                    break;
                }
                Err(_) => {
                    lease.recreate_in_background();
                    report.ambiguous.extend_from_slice(chunk);
                    for rem in &chunks[chunk_idx + 1..] {
                        report.retryable.extend_from_slice(rem);
                    }
                    report.error = Some(EtpError::Timeout {
                        id: etp.id.clone(),
                        timeout_ms,
                    });
                    return report;
                }
            }
        }

        if !written {
            lease.recreate_in_background();
            for rem in &chunks[chunk_idx..] {
                report.retryable.extend_from_slice(rem);
            }
            report.error = pre_err.or(Some(EtpError::Timeout {
                id: etp.id.clone(),
                timeout_ms,
            }));
            return report;
        }

        let resp = match tokio::time::timeout(
            io_timeout,
            read_http1_response(&mut lease, &mut state.read_buf),
        )
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                lease.recreate_in_background();
                report.ambiguous.extend_from_slice(chunk);
                for rem in &chunks[chunk_idx + 1..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(err);
                return report;
            }
            Err(_) => {
                lease.recreate_in_background();
                report.ambiguous.extend_from_slice(chunk);
                for rem in &chunks[chunk_idx + 1..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(EtpError::Timeout {
                    id: etp.id.clone(),
                    timeout_ms,
                });
                return report;
            }
        };

        let (status, resp_body) = resp;
        if !(200..300).contains(&status) {
            let err = EtpError::Io(Error::other(format!(
                "Upstash /pipeline HTTP {status}: {}",
                String::from_utf8_lossy(&resp_body)
            )));
            if (400..500).contains(&status) {
                report.retryable.extend_from_slice(chunk);
            } else {
                report.ambiguous.extend_from_slice(chunk);
            }
            for rem in &chunks[chunk_idx + 1..] {
                report.retryable.extend_from_slice(rem);
            }
            report.error = Some(err);
            return report;
        }

        let parsed: Vec<serde_json::Value> = match serde_json::from_slice(&resp_body) {
            Ok(v) => v,
            Err(e) => {
                report.ambiguous.extend_from_slice(chunk);
                for rem in &chunks[chunk_idx + 1..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("Upstash JSON parse failed: {e}"),
                )));
                return report;
            }
        };

        for (i, &(acc_hash, delta)) in chunk.iter().enumerate() {
            let Some(item) = parsed.get(i) else {
                report.ambiguous.push((acc_hash, delta));
                if report.error.is_none() {
                    report.error = Some(EtpError::Io(Error::new(
                        ErrorKind::InvalidData,
                        "Upstash HINCRBY pipeline response truncated",
                    )));
                }
                continue;
            };
            if let Some(err_str) = item.get("error").and_then(|v| v.as_str()) {
                report.retryable.push((acc_hash, delta));
                if report.error.is_none() {
                    report.error = Some(EtpError::Io(Error::new(
                        ErrorKind::InvalidData,
                        format!("Upstash HINCRBY error: {err_str}"),
                    )));
                }
            } else if let Some(val) = item.get("result").and_then(|v| v.as_i64()) {
                report.committed.push((acc_hash, val));
            } else {
                report.ambiguous.push((acc_hash, delta));
                if report.error.is_none() {
                    report.error = Some(EtpError::Io(Error::new(
                        ErrorKind::InvalidData,
                        format!("Unexpected Upstash HINCRBY result: {item}"),
                    )));
                }
            }
        }
    }

    report
}
