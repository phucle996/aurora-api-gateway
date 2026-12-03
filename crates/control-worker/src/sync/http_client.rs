//! HTTP(S)/1.1 Control Plane Spec Sync Client with ETag & Brotli decompression.
//!
//!   HttpSyncClient::sync_spec(current_hash)
//!     |-- GET {base_path}/api/v1/sync/spec
//!     |     Headers: Host, Accept-Encoding: br, Authorization: Bearer, If-None-Match: "<hash>"
//!     |-- TCP connect (5s) --> [optional tokio-rustls TLS/mTLS handshake]
//!     |-- 304 Not Modified --> SpecPollResponse::InSync
//!     '-- 200 OK           --> read body (Content-Length / chunked / EOF, <= 64 MiB)
//!                                |-- Content-Encoding: br --> brotli::Decompressor (<= 64 MiB guard)
//!                                '-- verify 64-hex SHA-256 + X-Aurora-Release-ID --> Updated
//!
//!   HttpSyncClient::report_spec(release_id, hash, status, message)
//!     '-- POST {base_path}/api/v1/sync/spec/report
//!           JSON: {"release_id", "hash", "status", "message"} --> expect 2xx

use crate::config::Config;
use crate::spec::schema::compute_sha256;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use std::collections::HashMap;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

pub const MAX_SPEC_JSON_BYTES: usize = 64 * 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecPollResponse {
    InSync,
    Updated {
        release_id: i64,
        hash: String,
        spec_json: String,
    },
}

#[derive(Clone)]
pub struct HttpSyncClient {
    connect_addr: String,
    host_header: String,
    base_path: String,
    auth_token: String,
    tls: Option<(TlsConnector, ServerName<'static>)>,
}

struct ParsedUrl {
    is_tls: bool,
    connect_addr: String,
    host_header: String,
    sni_host: String,
    base_path: String,
}

struct RawHttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpSyncClient {
    pub fn new(cfg: &Config) -> anyhow::Result<Self> {
        let parsed = parse_controller_url(&cfg.controller_url)?;
        if cfg.auth_token.contains(['\r', '\n']) {
            anyhow::bail!("AUTH_TOKEN contains invalid control characters");
        }

        let tls = if parsed.is_tls {
            let sni = cfg
                .tls_domain
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&parsed.sni_host);
            let server_name = ServerName::try_from(sni.to_string())
                .map_err(|e| anyhow::anyhow!("invalid TLS server name '{sni}': {e}"))?;
            let client_config = build_tls_client_config(
                cfg.ca_cert.as_deref(),
                cfg.client_cert.as_deref(),
                cfg.client_key.as_deref(),
            )?;
            Some((TlsConnector::from(Arc::new(client_config)), server_name))
        } else {
            None
        };

        Ok(Self {
            connect_addr: parsed.connect_addr,
            host_header: parsed.host_header,
            base_path: parsed.base_path,
            auth_token: cfg.auth_token.clone(),
            tls,
        })
    }

