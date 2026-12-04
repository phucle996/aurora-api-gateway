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
const MAX_HTTP_BODY_BYTES: usize = 512 * 1024;
const MAX_HTTP_CHUNKED_WIRE_BYTES: usize = MAX_HTTP_HEADER_BYTES + MAX_HTTP_BODY_BYTES + 64 * 1024;

pub(crate) struct ProviderState {
    pub cmd_buf: Vec<u8>,
    pub read_buf: Vec<u8>,
    pub ddb_signer: Option<dynamodb::DynamoDbSigV4Signer>,
}

impl ProviderState {
    pub(crate) fn new() -> Self {
        Self {
            cmd_buf: Vec::with_capacity(8192),
            read_buf: Vec::with_capacity(8192),
            ddb_signer: None,
        }
    }
}

pub(crate) struct FlushReport {
    pub committed: Vec<(u64, i64)>,
    pub retryable: Vec<(u64, i64)>,
    pub ambiguous: Vec<(u64, i64)>,
    pub error: Option<EtpError>,
}

impl FlushReport {
    pub(crate) fn with_capacity(n: usize) -> Self {
        Self {
            committed: Vec::with_capacity(n),
            retryable: Vec::new(),
            ambiguous: Vec::new(),
            error: None,
        }
    }

    pub(crate) fn retry_all(deltas: &[(u64, i64)], err: EtpError) -> Self {
        Self {
            committed: Vec::new(),
            retryable: deltas.to_vec(),
            ambiguous: Vec::new(),
            error: Some(err),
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
            "Plugin '{}' (api_metering) requires a supported SoT ETP (redis, valkey, dragonfly, aws_elasticache, gcp_memorystore, upstash, postgres, mysql, dynamodb) for etp_id '{}', got '{}'",
            plugin_id,
            etp_id.unwrap_or(""),
            instance.kind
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
        _ => None,
    };
    from_etp.unwrap_or_else(|| fallback.to_string())
}

pub(crate) async fn ensure_schema(
    etp: &Arc<EtpInstance>,
    state: &mut ProviderState,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    match etp.kind {
        EtpKind::Postgres => postgres::ensure_table(etp, &mut state.read_buf, io_timeout).await,
        EtpKind::MySql => mysql::ensure_table(etp, &mut state.read_buf, io_timeout).await,
        EtpKind::DynamoDb => dynamodb::ensure_table(etp, state, io_timeout).await,
        _ => Ok(()),
    }
}

pub(crate) async fn flush_deltas(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[(u64, i64)],
    state: &mut ProviderState,
    io_timeout: Duration,
) -> FlushReport {
    if deltas.is_empty() {
        return FlushReport::with_capacity(0);
    }
    match etp.kind {
        EtpKind::Redis
        | EtpKind::Valkey
        | EtpKind::Dragonfly
        | EtpKind::AwsElastiCache
        | EtpKind::GcpMemorystore => {
            resp::flush_deltas(etp, key_prefix, deltas, state, io_timeout).await
        }
        EtpKind::Upstash => upstash::flush_deltas(etp, key_prefix, deltas, state, io_timeout).await,
        EtpKind::Postgres => {
            postgres::flush_deltas(etp, key_prefix, deltas, state, io_timeout).await
        }
        EtpKind::MySql => mysql::flush_deltas(etp, key_prefix, deltas, state, io_timeout).await,
        EtpKind::DynamoDb => {
            dynamodb::flush_deltas(etp, key_prefix, deltas, state, io_timeout).await
        }
        other => FlushReport::retry_all(
            deltas,
            EtpError::Config(format!("Unsupported ETP kind {other:?} for api_metering")),
        ),
    }
}

pub(crate) async fn read_http1_response(
    stream: &mut EtpStream,
    buf: &mut Vec<u8>,
) -> Result<(u16, Vec<u8>), EtpError> {
    buf.clear();
    let mut tmp = [0u8; 4096];

    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "HTTP/1.1 response headers exceeded 32 KiB",
            )));
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "HTTP/1.1 peer closed connection before headers completed",
            )));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut parsed = httparse::Response::new(&mut headers);
    let status = match parsed.parse(&buf[..header_end]) {
        Ok(httparse::Status::Complete(_)) => parsed.code.ok_or_else(|| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "HTTP/1.1 response missing status code",
            ))
        })?,
        _ => {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Malformed HTTP/1.1 response headers",
            )));
        }
    };

    let mut is_chunked = false;
    let mut content_len: Option<usize> = None;
    for h in parsed.headers.iter() {
        if h.name.eq_ignore_ascii_case("transfer-encoding") {
            if std::str::from_utf8(h.value)
                .is_ok_and(|v| v.to_ascii_lowercase().contains("chunked"))
            {
                is_chunked = true;
            }
        } else if h.name.eq_ignore_ascii_case("content-length") {
            let s = std::str::from_utf8(h.value).map_err(|_| {
                EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "Non-UTF8 Content-Length header",
                ))
            })?;
            let len = s.trim().parse::<usize>().map_err(|_| {
                EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("Invalid Content-Length header '{s}'"),
                ))
            })?;
            content_len = Some(len);
        }
    }

    if is_chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&buf[header_end..], MAX_HTTP_BODY_BYTES)? {
                return Ok((status, decoded));
            }
            if buf.len() >= MAX_HTTP_CHUNKED_WIRE_BYTES {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "HTTP/1.1 chunked response exceeded 512 KiB cap",
                )));
            }
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "HTTP/1.1 chunked response truncated at EOF",
                )));
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    let body_len = content_len.unwrap_or(0);
    if body_len > MAX_HTTP_BODY_BYTES {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            format!("HTTP/1.1 Content-Length {body_len} exceeded 512 KiB cap"),
        )));
    }
    let total_needed = header_end.saturating_add(body_len);
    while buf.len() < total_needed {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "HTTP/1.1 response body truncated before Content-Length",
            )));
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    Ok((status, buf[header_end..total_needed].to_vec()))
}

fn try_decode_chunked(data: &[u8], max_body_bytes: usize) -> Result<Option<Vec<u8>>, EtpError> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    loop {
        let Some(rel_crlf) = data[cursor..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_line = std::str::from_utf8(&data[cursor..cursor + rel_crlf]).map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Invalid HTTP chunk size UTF-8",
            ))
        })?;
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex, 16).map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Invalid HTTP hex chunk size '{hex}'"),
            ))
        })?;
        cursor += rel_crlf + 2;

        if chunk_len == 0 {
            let rem = &data[cursor..];
            if rem.starts_with(b"\r\n") || rem.windows(4).any(|w| w == b"\r\n\r\n") {
                return Ok(Some(out));
            }
            return Ok(None);
        }

        if out.len().saturating_add(chunk_len) > max_body_bytes {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Decoded HTTP chunked body exceeded 512 KiB cap",
            )));
        }
        if data.len().saturating_sub(cursor) < chunk_len.saturating_add(2) {
            return Ok(None);
        }
        if &data[cursor + chunk_len..cursor + chunk_len + 2] != b"\r\n" {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Missing CRLF after HTTP chunk payload",
            )));
        }
        out.extend_from_slice(&data[cursor..cursor + chunk_len]);
        cursor += chunk_len + 2;
    }
}
