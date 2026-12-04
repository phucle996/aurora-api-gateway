use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_etp::dynamodb::DynamoDbEtpConfig;
use aurora_etp::{EtpError, EtpInstance};
use ring::{digest, hmac};

use super::{FlushReport, ProviderState, read_http1_response};
use crate::wire_baked::{BakedWire, format_amz_timestamps_bytes, format_hex64, json_escape_bytes};

const DESCRIBE_BODY: &[u8] = br#"{"TableName":"aurora_api_metering"}"#;
const CREATE_BODY: &[u8] = br#"{"TableName":"aurora_api_metering","AttributeDefinitions":[{"AttributeName":"pk","AttributeType":"S"}],"KeySchema":[{"AttributeName":"pk","KeyType":"HASH"}],"BillingMode":"PAY_PER_REQUEST"}"#;

const DDB_UPDATE_PREFIX: &[u8] = br#"{"TableName":"aurora_api_metering","Key":{"pk":{"S":""#;
const DDB_UPDATE_MID: &[u8] = br##"","}},"UpdateExpression":"ADD #c :d SET #u = :u","ExpressionAttributeNames":{"#c":"consumed","#u":"updated_at"},"ExpressionAttributeValues":{":d":{"N":""##;
const DDB_UPDATE_U_PRE: &[u8] = br#"","},":u":{"N":""#;
const DDB_UPDATE_TAIL: &[u8] = br#""}},"ReturnValues":"UPDATED_NEW"}"#;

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
        self.cached_signing_key
            .as_ref()
            .expect("cached signing key populated")
    }

    fn write_signed_request(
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
        let payload_arr: [u8; 32] = payload_digest
            .as_ref()
            .try_into()
            .expect("sha256 digest is 32 bytes");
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
        let creq_arr: [u8; 32] = creq_digest
            .as_ref()
            .try_into()
            .expect("sha256 digest is 32 bytes");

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

        let sig_tag = hmac::sign(self.signing_key_for_date(&date_stamp), creq_buf);
        let sig_arr: [u8; 32] = sig_tag
            .as_ref()
            .try_into()
            .expect("hmac-sha256 tag is 32 bytes");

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

pub(crate) async fn ensure_table(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_dynamodb()?;
    let signer = state
        .ddb_signer
        .get_or_insert_with(|| DynamoDbSigV4Signer::new(lease.config().clone()));
    let now_unix = aurora_engine::clock::coarse_sec();
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);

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
        let (st, body) = read_http1_response(&mut lease, &mut state.read_buf).await?;
        if (200..300).contains(&st) {
            return Ok(());
        }
        let err_s = String::from_utf8_lossy(&body);
        if !err_s.contains("ResourceNotFoundException") {
            return Err(EtpError::Io(Error::other(format!(
                "DynamoDB DescribeTable HTTP {st}: {err_s}"
            ))));
        }

        lease.write_all(&create_req).await?;
        lease.flush().await?;
        let (cst, cbody) = read_http1_response(&mut lease, &mut state.read_buf).await?;
        let cerr = String::from_utf8_lossy(&cbody);
        if (200..300).contains(&cst) || cerr.contains("ResourceInUseException") {
            Ok(())
        } else {
            Err(EtpError::Io(Error::other(format!(
                "DynamoDB CreateTable HTTP {cst}: {cerr}"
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
                timeout_ms,
            })
        }
    }
}

pub(crate) async fn flush_deltas(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[(u64, i64)],
    state: &mut ProviderState,
    io_timeout: Duration,
) -> FlushReport {
    let now_unix = aurora_engine::clock::coarse_sec();
    let mut now_buf = [0u8; 24];
    let now_len = fast_write_u64_slice(&mut now_buf, now_unix);
    let now_bytes = &now_buf[..now_len];
    let escaped_prefix = json_escape_bytes(key_prefix);
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);

    let mut lease = match etp.acquire().await.and_then(|l| l.into_dynamodb()) {
        Ok(l) => l,
        Err(err) => return FlushReport::retry_all(deltas, err),
    };

    let signer = state
        .ddb_signer
        .get_or_insert_with(|| DynamoDbSigV4Signer::new(lease.config().clone()));

    let mut report = FlushReport::with_capacity(deltas.len());
    let mut body_buf = Vec::with_capacity(384);
    let mut creq_buf = Vec::with_capacity(320);

    for (idx, &(acc_hash, delta)) in deltas.iter().enumerate() {
        {
            let mut bw = BakedWire::cleared(&mut body_buf, 384);
            bw.push_chunk(DDB_UPDATE_PREFIX);
            bw.push_chunk(&escaped_prefix);
            bw.push_chunk(b":metering:");
            bw.push_u64(acc_hash);
            bw.push_chunk(DDB_UPDATE_MID);
            bw.push_i64(delta);
            bw.push_chunk(DDB_UPDATE_U_PRE);
            bw.push_chunk(now_bytes);
            bw.push_chunk(DDB_UPDATE_TAIL);
        }

        signer.write_signed_request(
            b"DynamoDB_20120810.UpdateItem",
            &body_buf,
            now_unix,
            &mut creq_buf,
            &mut state.cmd_buf,
        );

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
                    report.ambiguous.push((acc_hash, delta));
                    report.retryable.extend_from_slice(&deltas[idx + 1..]);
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
            report.retryable.extend_from_slice(&deltas[idx..]);
            report.error = pre_err.or(Some(EtpError::Timeout {
                id: etp.id.clone(),
                timeout_ms,
            }));
            return report;
        }

        let (status, resp_body) = match tokio::time::timeout(
            io_timeout,
            read_http1_response(&mut lease, &mut state.read_buf),
        )
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                lease.recreate_in_background();
                report.ambiguous.push((acc_hash, delta));
                report.retryable.extend_from_slice(&deltas[idx + 1..]);
                report.error = Some(err);
                return report;
            }
            Err(_) => {
                lease.recreate_in_background();
                report.ambiguous.push((acc_hash, delta));
                report.retryable.extend_from_slice(&deltas[idx + 1..]);
                report.error = Some(EtpError::Timeout {
                    id: etp.id.clone(),
                    timeout_ms,
                });
                return report;
            }
        };

        if !(200..300).contains(&status) {
            let err = EtpError::Io(Error::other(format!(
                "DynamoDB UpdateItem HTTP {status}: {}",
                String::from_utf8_lossy(&resp_body)
            )));
            if (400..500).contains(&status) {
                report.retryable.extend_from_slice(&deltas[idx..]);
            } else {
                report.ambiguous.push((acc_hash, delta));
                report.retryable.extend_from_slice(&deltas[idx + 1..]);
            }
            report.error = Some(err);
            return report;
        }

        let parsed: serde_json::Value = match serde_json::from_slice(&resp_body) {
            Ok(v) => v,
            Err(e) => {
                report.ambiguous.push((acc_hash, delta));
                report.retryable.extend_from_slice(&deltas[idx + 1..]);
                report.error = Some(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("DynamoDB invalid JSON response: {e}"),
                )));
                return report;
            }
        };

        let Some(consumed) = parsed
            .get("Attributes")
            .and_then(|a| a.get("consumed"))
            .and_then(|c| c.get("N"))
            .and_then(|n| n.as_str())
            .and_then(|s| s.parse::<i64>().ok())
        else {
            report.ambiguous.push((acc_hash, delta));
            if report.error.is_none() {
                report.error = Some(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "DynamoDB UpdateItem response missing Attributes.consumed.N",
                )));
            }
            continue;
        };

        report.committed.push((acc_hash, consumed));
    }

    report
}
