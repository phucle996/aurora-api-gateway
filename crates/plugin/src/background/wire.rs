use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::time::Duration;

use aurora_engine::lut::decimal::DIGIT_PAIRS;
use aurora_observability::telemetry::TelemetryRecord;
use base64::Engine as _;
use bytes::{BufMut, Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::PluginError;

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

pub(super) enum Http1Outcome {
    Response { status: u16, close_after: bool },
    RetryableIo(io::Error),
    Protocol(String),
    Timeout,
}

pub(super) enum GrpcOutcome {
    Ok,
    Transport(String),
    Rejected { http_status_5xx: bool, msg: String },
    Timeout,
}

pub(super) fn validate_http_header_pair(
    key: &str,
    val: &str,
    ctx: &str,
) -> Result<(), PluginError> {
    if key.is_empty()
        || key.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0' | b':'))
        || val.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
    {
        return Err(PluginError::Config(format!(
            "{ctx} header '{key}' contains forbidden control characters or ':'"
        )));
    }
    Ok(())
}

pub(super) fn encode_basic_auth(raw: &str) -> Cow<'_, str> {
    if raw.contains(':') {
        Cow::Owned(base64::engine::general_purpose::STANDARD.encode(raw.as_bytes()))
    } else {
        Cow::Borrowed(raw)
    }
}

