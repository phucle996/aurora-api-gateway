use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use aurora_etp::config::{EtpTlsConfig, EtpTlsVersion};
use aurora_etp::tls::{CompiledTlsTarget, build_tls_target, compile_tls_config};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_rustls::client::TlsStream;

use crate::config::OutboundTlsConfig;
use crate::error::PluginError;
use crate::task::TaskHandle;

const MAX_RESP_HEADER_BYTES: usize = 32 * 1024;
const MAX_DRAIN_BODY_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct MirrorJob {
    pub wire: Vec<u8>,
    pub is_head: bool,
}

#[derive(Clone)]
pub(super) struct MirrorEndpoint {
    pub is_https: bool,
    pub host: Box<str>,
    pub host_header: Box<str>,
    pub base_path: Box<str>,
    pub connect_addr: Box<str>,
}

pub(super) fn parse_endpoint(plugin_id: &str, raw: &str) -> Result<MirrorEndpoint, PluginError> {
    let trimmed = raw.trim();
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': endpoint '{raw}' must start with http:// or https://"
        )));
    };

    if rest.is_empty()
        || rest
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7F || b == b'?' || b == b'#')
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': endpoint '{raw}' contains invalid characters, query, or fragment"
        )));
    }

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    if authority.is_empty() || authority.contains('@') {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': endpoint '{raw}' has invalid authority"
        )));
    }

    let default_port = if is_https { 443 } else { 80 };
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let end = after_bracket.find(']').ok_or_else(|| {
            PluginError::Config(format!(
                "Plugin '{plugin_id}': endpoint '{raw}' has unclosed IPv6 bracket"
            ))
        })?;
        let ipv6 = &after_bracket[..end];
        if ipv6.is_empty() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': endpoint '{raw}' has empty IPv6 host"
            )));
        }
        let tail = &after_bracket[end + 1..];
        let port = if tail.is_empty() {
            default_port
        } else if let Some(pstr) = tail.strip_prefix(':') {
            parse_port(plugin_id, raw, pstr)?
        } else {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': endpoint '{raw}' has invalid authority suffix"
            )));
        };
        (format!("[{ipv6}]"), port)
    } else if let Some((h, pstr)) = authority.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': endpoint '{raw}' has invalid host:port"
            )));
        }
        (h.to_string(), parse_port(plugin_id, raw, pstr)?)
    } else {
        (authority.to_string(), default_port)
    };

    let base_path = raw_path.trim_end_matches('/');
    let host_header = if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let connect_addr = format!("{host}:{port}");
    let sni_host = host.trim_start_matches('[').trim_end_matches(']').to_string();

    Ok(MirrorEndpoint {
        is_https,
        host: sni_host.into_boxed_str(),
        host_header: host_header.into_boxed_str(),
        base_path: base_path.into(),
        connect_addr: connect_addr.into_boxed_str(),
    })
}

fn parse_port(plugin_id: &str, raw: &str, pstr: &str) -> Result<u16, PluginError> {
    let port: u16 = pstr.parse().map_err(|_| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}': endpoint '{raw}' has invalid port '{pstr}'"
        ))
    })?;
    if port == 0 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': endpoint '{raw}' port must be 1..=65535"
        )));
    }
    Ok(port)
}

pub(super) fn compile_mirror_tls(
    plugin_id: &str,
    endpoint: &MirrorEndpoint,
    tls: &OutboundTlsConfig,
) -> Result<Option<Arc<CompiledTlsTarget>>, PluginError> {
    if !endpoint.is_https {
        return Ok(None);
    }
    let etp_tls = EtpTlsConfig {
        ca_cert_pem: tls.ca_pem.clone(),
        client_cert_pem: tls.client_cert_pem.clone(),
        client_key_pem: tls.client_key_pem.clone(),
        server_name: None,
        insecure_skip_verify: tls.insecure_skip_verify,
        pinned_cert_sha256: None,
        tls_version: EtpTlsVersion::Auto,
    };
    let compiled = compile_tls_config(plugin_id, &endpoint.host, Some(&etp_tls), &[b"http/1.1"])
        .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}' TLS config error: {e}")))?
        .ok_or_else(|| PluginError::Config(format!("Plugin '{plugin_id}': missing TLS config")))?;
    let target = build_tls_target(plugin_id, &compiled)
        .map_err(|e| PluginError::Config(format!("Plugin '{plugin_id}' TLS build error: {e}")))?;
    Ok(Some(Arc::new(target)))
}

