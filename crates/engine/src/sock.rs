//! Lightweight TCP Listener & Raw Address Helpers (`aurora_engine::sock`).

use crate::lut::ip::{format_ip_bytes, parse_ip_u128, v4_to_u128};
use parking_lot::Mutex;
use std::net::{SocketAddr, TcpListener};
use std::sync::OnceLock;

#[inline]
pub const fn socket_addr_to_raw(addr: SocketAddr) -> (u128, u16) {
    match addr {
        SocketAddr::V4(v4) => (v4_to_u128(u32::from_be_bytes(v4.ip().octets())), v4.port().to_be()),
        SocketAddr::V6(v6) => (u128::from_be_bytes(v6.ip().octets()), v6.port().to_be()),
    }
}

pub fn format_raw_addr(ip: u128, port_be: u16) -> String {
    let (buf, len) = format_ip_bytes(ip);
    let ip_str = std::str::from_utf8(&buf[..len]).unwrap_or("0.0.0.0");
    let port = u16::from_be(port_be);
    if crate::lut::ip::is_v4_u128(ip) {
        format!("{ip_str}:{port}")
    } else {
        format!("[{ip_str}]:{port}")
    }
}

pub struct SocketManager {
    active_shadow: Mutex<Vec<String>>,
    active_management: Mutex<Vec<String>>,
}

impl SocketManager {
    fn new() -> Self {
        Self {
            active_shadow: Mutex::new(Vec::new()),
            active_management: Mutex::new(Vec::new()),
        }
    }

    pub fn acquire_shadow_tcp(
        &self,
        ip: u128,
        port_be: u16,
        shadow_id: &str,
    ) -> std::io::Result<TcpListener> {
        let addr_str = format_raw_addr(ip, port_be);
        let listener = TcpListener::bind(&addr_str)?;
        listener.set_nonblocking(true)?;
        let mut guard = self.active_shadow.lock();
        if !guard.iter().any(|id| id == shadow_id) {
            guard.push(shadow_id.to_string());
        }
        Ok(listener)
    }

    pub fn acquire_management_tcp(
        &self,
        ip: u128,
        port_be: u16,
        management_id: &str,
    ) -> std::io::Result<TcpListener> {
        let addr_str = format_raw_addr(ip, port_be);
        let listener = TcpListener::bind(&addr_str)?;
        listener.set_nonblocking(true)?;
        let mut guard = self.active_management.lock();
        if !guard.iter().any(|id| id == management_id) {
            guard.push(management_id.to_string());
        }
        Ok(listener)
    }

    pub fn release_shadow_tcp(&self, shadow_id: &str) {
        self.active_shadow.lock().retain(|id| id != shadow_id);
    }

    pub fn release_management_tcp(&self, management_id: &str) {
        self.active_management.lock().retain(|id| id != management_id);
    }
}

pub mod socket {
    use super::*;
    static MANAGER: OnceLock<SocketManager> = OnceLock::new();
    pub fn global_socket_manager() -> &'static SocketManager {
        MANAGER.get_or_init(SocketManager::new)
    }
}

pub fn parse_raw_addr(s: &str) -> Option<(u128, u16)> {
    let addr: SocketAddr = s.parse().ok()?;
    Some(socket_addr_to_raw(addr))
}

pub fn parse_ip_str_u128(s: &str) -> Option<u128> {
    parse_ip_u128(s.as_bytes())
}