pub(super) async fn exchange_http1<S, F>(
    stream: &mut S,
    head: &[u8],
    body: &[u8],
    resp_buf: &mut Vec<u8>,
    timeout: Duration,
    ctx: &str,
    mut on_body: F,
) -> Http1Outcome
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(u16, &[u8]),
{
    let res: Result<Result<(u16, bool), io::Error>, _> = tokio::time::timeout(timeout, async {
        stream.write_all(head).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await?;

        resp_buf.clear();
        let mut tmp = [0u8; 4096];
        let (status, hdr_len, content_length, chunked, connection_close) = loop {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    format!("{ctx} closed before HTTP response headers"),
                ));
            }
            if let Some(chunk) = tmp.get(..n) {
                resp_buf.extend_from_slice(chunk);
            }
            if resp_buf.len() > 32 * 1024 {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("{ctx} HTTP response headers > 32 KiB"),
                ));
            }

            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut resp = httparse::Response::new(&mut headers);
            match resp.parse(resp_buf) {
                Ok(httparse::Status::Complete(hdr_len)) => {
                    let code = resp.code.ok_or_else(|| {
                        io::Error::new(ErrorKind::InvalidData, "Missing HTTP status")
                    })?;
                    let mut cl: Option<usize> = None;
                    let mut is_chunked = false;
                    let mut is_close = false;
                    for h in resp.headers.iter() {
                        if h.name.eq_ignore_ascii_case("content-length") {
                            cl = std::str::from_utf8(h.value)
                                .ok()
                                .and_then(|s| s.trim().parse().ok());
                        } else if h.name.eq_ignore_ascii_case("transfer-encoding")
                            && h.value.windows(7).any(|w| w.eq_ignore_ascii_case(b"chunked"))
                        {
                            is_chunked = true;
                        } else if h.name.eq_ignore_ascii_case("connection")
                            && std::str::from_utf8(h.value)
                                .is_ok_and(|s| s.trim().eq_ignore_ascii_case("close"))
                        {
                            is_close = true;
                        }
                    }
                    break (code, hdr_len, cl, is_chunked, is_close);
                }
                Ok(httparse::Status::Partial) => continue,
                Err(err) => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("Invalid {ctx} HTTP response: {err}"),
                    ));
                }
            }
        };

        let mut close_after = connection_close;
        if chunked {
            let mut pos = hdr_len;
            loop {
                let crlf_rel = read_until_crlf(stream, resp_buf, pos, &mut tmp, "Chunk size line").await?;
                let size_slice = pos
                    .checked_add(crlf_rel)
                    .and_then(|end| resp_buf.get(pos..end))
                    .ok_or_else(|| {
                        io::Error::new(ErrorKind::InvalidData, "Invalid chunk size range")
                    })?;
                let size_line = std::str::from_utf8(size_slice).map_err(|_| {
                    io::Error::new(ErrorKind::InvalidData, "Invalid UTF-8 chunk size")
                })?;
                let hex_part = size_line.split(';').next().unwrap_or("").trim();
                let chunk_size = usize::from_str_radix(hex_part, 16).map_err(|_| {
                    io::Error::new(ErrorKind::InvalidData, format!("Bad chunk size '{size_line}'"))
                })?;
                pos += crlf_rel + 2;

                if chunk_size == 0 {
                    loop {
                        let trailer_rel =
                            read_until_crlf(stream, resp_buf, pos, &mut tmp, "Chunk trailer").await?;
                        pos += trailer_rel + 2;
                        if trailer_rel == 0 {
                            break;
                        }
                    }
                    break;
                }

                let need = chunk_size
                    .checked_add(2)
                    .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "Chunk size overflow"))?;
                let avail = resp_buf.len().saturating_sub(pos);
                if avail >= need {
                    if let Some(chunk_body) = pos
                        .checked_add(chunk_size)
                        .and_then(|end| resp_buf.get(pos..end))
                    {
                        on_body(status, chunk_body);
                    }
                    pos += need;
                    if pos >= resp_buf.len() {
                        resp_buf.clear();
                        pos = 0;
                    } else if pos > 4096 {
                        let tail_len = resp_buf.len().saturating_sub(pos);
                        resp_buf.copy_within(pos.., 0);
                        resp_buf.truncate(tail_len);
                        pos = 0;
                    }
                } else {
                    let body_in_buf = avail.min(chunk_size);
                    if body_in_buf > 0
                        && let Some(chunk_body) = pos
                            .checked_add(body_in_buf)
                            .and_then(|end| resp_buf.get(pos..end))
                    {
                        on_body(status, chunk_body);
                    }
                    let mut body_rem = chunk_size.saturating_sub(avail);
                    let mut remaining = need - avail;
                    resp_buf.clear();
                    pos = 0;
                    let mut sink = [0u8; 8192];
                    while remaining > 0 {
                        let to_read = remaining.min(sink.len());
                        if let Some(buf) = sink.get_mut(..to_read) {
                            stream.read_exact(buf).await?;
                            let body_bytes = to_read.min(body_rem);
                            if body_bytes > 0 {
                                on_body(status, &buf[..body_bytes]);
                            }
                        }
                        body_rem = body_rem.saturating_sub(to_read);
                        remaining -= to_read;
                    }
                }
            }
        } else if let Some(len) = content_length {
            if len > 0 {
                let already = resp_buf.len().saturating_sub(hdr_len);
                let in_buf_body = already.min(len);
                if in_buf_body > 0
                    && let Some(body_slice) = hdr_len
                        .checked_add(in_buf_body)
                        .and_then(|end| resp_buf.get(hdr_len..end))
                {
                    on_body(status, body_slice);
                }
                let mut remaining = len.saturating_sub(already);
                let mut sink = [0u8; 8192];
                while remaining > 0 {
                    let to_read = remaining.min(sink.len());
                    if let Some(buf) = sink.get_mut(..to_read) {
                        stream.read_exact(buf).await?;
                        on_body(status, buf);
                    }
                    remaining -= to_read;
                }
            }
        } else if status != 204 {
            close_after = true;
            if let Some(body_slice) = resp_buf.get(hdr_len..)
                && !body_slice.is_empty()
            {
                on_body(status, body_slice);
            }
        }

        Ok((status, close_after))
    })
    .await;

    match res {
        Ok(Ok((status, close_after))) => Http1Outcome::Response {
            status,
            close_after,
        },
        Ok(Err(err)) if err.kind() == ErrorKind::InvalidData => {
            Http1Outcome::Protocol(err.to_string())
        }
        Ok(Err(err)) => Http1Outcome::RetryableIo(err),
        Err(_) => Http1Outcome::Timeout,
    }
}

async fn read_until_crlf<S: AsyncRead + Unpin>(
    stream: &mut S,
    resp_buf: &mut Vec<u8>,
    pos: usize,
    tmp: &mut [u8; 4096],
    label: &str,
) -> io::Result<usize> {
    loop {
        if let Some(rel) = resp_buf
            .get(pos..)
            .and_then(|t| t.windows(2).position(|w| w == b"\r\n"))
        {
            return Ok(rel);
        }
        if resp_buf.len().saturating_sub(pos) > 8192 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("{label} > 8 KiB"),
            ));
        }
        let n = stream.read(tmp).await?;
        if n == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                format!("EOF reading {label}"),
            ));
        }
        if let Some(chunk) = tmp.get(..n) {
            resp_buf.extend_from_slice(chunk);
        }
    }
}

