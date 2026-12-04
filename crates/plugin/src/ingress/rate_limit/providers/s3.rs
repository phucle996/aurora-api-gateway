use std::io::Error;
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::{EtpError, EtpInstance};

use super::{SigV4Credentials, SigV4Request, SigV4Signer, read_http1_response};
use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::BakedWire;

pub async fn push_and_read_totals(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[DirtyKeyDelta],
    io_timeout: Duration,
) -> Result<Vec<ReconciledClusterTotal>, EtpError> {
    if deltas.is_empty() {
        return Ok(Vec::new());
    }

    let safe_prefix: String = key_prefix
        .trim_matches('/')
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut lease = etp.acquire().await?.into_s3()?;
    let cfg = lease.config().clone();
    let uri_prefix: Vec<u8> = if cfg.force_path_style {
        if safe_prefix.is_empty() {
            format!("/{}/", cfg.bucket).into_bytes()
        } else {
            format!("/{}/{safe_prefix}/", cfg.bucket).into_bytes()
        }
    } else if safe_prefix.is_empty() {
        b"/".to_vec()
    } else {
        format!("/{safe_prefix}/").into_bytes()
    };

    let now_unix = aurora_engine::clock::coarse_sec();
    let mut signer = SigV4Signer::new(SigV4Credentials {
        access_key_id: &cfg.access_key_id,
        secret_access_key: &cfg.secret_access_key,
        session_token: cfg.session_token.as_deref(),
        region: &cfg.region,
        host_header: &cfg.host_header,
        service: b"s3",
    });
    let mut uri_buf = Vec::with_capacity(uri_prefix.len() + 48);
    let mut body_buf = Vec::with_capacity(64);
    let mut creq_buf = Vec::with_capacity(320);
    let mut req_buf = Vec::with_capacity(768);
    let mut resp_buf = Vec::with_capacity(4096);
    let mut out = Vec::with_capacity(deltas.len());
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let pending = &deltas[out.len()..];
        let res: Result<Result<(), EtpError>, _> = tokio::time::timeout(io_timeout, async {
            for d in pending {
                {
                    let mut uw = BakedWire::cleared(&mut uri_buf, uri_prefix.len() + 48);
                    uw.push_chunk(&uri_prefix);
                    uw.push_u64(u64::from(d.tier));
                    uw.push_byte(b'_');
                    uw.push_hex16(d.key_hash);
                    uw.push_byte(b'_');
                    uw.push_u64(d.window_epoch);
                    uw.push_chunk(b".json");
                }

                let mut written_total = None;
                for _ in 0..3 {
                    signer.write_signed(
                        &SigV4Request {
                            method: b"GET",
                            uri_path: &uri_buf,
                            content_type: None,
                            amz_target: None,
                            if_match: None,
                            include_content_sha256: true,
                            body: &[],
                            unix_secs: now_unix,
                        },
                        &mut creq_buf,
                        &mut req_buf,
                    );
                    lease.write_all(&req_buf).await?;
                    lease.flush().await?;
                    let get_resp = read_http1_response(&mut lease, &mut resp_buf).await?;

                    let existing = if get_resp.status == 200 {
                        serde_json::from_slice::<serde_json::Value>(&get_resp.body)
                            .ok()
                            .and_then(|v| v.get("cnt").and_then(|c| c.as_u64()))
                            .unwrap_or(0)
                    } else if get_resp.status == 404 {
                        0
                    } else {
                        return Err(EtpError::Io(Error::other(format!(
                            "S3 GET {} returned HTTP {}",
                            String::from_utf8_lossy(&uri_buf),
                            get_resp.status
                        ))));
                    };

                    let total = existing.saturating_add(d.delta);
                    {
                        let mut bw = BakedWire::cleared(&mut body_buf, 64);
                        bw.push_chunk(b"{\"cnt\":");
                        bw.push_u64(total);
                        bw.push_chunk(b",\"epoch\":");
                        bw.push_u64(d.window_epoch);
                        bw.push_byte(b'}');
                    }

                    signer.write_signed(
                        &SigV4Request {
                            method: b"PUT",
                            uri_path: &uri_buf,
                            content_type: None,
                            amz_target: None,
                            if_match: get_resp.etag.as_deref(),
                            include_content_sha256: true,
                            body: &body_buf,
                            unix_secs: now_unix,
                        },
                        &mut creq_buf,
                        &mut req_buf,
                    );
                    lease.write_all(&req_buf).await?;
                    lease.flush().await?;
                    let put_resp = read_http1_response(&mut lease, &mut resp_buf).await?;
                    if (200..300).contains(&put_resp.status) {
                        written_total = Some(total);
                        break;
                    }
                    if put_resp.status == 412 {
                        continue;
                    }
                    return Err(EtpError::Io(Error::other(format!(
                        "S3 PUT {} returned HTTP {}: {}",
                        String::from_utf8_lossy(&uri_buf),
                        put_resp.status,
                        String::from_utf8_lossy(&put_resp.body)
                    ))));
                }

                let Some(total) = written_total else {
                    return Err(EtpError::Io(Error::other(format!(
                        "S3 CAS conflict (412) persisted after retries for {}",
                        String::from_utf8_lossy(&uri_buf)
                    ))));
                };
                out.push(ReconciledClusterTotal {
                    key_hash: d.key_hash,
                    tier: d.tier,
                    pushed_delta: d.delta,
                    window_epoch: d.window_epoch,
                    cluster_total: total,
                });
            }
            Ok(())
        })
        .await;

        match res {
            Ok(Ok(())) => return Ok(out),
            Ok(Err(err)) => {
                last_err = err;
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                break;
            }
            Err(_) => {
                lease.recreate_in_background();
                break;
            }
        }
    }

    Err(last_err)
}