    pub async fn sync_spec(&self, current_hash: &str) -> Result<SpecPollResponse, String> {
        if current_hash.contains(['\r', '\n', '"']) {
            return Err("current_hash contains invalid header characters".to_string());
        }

        let mut req = format!(
            "GET {}/api/v1/sync/spec HTTP/1.1\r\nHost: {}\r\nAccept-Encoding: br\r\nConnection: close\r\n",
            self.base_path, self.host_header
        );
        if !self.auth_token.is_empty() {
            req.push_str(&format!("Authorization: Bearer {}\r\n", self.auth_token));
        }
        if !current_hash.is_empty() {
            req.push_str(&format!("If-None-Match: \"{}\"\r\n", current_hash));
        }
        req.push_str("\r\n");

        let resp = self.send_http_request(req.as_bytes(), false).await?;

        if resp.status == 304 {
            return Ok(SpecPollResponse::InSync);
        }
        if resp.status != 200 {
            let err_preview = String::from_utf8_lossy(&resp.body[..resp.body.len().min(512)]);
            return Err(format!(
                "Control Plane GET /api/v1/sync/spec returned HTTP {}: {}",
                resp.status,
                err_preview.trim()
            ));
        }

        let content_encoding = resp
            .headers
            .get("content-encoding")
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();

        let decoded = match content_encoding.as_str() {
            "" | "identity" => resp.body,
            "br" => decompress_brotli_bounded(&resp.body, MAX_SPEC_JSON_BYTES)?,
            other => {
                return Err(format!(
                    "Control Plane returned unsupported Content-Encoding: {other}"
                ));
            }
        };

        let spec_json = String::from_utf8(decoded)
            .map_err(|e| format!("Control Plane spec payload is not valid UTF-8: {e}"))?;
        if spec_json.trim().is_empty() {
            return Err("Control Plane returned empty spec JSON".to_string());
        }

        let hash = extract_spec_hash(&resp.headers)?;
        let calculated = compute_sha256(spec_json.as_bytes());
        if calculated != hash {
            return Err(format!(
                "Spec SHA-256 mismatch: header={hash}, computed={calculated}"
            ));
        }

        let release_id = resp
            .headers
            .get("x-aurora-release-id")
            .ok_or_else(|| "Missing X-Aurora-Release-ID header".to_string())?
            .trim()
            .parse::<i64>()
            .map_err(|e| format!("Invalid X-Aurora-Release-ID header: {e}"))?;

        Ok(SpecPollResponse::Updated {
            release_id,
            hash,
            spec_json,
        })
    }

    pub async fn report_spec(
        &self,
        release_id: i64,
        hash: &str,
        status: &str,
        message: &str,
    ) -> Result<(), String> {
        let body = serde_json::to_vec(&serde_json::json!({
            "release_id": release_id,
            "hash": hash,
            "status": status,
            "message": message,
        }))
        .map_err(|e| format!("failed to serialize spec report: {e}"))?;

        let mut head = format!(
            "POST {}/api/v1/sync/spec/report HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.base_path,
            self.host_header,
            body.len()
        );
        if !self.auth_token.is_empty() {
            head.push_str(&format!("Authorization: Bearer {}\r\n", self.auth_token));
        }
        head.push_str("\r\n");

        let mut wire = Vec::with_capacity(head.len() + body.len());
        wire.extend_from_slice(head.as_bytes());
        wire.extend_from_slice(&body);

        let resp = self.send_http_request(&wire, true).await?;
        if !(200..300).contains(&resp.status) {
            let err_preview = String::from_utf8_lossy(&resp.body[..resp.body.len().min(512)]);
            return Err(format!(
                "Control Plane POST /api/v1/sync/spec/report returned HTTP {}: {}",
                resp.status,
                err_preview.trim()
            ));
        }
        Ok(())
    }

    async fn send_http_request(
        &self,
        request_bytes: &[u8],
        ignore_empty_body_on_204: bool,
    ) -> Result<RawHttpResponse, String> {
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&self.connect_addr))
            .await
            .map_err(|_| format!("connect timeout to {}", self.connect_addr))?
            .map_err(|e| format!("connect error to {}: {e}", self.connect_addr))?;

        match &self.tls {
            Some((connector, server_name)) => {
                let tls_stream = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    connector.connect(server_name.clone(), tcp),
                )
                .await
                .map_err(|_| format!("TLS handshake timeout to {}", self.connect_addr))?
                .map_err(|e| format!("TLS handshake failed to {}: {e}", self.connect_addr))?;
                tokio::time::timeout(
                    IO_TIMEOUT,
                    execute_http_exchange(tls_stream, request_bytes, ignore_empty_body_on_204),
                )
                .await
                .map_err(|_| "HTTP response timed out".to_string())?
            }
            None => tokio::time::timeout(
                IO_TIMEOUT,
                execute_http_exchange(tcp, request_bytes, ignore_empty_body_on_204),
            )
            .await
            .map_err(|_| "HTTP response timed out".to_string())?,
        }
    }
}

