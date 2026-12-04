use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::{EtpError, EtpInstance};
use tokio::task::JoinSet;

use super::{SigV4Credentials, SigV4Request, SigV4Signer, read_http1_response};
use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::{BakedWire, json_escape_bytes};

const DESCRIBE_BODY: &[u8] = b"{\"TableName\":\"velda_rate_limit\"}";
const CREATE_BODY: &[u8] = b"{\"TableName\":\"velda_rate_limit\",\"AttributeDefinitions\":[{\"AttributeName\":\"pk\",\"AttributeType\":\"S\"}],\"KeySchema\":[{\"AttributeName\":\"pk\",\"KeyType\":\"HASH\"}],\"BillingMode\":\"PAY_PER_REQUEST\"}";

const CHUNK_0: &[u8] = b"{\"TableName\":\"velda_rate_limit\",\"Key\":{\"pk\":{\"S\":\"";
const CHUNK_1: &[u8] = b"\"}},\"UpdateExpression\":\"ADD #c :d SET #ttl = if_not_exists(#ttl, :t)\",\"ExpressionAttributeNames\":{\"#c\":\"cnt\",\"#ttl\":\"ttl\"},\"ExpressionAttributeValues\":{\":d\":{\"N\":\"";
const CHUNK_2: &[u8] = b"\"},\":t\":{\"N\":\"";
const CHUNK_3: &[u8] = b"\"}},\"ReturnValues\":\"UPDATED_NEW\"}";

