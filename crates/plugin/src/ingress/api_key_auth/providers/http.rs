//! Shared HTTP/1.1 Keep-Alive Codec & AWS SigV4 Signer (`api_key_auth::providers::http`).
//!
//! ```text
//!   EtpStream (HTTP/1.1 keep-alive)
//!     ├─► read_http1_response(): header scan ("\r\n\r\n", <= 32 KiB)
//!     │     ├─► Transfer-Encoding: chunked ──► try_decode_chunked()
//!     │     ├─► Content-Length             ──► exact byte read
//!     │     └─► 204 / 304 / Connection: close ──► empty / EOF drain
//!     └─► sign_sigv4():
//!           date_short ("YYYYMMDD") + amz_date ("YYYYMMDDTHHMMSSZ")
//!           HMAC-SHA256 key chain ("AWS4"+secret -> date -> region -> service -> "aws4_request")
//! ```

use std::fmt::Write as _;
use std::io::{Error, ErrorKind};

use ring::digest::{SHA256, digest};
use ring::hmac;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use aurora_etp::EtpError;

use crate::wire_baked::{format_amz_timestamps_bytes, format_hex64};

const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;

/// Computes lowercase 64-byte SHA-256 hex digest string.
pub(crate) fn sha256_hex_string(bytes: &[u8]) -> String {
    let d = digest(&SHA256, bytes);
    let mut arr = [0u8; 32];
    arr.copy_from_slice(d.as_ref());
    let mut hex = [0u8; 64];
    format_hex64(&arr, &mut hex);
    String::from_utf8_lossy(&hex).into_owned()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, data).as_ref().to_vec()
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Computes AWS Signature Version 4 Authorization components (`amz_date`, `scope`, `signature`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sign_sigv4(
    service: &str,
    method: &str,
    uri_path: &str,
    canonical_headers: &str,
    signed_headers: &str,
    payload_sha256_hex: &str,
    region: &str,
    secret_access_key: &str,
    epoch_sec: u64,
) -> (String, String, String) {
    let (date_b, full_b) = format_amz_timestamps_bytes(epoch_sec);
    let date_short = String::from_utf8_lossy(&date_b).into_owned();
    let amz_date = String::from_utf8_lossy(&full_b).into_owned();

    let canonical_request = format!(
        "{method}\n{uri_path}\n\n{canonical_headers}\n{signed_headers}\n{payload_sha256_hex}"
    );
    let scope = format!("{date_short}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex_string(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{secret_access_key}").as_bytes(),
        date_short.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_sign = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex_lower(&hmac_sha256(&k_sign, string_to_sign.as_bytes()));

    (amz_date, scope, signature)
}

/// Sends an HTTP/1.1 request and reads the status code, keep-alive viability, and response body.
pub(crate) async fn send_and_read_http1<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_bytes: &[u8],
) -> Result<(u16, bool, Vec<u8>), EtpError> {
    stream.write_all(req_bytes).await?;
    stream.flush().await?;
    read_http1_response(stream).await
}

/// Reads an HTTP/1.1 response from `stream` cleanly preserving keep-alive alignment.
pub(crate) async fn read_http1_response<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(u16, bool, Vec<u8>), EtpError> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "HTTP ETP peer closed before headers",
            )));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "HTTP ETP response headers exceeded 32 KiB",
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
                "Malformed HTTP/1.1 status line from ETP",
            )));
        }
    };

    let mut is_chunked = false;
    let mut content_len: Option<usize> = None;
    let mut conn_close = parsed.version == Some(0);

    for h in parsed.headers.iter() {
        if h.name.eq_ignore_ascii_case("transfer-encoding")
            && std::str::from_utf8(h.value)
                .is_ok_and(|v| v.to_ascii_lowercase().contains("chunked"))
        {
            is_chunked = true;
        } else if h.name.eq_ignore_ascii_case("content-length") {
            content_len = std::str::from_utf8(h.value)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok());
        } else if h.name.eq_ignore_ascii_case("connection")
            && std::str::from_utf8(h.value).is_ok_and(|v| v.to_ascii_lowercase().contains("close"))
        {
            conn_close = true;
        }
    }

    if status == 204 || status == 304 {
        return Ok((status, !conn_close, Vec::new()));
    }

    if is_chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&buf[header_end..])? {
                return Ok((status, !conn_close, decoded));
            }
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "HTTP chunked body truncated",
                )));
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > MAX_HTTP_HEADER_BYTES + MAX_HTTP_BODY_BYTES {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "HTTP chunked body exceeded 1 MiB limit",
                )));
            }
        }
    }

    if let Some(len) = content_len {
        if len > MAX_HTTP_BODY_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "HTTP Content-Length exceeded 1 MiB limit",
            )));
        }
        while buf.len() < header_end + len {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "HTTP Content-Length body truncated",
                )));
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body = buf[header_end..header_end + len].to_vec();
        return Ok((status, !conn_close, body));
    }

    // No Content-Length and not chunked: drain until EOF; connection cannot be reused.
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_HTTP_HEADER_BYTES + MAX_HTTP_BODY_BYTES {
            break;
        }
    }
    Ok((status, false, buf[header_end..].to_vec()))
}

fn try_decode_chunked(data: &[u8]) -> Result<Option<Vec<u8>>, EtpError> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    loop {
        let Some(rel_crlf) = data[cursor..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_line = std::str::from_utf8(&data[cursor..cursor + rel_crlf]).map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Invalid HTTP chunk size encoding",
            ))
        })?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16).map_err(|_| {
            EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Invalid chunk hex size '{hex_part}'"),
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

/// Percent-encodes ASCII path segments safely for REST GET lookups (Upstash, Vault, S3).
pub(crate) fn url_encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Joins optional ETP prefix with plugin key prefix and 64-char SHA-256 hex digest cleanly.
pub(crate) fn build_kv_full_key(
    etp_prefix: Option<&str>,
    plugin_prefix: &str,
    key_hex: &[u8; 64],
    sep: char,
) -> String {
    let hex_str = std::str::from_utf8(key_hex).unwrap_or("");
    let p_trim = plugin_prefix.trim_matches(sep);
    match etp_prefix
        .map(|s| s.trim_matches(sep))
        .filter(|s| !s.is_empty())
    {
        Some(ep) if p_trim.is_empty() => format!("{ep}{sep}{hex_str}"),
        Some(ep) => format!("{ep}{sep}{p_trim}{sep}{hex_str}"),
        None if p_trim.is_empty() => hex_str.to_string(),
        None => format!("{p_trim}{sep}{hex_str}"),
    }
}