async fn execute_http_exchange<S>(
    mut stream: S,
    request_bytes: &[u8],
    ignore_empty_body_on_204: bool,
) -> Result<RawHttpResponse, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream
        .write_all(request_bytes)
        .await
        .map_err(|e| format!("HTTP write failed: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("HTTP flush failed: {e}"))?;

    read_http_response(stream, ignore_empty_body_on_204).await
}

async fn read_http_response<S>(
    mut stream: S,
    ignore_empty_body_on_204: bool,
) -> Result<RawHttpResponse, String>
where
    S: AsyncRead + Unpin,
{
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let header_end;

    loop {
        if let Some(pos) = find_header_end(&raw) {
            header_end = pos;
            break;
        }
        if raw.len() >= MAX_HTTP_HEADER_BYTES {
            return Err("HTTP response headers exceed 64 KiB limit".to_string());
        }
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|e| format!("HTTP header read failed: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while reading HTTP response headers".to_string());
        }
        raw.extend_from_slice(&buf[..n]);
    }

    let header_bytes = &raw[..header_end];
    let header_str = std::str::from_utf8(header_bytes)
        .map_err(|e| format!("HTTP headers are not valid UTF-8: {e}"))?;

    let mut lines = header_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "empty HTTP status line".to_string())?;
    let status = parse_status_code(status_line)?;

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }
    }

    if status == 304 || (ignore_empty_body_on_204 && status == 204) {
        return Ok(RawHttpResponse {
            status,
            headers,
            body: Vec::new(),
        });
    }

    let leftover = &raw[header_end + 4..];
    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|te| te.to_ascii_lowercase().contains("chunked"));

    let body = if is_chunked {
        read_chunked_body(&mut stream, leftover).await?
    } else if let Some(cl_str) = headers.get("content-length") {
        let len = cl_str
            .trim()
            .parse::<usize>()
            .map_err(|e| format!("invalid Content-Length '{cl_str}': {e}"))?;
        if len > MAX_SPEC_JSON_BYTES {
            return Err(format!(
                "HTTP Content-Length {len} exceeds {} byte limit",
                MAX_SPEC_JSON_BYTES
            ));
        }
        read_exact_body(&mut stream, leftover, len).await?
    } else {
        read_eof_body(&mut stream, leftover).await?
    };

    Ok(RawHttpResponse {
        status,
        headers,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_status_code(status_line: &str) -> Result<u16, String> {
    let mut parts = status_line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| format!("malformed HTTP status line: {status_line}"))?;
    if !version.starts_with("HTTP/1.") {
        return Err(format!("unsupported HTTP version in '{status_line}'"));
    }
    let code_str = parts
        .next()
        .ok_or_else(|| format!("missing status code in '{status_line}'"))?;
    code_str
        .parse::<u16>()
        .map_err(|e| format!("invalid HTTP status code '{code_str}': {e}"))
}

async fn read_exact_body<S>(
    stream: &mut S,
    leftover: &[u8],
    content_length: usize,
) -> Result<Vec<u8>, String>
where
    S: AsyncRead + Unpin,
{
    let mut body = Vec::with_capacity(content_length.min(1024 * 1024));
    let take = leftover.len().min(content_length);
    body.extend_from_slice(&leftover[..take]);
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let mut chunk = vec![0u8; remaining.min(16 * 1024)];
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("HTTP body read failed: {e}"))?;
        if n == 0 {
            return Err(format!(
                "unexpected EOF: expected {content_length} bytes, got {}",
                body.len()
            ));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Ok(body)
}

async fn read_eof_body<S>(stream: &mut S, leftover: &[u8]) -> Result<Vec<u8>, String>
where
    S: AsyncRead + Unpin,
{
    if leftover.len() > MAX_SPEC_JSON_BYTES {
        return Err(format!(
            "HTTP response body exceeds {} byte limit",
            MAX_SPEC_JSON_BYTES
        ));
    }
    let mut body = leftover.to_vec();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|e| format!("HTTP body read failed: {e}"))?;
        if n == 0 {
            break;
        }
        if body.len() + n > MAX_SPEC_JSON_BYTES {
            return Err(format!(
                "HTTP response body exceeds {} byte limit",
                MAX_SPEC_JSON_BYTES
            ));
        }
        body.extend_from_slice(&buf[..n]);
    }
    Ok(body)
}

