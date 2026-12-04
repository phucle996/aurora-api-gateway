use std::mem::ManuallyDrop;
use std::net::SocketAddr;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_observability::MetricsStore;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use base64::prelude::*;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, watch};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::background::metrics_exporter::config::PrometheusPullConfig;
use crate::error::PluginError;

use super::template::PrometheusTemplate;

const UNAUTHORIZED_BEARER: &[u8] = b"HTTP/1.1 401 Unauthorized\r\n\
WWW-Authenticate: Bearer realm=\"aurora-metrics\"\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 12\r\n\
Connection: close\r\n\r\n\
Unauthorized";

const UNAUTHORIZED_BASIC: &[u8] = b"HTTP/1.1 401 Unauthorized\r\n\
WWW-Authenticate: Basic realm=\"aurora-metrics\"\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 12\r\n\
Connection: close\r\n\r\n\
Unauthorized";

const METHOD_NOT_ALLOWED: &[u8] = b"HTTP/1.1 405 Method Not Allowed\r\n\
Allow: GET, HEAD, OPTIONS\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 18\r\n\
Connection: close\r\n\r\n\
Method Not Allowed";

const CORS_ALLOW_ANY: &[u8] = b"Access-Control-Allow-Origin: *\r\nVary: Origin\r\n";

struct BufferPool {
    pool: std::sync::Mutex<Vec<Vec<u8>>>,
    initial_capacity: usize,
    max_count: usize,
}

impl BufferPool {
    fn new(capacity_count: usize, buffer_bytes: usize) -> Self {
        let pool = (0..capacity_count)
            .map(|_| Vec::with_capacity(buffer_bytes))
            .collect();
        Self {
            pool: std::sync::Mutex::new(pool),
            initial_capacity: buffer_bytes,
            max_count: capacity_count,
        }
    }

    fn acquire(&self) -> PooledBuffer<'_> {
        let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let buf = guard
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(self.initial_capacity));
        PooledBuffer {
            buf: ManuallyDrop::new(buf),
            pool: self,
        }
    }
}

struct PooledBuffer<'a> {
    buf: ManuallyDrop<Vec<u8>>,
    pool: &'a BufferPool,
}

impl<'a> Deref for PooledBuffer<'a> {
    type Target = Vec<u8>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.buf
    }
}

impl<'a> DerefMut for PooledBuffer<'a> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.buf
    }
}

impl<'a> Drop for PooledBuffer<'a> {
    fn drop(&mut self) {
        // SAFETY: `self.buf` is initialized and never accessed after `Drop`.
        let mut buf = unsafe { ManuallyDrop::take(&mut self.buf) };
        buf.clear();
        let mut guard = self.pool.pool.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < self.pool.max_count {
            guard.push(buf);
        }
    }
}

