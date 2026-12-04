use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::clock::coarse_sec;
use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_etp::dynamodb::DynamoDbEtpConfig;
use aurora_etp::{EtpError, EtpInstance};
use ring::{digest, hmac};

use super::{ProviderState, compute_lease_and_refund, read_http1_response};
use crate::wire_baked::{BakedWire, format_amz_timestamps_bytes, format_hex64};

const DESCRIBE_BODY: &[u8] = br#"{"TableName":"aurora_openai_token_quota"}"#;
const CREATE_BODY: &[u8] = br#"{"TableName":"aurora_openai_token_quota","AttributeDefinitions":[{"AttributeName":"pk","AttributeType":"S"}],"KeySchema":[{"AttributeName":"pk","KeyType":"HASH"}],"BillingMode":"PAY_PER_REQUEST"}"#;

const DDB_PK_PREFIX: &[u8] = br#"{"TableName":"aurora_openai_token_quota","Key":{"pk":{"S":""#;
const DDB_DECR_MID: &[u8] = br##""}},"UpdateExpression":"ADD #r :d SET #u = :u","ExpressionAttributeNames":{"#r":"remaining","#u":"updated_at"},"ExpressionAttributeValues":{":d":{"N":""##;
const DDB_REFUND_MID: &[u8] = br##""}},"UpdateExpression":"ADD #r :ref SET #u = :u","ExpressionAttributeNames":{"#r":"remaining","#u":"updated_at"},"ExpressionAttributeValues":{":ref":{"N":""##;
const DDB_U_SEP: &[u8] = br#""},":u":{"N":""#;
const DDB_DECR_TAIL: &[u8] = br#""}},"ReturnValues":"ALL_NEW"}"#;
const DDB_REFUND_TAIL: &[u8] = br#""}}}"#;

pub(crate) struct DynamoDbSigV4Signer {
    cfg: DynamoDbEtpConfig,
    aws4_secret: Vec<u8>,
    cached_date: [u8; 8],
    cached_signing_key: Option<hmac::Key>,
}

impl DynamoDbSigV4Signer {
    pub(crate) fn new(cfg: DynamoDbEtpConfig) -> Self {
        let mut aws4_secret = Vec::with_capacity(4 + cfg.secret_access_key.len());
        aws4_secret.extend_from_slice(b"AWS4");
        aws4_secret.extend_from_slice(cfg.secret_access_key.as_bytes());
        Self {
            cfg,
            aws4_secret,
            cached_date: [0u8; 8],
            cached_signing_key: None,
        }
    }

