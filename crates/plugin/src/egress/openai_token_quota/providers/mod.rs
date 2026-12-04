pub mod dynamodb;
pub mod mysql;
pub mod postgres;
pub mod resp;
pub mod upstash;

use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpError, EtpInstance, EtpKind};

use crate::error::PluginError;

const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;

pub(crate) struct ProviderState {
    pub cmd_buf: Vec<u8>,
    pub resp_buf: Vec<u8>,
    pub ddb_signer: Option<dynamodb::DynamoDbSigV4Signer>,
}

impl ProviderState {
    pub(crate) fn new(_etp: &EtpInstance) -> Self {
        Self {
            cmd_buf: Vec::with_capacity(2048),
            resp_buf: Vec::with_capacity(4096),
            ddb_signer: None,
        }
    }
}

pub fn validate_etp_instance(
    plugin_id: &str,
    etp_id: Option<&str>,
    instance: &EtpInstance,
) -> Result<(), PluginError> {
    match instance.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore
        | EtpKind::Upstash
        | EtpKind::Postgres
        | EtpKind::MySql
        | EtpKind::DynamoDb => Ok(()),
        _ => Err(PluginError::Config(format!(
            "Plugin '{}' (openai_token_quota) requires a supported SoT ETP \
             (redis, valkey, dragonfly, aws_elasticache, gcp_memorystore, upstash, postgres, mysql, dynamodb) \
             for etp_id '{}', got '{}'",
            plugin_id,
            etp_id.unwrap_or(""),
            instance.kind
        ))),
    }
}

pub(crate) fn resolve_key_prefix(etp: &EtpInstance) -> String {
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
        _ => None,
    };
    from_etp.unwrap_or_default()
}

#[inline(always)]
pub(crate) fn compute_lease_and_refund(after: i64, batch_i64: i64) -> (i64, i64) {
    if after >= 0 {
        (batch_i64, 0)
    } else {
        let prev = after.saturating_add(batch_i64);
        if prev > 0 {
            let leased = prev.min(batch_i64);
            (leased, batch_i64 - leased)
        } else {
            (0, batch_i64)
        }
    }
}

pub(crate) async fn ensure_schema(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    match etp.kind {
        EtpKind::Postgres => postgres::ensure_table(etp, io_timeout).await,
        EtpKind::MySql => mysql::ensure_table(etp, io_timeout).await,
        EtpKind::DynamoDb => dynamodb::ensure_table(etp, state, io_timeout).await,
        _ => Ok(()),
    }
}

pub(crate) async fn flush_batch(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    batch: &[(usize, String)],
    batch_i64: i64,
    io_timeout: Duration,
) -> Result<Vec<(usize, i64)>, EtpError> {
    if batch.is_empty() {
        return Ok(Vec::new());
    }
    match etp.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore => resp::flush_batch(etp, state, batch, batch_i64, io_timeout).await,
        EtpKind::Upstash => upstash::flush_batch(etp, state, batch, batch_i64, io_timeout).await,
        EtpKind::Postgres => postgres::flush_batch(etp, batch, batch_i64, io_timeout).await,
        EtpKind::MySql => mysql::flush_batch(etp, batch, batch_i64, io_timeout).await,
        EtpKind::DynamoDb => dynamodb::flush_batch(etp, state, batch, batch_i64, io_timeout).await,
        other => Err(EtpError::Config(format!(
            "Unsupported ETP kind '{}' for openai_token_quota ETP '{}'",
            other, etp.id
        ))),
    }
}

pub(crate) struct Http1Resp {
    pub status: u16,
    pub body: Vec<u8>,
    pub close: bool,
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
        if buf.len() > MAX_HTTP_HEADER_BYTES {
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

    let mut is_chunked = false;
    let mut content_len: usize = 0;
    let mut close = parsed.version == Some(0);
    for h in parsed.headers.iter() {
        if h.name.eq_ignore_ascii_case("transfer-encoding") {
            if std::str::from_utf8(h.value)
                .is_ok_and(|v| v.to_ascii_lowercase().contains("chunked"))
            {
                is_chunked = true;
            }
        } else if h.name.eq_ignore_ascii_case("content-length") {
            if let Ok(s) = std::str::from_utf8(h.value) {
                content_len = s.trim().parse::<usize>().map_err(|_| {
                    EtpError::Io(Error::new(
                        ErrorKind::InvalidData,
                        "Invalid HTTP Content-Length",
                    ))
                })?;
            }
        } else if h.name.eq_ignore_ascii_case("connection")
            && let Ok(s) = std::str::from_utf8(h.value)
            && s.split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("close"))
        {
            close = true;
        }
    }

    if is_chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&buf[header_end..], MAX_HTTP_BODY_BYTES)? {
                return Ok(Http1Resp {
                    status,
                    body: decoded,
                    close,
                });
            }
            if buf.len() > header_end + MAX_HTTP_BODY_BYTES + 65_536 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "HTTP SoT chunked response exceeded body limit",
                )));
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

    if content_len > MAX_HTTP_BODY_BYTES {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            "HTTP SoT Content-Length exceeded body limit",
        )));
    }

    let total_needed = header_end + content_len;
    while buf.len() < total_needed {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "HTTP SoT closed connection before body completed",
            )));
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    Ok(Http1Resp {
        status,
        body: buf[header_end..total_needed].to_vec(),
        close,
    })
}

fn try_decode_chunked(data: &[u8], max_body: usize) -> Result<Option<Vec<u8>>, EtpError> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    loop {
        let Some(rel_crlf) = data[cursor..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_line = std::str::from_utf8(&data[cursor..cursor + rel_crlf]).map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Invalid chunk size UTF-8",
            ))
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
            if data.len() < cursor + 2 {
                return Ok(None);
            }
            return Ok(Some(out));
        }
        if out.len().saturating_add(chunk_len) > max_body {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Decoded HTTP chunked body exceeded limit",
            )));
        }
        let Some(next_cursor) = cursor.checked_add(chunk_len).and_then(|c| c.checked_add(2)) else {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Chunk length overflow",
            )));
        };
        if data.len() < next_cursor {
            return Ok(None);
        }
        out.extend_from_slice(&data[cursor..cursor + chunk_len]);
        cursor = next_cursor;
    }
}