async fn read_chunked_body<S>(stream: &mut S, leftover: &[u8]) -> Result<Vec<u8>, String>
where
    S: AsyncRead + Unpin,
{
    let mut buf = leftover.to_vec();
    let mut out = Vec::new();
    let mut tmp = [0u8; 8192];

    loop {
        let line_end = loop {
            if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            if buf.len() > 4096 {
                return Err("chunked size line too long".to_string());
            }
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("chunked read failed: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading chunk size".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        };

        let size_line = std::str::from_utf8(&buf[..line_end])
            .map_err(|e| format!("invalid chunk size line: {e}"))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|e| format!("invalid chunk size '{hex_part}': {e}"))?;

        buf.drain(..line_end + 2);

        if chunk_size == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(chunk_size) > MAX_SPEC_JSON_BYTES {
            return Err(format!(
                "chunked HTTP body exceeds {} byte limit",
                MAX_SPEC_JSON_BYTES
            ));
        }

        let needed = chunk_size + 2;
        while buf.len() < needed {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("chunked payload read failed: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading chunk payload".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        if &buf[chunk_size..chunk_size + 2] != b"\r\n" {
            return Err("malformed chunk terminator".to_string());
        }
        out.extend_from_slice(&buf[..chunk_size]);
        buf.drain(..needed);
    }
}

fn decompress_brotli_bounded(compressed: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut reader = brotli::Decompressor::new(Cursor::new(compressed), 4096);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("brotli decompression failed: {e}"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_bytes {
            return Err(format!(
                "decompressed brotli spec exceeds {} byte limit",
                max_bytes
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn extract_spec_hash(headers: &HashMap<String, String>) -> Result<String, String> {
    let raw = if let Some(h) = headers.get("x-aurora-spec-hash") {
        h.trim().to_string()
    } else if let Some(etag) = headers.get("etag") {
        let trimmed = etag.trim();
        let without_weak = trimmed.strip_prefix("W/").unwrap_or(trimmed).trim();
        without_weak
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(without_weak)
            .trim()
            .to_string()
    } else {
        return Err("Missing X-Aurora-Spec-Hash and ETag headers".to_string());
    };

    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "Invalid SHA-256 hash returned from Control Plane: {raw}"
        ));
    }
    Ok(raw.to_ascii_lowercase())
}

fn parse_controller_url(raw: &str) -> anyhow::Result<ParsedUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("CONTROLLER_URL cannot be empty");
    }

    let (is_tls, default_port, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, 443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, 80u16, r)
    } else {
        anyhow::bail!("CONTROLLER_URL must start with http:// or https://: {trimmed}");
    };

    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        anyhow::bail!("invalid authority in CONTROLLER_URL: {trimmed}");
    }
    if path_raw.contains(['?', '#', '\r', '\n']) {
        anyhow::bail!("CONTROLLER_URL base path must not contain query or fragment: {trimmed}");
    }
    let base_path = path_raw.trim_end_matches('/').to_string();

    let (host_no_brackets, port_opt) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| anyhow::anyhow!("unclosed IPv6 bracket in CONTROLLER_URL"))?;
        let host = &authority[1..close];
        let after = &authority[close + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            Some(
                p.parse::<u16>()
                    .map_err(|e| anyhow::anyhow!("invalid port in CONTROLLER_URL: {e}"))?,
            )
        } else if after.is_empty() {
            None
        } else {
            anyhow::bail!("invalid authority suffix in CONTROLLER_URL: {trimmed}");
        };
        (host, port)
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        let port = port_str
            .parse::<u16>()
            .map_err(|e| anyhow::anyhow!("invalid port in CONTROLLER_URL: {e}"))?;
        (host, Some(port))
    } else {
        (authority, None)
    };

    if host_no_brackets.is_empty() {
        anyhow::bail!("empty host in CONTROLLER_URL: {trimmed}");
    }

    let port = port_opt.unwrap_or(default_port);
    let formatted_host = if host_no_brackets.contains(':') {
        format!("[{host_no_brackets}]")
    } else {
        host_no_brackets.to_string()
    };
    let connect_addr = format!("{formatted_host}:{port}");
    let host_header = match port_opt {
        Some(p) if p != default_port => format!("{formatted_host}:{p}"),
        _ => formatted_host,
    };

    Ok(ParsedUrl {
        is_tls,
        connect_addr,
        host_header,
        sni_host: host_no_brackets.to_string(),
        base_path,
    })
}