    fn signing_key_for_date(&mut self, date_yyyymmdd: &[u8; 8]) -> &hmac::Key {
        if &self.cached_date != date_yyyymmdd || self.cached_signing_key.is_none() {
            let k_secret = hmac::Key::new(hmac::HMAC_SHA256, &self.aws4_secret);
            let k_date = hmac::sign(&k_secret, date_yyyymmdd);
            let k_region = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, k_date.as_ref()),
                self.cfg.region.as_bytes(),
            );
            let k_service = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, k_region.as_ref()),
                b"dynamodb",
            );
            let k_signing = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, k_service.as_ref()),
                b"aws4_request",
            );
            self.cached_date = *date_yyyymmdd;
            self.cached_signing_key = Some(hmac::Key::new(hmac::HMAC_SHA256, k_signing.as_ref()));
        }
        self.cached_signing_key.as_ref().expect("signing key cached")
    }

    pub(crate) fn write_signed_request(
        &mut self,
        target: &[u8],
        body: &[u8],
        unix_secs: u64,
        creq_buf: &mut Vec<u8>,
        req_buf: &mut Vec<u8>,
    ) {
        if self.cfg.access_key_id.is_empty() || self.cfg.secret_access_key.is_empty() {
            let mut rw = BakedWire::cleared(req_buf, 256 + body.len());
            rw.push_chunk(b"POST / HTTP/1.1\r\nHost: ");
            rw.push_chunk(self.cfg.host_header.as_bytes());
            rw.push_chunk(b"\r\nContent-Type: application/x-amz-json-1.0\r\nX-Amz-Target: ");
            rw.push_chunk(target);
            rw.push_chunk(b"\r\nConnection: keep-alive\r\nContent-Length: ");
            rw.push_u64(body.len() as u64);
            rw.push_chunk(b"\r\n\r\n");
            rw.push_chunk(body);
            return;
        }

        let (date_stamp, amz_date) = format_amz_timestamps_bytes(unix_secs);
        let payload_digest = digest::digest(&digest::SHA256, body);
        let payload_arr: [u8; 32] = payload_digest.as_ref().try_into().expect("sha256 32B");
        let mut payload_hex = [0u8; 64];
        format_hex64(&payload_arr, &mut payload_hex);

        let signed_hdrs: &[u8] = if self.cfg.session_token.is_some() {
            b"content-type;host;x-amz-date;x-amz-security-token;x-amz-target"
        } else {
            b"content-type;host;x-amz-date;x-amz-target"
        };

        {
            let mut cw = BakedWire::cleared(creq_buf, 320);
            cw.push_chunk(b"POST\n/\n\ncontent-type:application/x-amz-json-1.0\nhost:");
            cw.push_chunk(self.cfg.host_header.as_bytes());
            cw.push_chunk(b"\nx-amz-date:");
            cw.push_chunk(&amz_date);
            if let Some(ref sts) = self.cfg.session_token {
                cw.push_chunk(b"\nx-amz-security-token:");
                cw.push_chunk(sts.as_bytes());
            }
            cw.push_chunk(b"\nx-amz-target:");
            cw.push_chunk(target);
            cw.push_chunk(b"\n\n");
            cw.push_chunk(signed_hdrs);
            cw.push_byte(b'\n');
            cw.push_chunk(&payload_hex);
        }
        let creq_digest = digest::digest(&digest::SHA256, creq_buf);
        let creq_arr: [u8; 32] = creq_digest.as_ref().try_into().expect("sha256 32B");

        {
            let mut sw = BakedWire::cleared(creq_buf, 160);
            sw.push_chunk(b"AWS4-HMAC-SHA256\n");
            sw.push_chunk(&amz_date);
            sw.push_byte(b'\n');
            sw.push_chunk(&date_stamp);
            sw.push_byte(b'/');
            sw.push_chunk(self.cfg.region.as_bytes());
            sw.push_chunk(b"/dynamodb/aws4_request\n");
            sw.push_hex64(&creq_arr);
        }

        let signing_key = self.signing_key_for_date(&date_stamp);
        let sig_tag = hmac::sign(signing_key, creq_buf);
        let sig_arr: [u8; 32] = sig_tag.as_ref().try_into().expect("hmac 32B");

        let mut rw = BakedWire::cleared(req_buf, 512 + body.len());
        rw.push_chunk(b"POST / HTTP/1.1\r\nHost: ");
        rw.push_chunk(self.cfg.host_header.as_bytes());
        rw.push_chunk(b"\r\nContent-Type: application/x-amz-json-1.0\r\nx-amz-date: ");
        rw.push_chunk(&amz_date);
        if let Some(ref sts) = self.cfg.session_token {
            rw.push_chunk(b"\r\nx-amz-security-token: ");
            rw.push_chunk(sts.as_bytes());
        }
        rw.push_chunk(b"\r\nx-amz-target: ");
        rw.push_chunk(target);
        rw.push_chunk(b"\r\nAuthorization: AWS4-HMAC-SHA256 Credential=");
        rw.push_chunk(self.cfg.access_key_id.as_bytes());
        rw.push_byte(b'/');
        rw.push_chunk(&date_stamp);
        rw.push_byte(b'/');
        rw.push_chunk(self.cfg.region.as_bytes());
        rw.push_chunk(b"/dynamodb/aws4_request, SignedHeaders=");
        rw.push_chunk(signed_hdrs);
        rw.push_chunk(b", Signature=");
        rw.push_hex64(&sig_arr);
        rw.push_chunk(b"\r\nConnection: keep-alive\r\nContent-Length: ");
        rw.push_u64(body.len() as u64);
        rw.push_chunk(b"\r\n\r\n");
        rw.push_chunk(body);
    }
}

