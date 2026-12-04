use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::watch;

const RETRY_INTERVAL: Duration = Duration::from_millis(25);
const MAX_RETRY_DURATION: Duration = Duration::from_secs(5);

fn try_bind_reuse(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.set_reuseaddr(true)?;
    // QUIRK: NGINX SIGHUP spawns replacement workers before old workers finish draining;
    // SO_REUSEPORT allows zero-downtime handoff of background management/metrics ports.
    #[cfg(unix)]
    socket.set_reuseport(true)?;
    socket.bind(addr)?;
    socket.listen(128)
}

pub(crate) async fn bind_reloadable_listener(
    addr: SocketAddr,
    shutdown: &mut watch::Receiver<bool>,
) -> std::io::Result<Option<TcpListener>> {
    let deadline = tokio::time::Instant::now() + MAX_RETRY_DURATION;
    loop {
        match try_bind_reuse(addr) {
            Ok(listener) => return Ok(Some(listener)),
            Err(e)
                if e.kind() == std::io::ErrorKind::AddrInUse
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::select! {
                    _ = tokio::time::sleep(RETRY_INTERVAL) => {}
                    res = shutdown.changed() => {
                        if res.is_err() || *shutdown.borrow() {
                            return Ok(None);
                        }
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
}