fn build_tls_client_config(
    ca_cert: Option<&Path>,
    client_cert: Option<&Path>,
    client_key: Option<&Path>,
) -> anyhow::Result<ClientConfig> {
    let builder = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| anyhow::anyhow!("failed to configure TLS protocol versions: {e}"))?;

    let builder = if let Some(ca_path) = ca_cert {
        let ca_bytes = std::fs::read(ca_path).map_err(|e| {
            anyhow::anyhow!("failed to read TLS_CA_CERT at {}: {e}", ca_path.display())
        })?;
        let mut reader = BufReader::new(Cursor::new(ca_bytes));
        let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                anyhow::anyhow!("failed to parse TLS_CA_CERT at {}: {e}", ca_path.display())
            })?;
        if certs.is_empty() {
            anyhow::bail!("no certificates found in TLS_CA_CERT {}", ca_path.display());
        }
        let mut store = RootCertStore::empty();
        for cert in certs {
            store
                .add(cert)
                .map_err(|e| anyhow::anyhow!("invalid CA certificate: {e}"))?;
        }
        builder.with_root_certificates(store)
    } else {
        let mut store = RootCertStore::empty();
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(store)
    };

    let client_config = match (client_cert, client_key) {
        (Some(cert_path), Some(key_path)) => {
            let cert_bytes = std::fs::read(cert_path).map_err(|e| {
                anyhow::anyhow!(
                    "failed to read TLS_CLIENT_CERT at {}: {e}",
                    cert_path.display()
                )
            })?;
            let key_bytes = std::fs::read(key_path).map_err(|e| {
                anyhow::anyhow!(
                    "failed to read TLS_CLIENT_KEY at {}: {e}",
                    key_path.display()
                )
            })?;
            let certs: Vec<CertificateDer<'static>> =
                rustls_pemfile::certs(&mut BufReader::new(Cursor::new(cert_bytes)))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| anyhow::anyhow!("invalid TLS_CLIENT_CERT PEM: {e}"))?;
            if certs.is_empty() {
                anyhow::bail!("no certificates found in {}", cert_path.display());
            }
            let key: PrivateKeyDer<'static> =
                rustls_pemfile::private_key(&mut BufReader::new(Cursor::new(key_bytes)))
                    .map_err(|e| anyhow::anyhow!("invalid TLS_CLIENT_KEY PEM: {e}"))?
                    .ok_or_else(|| {
                        anyhow::anyhow!("no private key found in {}", key_path.display())
                    })?;
            builder
                .with_client_auth_cert(certs, key)
                .map_err(|e| anyhow::anyhow!("invalid mTLS client cert/key: {e}"))?
        }
        (None, None) => builder.with_no_client_auth(),
        _ => anyhow::bail!("TLS_CLIENT_CERT and TLS_CLIENT_KEY must both be provided"),
    };

    Ok(client_config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tokio::net::TcpListener;

    fn compress_brotli(input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut writer = brotli::CompressorWriter::new(&mut out, 4096, 9, 22);
            writer.write_all(input).unwrap();
        }
        out
    }

    async fn read_http_request_bytes(stream: &mut TcpStream) -> Vec<u8> {
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = find_header_end(&req) {
                break pos;
            }
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF reading request");
            req.extend_from_slice(&buf[..n]);
        };

        let header_str = std::str::from_utf8(&req[..header_end]).unwrap();
        let content_length = header_str
            .split("\r\n")
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") {
                    v.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);

        while req.len() < header_end + 4 + content_length {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF reading request body");
            req.extend_from_slice(&buf[..n]);
        }
        req
    }

    #[tokio::test]
    async fn test_http_sync_spec_brotli_and_sha256_verified() {
        let spec_json = r#"{"version":5,"release_id":42,"routes":[]}"#;
        let expected_hash = compute_sha256(spec_json.as_bytes());
        let compressed = compress_brotli(spec_json.as_bytes());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_hash = expected_hash.clone();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request_bytes(&mut sock).await;
            let req_str = String::from_utf8(req).unwrap();
            assert!(req_str.starts_with("GET /api/v1/sync/spec HTTP/1.1\r\n"));
            assert!(req_str.contains("Accept-Encoding: br\r\n"));
            assert!(req_str.contains("Authorization: Bearer secret-tok\r\n"));
            assert!(!req_str.contains("If-None-Match:"));

            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: br\r\nETag: \"{}\"\r\nX-Aurora-Spec-Hash: {}\r\nX-Aurora-Release-ID: 42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                server_hash,
                server_hash,
                compressed.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&compressed).await.unwrap();
            sock.shutdown().await.unwrap();
        });

        let cfg = Config {
            controller_url: format!("http://{addr}"),
            auth_token: "secret-tok".to_string(),
            ..Default::default()
        };
        let client = HttpSyncClient::new(&cfg).unwrap();
        let res = client.sync_spec("").await.unwrap();
        server_task.await.unwrap();

        assert_eq!(
            res,
            SpecPollResponse::Updated {
                release_id: 42,
                hash: expected_hash,
                spec_json: spec_json.to_string(),
            }
        );
    }

    #[tokio::test]
    async fn test_http_sync_spec_304_not_modified_on_if_none_match() {
        let current_hash = "a".repeat(64);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let expected_inm = format!("If-None-Match: \"{current_hash}\"\r\n");
        let etag_hash = current_hash.clone();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request_bytes(&mut sock).await;
            let req_str = String::from_utf8(req).unwrap();
            assert!(req_str.contains(&expected_inm));

            let resp = format!(
                "HTTP/1.1 304 Not Modified\r\nETag: \"{}\"\r\nConnection: close\r\n\r\n",
                etag_hash
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
        });

        let cfg = Config {
            controller_url: format!("http://{addr}"),
            auth_token: "secret-tok".to_string(),
            ..Default::default()
        };
        let client = HttpSyncClient::new(&cfg).unwrap();
        let res = client.sync_spec(&current_hash).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(res, SpecPollResponse::InSync);
    }

    #[tokio::test]
    async fn test_http_sync_spec_rejects_oversized_brotli_bomb() {
        // 65 MiB of identical spaces compresses cleanly in RAM to a few KiB, exceeding MAX_SPEC_JSON_BYTES (64 MiB).
        let huge = vec![b' '; MAX_SPEC_JSON_BYTES + 1024];
        let compressed = compress_brotli(&huge);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request_bytes(&mut sock).await;
            let hash = "b".repeat(64);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: br\r\nX-Aurora-Spec-Hash: {hash}\r\nX-Aurora-Release-ID: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                compressed.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&compressed).await.unwrap();
            sock.shutdown().await.unwrap();
        });

        let cfg = Config {
            controller_url: format!("http://{addr}"),
            auth_token: "secret-tok".to_string(),
            ..Default::default()
        };
        let client = HttpSyncClient::new(&cfg).unwrap();
        let err = client.sync_spec("").await.unwrap_err();
        server_task.await.unwrap();

        assert!(
            err.contains("exceeds") && err.contains("limit"),
            "expected bounded decompression error, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_http_report_spec_sends_flat_json_without_node_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request_bytes(&mut sock).await;
            let req_str = String::from_utf8(req).unwrap();
            let (head, body) = req_str.split_once("\r\n\r\n").unwrap();
            assert!(head.starts_with("POST /api/v1/sync/spec/report HTTP/1.1\r\n"));
            assert!(head.contains("Content-Type: application/json\r\n"));
            assert!(head.contains("Authorization: Bearer secret-tok"));

            let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(parsed["release_id"], 9);
            assert_eq!(parsed["hash"], "c".repeat(64));
            assert_eq!(parsed["status"], "applied");
            assert_eq!(parsed["message"], "ok");
            assert!(parsed.get("node_id").is_none(), "node_id must not be sent");

            sock.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            sock.shutdown().await.unwrap();
        });

        let cfg = Config {
            controller_url: format!("http://{addr}"),
            auth_token: "secret-tok".to_string(),
            ..Default::default()
        };
        let client = HttpSyncClient::new(&cfg).unwrap();
        client
            .report_spec(9, &"c".repeat(64), "applied", "ok")
            .await
            .unwrap();
        server_task.await.unwrap();
    }
}