enum ExporterStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for ExporterStream {
    #[inline]
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ExporterStream {
    #[inline]
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    #[inline]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    #[inline]
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

pub(crate) struct PrometheusExporter {
    config: PrometheusPullConfig,
    listen_addr: SocketAddr,
    metrics: Arc<MetricsStore>,
    tls_acceptor: Option<TlsAcceptor>,
    concurrency_limiter: Arc<Semaphore>,
    expected_auth_header: Option<Box<[u8]>>,
    unauthorized_resp: &'static [u8],
    cors_allow_any: bool,
    options_suffix: Box<[u8]>,
    buffer_pool: BufferPool,
}

impl PrometheusExporter {
    pub(crate) fn new(
        config: PrometheusPullConfig,
        metrics: Arc<MetricsStore>,
    ) -> Result<Self, PluginError> {
        let listen_addr = config
            .listen
            .trim()
            .parse::<SocketAddr>()
            .map_err(|e| PluginError::Config(format!("Invalid listen address '{}': {e}", config.listen)))?;
        let concurrency_limiter = Arc::new(Semaphore::new(config.scrape.max_concurrency));

        let (expected_auth_header, unauthorized_resp) =
            match config.auth.mode.trim().to_ascii_lowercase().as_str() {
                "bearer" => {
                    let token = config.auth.token.as_deref().unwrap_or("").trim();
                    (
                        Some(format!("Bearer {token}").into_bytes().into_boxed_slice()),
                        UNAUTHORIZED_BEARER,
                    )
                }
                "basic" => {
                    let username = config.auth.username.as_deref().unwrap_or("").trim();
                    let password = config.auth.password.as_deref().unwrap_or("").trim();
                    let raw = format!("{username}:{password}");
                    let encoded = BASE64_STANDARD.encode(raw.as_bytes());
                    (
                        Some(format!("Basic {encoded}").into_bytes().into_boxed_slice()),
                        UNAUTHORIZED_BASIC,
                    )
                }
                _ => (None, UNAUTHORIZED_BEARER),
            };

        let tls_acceptor = if config.protocol.eq_ignore_ascii_case("https")
            || !config.tls.mode.eq_ignore_ascii_case("none")
        {
            let cert_path = config.tls.cert_file.as_deref().ok_or_else(|| {
                PluginError::Config("Missing cert_file in TLS exporter config".into())
            })?;
            let key_path = config.tls.key_file.as_deref().ok_or_else(|| {
                PluginError::Config("Missing key_file in TLS exporter config".into())
            })?;

            let cert_pem = std::fs::read_to_string(cert_path).map_err(|e| {
                PluginError::Tls(format!("Failed to read cert_file '{cert_path}': {e}"))
            })?;
            let key_pem = std::fs::read_to_string(key_path).map_err(|e| {
                PluginError::Tls(format!("Failed to read key_file '{key_path}': {e}"))
            })?;

            let client_ca_pem = if config.tls.mode.eq_ignore_ascii_case("mtls") {
                let ca_path = config.tls.client_ca_file.as_deref().ok_or_else(|| {
                    PluginError::Config("Missing client_ca_file in mTLS exporter config".into())
                })?;
                Some(std::fs::read_to_string(ca_path).map_err(|e| {
                    PluginError::Tls(format!("Failed to read client_ca_file '{ca_path}': {e}"))
                })?)
            } else {
                None
            };

            let rustls_config =
                build_prometheus_tls_config(&cert_pem, &key_pem, client_ca_pem.as_deref())?;
            Some(TlsAcceptor::from(rustls_config))
        } else {
            None
        };

        let cors_allow_any = config.cors.allow_origins.iter().any(|o| o == "*");
        let options_suffix = if config.cors.enabled {
            let allow_methods = if config.cors.allow_methods.is_empty() {
                "GET, HEAD, OPTIONS".to_string()
            } else {
                config.cors.allow_methods.join(", ")
            };
            let allow_headers = config.cors.allow_headers.join(", ");
            format!(
                "Access-Control-Allow-Methods: {allow_methods}\r\n\
                 Access-Control-Allow-Headers: {allow_headers}\r\n\
                 Access-Control-Max-Age: 86400\r\n\r\n"
            )
            .into_bytes()
            .into_boxed_slice()
        } else {
            Box::new([])
        };

        let buffer_bytes = config.scrape.max_buffer_size_kb.max(32) * 1024;
        let buffer_pool = BufferPool::new(config.scrape.max_concurrency, buffer_bytes);

        Ok(Self {
            config,
            listen_addr,
            metrics,
            tls_acceptor,
            concurrency_limiter,
            expected_auth_header,
            unauthorized_resp,
            cors_allow_any,
            options_suffix,
            buffer_pool,
        })
    }

    pub(in crate::background::metrics_exporter) async fn run_server(
        self: Arc<Self>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> Result<(), PluginError> {
        let Some(listener) =
            crate::background::bind::bind_reloadable_listener(self.listen_addr, &mut shutdown_rx)
                .await
                .map_err(|e| {
                    PluginError::Config(format!(
                        "Failed to bind metrics exporter listener '{}': {e}",
                        self.listen_addr
                    ))
                })?
        else {
            return Ok(());
        };

        tracing::info!(
            listen = %self.listen_addr,
            path = %self.config.path,
            protocol = %self.config.protocol,
            auth_mode = %self.config.auth.mode,
            tls_mode = %self.config.tls.mode,
            "Prometheus exporter started on shadow subsystem"
        );

        loop {
            tokio::select! {
                accept_res = listener.accept() => {
                    let (mut tcp_stream, _peer_addr) = match accept_res {
                        Ok(res) => res,
                        Err(err) => {
                            tracing::warn!(error = %err, "Exporter accept error");
                            continue;
                        }
                    };

                    let permit = match self.concurrency_limiter.clone().try_acquire_owned() {
                        Ok(permit) => permit,
                        Err(_) => {
                            let response = b"HTTP/1.1 503 Service Unavailable\r\n\
                                             Retry-After: 1\r\n\
                                             Content-Type: text/plain; charset=utf-8\r\n\
                                             Content-Length: 30\r\n\
                                             Connection: close\r\n\r\n\
                                             Max Scrape Concurrency Reached";
                            let _ = tcp_stream.write_all(response).await;
                            let _ = tcp_stream.flush().await;
                            drop(tcp_stream);
                            continue;
                        }
                    };

                    let server = Arc::clone(&self);
                    tokio::spawn(async move {
                        let _permit = permit;
                        if let Err(err) = server.handle_connection(tcp_stream).await {
                            tracing::debug!(error = %err, "Exporter client connection ended");
                        }
                    });
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        tracing::info!("Prometheus exporter received shutdown signal; stopping accept loop");
                        break;
                    }
                }
            }
        }

        Ok(())
    }

    async fn handle_connection(&self, tcp_stream: TcpStream) -> Result<(), PluginError> {
        let timeout_duration = Duration::from_millis(self.config.scrape.timeout_ms);
        let handshake_timeout = Duration::from_millis(self.config.scrape.timeout_ms.min(2000));

        let mut stream = if let Some(tls_acceptor) = &self.tls_acceptor {
            let tls_stream =
                tokio::time::timeout(handshake_timeout, tls_acceptor.accept(tcp_stream))
                    .await
                    .map_err(|_| PluginError::ScrapeTimeout(handshake_timeout.as_millis() as u64))?
                    .map_err(|e| PluginError::Tls(format!("TLS handshake failed: {e}")))?;
            ExporterStream::Tls(Box::new(tls_stream))
        } else {
            ExporterStream::Plain(tcp_stream)
        };

        tokio::time::timeout(timeout_duration, self.serve_stream(&mut stream))
            .await
            .map_err(|_| PluginError::ScrapeTimeout(self.config.scrape.timeout_ms))?
    }

    async fn serve_stream(&self, stream: &mut ExporterStream) -> Result<(), PluginError> {
        let mut buf = [0u8; 4096];
        let mut filled = 0usize;
        let read_timeout = Duration::from_millis(self.config.scrape.timeout_ms.min(2000));

        let (method, path, client_origin, client_auth) = loop {
            let n = tokio::time::timeout(read_timeout, stream.read(&mut buf[filled..]))
                .await
                .map_err(|_| PluginError::ScrapeTimeout(read_timeout.as_millis() as u64))??;
            if n == 0 {
                return Ok(());
            }
            filled += n;

            let mut headers = [httparse::EMPTY_HEADER; 32];
            let mut req = httparse::Request::new(&mut headers);
            match req
                .parse(&buf[..filled])
                .map_err(|e| PluginError::Http(format!("Failed to parse HTTP request: {e}")))?
            {
                httparse::Status::Complete(_) => {
                    let method = req.method.unwrap_or("");
                    let raw_path = req.path.unwrap_or("");
                    let path = raw_path.split('?').next().unwrap_or(raw_path);
                    let mut origin = None;
                    let mut auth = None;
                    for h in req.headers.iter() {
                        if h.name.eq_ignore_ascii_case("origin") {
                            origin = std::str::from_utf8(h.value).ok().map(str::trim);
                        } else if h.name.eq_ignore_ascii_case("authorization") {
                            auth = std::str::from_utf8(h.value).ok().map(str::trim);
                        }
                    }
                    break (method, path, origin, auth);
                }
                httparse::Status::Partial => {
                    if filled == buf.len() {
                        return Err(PluginError::Http(
                            "HTTP request headers exceeded 4 KiB limit".into(),
                        ));
                    }
                }
            }
        };

        let mut cors_buf = [0u8; 320];
        let mut cors_len = 0usize;
        if self.config.cors.enabled
            && let Some(origin) = client_origin
            && !origin.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
        {
            if self.cors_allow_any {
                cors_buf[..CORS_ALLOW_ANY.len()].copy_from_slice(CORS_ALLOW_ANY);
                cors_len = CORS_ALLOW_ANY.len();
            } else if self
                .config
                .cors
                .allow_origins
                .iter()
                .any(|o| o.eq_ignore_ascii_case(origin))
            {
                cors_len = format_cors_origin_header(&mut cors_buf, origin.as_bytes());
            }
        }
        let cors_header = &cors_buf[..cors_len];

        if self.config.cors.enabled && method.eq_ignore_ascii_case("OPTIONS") {
            let head = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n";
            stream.write_all(head).await?;
            stream.write_all(cors_header).await?;
            stream.write_all(&self.options_suffix).await?;
            stream.flush().await?;
            return Ok(());
        }

        let is_get = method.eq_ignore_ascii_case("GET");
        let is_head = method.eq_ignore_ascii_case("HEAD");
        if !is_get && !is_head {
            stream.write_all(METHOD_NOT_ALLOWED).await?;
            stream.flush().await?;
            return Ok(());
        }

        if path == "/healthz" {
            let head = b"HTTP/1.1 200 OK\r\n\
                         Content-Type: text/plain; charset=utf-8\r\n\
                         Content-Length: 2\r\n\
                         Connection: close\r\n\r\n";
            stream.write_all(head).await?;
            if !is_head {
                stream.write_all(b"OK").await?;
            }
            stream.flush().await?;
            return Ok(());
        }

        if let Some(expected_auth) = &self.expected_auth_header {
            let authorized =
                client_auth.is_some_and(|auth| constant_time_eq(auth.as_bytes(), expected_auth));
            if !authorized {
                stream.write_all(self.unauthorized_resp).await?;
                stream.flush().await?;
                return Ok(());
            }
        }

        if path == self.config.path {
            let snapshot = self.metrics.snapshot();
            let max_buffer_bytes = self.config.scrape.max_buffer_size_kb * 1024;
            let mut body_buf = self.buffer_pool.acquire();

            match PrometheusTemplate::format_snapshot_into(&snapshot, &mut body_buf, max_buffer_bytes) {
                Ok(()) => {
                    let mut header_buf = [0u8; 512];
                    let header_len =
                        format_http_200_header(&mut header_buf, body_buf.len(), cors_header);
                    stream.write_all(&header_buf[..header_len]).await?;
                    if !is_head {
                        stream.write_all(&body_buf).await?;
                    }
                    stream.flush().await?;
                }
                Err(PluginError::BufferOverflow(limit_kb)) => {
                    let err_msg = format!("Metrics output exceeded {limit_kb} KB limit");
                    write_error_response(stream, 500, "Internal Server Error", &err_msg).await?;
                }
                Err(e) => {
                    write_error_response(stream, 500, "Internal Server Error", &e.to_string()).await?;
                }
            }
        } else {
            let response = b"HTTP/1.1 404 Not Found\r\n\
                             Content-Type: text/plain; charset=utf-8\r\n\
                             Content-Length: 9\r\n\
                             Connection: close\r\n\r\n\
                             Not Found";
            stream.write_all(response).await?;
            stream.flush().await?;
        }

        Ok(())
    }
}

fn build_prometheus_tls_config(
    cert_pem: &str,
    key_pem: &str,
    client_ca_pem: Option<&str>,
) -> Result<Arc<rustls::ServerConfig>, PluginError> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PluginError::Tls(format!("Failed to parse certificate PEM: {e}")))?;
    if certs.is_empty() {
        return Err(PluginError::Tls("Certificate PEM contains no certificates".into()));
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|e| PluginError::Tls(format!("Failed to parse private key PEM: {e}")))?;

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| PluginError::Tls(format!("Invalid TLS protocol versions: {e}")))?;

    let builder = if let Some(ca_pem) = client_ca_pem {
        let mut roots = rustls::RootCertStore::empty();
        let ca_certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(ca_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| PluginError::Tls(format!("Failed to parse CA PEM: {e}")))?;
        for cert in ca_certs {
            roots
                .add(cert)
                .map_err(|e| PluginError::Tls(format!("Failed to add CA cert: {e}")))?;
        }
        let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|e| PluginError::Tls(format!("Failed to build mTLS verifier: {e}")))?;
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    };

    let mut cfg = builder
        .with_single_cert(certs, key)
        .map_err(|e| PluginError::Tls(format!("Invalid server cert/key: {e}")))?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