fn build_decr_body(key: &str, batch_i64: i64, now_bytes: &[u8], out: &mut Vec<u8>) {
    let mut bw = BakedWire::cleared(out, 384);
    bw.push_chunk(DDB_PK_PREFIX);
    bw.push_json_escaped_str(key);
    bw.push_chunk(DDB_DECR_MID);
    bw.push_i64(-batch_i64);
    bw.push_chunk(DDB_U_SEP);
    bw.push_chunk(now_bytes);
    bw.push_chunk(DDB_DECR_TAIL);
}

fn build_refund_body(key: &str, refund: i64, now_bytes: &[u8], out: &mut Vec<u8>) {
    let mut bw = BakedWire::cleared(out, 384);
    bw.push_chunk(DDB_PK_PREFIX);
    bw.push_json_escaped_str(key);
    bw.push_chunk(DDB_REFUND_MID);
    bw.push_i64(refund);
    bw.push_chunk(DDB_U_SEP);
    bw.push_chunk(now_bytes);
    bw.push_chunk(DDB_REFUND_TAIL);
}

pub(crate) async fn ensure_table(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_dynamodb()?;
    let signer = state
        .ddb_signer
        .get_or_insert_with(|| DynamoDbSigV4Signer::new(lease.config().clone()));
    let now_unix = coarse_sec();
    let mut creq_buf = Vec::with_capacity(320);
    let mut desc_req = Vec::with_capacity(512);
    let mut create_req = Vec::with_capacity(768);
    signer.write_signed_request(
        b"DynamoDB_20120810.DescribeTable",
        DESCRIBE_BODY,
        now_unix,
        &mut creq_buf,
        &mut desc_req,
    );
    signer.write_signed_request(
        b"DynamoDB_20120810.CreateTable",
        CREATE_BODY,
        now_unix,
        &mut creq_buf,
        &mut create_req,
    );

    let res = tokio::time::timeout(io_timeout, async {
        lease.write_all(&desc_req).await?;
        lease.flush().await?;
        let resp = read_http1_response(&mut lease, &mut state.resp_buf).await?;
        if resp.close {
            lease.recreate_in_background();
        }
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

        if resp.close {
            lease.reconnect().await?;
        }
        lease.write_all(&create_req).await?;
        lease.flush().await?;
        let cresp = read_http1_response(&mut lease, &mut state.resp_buf).await?;
        if cresp.close {
            lease.recreate_in_background();
        }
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

pub(crate) async fn flush_batch(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    batch: &[(usize, String)],
    batch_i64: i64,
    io_timeout: Duration,
) -> Result<Vec<(usize, i64)>, EtpError> {
    let now_unix = coarse_sec();
    let mut now_buf = [0u8; 24];
    let now_len = fast_write_u64_slice(&mut now_buf, now_unix);
    let now_bytes = &now_buf[..now_len];

    let mut lease = etp.acquire().await?.into_dynamodb()?;
    let signer = state
        .ddb_signer
        .get_or_insert_with(|| DynamoDbSigV4Signer::new(lease.config().clone()));
    let mut body_buf = Vec::with_capacity(384);
    let mut creq_buf = Vec::with_capacity(320);

    let res = tokio::time::timeout(io_timeout, async {
        let mut out = Vec::with_capacity(batch.len());
        let mut needs_reconnect = false;

        for (slot_idx, key) in batch {
            if needs_reconnect {
                lease.reconnect().await?;
                needs_reconnect = false;
            }
            build_decr_body(key, batch_i64, now_bytes, &mut body_buf);
            signer.write_signed_request(
                b"DynamoDB_20120810.UpdateItem",
                &body_buf,
                now_unix,
                &mut creq_buf,
                &mut state.cmd_buf,
            );
            lease.write_all(&state.cmd_buf).await?;
            lease.flush().await?;
            let resp = read_http1_response(&mut lease, &mut state.resp_buf).await?;
            if resp.close {
                needs_reconnect = true;
            }
            if !(200..300).contains(&resp.status) {
                return Err(EtpError::Io(Error::other(format!(
                    "DynamoDB UpdateItem HTTP {}: {}",
                    resp.status,
                    String::from_utf8_lossy(&resp.body)
                ))));
            }
            let parsed: serde_json::Value = serde_json::from_slice(&resp.body).map_err(|e| {
                EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("DynamoDB invalid JSON: {e}"),
                ))
            })?;
            let after = parsed
                .get("Attributes")
                .and_then(|a| a.get("remaining"))
                .and_then(|c| c.get("N"))
                .and_then(|n| n.as_str())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(-batch_i64);

            let (leased, refund) = compute_lease_and_refund(after, batch_i64);
            if refund > 0 {
                if needs_reconnect {
                    lease.reconnect().await?;
                    needs_reconnect = false;
                }
                build_refund_body(key, refund, now_bytes, &mut body_buf);
                signer.write_signed_request(
                    b"DynamoDB_20120810.UpdateItem",
                    &body_buf,
                    now_unix,
                    &mut creq_buf,
                    &mut state.cmd_buf,
                );
                lease.write_all(&state.cmd_buf).await?;
                lease.flush().await?;
                let rresp = read_http1_response(&mut lease, &mut state.resp_buf).await?;
                if rresp.close {
                    needs_reconnect = true;
                }
                if !(200..300).contains(&rresp.status) {
                    tracing::warn!(
                        id = %etp.id,
                        key = %key,
                        status = rresp.status,
                        body = %String::from_utf8_lossy(&rresp.body),
                        "DynamoDB compensating refund failed"
                    );
                }
            }
            out.push((*slot_idx, leased));
        }

        if needs_reconnect {
            lease.recreate_in_background();
        }
        Ok::<Vec<(usize, i64)>, EtpError>(out)
    })
    .await;

    match res {
        Ok(Ok(vals)) => Ok(vals),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamodb_payload_valid_json() {
        let desc: serde_json::Value =
            serde_json::from_slice(DESCRIBE_BODY).expect("DescribeTable JSON valid");
        assert_eq!(desc["TableName"], "aurora_openai_token_quota");

        let create: serde_json::Value =
            serde_json::from_slice(CREATE_BODY).expect("CreateTable JSON valid");
        assert_eq!(create["TableName"], "aurora_openai_token_quota");

        let mut buf = Vec::new();
        build_decr_body("aurora:plugin:ai:t\"1\x1fu2", 50, b"1700000000", &mut buf);
        let decr_str = std::str::from_utf8(&buf).unwrap();
        let decr: serde_json::Value =
            serde_json::from_str(decr_str).expect("UpdateItem decr JSON valid");
        assert_eq!(decr["TableName"], "aurora_openai_token_quota");
        assert_eq!(decr["Key"]["pk"]["S"], "aurora:plugin:ai:t\"1\x1fu2");
        assert_eq!(decr["ExpressionAttributeValues"][":d"]["N"], "-50");
        assert_eq!(decr["ExpressionAttributeValues"][":u"]["N"], "1700000000");

        build_refund_body("aurora:plugin:ai:t1", 20, b"1700000000", &mut buf);
        let refund_str = std::str::from_utf8(&buf).unwrap();
        let refund: serde_json::Value =
            serde_json::from_str(refund_str).expect("UpdateItem refund JSON valid");
        assert_eq!(refund["ExpressionAttributeValues"][":ref"]["N"], "20");
    }
}
