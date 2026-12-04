pub mod clickhouse;
pub mod dynamodb;
pub mod elasticsearch;
pub mod memcached;
pub mod mysql;
pub mod nats;
pub mod postgres;
pub mod resp;
pub mod s3;
pub mod upstash;

use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpError, EtpInstance, EtpKind};
use ring::{digest, hmac};

use crate::error::PluginError;
use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::{BakedWire, format_amz_timestamps_bytes, format_hex64};

pub fn validate_etp_instance(instance: &EtpInstance) -> Result<(), PluginError> {
    match instance.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore
        | EtpKind::Upstash
        | EtpKind::Memcached
        | EtpKind::DynamoDb
        | EtpKind::Postgres
        | EtpKind::MySql
        | EtpKind::Nats
        | EtpKind::ClickHouse
        | EtpKind::Elasticsearch
        | EtpKind::S3 => Ok(()),
        other => Err(PluginError::Config(format!(
            "Plugin 'rate_limit' does not support ETP '{}' of non-SoT kind {:?}; \
             supported SoT ETPs: redis, valkey, dragonfly, aws_elasticache, gcp_memorystore, \
             upstash, memcached, dynamodb, postgres, mysql, nats, clickhouse, elasticsearch, s3",
            instance.id, other
        ))),
    }
}

pub fn resolve_key_prefix(etp: &EtpInstance, fallback: &str) -> String {
    let from_etp = match etp.kind {
        EtpKind::Redis => etp.redis_config().ok().and_then(|c| c.key_prefix.clone()),
        EtpKind::Valkey => etp.valkey_config().ok().and_then(|c| c.key_prefix.clone()),
        EtpKind::Dragonfly => etp
            .dragonfly_config()
            .ok()
            .and_then(|c| c.key_prefix.clone()),
        EtpKind::AwsElastiCache => etp
            .aws_elasticache_config()
            .ok()
            .and_then(|c| c.key_prefix.clone()),
        EtpKind::GcpMemorystore => etp
            .gcp_memorystore_config()
            .ok()
            .and_then(|c| c.key_prefix.clone()),
        EtpKind::Upstash => etp.upstash_config().ok().and_then(|c| c.key_prefix.clone()),
        EtpKind::Memcached => etp
            .memcached_config()
            .ok()
            .and_then(|c| c.key_prefix.clone()),
        _ => None,
    };
    from_etp.unwrap_or_else(|| fallback.to_string())
}

pub async fn ensure_schema(etp: &Arc<EtpInstance>, io_timeout: Duration) -> Result<(), EtpError> {
    match etp.kind {
        EtpKind::Postgres => postgres::ensure_table(etp, io_timeout).await,
        EtpKind::MySql => mysql::ensure_table(etp, io_timeout).await,
        EtpKind::DynamoDb => dynamodb::ensure_table(etp, io_timeout).await,
        EtpKind::ClickHouse => clickhouse::ensure_table(etp, io_timeout).await,
        _ => Ok(()),
    }
}

pub async fn probe_health(etp: &Arc<EtpInstance>, io_timeout: Duration) -> Result<(), EtpError> {
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);
    let lease = tokio::time::timeout(io_timeout, etp.acquire())
        .await
        .map_err(|_| EtpError::Timeout {
            id: etp.id.clone(),
            timeout_ms,
        })??;
    drop(lease);
    Ok(())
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
    match etp.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore
        | EtpKind::Dragonfly => resp::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await,
        EtpKind::Upstash => upstash::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await,
        EtpKind::Memcached => {
            memcached::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await
        }
        EtpKind::Nats => nats::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await,
        EtpKind::Postgres => {
            postgres::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await
        }
        EtpKind::MySql => mysql::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await,
        EtpKind::DynamoDb => {
            dynamodb::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await
        }
        EtpKind::ClickHouse => {
            clickhouse::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await
        }
        EtpKind::Elasticsearch => {
            elasticsearch::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await
        }
        EtpKind::S3 => s3::push_and_read_totals(etp, key_prefix, deltas, io_timeout).await,
        other => Err(EtpError::Config(format!(
            "Unsupported ETP kind {:?} for rate_limit",
            other
        ))),
    }
}