pub(super) fn frame_grpc_payload(
    grpc_buf: &mut BytesMut,
    payload: &[u8],
    ctx: &str,
) -> Result<Bytes, PluginError> {
    let len_u32 = u32::try_from(payload.len())
        .map_err(|_| PluginError::Http(format!("{ctx} gRPC frame exceeds 4 GiB")))?;
    grpc_buf.clear();
    grpc_buf.reserve(5 + payload.len());
    grpc_buf.put_u8(0);
    grpc_buf.put_u32(len_u32);
    grpc_buf.extend_from_slice(payload);
    Ok(grpc_buf.split().freeze())
}

pub(super) async fn send_unary_grpc(
    send_req: &mut h2::client::SendRequest<Bytes>,
    uri: &http::Uri,
    headers: &http::HeaderMap,
    frame_bytes: Bytes,
    timeout: Duration,
    ctx: &str,
) -> GrpcOutcome {
    let mut req = http::Request::new(());
    *req.method_mut() = http::Method::POST;
    *req.uri_mut() = uri.clone();
    *req.headers_mut() = headers.clone();

    let rpc = async {
        let mut ready_client = send_req
            .clone()
            .ready()
            .await
            .map_err(|e| GrpcOutcome::Transport(format!("H2 not ready: {e}")))?;
        let (response_fut, mut send_stream) = ready_client
            .send_request(req, false)
            .map_err(|e| GrpcOutcome::Transport(format!("H2 send_request: {e}")))?;
        send_stream
            .send_data(frame_bytes, true)
            .map_err(|e| GrpcOutcome::Transport(format!("H2 send_data: {e}")))?;

        let response = response_fut
            .await
            .map_err(|e| GrpcOutcome::Transport(format!("H2 response: {e}")))?;
        let status = response.status();
        if status != http::StatusCode::OK {
            return Err(GrpcOutcome::Rejected {
                http_status_5xx: status.as_u16() >= 500,
                msg: format!("{ctx} gRPC HTTP status {status}"),
            });
        }

        // QUIRK: gRPC Trailers-Only responses deliver grpc-status in initial HEADERS.
        if let Some(status_str) = response
            .headers()
            .get("grpc-status")
            .and_then(|v| v.to_str().ok())
        {
            if status_str != "0" {
                let msg = response
                    .headers()
                    .get("grpc-message")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("Unknown error");
                return Err(GrpcOutcome::Rejected {
                    http_status_5xx: false,
                    msg: format!("{ctx} gRPC rejected status {status_str}: {msg}"),
                });
            }
            return Ok(());
        }

        let mut body = response.into_body();
        while let Some(chunk) = body.data().await {
            let data = chunk.map_err(|e| GrpcOutcome::Transport(format!("H2 body: {e}")))?;
            let _ = body.flow_control().release_capacity(data.len());
        }

        if let Some(trailers) = body
            .trailers()
            .await
            .map_err(|e| GrpcOutcome::Transport(format!("H2 trailers: {e}")))?
            && let Some(status_str) = trailers.get("grpc-status").and_then(|h| h.to_str().ok())
            && status_str != "0"
        {
            let msg = trailers
                .get("grpc-message")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("Unknown error");
            return Err(GrpcOutcome::Rejected {
                http_status_5xx: false,
                msg: format!("{ctx} gRPC rejected status {status_str}: {msg}"),
            });
        }

        Ok(())
    };

    match tokio::time::timeout(timeout, rpc).await {
        Ok(Ok(())) => GrpcOutcome::Ok,
        Ok(Err(outcome)) => outcome,
        Err(_) => GrpcOutcome::Timeout,
    }
}

#[inline]
pub(super) fn write_json_escaped(out: &mut Vec<u8>, s: &[u8]) {
    let mut start = 0;
    for (i, &b) in s.iter().enumerate() {
        let escaped = match b {
            b'"' | b'\\' => {
                out.extend_from_slice(&s[start..i]);
                out.push(b'\\');
                out.push(b);
                true
            }
            0x00..=0x1F => {
                out.extend_from_slice(&s[start..i]);
                out.extend_from_slice(b"\\u00");
                out.push(HEX_DIGITS[(b >> 4) as usize]);
                out.push(HEX_DIGITS[(b & 0x0f) as usize]);
                true
            }
            _ => false,
        };
        if escaped {
            start = i + 1;
        }
    }
    out.extend_from_slice(&s[start..]);
}

