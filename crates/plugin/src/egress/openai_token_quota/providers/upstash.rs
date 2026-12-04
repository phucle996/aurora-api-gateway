use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::{EtpError, EtpInstance};

use super::{ProviderState, compute_lease_and_refund, read_http1_response};
use crate::wire_baked::BakedWire;

async fn post_upstash_pipeline(
    etp: &Arc<EtpInstance>,
    body: &[u8],
    req_buf: &mut Vec<u8>,
    resp_buf: &mut Vec<u8>,
    io_timeout: Duration,
) -> Result<Vec<serde_json::Value>, EtpError> {
    let mut lease = etp.acquire().await?.into_upstash()?;
    let cfg = lease.config().clone();
    {
        let mut rw = BakedWire::cleared(req_buf, 192 + body.len());
        rw.push_chunk(b"POST ");
        rw.push_chunk(cfg.base_path.as_bytes());
        rw.push_chunk(b"/pipeline HTTP/1.1\r\nHost: ");
        rw.push_chunk(cfg.host_header.as_bytes());
        rw.push_chunk(b"\r\nAuthorization: Bearer ");
        rw.push_chunk(cfg.token.as_bytes());
        rw.push_chunk(
            b"\r\nContent-Type: application/json\r\nConnection: keep-alive\r\nContent-Length: ",
        );
        rw.push_u64(body.len() as u64);
        rw.push_chunk(b"\r\n\r\n");
        rw.push_chunk(body);
    }

    let exchange = tokio::time::timeout(io_timeout, async {
        lease.write_all(req_buf).await?;
        lease.flush().await?;
        let resp = read_http1_response(&mut lease, resp_buf).await?;
        if resp.close {
            lease.recreate_in_background();
        }
        if !(200..300).contains(&resp.status) {
            return Err(EtpError::Io(Error::other(format!(
                "Upstash /pipeline HTTP {}: {}",
                resp.status,
                String::from_utf8_lossy(&resp.body)
            ))));
        }
        serde_json::from_slice::<Vec<serde_json::Value>>(&resp.body).map_err(|e| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Upstash JSON parse failed: {e}"),
            ))
        })
    })
    .await;

    match exchange {
        Ok(Ok(arr)) => Ok(arr),
        Ok(Err(err)) => {
            lease.recreate_in_background();
            Err(err)
        }
        Err(_) => {
            lease.recreate_in_background();
            Err(EtpError::Timeout {
                id: etp.id.clone(),
                timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
            })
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
    let mut body_buf = Vec::with_capacity(4 + batch.len() * 64);
    let mut batch_tail = Vec::with_capacity(24);
    {
        let mut tw = BakedWire::new(&mut batch_tail);
        tw.push_chunk(br#"","#);
        tw.push_i64(batch_i64);
        tw.push_byte(b']');
    }

    {
        let mut bw = BakedWire::cleared(&mut body_buf, 4 + batch.len() * 64);
        bw.push_byte(b'[');
        for (idx, (_, key)) in batch.iter().enumerate() {
            if idx > 0 {
                bw.push_byte(b',');
            }
            bw.push_chunk(br#"["DECRBY",""#);
            bw.push_json_escaped_str(key);
            bw.push_chunk(&batch_tail);
        }
        bw.push_byte(b']');
    }

    let parsed = post_upstash_pipeline(
        etp,
        &body_buf,
        &mut state.cmd_buf,
        &mut state.resp_buf,
        io_timeout,
    )
    .await?;

    if parsed.len() < batch.len() {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            format!(
                "Upstash pipeline truncated: expected {} replies, got {}",
                batch.len(),
                parsed.len()
            ),
        )));
    }

    let mut has_refunds = false;
    let mut updates = Vec::with_capacity(batch.len());
    {
        let mut rw = BakedWire::cleared(&mut body_buf, 128);
        rw.push_byte(b'[');
        for ((slot_idx, key), item) in batch.iter().zip(parsed.iter()) {
            if let Some(err) = item.get("error").and_then(|v| v.as_str()) {
                tracing::warn!(key = %key, error = %err, "Upstash DECRBY item error");
                updates.push((*slot_idx, 0));
                continue;
            }
            let Some(after) = item.get("result").and_then(|v| v.as_i64()) else {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("Unexpected Upstash DECRBY item: {item}"),
                )));
            };
            let (leased, refund) = compute_lease_and_refund(after, batch_i64);
            if refund > 0 {
                if has_refunds {
                    rw.push_byte(b',');
                }
                rw.push_chunk(br#"["INCRBY",""#);
                rw.push_json_escaped_str(key);
                rw.push_chunk(br#"","#);
                rw.push_i64(refund);
                rw.push_byte(b']');
                has_refunds = true;
            }
            updates.push((*slot_idx, leased));
        }
        rw.push_byte(b']');
    }

    if has_refunds
        && let Err(err) = post_upstash_pipeline(
            etp,
            &body_buf,
            &mut state.cmd_buf,
            &mut state.resp_buf,
            io_timeout,
        )
        .await
    {
        tracing::warn!(
            id = %etp.id,
            error = %err,
            "Failed to flush compensating Upstash INCRBY refunds"
        );
    }

    Ok(updates)
}
