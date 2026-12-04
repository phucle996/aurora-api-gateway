use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::{EtpError, EtpInstance};

use super::read_http1_response;
use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::{BakedWire, json_escape_bytes};

const SET_PREFIX: &[u8] = b"[\"SET\",\"";
const SET_TAIL_AND_INCR_PREFIX: &[u8] = b"\",\"0\",\"EX\",15,\"NX\"],[\"INCRBY\",\"";
const INCR_MID: &[u8] = b"\",";

pub async fn push_and_read_totals(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[DirtyKeyDelta],
    io_timeout: Duration,
) -> Result<Vec<ReconciledClusterTotal>, EtpError> {
    if deltas.is_empty() {
        return Ok(Vec::new());
    }

    let effective_prefix = if key_prefix.is_empty() {
        "velda:rl:"
    } else {
        key_prefix
    };
    let escaped_prefix = json_escape_bytes(effective_prefix);

    let mut body_buf = Vec::with_capacity(2 + deltas.len() * (escaped_prefix.len() + 112));
    {
        let mut w = BakedWire::new(&mut body_buf);
        w.push_byte(b'[');
        for (i, d) in deltas.iter().enumerate() {
            if i > 0 {
                w.push_byte(b',');
            }
            w.push_chunk(SET_PREFIX);
            w.push_chunk(&escaped_prefix);
            w.push_u64(u64::from(d.tier));
            w.push_byte(b':');
            w.push_hex16(d.key_hash);
            w.push_byte(b':');
            w.push_u64(d.window_epoch);
            w.push_chunk(SET_TAIL_AND_INCR_PREFIX);
            w.push_chunk(&escaped_prefix);
            w.push_u64(u64::from(d.tier));
            w.push_byte(b':');
            w.push_hex16(d.key_hash);
            w.push_byte(b':');
            w.push_u64(d.window_epoch);
            w.push_chunk(INCR_MID);
            w.push_u64(d.delta);
            w.push_byte(b']');
        }
        w.push_byte(b']');
    }

    let mut lease = etp.acquire().await?.into_upstash()?;
    let cfg = lease.config().clone();
    let head_prefix = format!(
        "POST {}/pipeline HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nConnection: keep-alive\r\nContent-Length: ",
        cfg.base_path, cfg.host_header, cfg.token
    );
    let mut head_buf = Vec::with_capacity(head_prefix.len() + 24);
    {
        let mut hw = BakedWire::new(&mut head_buf);
        hw.push_chunk(head_prefix.as_bytes());
        hw.push_u64(body_buf.len() as u64);
        hw.push_chunk(b"\r\n\r\n");
    }

    let mut resp_buf = Vec::with_capacity(4096);
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let res: Result<Result<Vec<ReconciledClusterTotal>, EtpError>, _> =
            tokio::time::timeout(io_timeout, async {
                lease.write_all(&head_buf).await?;
                lease.write_all(&body_buf).await?;
                lease.flush().await?;
                let resp = read_http1_response(&mut lease, &mut resp_buf).await?;
                if !(200..300).contains(&resp.status) {
                    return Err(EtpError::Io(Error::other(format!(
                        "Upstash /pipeline HTTP {}: {}",
                        resp.status,
                        String::from_utf8_lossy(&resp.body)
                    ))));
                }
                let parsed: Vec<serde_json::Value> =
                    serde_json::from_slice(&resp.body).map_err(|e| {
                        EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("Upstash JSON parse failed: {e}"),
                        ))
                    })?;

                let mut out = Vec::with_capacity(deltas.len());
                for (i, d) in deltas.iter().enumerate() {
                    let incr_item = parsed.get(i * 2 + 1).ok_or_else(|| {
                        EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            "Upstash pipeline response truncated",
                        ))
                    })?;
                    if let Some(err) = incr_item.get("error").and_then(|v| v.as_str()) {
                        return Err(EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("Upstash INCRBY error: {err}"),
                        )));
                    }
                    let total = incr_item
                        .get("result")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| {
                            EtpError::Io(Error::new(
                                ErrorKind::InvalidData,
                                format!("Unexpected Upstash INCRBY result: {incr_item}"),
                            ))
                        })?;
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
                last_err = err;
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                return Err(last_err);
            }
            Err(_) => {
                lease.recreate_in_background();
                return Err(last_err);
            }
        }
    }

    Err(last_err)
}
