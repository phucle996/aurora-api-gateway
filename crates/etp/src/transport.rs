use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpStream, UdpSocket};
use tokio_rustls::client::TlsStream;

use crate::error::EtpError;
use crate::tls::CompiledTlsTarget;

#[derive(Debug)]
pub(crate) enum ColdTargetAddr {
    Ip {
        addr: SocketAddr,
    },
    Dns {
        host: Box<str>,
        port: u16,
        port_be: u16,
        cached_ip_lo: AtomicU64,
        cached_ip_hi: AtomicU64,
        cached_ip_seq: AtomicU64,
    },
}

impl Clone for ColdTargetAddr {
    fn clone(&self) -> Self {
        match self {
            Self::Ip { addr } => Self::Ip { addr: *addr },
            Self::Dns {
                host,
                port,
                port_be,
                ..
            } => {
                let ip = self.cached_ip_u128();
                Self::Dns {
                    host: host.clone(),
                    port: *port,
                    port_be: *port_be,
                    cached_ip_lo: AtomicU64::new(ip as u64),
                    cached_ip_hi: AtomicU64::new((ip >> 64) as u64),
                    cached_ip_seq: AtomicU64::new(0),
                }
            }
        }
    }
}

#[inline(always)]
pub(crate) fn ip_u128_to_socket_addr(ip_u128: u128, port_be: u16) -> SocketAddr {
    if aurora_engine::lut::ip::is_v4_u128(ip_u128) {
        SocketAddr::V4(aurora_engine::lut::ip::v4itoaddr(ip_u128, port_be))
    } else {
        SocketAddr::V6(aurora_engine::lut::ip::v6itoaddr(ip_u128, port_be))
    }
}

impl ColdTargetAddr {
    pub fn parse(host: &str, port: u16) -> Self {
        Self::parse_with_seed(host, port, None)
    }

    pub fn parse_with_seed(host: &str, port: u16, seed_ip: Option<[u8; 16]>) -> Self {
        let trimmed = host.trim();
        let clean_host = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        let port_be = port.to_be();

        if let Some(ip_u128) = aurora_engine::lut::ip::parse_ip_u128(clean_host.as_bytes()) {
            Self::Ip {
                addr: ip_u128_to_socket_addr(ip_u128, port_be),
            }
        } else {
            let seed_u128 = seed_ip.map(u128::from_le_bytes).unwrap_or(0);
            Self::Dns {
                host: clean_host.into(),
                port,
                port_be,
                cached_ip_lo: AtomicU64::new(seed_u128 as u64),
                cached_ip_hi: AtomicU64::new((seed_u128 >> 64) as u64),
                cached_ip_seq: AtomicU64::new(0),
            }
        }
    }

    #[inline]
    pub fn cached_ip_u128(&self) -> u128 {
        match self {
            Self::Ip { addr } => aurora_engine::lut::ip::encode_ip_u128(addr.ip()),
            Self::Dns {
                cached_ip_lo,
                cached_ip_hi,
                cached_ip_seq,
                ..
            } => loop {
                // Seqlock read pairs 64-bit lo/hi IP halves cleanly across concurrent DNS updates.
                let seq1 = cached_ip_seq.load(Ordering::Acquire);
                if (seq1 & 1) != 0 {
                    std::hint::spin_loop();
                    continue;
                }
                let lo = cached_ip_lo.load(Ordering::Acquire);
                let hi = cached_ip_hi.load(Ordering::Acquire);
                std::sync::atomic::fence(Ordering::Acquire);
                let seq2 = cached_ip_seq.load(Ordering::Relaxed);
                if seq1 == seq2 {
                    return ((hi as u128) << 64) | (lo as u128);
                }
            },
        }
    }

    #[inline]
    pub fn freeze_ip(&self, ip: std::net::IpAddr) {
        if let Self::Dns {
            cached_ip_lo,
            cached_ip_hi,
            cached_ip_seq,
            ..
        } = self
        {
            let ip_u128 = aurora_engine::lut::ip::encode_ip_u128(ip);
            let mut seq = cached_ip_seq.load(Ordering::Relaxed);
            loop {
                if (seq & 1) != 0 {
                    std::hint::spin_loop();
                    seq = cached_ip_seq.load(Ordering::Relaxed);
                    continue;
                }
                match cached_ip_seq.compare_exchange_weak(
                    seq,
                    seq.wrapping_add(1),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(observed) => seq = observed,
                }
            }
            std::sync::atomic::fence(Ordering::Release);
            cached_ip_lo.store(ip_u128 as u64, Ordering::Release);
            cached_ip_hi.store((ip_u128 >> 64) as u64, Ordering::Release);
            cached_ip_seq.store(seq.wrapping_add(2), Ordering::Release);
        }
    }
}

#[repr(align(64))]
#[derive(Debug, Clone)]
pub(crate) struct ColdConnectBlueprint {
    pub id: Box<str>,
    pub target: ColdTargetAddr,
    pub tls: Option<CompiledTlsTarget>,
    pub connect_timeout: Duration,
}