#[inline]
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    core::hint::black_box(diff) == 0
}

fn format_cors_origin_header(out: &mut [u8; 320], origin: &[u8]) -> usize {
    const PREFIX: &[u8] = b"Access-Control-Allow-Origin: ";
    const SUFFIX: &[u8] = b"\r\nVary: Origin\r\n";
    let needed = PREFIX.len() + origin.len() + SUFFIX.len();
    if needed > out.len() {
        return 0;
    }
    let mut curr = 0;
    out[curr..curr + PREFIX.len()].copy_from_slice(PREFIX);
    curr += PREFIX.len();
    out[curr..curr + origin.len()].copy_from_slice(origin);
    curr += origin.len();
    out[curr..curr + SUFFIX.len()].copy_from_slice(SUFFIX);
    curr + SUFFIX.len()
}

fn format_http_200_header(out: &mut [u8; 512], content_len: usize, cors_header: &[u8]) -> usize {
    const P1: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\nContent-Length: ";
    const P2: &[u8] = b"\r\nConnection: close\r\n";

    let mut curr = 0;
    out[curr..curr + P1.len()].copy_from_slice(P1);
    curr += P1.len();

    let mut len_digits = [0u8; 24];
    let len_str_len = fast_write_u64_slice(&mut len_digits, content_len as u64);
    out[curr..curr + len_str_len].copy_from_slice(&len_digits[..len_str_len]);
    curr += len_str_len;

    out[curr..curr + P2.len()].copy_from_slice(P2);
    curr += P2.len();

    if !cors_header.is_empty() && curr + cors_header.len() + 2 <= out.len() {
        out[curr..curr + cors_header.len()].copy_from_slice(cors_header);
        curr += cors_header.len();
    }

    out[curr..curr + 2].copy_from_slice(b"\r\n");
    curr + 2
}

async fn write_error_response(
    stream: &mut ExporterStream,
    code: u16,
    reason: &str,
    msg: &str,
) -> Result<(), PluginError> {
    let response = format!(
        "HTTP/1.1 {code} {reason}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {msg}",
        msg.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}