enum MirrorStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for MirrorStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for MirrorStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub(super) struct MirrorDispatcher {
    connect_addr: Box<str>,
    tls: Option<Arc<CompiledTlsTarget>>,
    concurrency: usize,
    connect_timeout: Duration,
    request_timeout: Duration,
    pool: Mutex<Vec<MirrorStream>>,
}

impl MirrorDispatcher {
    pub(super) fn new(
        connect_addr: Box<str>,
        tls: Option<Arc<CompiledTlsTarget>>,
        concurrency: usize,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Self {
        Self {
            connect_addr,
            tls,
            concurrency,
            connect_timeout,
            request_timeout,
            pool: Mutex::new(Vec::with_capacity(concurrency)),
        }
    }

    pub(super) fn spawn(
        self: Arc<Self>,
        mut rx: mpsc::Receiver<MirrorJob>,
        handle: &TaskHandle,
        mut shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let sem = Arc::new(Semaphore::new(self.concurrency));
        let rt = handle.rt_handle.clone();
        crate::task::spawn_task(
            handle,
            crate::task::Task {
                name: "request_mirror",
                task_weight: 10,
                fut: async move {
                    loop {
                        if *shutdown.borrow() {
                            break;
                        }
                        let permit = tokio::select! {
                            biased;
                            _ = shutdown.changed() => break,
                            p = Arc::clone(&sem).acquire_owned() => match p {
                                Ok(p) => p,
                                Err(_) => break,
                            },
                        };
                        let job = tokio::select! {
                            biased;
                            _ = shutdown.changed() => break,
                            j = rx.recv() => match j {
                                Some(j) => j,
                                None => break,
                            },
                        };
                        let disp = Arc::clone(&self);
                        rt.spawn(async move {
                            let _permit = permit;
                            disp.dispatch_one(job).await;
                        });
                    }
                },
            },
        )
    }

    fn pop_idle(&self) -> Option<MirrorStream> {
        self.pool.lock().unwrap_or_else(|e| e.into_inner()).pop()
    }

    fn push_idle(&self, stream: MirrorStream) {
        let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < self.concurrency {
            guard.push(stream);
        }
    }

    async fn connect(&self) -> io::Result<MirrorStream> {
        let tcp = tokio::time::timeout(
            self.connect_timeout,
            TcpStream::connect(self.connect_addr.as_ref()),
        )
        .await
        .map_err(|_| io::Error::new(ErrorKind::TimedOut, "mirror connect timeout"))??;
        let _ = tcp.set_nodelay(true);

        if let Some(ref tls) = self.tls {
            let tls_stream = tokio::time::timeout(
                self.connect_timeout,
                tls.connector.connect(tls.server_name.clone(), tcp),
            )
            .await
            .map_err(|_| io::Error::new(ErrorKind::TimedOut, "mirror tls handshake timeout"))??;
            Ok(MirrorStream::Tls(Box::new(tls_stream)))
        } else {
            Ok(MirrorStream::Plain(tcp))
        }
    }

    async fn dispatch_one(&self, job: MirrorJob) {
        if let Some(mut stream) = self.pop_idle() {
            match send_and_drain(&mut stream, &job.wire, job.is_head, self.request_timeout).await {
                Ok(false) => {
                    self.push_idle(stream);
                    return;
                }
                Ok(true) => return,
                Err(_) => {}
            }
        }

        let Ok(mut stream) = self.connect().await else {
            return;
        };
        if let Ok(false) =
            send_and_drain(&mut stream, &job.wire, job.is_head, self.request_timeout).await
        {
            self.push_idle(stream);
        }
    }
}

async fn send_and_drain(
    stream: &mut MirrorStream,
    wire: &[u8],
    is_head: bool,
    timeout: Duration,
) -> io::Result<bool> {
    tokio::time::timeout(timeout, async {
        stream.write_all(wire).await?;
        stream.flush().await?;

        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 4096];
        let (status, hdr_len, content_length, chunked, close_after) = loop {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(io::Error::new(ErrorKind::UnexpectedEof, "mirror eof"));
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > MAX_RESP_HEADER_BYTES {
                return Err(io::Error::new(ErrorKind::InvalidData, "mirror headers > 32KiB"));
            }

            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut resp = httparse::Response::new(&mut headers);
            match resp.parse(&buf) {
                Ok(httparse::Status::Complete(hdr_len)) => {
                    let status = resp.code.unwrap_or(200);
                    let mut cl: Option<usize> = None;
                    let mut is_chunked = false;
                    let mut close = resp.version == Some(0);
                    for h in resp.headers {
                        if h.name.eq_ignore_ascii_case("content-length") {
                            if let Ok(s) = std::str::from_utf8(h.value)
                                && let Ok(v) = s.trim().parse::<usize>()
                            {
                                cl = Some(v);
                            }
                        } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
                            if h.value.windows(7).any(|w| w.eq_ignore_ascii_case(b"chunked")) {
                                is_chunked = true;
                            }
                        } else if h.name.eq_ignore_ascii_case("connection")
                            && h.value.windows(5).any(|w| w.eq_ignore_ascii_case(b"close"))
                        {
                            close = true;
                        }
                    }
                    break (status, hdr_len, cl, is_chunked, close);
                }
                Ok(httparse::Status::Partial) => continue,
                Err(_) => return Err(io::Error::new(ErrorKind::InvalidData, "bad mirror http")),
            }
        };

        if is_head || (100..200).contains(&status) || status == 204 || status == 304 {
            return Ok(close_after);
        }

        if chunked {
            let drained = drain_chunked(stream, &buf[hdr_len..], &mut tmp).await?;
            return Ok(close_after || !drained);
        }

        if let Some(cl) = content_length {
            if cl > MAX_DRAIN_BODY_BYTES {
                return Ok(true);
            }
            let already = buf.len().saturating_sub(hdr_len);
            let mut remain = cl.saturating_sub(already);
            while remain > 0 {
                let to_read = remain.min(tmp.len());
                let n = stream.read(&mut tmp[..to_read]).await?;
                if n == 0 {
                    return Ok(true);
                }
                remain -= n;
            }
            return Ok(close_after);
        }

        Ok(true)
    })
    .await
    .map_err(|_| io::Error::new(ErrorKind::TimedOut, "mirror request timeout"))?
}