pub(crate) struct Http1Resp {
    pub status: u16,
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

pub(crate) async fn read_http1_response(
    stream: &mut EtpStream,
    buf: &mut Vec<u8>,
) -> Result<Http1Resp, EtpError> {
    buf.clear();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "HTTP SoT closed connection before headers completed",
            )));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 32 * 1024 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "HTTP SoT response headers exceeded 32 KiB",
            )));
        }
    };

    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut parsed = httparse::Response::new(&mut headers);
    let status = match parsed.parse(&buf[..header_end]) {
        Ok(httparse::Status::Complete(_)) => parsed.code.unwrap_or(500),
        _ => {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Malformed HTTP/1.1 response from SoT",
            )));
        }
    };

    let mut etag: Option<String> = None;
    let mut is_chunked = false;
    let mut content_len: usize = 0;
    for h in parsed.headers.iter() {
        if h.name.eq_ignore_ascii_case("etag") {
            if let Ok(v) = std::str::from_utf8(h.value) {
                etag = Some(v.trim().to_string());
            }
        } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
            if std::str::from_utf8(h.value)
                .is_ok_and(|v| v.to_ascii_lowercase().contains("chunked"))
            {
                is_chunked = true;
            }
        } else if h.name.eq_ignore_ascii_case("content-length")
            && let Ok(s) = std::str::from_utf8(h.value)
        {
            content_len = s.trim().parse::<usize>().unwrap_or(0);
        }
    }

    if is_chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&buf[header_end..])? {
                return Ok(Http1Resp {
                    status,
                    etag,
                    body: decoded,
                });
            }
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "HTTP SoT chunked stream ended prematurely",
                )));
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    while buf.len() < header_end + content_len {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    Ok(Http1Resp {
        status,
        etag,
        body: buf[header_end..(header_end + content_len).min(buf.len())].to_vec(),
    })
}

fn try_decode_chunked(data: &[u8]) -> Result<Option<Vec<u8>>, EtpError> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    loop {
        let Some(rel_crlf) = data[cursor..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_line = std::str::from_utf8(&data[cursor..cursor + rel_crlf]).map_err(|_| {
            EtpError::Io(Error::new(ErrorKind::InvalidData, "Invalid chunk size UTF-8"))
        })?;
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex, 16).map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Invalid hex chunk size '{hex}'"),
            ))
        })?;
        cursor += rel_crlf + 2;
        if chunk_len == 0 {
            if data[cursor..].len() < 2 {
                return Ok(None);
            }
            return Ok(Some(out));
        }
        if data[cursor..].len() < chunk_len + 2 {
            return Ok(None);
        }
        out.extend_from_slice(&data[cursor..cursor + chunk_len]);
        cursor += chunk_len + 2;
    }
}

pub(crate) struct SigV4Credentials<'a> {
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub session_token: Option<&'a str>,
    pub region: &'a str,
    pub host_header: &'a str,
    pub service: &'a [u8],
}

pub(crate) struct SigV4Signer<'a> {
    creds: SigV4Credentials<'a>,
    aws4_secret: Vec<u8>,
    cached_date: [u8; 8],
    cached_key: Option<hmac::Key>,
}

pub(crate) struct SigV4Request<'a> {
    pub method: &'a [u8],
    pub uri_path: &'a [u8],
    pub content_type: Option<&'a [u8]>,
    pub amz_target: Option<&'a [u8]>,
    pub if_match: Option<&'a str>,
    pub include_content_sha256: bool,
    pub body: &'a [u8],
    pub unix_secs: u64,
}

impl<'a> SigV4Signer<'a> {
    pub(crate) fn new(creds: SigV4Credentials<'a>) -> Self {
        let mut aws4_secret = Vec::with_capacity(4 + creds.secret_access_key.len());
        aws4_secret.extend_from_slice(b"AWS4");
        aws4_secret.extend_from_slice(creds.secret_access_key.as_bytes());
        Self {
            creds,
            aws4_secret,
            cached_date: [0u8; 8],
            cached_key: None,
        }
    }