impl ColdConnectBlueprint {
    pub fn new(
        id: &str,
        host: &str,
        port: u16,
        tls: Option<CompiledTlsTarget>,
        connect_timeout: Duration,
    ) -> Self {
        Self::new_with_seed(id, host, port, None, tls, connect_timeout)
    }

    pub fn new_with_seed(
        id: &str,
        host: &str,
        port: u16,
        seed_ip: Option<[u8; 16]>,
        tls: Option<CompiledTlsTarget>,
        connect_timeout: Duration,
    ) -> Self {
        Self {
            id: id.into(),
            target: ColdTargetAddr::parse_with_seed(host, port, seed_ip),
            tls,
            connect_timeout,
        }
    }

    #[cold]
    pub async fn connect_stream(&self) -> Result<EtpStream, EtpError> {
        match EtpStream::connect_target(&self.target, self.tls.as_ref(), self.connect_timeout).await
        {
            Ok(stream) => Ok(stream),
            Err(EtpError::Timeout { timeout_ms, .. }) => Err(EtpError::Timeout {
                id: self.id.to_string(),
                timeout_ms,
            }),
            Err(err) => Err(err),
        }
    }

    #[cold]
    pub async fn connect_tcp(&self) -> Result<EtpStream, EtpError> {
        let timeout_ms = u64::try_from(self.connect_timeout.as_millis()).unwrap_or(u64::MAX);
        match tokio::time::timeout(self.connect_timeout, connect_tcp_target(&self.target)).await {
            Ok(Ok(tcp)) => Ok(EtpStream::Plain(tcp)),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(EtpError::Timeout {
                id: self.id.to_string(),
                timeout_ms,
            }),
        }
    }

    #[cold]
    pub async fn upgrade_tls(&self, stream: EtpStream) -> Result<EtpStream, EtpError> {
        match stream.upgrade_tls(self.tls.as_ref(), self.connect_timeout).await {
            Ok(upgraded) => Ok(upgraded),
            Err(EtpError::Timeout { timeout_ms, .. }) => Err(EtpError::Timeout {
                id: self.id.to_string(),
                timeout_ms,
            }),
            Err(err) => Err(err),
        }
    }
}

#[cold]
async fn connect_tcp_target(target: &ColdTargetAddr) -> Result<TcpStream, EtpError> {
    let tcp = match target {
        ColdTargetAddr::Ip { addr } => TcpStream::connect(*addr).await?,
        ColdTargetAddr::Dns {
            host,
            port,
            port_be,
            ..
        } => {
            let cached = target.cached_ip_u128();
            if cached != 0 {
                let cached_addr = ip_u128_to_socket_addr(cached, *port_be);
                if let Ok(stream) = TcpStream::connect(cached_addr).await {
                    stream
                } else {
                    connect_and_freeze_dns(target, host, *port).await?
                }
            } else {
                connect_and_freeze_dns(target, host, *port).await?
            }
        }
    };
    tcp.set_nodelay(true)?;
    Ok(tcp)
}

#[cold]
pub(crate) async fn connect_udp_target(
    target: &ColdTargetAddr,
    id: &str,
) -> Result<UdpSocket, EtpError> {
    let target_addr: SocketAddr = match target {
        ColdTargetAddr::Ip { addr } => *addr,
        ColdTargetAddr::Dns {
            host,
            port,
            port_be,
            ..
        } => {
            let cached = target.cached_ip_u128();
            if cached != 0 {
                ip_u128_to_socket_addr(cached, *port_be)
            } else {
                let resolved = tokio::net::lookup_host((&**host, *port))
                    .await?
                    .next()
                    .ok_or_else(|| {
                        EtpError::Config(format!(
                            "StatsD ETP '{id}' host '{host}:{port}' resolved no addresses"
                        ))
                    })?;
                target.freeze_ip(resolved.ip());
                resolved
            }
        }
    };

    let bind_addr = match target_addr {
        SocketAddr::V4(_) => "0.0.0.0:0",
        SocketAddr::V6(_) => "[::]:0",
    };
    let socket = UdpSocket::bind(bind_addr).await?;
    socket.connect(target_addr).await?;
    Ok(socket)
}

#[cold]
pub(crate) async fn connect_h2(
    stream: EtpStream,
    id: &str,
    label: &'static str,
    timeout: Duration,
) -> Result<h2::client::SendRequest<bytes::Bytes>, EtpError> {
    let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    let (send_request, connection) = tokio::time::timeout(timeout, h2::client::handshake(stream))
        .await
        .map_err(|_| EtpError::Timeout {
            id: id.to_string(),
            timeout_ms,
        })?
        .map_err(|err| {
            EtpError::Io(std::io::Error::other(format!(
                "{label} ETP '{id}' HTTP/2 handshake failed: {err}"
            )))
        })?;

    let etp_id = id.to_string();
    tokio::spawn(async move {
        if let Err(err) = connection.await {
            tracing::debug!(id = %etp_id, error = %err, "{label} ETP H2 driver exited");
        }
    });

    send_request.ready().await.map_err(|err| {
        EtpError::Io(std::io::Error::other(format!(
            "{label} ETP '{id}' HTTP/2 session not ready: {err}"
        )))
    })
}