/// # Safety
///
/// Caller must ensure `ptr` is valid for writes of at least `s.len() * 6` bytes.
#[inline]
pub(super) unsafe fn write_json_escaped_ptr(ptr: *mut u8, s: &[u8]) -> usize {
    let mut p = ptr;
    for &b in s {
        // SAFETY: caller reserved `s.len() * 6` bytes; each input byte emits at most 6 bytes.
        unsafe {
            match b {
                b'"' | b'\\' => {
                    *p = b'\\';
                    *p.add(1) = b;
                    p = p.add(2);
                }
                0x00..=0x1F => {
                    core::ptr::copy_nonoverlapping(b"\\u00".as_ptr(), p, 4);
                    *p.add(4) = HEX_DIGITS[(b >> 4) as usize];
                    *p.add(5) = HEX_DIGITS[(b & 0x0f) as usize];
                    p = p.add(6);
                }
                _ => {
                    *p = b;
                    p = p.add(1);
                }
            }
        }
    }
    p as usize - ptr as usize
}

#[inline(always)]
pub(super) const fn varint_len(mut v: usize) -> usize {
    let mut len = 1;
    while v >= 0x80 {
        v >>= 7;
        len += 1;
    }
    len
}

#[inline(always)]
pub(super) fn write_varint(out: &mut Vec<u8>, mut v: usize) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// # Safety
///
/// Caller must ensure `ptr` is valid for writes of at least 10 bytes (maximum 64-bit LEB128 varint).
#[inline(always)]
pub(super) unsafe fn write_varint_ptr(ptr: *mut u8, mut v: usize) -> usize {
    let mut p = ptr;
    // SAFETY: caller guarantees 10 writable bytes at `ptr`.
    unsafe {
        while v >= 0x80 {
            *p = (v as u8 & 0x7F) | 0x80;
            p = p.add(1);
            v >>= 7;
        }
        *p = v as u8;
        p = p.add(1);
    }
    p as usize - ptr as usize
}

#[inline(always)]
pub(super) fn format_iso8601_utc_bytes(ts: u64) -> [u8; 20] {
    let sec = (ts % 60) as usize;
    let min = ((ts / 60) % 60) as usize;
    let hour = ((ts / 3600) % 24) as usize;
    let days = (ts / 86_400) as i64;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as usize;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as usize;
    let year = (y + i64::from(m <= 2)).clamp(0, 9999) as usize;

    let y_hi = (year / 100) * 2;
    let y_lo = (year % 100) * 2;
    let m2 = m * 2;
    let d2 = d * 2;
    let h2 = hour * 2;
    let min2 = min * 2;
    let s2 = sec * 2;

    [
        DIGIT_PAIRS[y_hi],
        DIGIT_PAIRS[y_hi + 1],
        DIGIT_PAIRS[y_lo],
        DIGIT_PAIRS[y_lo + 1],
        b'-',
        DIGIT_PAIRS[m2],
        DIGIT_PAIRS[m2 + 1],
        b'-',
        DIGIT_PAIRS[d2],
        DIGIT_PAIRS[d2 + 1],
        b'T',
        DIGIT_PAIRS[h2],
        DIGIT_PAIRS[h2 + 1],
        b':',
        DIGIT_PAIRS[min2],
        DIGIT_PAIRS[min2 + 1],
        b':',
        DIGIT_PAIRS[s2],
        DIGIT_PAIRS[s2 + 1],
        b'Z',
    ]
}

#[inline(always)]
pub(super) fn fast_write_iso8601_utc(buf: &mut Vec<u8>, ts: u64) {
    buf.extend_from_slice(&format_iso8601_utc_bytes(ts));
}

#[inline(always)]
pub(super) fn prefetch_telemetry_record(recs: &[TelemetryRecord], idx: usize) {
    #[cfg(target_arch = "x86_64")]
    if idx + 4 < recs.len() {
        // SAFETY: `idx + 4 < recs.len()` guarantees `recs[idx + 4]` (256B = 4 cache lines) is in bounds.
        unsafe {
            use core::arch::x86_64::*;
            let next_rec = recs.get_unchecked(idx + 4) as *const TelemetryRecord as *const i8;
            _mm_prefetch(next_rec, _MM_HINT_T1);
            _mm_prefetch(next_rec.add(64), _MM_HINT_T1);
            _mm_prefetch(next_rec.add(128), _MM_HINT_T1);
            _mm_prefetch(next_rec.add(192), _MM_HINT_T1);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (recs, idx);
}