    fn signing_key(&mut self, date_stamp: &[u8; 8]) -> &hmac::Key {
        if &self.cached_date != date_stamp || self.cached_key.is_none() {
            let k_secret = hmac::Key::new(hmac::HMAC_SHA256, &self.aws4_secret);
            let k_date = hmac::sign(&k_secret, date_stamp);
            let k_region = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, k_date.as_ref()),
                self.creds.region.as_bytes(),
            );
            let k_service = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, k_region.as_ref()),
                self.creds.service,
            );
            let k_signing = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, k_service.as_ref()),
                b"aws4_request",
            );
            self.cached_date = *date_stamp;
            self.cached_key = Some(hmac::Key::new(hmac::HMAC_SHA256, k_signing.as_ref()));
        }
        self.cached_key.as_ref().expect("signing key populated")
    }

    pub(crate) fn write_signed(
        &mut self,
        req: &SigV4Request<'_>,
        creq_buf: &mut Vec<u8>,
        out_buf: &mut Vec<u8>,
    ) {
        if self.creds.access_key_id.is_empty() || self.creds.secret_access_key.is_empty() {
            let mut rw = BakedWire::cleared(out_buf, 256 + req.body.len());
            rw.push_chunk(req.method);
            rw.push_byte(b' ');
            rw.push_chunk(req.uri_path);
            rw.push_chunk(b" HTTP/1.1\r\nHost: ");
            rw.push_chunk(self.creds.host_header.as_bytes());
            if let Some(ct) = req.content_type {
                rw.push_chunk(b"\r\nContent-Type: ");
                rw.push_chunk(ct);
            }
            if let Some(target) = req.amz_target {
                rw.push_chunk(b"\r\nX-Amz-Target: ");
                rw.push_chunk(target);
            }
            if let Some(etag) = req.if_match {
                rw.push_chunk(b"\r\nIf-Match: ");
                rw.push_chunk(etag.as_bytes());
            }
            rw.push_chunk(b"\r\nConnection: keep-alive\r\nContent-Length: ");
            rw.push_u64(req.body.len() as u64);
            rw.push_chunk(b"\r\n\r\n");
            rw.push_chunk(req.body);
            return;
        }

        let (date_stamp, amz_date) = format_amz_timestamps_bytes(req.unix_secs);
        let payload_digest = digest::digest(&digest::SHA256, req.body);
        let payload_arr: [u8; 32] = payload_digest.as_ref().try_into().expect("sha256 32B");
        let mut payload_hex = [0u8; 64];
        format_hex64(&payload_arr, &mut payload_hex);

        let mut signed_hdrs = Vec::with_capacity(96);
        {
            let mut cw = BakedWire::cleared(creq_buf, 320);
            cw.push_chunk(req.method);
            cw.push_byte(b'\n');
            cw.push_chunk(req.uri_path);
            cw.push_chunk(b"\n\n");

            if let Some(ct) = req.content_type {
                cw.push_chunk(b"content-type:");
                cw.push_chunk(ct);
                cw.push_byte(b'\n');
                signed_hdrs.extend_from_slice(b"content-type;");
            }
            cw.push_chunk(b"host:");
            cw.push_chunk(self.creds.host_header.as_bytes());
            cw.push_byte(b'\n');
            signed_hdrs.extend_from_slice(b"host");

            if req.include_content_sha256 {
                cw.push_chunk(b"x-amz-content-sha256:");
                cw.push_chunk(&payload_hex);
                cw.push_byte(b'\n');
                signed_hdrs.extend_from_slice(b";x-amz-content-sha256");
            }
            cw.push_chunk(b"x-amz-date:");
            cw.push_chunk(&amz_date);
            cw.push_byte(b'\n');
            signed_hdrs.extend_from_slice(b";x-amz-date");

            if let Some(sts) = self.creds.session_token {
                cw.push_chunk(b"x-amz-security-token:");
                cw.push_chunk(sts.as_bytes());
                cw.push_byte(b'\n');
                signed_hdrs.extend_from_slice(b";x-amz-security-token");
            }
            if let Some(target) = req.amz_target {
                cw.push_chunk(b"x-amz-target:");
                cw.push_chunk(target);
                cw.push_byte(b'\n');
                signed_hdrs.extend_from_slice(b";x-amz-target");
            }
            cw.push_byte(b'\n');
            cw.push_chunk(&signed_hdrs);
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
            sw.push_chunk(self.creds.region.as_bytes());
            sw.push_byte(b'/');
            sw.push_chunk(self.creds.service);
            sw.push_chunk(b"/aws4_request\n");
            sw.push_hex64(&creq_arr);
        }

        let sig_tag = hmac::sign(self.signing_key(&date_stamp), creq_buf);
        let sig_arr: [u8; 32] = sig_tag.as_ref().try_into().expect("hmac 32B");

        let mut rw = BakedWire::cleared(out_buf, 512 + req.body.len());
        rw.push_chunk(req.method);
        rw.push_byte(b' ');
        rw.push_chunk(req.uri_path);
        rw.push_chunk(b" HTTP/1.1\r\nHost: ");
        rw.push_chunk(self.creds.host_header.as_bytes());
        if let Some(ct) = req.content_type {
            rw.push_chunk(b"\r\nContent-Type: ");
            rw.push_chunk(ct);
        }
        if req.include_content_sha256 {
            rw.push_chunk(b"\r\nx-amz-content-sha256: ");
            rw.push_chunk(&payload_hex);
        }
        rw.push_chunk(b"\r\nx-amz-date: ");
        rw.push_chunk(&amz_date);
        if let Some(sts) = self.creds.session_token {
            rw.push_chunk(b"\r\nx-amz-security-token: ");
            rw.push_chunk(sts.as_bytes());
        }
        if let Some(target) = req.amz_target {
            rw.push_chunk(b"\r\nX-Amz-Target: ");
            rw.push_chunk(target);
        }
        if let Some(etag) = req.if_match {
            rw.push_chunk(b"\r\nIf-Match: ");
            rw.push_chunk(etag.as_bytes());
        }
        rw.push_chunk(b"\r\nAuthorization: AWS4-HMAC-SHA256 Credential=");
        rw.push_chunk(self.creds.access_key_id.as_bytes());
        rw.push_byte(b'/');
        rw.push_chunk(&date_stamp);
        rw.push_byte(b'/');
        rw.push_chunk(self.creds.region.as_bytes());
        rw.push_byte(b'/');
        rw.push_chunk(self.creds.service);
        rw.push_chunk(b"/aws4_request, SignedHeaders=");
        rw.push_chunk(&signed_hdrs);
        rw.push_chunk(b", Signature=");
        rw.push_hex64(&sig_arr);
        rw.push_chunk(b"\r\nConnection: keep-alive\r\nContent-Length: ");
        rw.push_u64(req.body.len() as u64);
        rw.push_chunk(b"\r\n\r\n");
        rw.push_chunk(req.body);
    }
}