#[derive(Debug)]
pub enum EtpStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl EtpStream {
    pub(crate) async fn connect_target(
        target: &ColdTargetAddr,
        tls: Option<&CompiledTlsTarget>,
        timeout: Duration,
    ) -> Result<Self, EtpError> {
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);

        let fut = async {
            let tcp = connect_tcp_target(target).await?;
            if let Some(tls_target) = tls {
                let tls_stream = tls_target
                    .connector
                    .connect(tls_target.server_name.clone(), tcp)
                    .await
                    .map_err(|e| EtpError::Tls(format!("TLS handshake failed: {e}")))?;
                Ok(Self::Tls(Box::new(tls_stream)))
            } else {
                Ok(Self::Plain(tcp))
            }
        };

        match tokio::time::timeout(timeout, fut).await {
            Ok(res) => res,
            Err(_) => {
                let id = match target {
                    ColdTargetAddr::Ip { addr } => addr.to_string(),
                    ColdTargetAddr::Dns { host, port, .. } => format!("{host}:{port}"),
                };
                Err(EtpError::Timeout { id, timeout_ms })
            }
        }
    }

    pub async fn connect(
        host: &str,
        port: u16,
        tls: Option<&CompiledTlsTarget>,
        timeout: Duration,
    ) -> Result<Self, EtpError> {
        let target = ColdTargetAddr::parse(host, port);
        Self::connect_target(&target, tls, timeout).await
    }

    pub async fn upgrade_tls(
        self,
        tls: Option<&CompiledTlsTarget>,
        timeout: Duration,
    ) -> Result<Self, EtpError> {
        match (self, tls) {
            (Self::Plain(tcp), Some(tls_target)) => {
                let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                match tokio::time::timeout(
                    timeout,
                    tls_target.connector.connect(tls_target.server_name.clone(), tcp),
                )
                .await
                {
                    Ok(Ok(tls_stream)) => Ok(Self::Tls(Box::new(tls_stream))),
                    Ok(Err(e)) => Err(EtpError::Tls(format!("StartTLS handshake failed: {e}"))),
                    Err(_) => Err(EtpError::Timeout {
                        id: "starttls".to_string(),
                        timeout_ms,
                    }),
                }
            }
            (Self::Tls(tls_stream), _) => Ok(Self::Tls(tls_stream)),
            (Self::Plain(_), None) => Err(EtpError::Tls(
                "StartTLS requested without compiled TLS config".to_string(),
            )),
        }
    }

    pub fn set_nodelay(&self, nodelay: bool) -> Result<(), EtpError> {
        match self {
            Self::Plain(tcp) => tcp.set_nodelay(nodelay).map_err(EtpError::Io),
            Self::Tls(tls) => tls.get_ref().0.set_nodelay(nodelay).map_err(EtpError::Io),
        }
    }

    pub fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    pub async fn write_all(&mut self, buf: &[u8]) -> Result<(), EtpError> {
        match self {
            Self::Plain(tcp) => tcp.write_all(buf).await?,
            Self::Tls(tls) => tls.write_all(buf).await?,
        }
        Ok(())
    }

    pub async fn flush(&mut self) -> Result<(), EtpError> {
        match self {
            Self::Plain(tcp) => tcp.flush().await?,
            Self::Tls(tls) => tls.flush().await?,
        }
        Ok(())
    }

    pub async fn read(&mut self, buf: &mut [u8]) -> Result<usize, EtpError> {
        let n = match self {
            Self::Plain(tcp) => tcp.read(buf).await?,
            Self::Tls(tls) => tls.read(buf).await?,
        };
        Ok(n)
    }

    pub async fn read_exact(&mut self, buf: &mut [u8]) -> Result<usize, EtpError> {
        let n = match self {
            Self::Plain(tcp) => tcp.read_exact(buf).await?,
            Self::Tls(tls) => tls.read_exact(buf).await?,
        };
        Ok(n)
    }
}

impl AsyncRead for EtpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_read(cx, buf),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for EtpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_write(cx, buf),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_flush(cx),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_shutdown(cx),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_shutdown(cx),
        }
    }
}

async fn connect_and_freeze_dns(
    target: &ColdTargetAddr,
    host: &str,
    port: u16,
) -> Result<TcpStream, EtpError> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
    if addrs.is_empty() {
        return Err(EtpError::Io(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            format!("DNS lookup for '{host}:{port}' returned no addresses"),
        )));
    }

    let mut last_err: Option<std::io::Error> = None;
    for addr in addrs {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                target.freeze_ip(addr.ip());
                return Ok(stream);
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    Err(EtpError::Io(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            format!("Failed to connect to resolved addresses for '{host}:{port}'"),
        )
    })))
}