async fn drain_chunked(
    stream: &mut MirrorStream,
    initial: &[u8],
    tmp: &mut [u8],
) -> io::Result<bool> {
    let mut acc = Vec::with_capacity(initial.len().max(512));
    acc.extend_from_slice(initial);
    let mut pos = 0usize;
    let mut total_drained = 0usize;

    loop {
        let line_end = loop {
            if let Some(rel) = find_crlf(&acc[pos..]) {
                break pos + rel;
            }
            if acc.len() - pos > 1024 {
                return Ok(false);
            }
            let n = stream.read(tmp).await?;
            if n == 0 {
                return Ok(false);
            }
            acc.extend_from_slice(&tmp[..n]);
        };

        let size_line = &acc[pos..line_end];
        let hex_part = match size_line.iter().position(|&b| b == b';') {
            Some(i) => &size_line[..i],
            None => size_line,
        };
        let Ok(hex_str) = std::str::from_utf8(hex_part) else {
            return Ok(false);
        };
        let Ok(chunk_len) = usize::from_str_radix(hex_str.trim(), 16) else {
            return Ok(false);
        };
        pos = line_end + 2;

        if chunk_len == 0 {
            loop {
                if acc[pos..].starts_with(b"\r\n") {
                    return Ok(true);
                }
                if let Some(rel) = find_crlf(&acc[pos..]) {
                    pos += rel + 2;
                    continue;
                }
                if acc.len() - pos > MAX_RESP_HEADER_BYTES {
                    return Ok(false);
                }
                let n = stream.read(tmp).await?;
                if n == 0 {
                    return Ok(false);
                }
                acc.extend_from_slice(&tmp[..n]);
            }
        }

        total_drained = total_drained.saturating_add(chunk_len);
        if total_drained > MAX_DRAIN_BODY_BYTES {
            return Ok(false);
        }

        let need = chunk_len + 2;
        while acc.len() - pos < need {
            let n = stream.read(tmp).await?;
            if n == 0 {
                return Ok(false);
            }
            acc.extend_from_slice(&tmp[..n]);
        }
        pos += need;
        if pos >= 8192 {
            acc.drain(..pos);
            pos = 0;
        }
    }
}

#[inline]
fn find_crlf(haystack: &[u8]) -> Option<usize> {
    haystack.windows(2).position(|w| w == b"\r\n")
}