pub async fn ensure_table(etp: &Arc<EtpInstance>, io_timeout: Duration) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_dynamodb()?;
    let cfg = lease.config().clone();
    let now_unix = aurora_engine::clock::coarse_sec();
    let mut signer = SigV4Signer::new(SigV4Credentials {
        access_key_id: &cfg.access_key_id,
        secret_access_key: &cfg.secret_access_key,
        session_token: cfg.session_token.as_deref(),
        region: &cfg.region,
        host_header: &cfg.host_header,
        service: b"dynamodb",
    });

    let mut creq_buf = Vec::with_capacity(320);
    let mut desc_req = Vec::with_capacity(512);
    let mut create_req = Vec::with_capacity(768);
    signer.write_signed(
        &SigV4Request {
            method: b"POST",
            uri_path: b"/",
            content_type: Some(b"application/x-amz-json-1.0"),
            amz_target: Some(b"DynamoDB_20120810.DescribeTable"),
            if_match: None,
            include_content_sha256: false,
            body: DESCRIBE_BODY,
            unix_secs: now_unix,
        },
        &mut creq_buf,
        &mut desc_req,
    );
    signer.write_signed(
        &SigV4Request {
            method: b"POST",
            uri_path: b"/",
            content_type: Some(b"application/x-amz-json-1.0"),
            amz_target: Some(b"DynamoDB_20120810.CreateTable"),
            if_match: None,
            include_content_sha256: false,
            body: CREATE_BODY,
            unix_secs: now_unix,
        },
        &mut creq_buf,
        &mut create_req,
    );

    let mut resp_buf = Vec::with_capacity(2048);
    let res = tokio::time::timeout(io_timeout, async {
        lease.write_all(&desc_req).await?;
        lease.flush().await?;
        let resp = read_http1_response(&mut lease, &mut resp_buf).await?;
        if (200..300).contains(&resp.status) {
            return Ok(());
        }
        let err_s = String::from_utf8_lossy(&resp.body);
        if !err_s.contains("ResourceNotFoundException") {
            return Err(EtpError::Io(Error::other(format!(
                "DynamoDB DescribeTable HTTP {}: {err_s}",
                resp.status
            ))));
        }

        lease.write_all(&create_req).await?;
        lease.flush().await?;
        let cresp = read_http1_response(&mut lease, &mut resp_buf).await?;
        let cerr = String::from_utf8_lossy(&cresp.body);
        if (200..300).contains(&cresp.status) || cerr.contains("ResourceInUseException") {
            Ok(())
        } else {
            Err(EtpError::Io(Error::other(format!(
                "DynamoDB CreateTable HTTP {}: {cerr}",
                cresp.status
            ))))
        }
    })
    .await;

    match res {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            lease.recreate_in_background();
            Err(e)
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

struct ChunkCtx {
    etp: Arc<EtpInstance>,
    escaped_prefix: Arc<Vec<u8>>,
    ttl_epoch: u64,
    now_unix: u64,
    base_idx: usize,
    io_timeout: Duration,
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

    let escaped_prefix = Arc::new(json_escape_bytes(key_prefix));
    let now_unix = aurora_engine::clock::coarse_sec();
    let ttl_epoch = now_unix + 300;
    let concurrency = etp.pool.pool_size.clamp(1, 8).min(deltas.len());
    let chunk_size = deltas.len().div_ceil(concurrency);

    let mut set = JoinSet::new();
    for (chunk_idx, chunk) in deltas.chunks(chunk_size).enumerate() {
        let ctx = ChunkCtx {
            etp: Arc::clone(etp),
            escaped_prefix: Arc::clone(&escaped_prefix),
            ttl_epoch,
            now_unix,
            base_idx: chunk_idx * chunk_size,
            io_timeout,
        };
        let sub_deltas = chunk.to_vec();
        set.spawn(async move { push_chunk(ctx, &sub_deltas).await });
    }

    let mut ordered: Vec<Option<ReconciledClusterTotal>> = vec![None; deltas.len()];
    while let Some(joined) = set.join_next().await {
        let pairs = joined
            .map_err(|e| EtpError::Io(Error::other(format!("DynamoDB sync worker panicked: {e}"))))??;
        for (idx, item) in pairs {
            ordered[idx] = Some(item);
        }
    }
    Ok(ordered.into_iter().flatten().collect())
}

async fn push_chunk(
    ctx: ChunkCtx,
    deltas: &[DirtyKeyDelta],
) -> Result<Vec<(usize, ReconciledClusterTotal)>, EtpError> {
    let mut lease = ctx.etp.acquire().await?.into_dynamodb()?;
    let cfg = lease.config().clone();
    let mut signer = SigV4Signer::new(SigV4Credentials {
        access_key_id: &cfg.access_key_id,
        secret_access_key: &cfg.secret_access_key,
        session_token: cfg.session_token.as_deref(),
        region: &cfg.region,
        host_header: &cfg.host_header,
        service: b"dynamodb",
    });
    let mut body_buf = Vec::with_capacity(384);
    let mut creq_buf = Vec::with_capacity(320);
    let mut req_buf = Vec::with_capacity(1024);
    let mut resp_buf = Vec::with_capacity(2048);
    let mut out = Vec::with_capacity(deltas.len());
    let mut last_err = EtpError::Timeout {
        id: ctx.etp.id.clone(),
        timeout_ms: u64::try_from(ctx.io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let done = out.len();
        let pending = &deltas[done..];
        let res: Result<Result<(), EtpError>, _> = tokio::time::timeout(ctx.io_timeout, async {
            for (rel_i, d) in pending.iter().enumerate() {
                {
                    let mut bw = BakedWire::cleared(&mut body_buf, 384);
                    bw.push_chunk(CHUNK_0);
                    bw.push_chunk(&ctx.escaped_prefix);
                    bw.push_u64(u64::from(d.tier));
                    bw.push_byte(b':');
                    bw.push_hex16(d.key_hash);
                    bw.push_byte(b':');
                    bw.push_u64(d.window_epoch);
                    bw.push_chunk(CHUNK_1);
                    bw.push_u64(d.delta);
                    bw.push_chunk(CHUNK_2);
                    bw.push_u64(ctx.ttl_epoch);
                    bw.push_chunk(CHUNK_3);
                }

                signer.write_signed(
                    &SigV4Request {
                        method: b"POST",
                        uri_path: b"/",
                        content_type: Some(b"application/x-amz-json-1.0"),
                        amz_target: Some(b"DynamoDB_20120810.UpdateItem"),
                        if_match: None,
                        include_content_sha256: false,
                        body: &body_buf,
                        unix_secs: ctx.now_unix,
                    },
                    &mut creq_buf,
                    &mut req_buf,
                );
                lease.write_all(&req_buf).await?;
                lease.flush().await?;

                let resp = read_http1_response(&mut lease, &mut resp_buf).await?;
                if !(200..300).contains(&resp.status) {
                    return Err(EtpError::Io(Error::other(format!(
                        "DynamoDB UpdateItem HTTP {}: {}",
                        resp.status,
                        String::from_utf8_lossy(&resp.body)
                    ))));
                }
                let parsed: serde_json::Value =
                    serde_json::from_slice(&resp.body).map_err(|e| {
                        EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            format!("DynamoDB invalid JSON response: {e}"),
                        ))
                    })?;
                let total = parsed
                    .get("Attributes")
                    .and_then(|a| a.get("cnt"))
                    .and_then(|c| c.get("N"))
                    .and_then(|n| n.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(d.delta);

                out.push((
                    ctx.base_idx + done + rel_i,
                    ReconciledClusterTotal {
                        key_hash: d.key_hash,
                        tier: d.tier,
                        pushed_delta: d.delta,
                        window_epoch: d.window_epoch,
                        cluster_total: total,
                    },
                ));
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
