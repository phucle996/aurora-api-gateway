use std::fmt;
use std::sync::Arc;

use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::arena::ReadyAcquire;
use crate::config::EtpTransportSecurity;
use crate::error::EtpError;
use crate::mysql::config::MysqlEtpConfig;
use crate::mysql::lease::MysqlLease;
use crate::pool::PoolCore;
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream};

const CLIENT_CONNECT_WITH_DB: u32 = 0x0000_0008;
const CLIENT_PROTOCOL_41: u32 = 0x0000_0200;
const CLIENT_SSL: u32 = 0x0000_0800;
const CLIENT_SECURE_CONNECTION: u32 = 0x0000_8000;
const CLIENT_PLUGIN_AUTH: u32 = 0x0008_0000;
const CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA: u32 = 0x0020_0000;

pub struct MysqlEtp {
    pub config: MysqlEtpConfig,
    blueprint: ColdConnectBlueprint,
    pub(crate) core: PoolCore<EtpStream>,
    has_tls: bool,
}

impl fmt::Debug for MysqlEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MysqlEtp")
            .field("id", &self.config.id)
            .field("host", &self.config.host)
            .field("port", &self.config.port)
            .field("database", &self.config.database)
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl MysqlEtp {
    pub fn from_compiled(config: MysqlEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: MysqlEtpConfig) -> Result<Self, EtpError> {
        let tls_target = config
            .tls
            .as_ref()
            .map(|c| build_tls_target_for_host(&config.id, &config.host, c))
            .transpose()?;
        let has_tls = tls_target.is_some();
        let core = PoolCore::new(&config.pool);
        let blueprint = ColdConnectBlueprint::new_with_seed(
            &config.id,
            &config.host,
            config.port,
            config.seed_ip,
            tls_target,
            core.connect_timeout(),
        );

        Ok(Self {
            config,
            blueprint,
            core,
            has_tls,
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_authenticated(&self) -> Result<EtpStream, EtpError> {
        let id = &self.config.id;
        let username = &self.config.username;
        let password = self.config.password.as_deref().unwrap_or("");
        let database = self.config.database.as_deref();
        let has_tls = self.has_tls;
        let connect_timeout = self.core.connect_timeout();
        let timeout_ms = u64::try_from(connect_timeout.as_millis()).unwrap_or(u64::MAX);

        let (mut stream, mut seq, greeting) = match self.config.security {
            EtpTransportSecurity::Plain => {
                let mut stream = self.blueprint.connect_stream().await?;
                let (seq, greeting_pkt) =
                    match tokio::time::timeout(connect_timeout, read_mysql_packet(&mut stream))
                        .await
                    {
                        Ok(res) => res?,
                        Err(_) => {
                            return Err(EtpError::Timeout {
                                id: id.clone(),
                                timeout_ms,
                            });
                        }
                    };
                let greeting = parse_handshake_v10(&greeting_pkt, id)?;
                (stream, seq, greeting)
            }
            EtpTransportSecurity::StartTls => {
                let mut tcp = self.blueprint.connect_tcp().await?;
                let mut caps = CLIENT_SSL
                    | CLIENT_PROTOCOL_41
                    | CLIENT_SECURE_CONNECTION
                    | CLIENT_PLUGIN_AUTH
                    | CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA;
                if database.is_some() {
                    caps |= CLIENT_CONNECT_WITH_DB;
                }
                let ssl_req = build_ssl_request(caps);
                let negotiate = async {
                    let (srv_seq, greeting_pkt) = read_mysql_packet(&mut tcp).await?;
                    let greeting = parse_handshake_v10(&greeting_pkt, id)?;
                    if (greeting.server_caps & CLIENT_SSL) == 0 {
                        return Err(EtpError::Tls(format!(
                            "MySQL '{id}' server does not advertise CLIENT_SSL capability for StartTLS"
                        )));
                    }
                    let ssl_seq = srv_seq.wrapping_add(1);
                    write_mysql_packet(&mut tcp, ssl_seq, &ssl_req).await?;
                    Ok((ssl_seq, greeting))
                };
                let (ssl_seq, greeting) = match tokio::time::timeout(connect_timeout, negotiate).await {
                    Ok(res) => res?,
                    Err(_) => {
                        return Err(EtpError::Timeout {
                            id: id.clone(),
                            timeout_ms,
                        });
                    }
                };
                let stream = self.blueprint.upgrade_tls(tcp).await?;
                (stream, ssl_seq, greeting)
            }
            other => {
                return Err(EtpError::Config(format!(
                    "MySQL '{id}' unsupported transport security '{other}'"
                )));
            }
        };

        let handshake = async {
            let mut active_plugin = greeting.auth_plugin_name;
            let auth_token = compute_auth_token(&active_plugin, password, &greeting.scramble, id)?;
            let mut caps = CLIENT_PROTOCOL_41
                | CLIENT_SECURE_CONNECTION
                | CLIENT_PLUGIN_AUTH
                | CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA;
            if has_tls {
                caps |= CLIENT_SSL;
            }
            if database.is_some() {
                caps |= CLIENT_CONNECT_WITH_DB;
            }

            let response =
                build_handshake_response_41(caps, username, &auth_token, database, &active_plugin);
            seq = seq.wrapping_add(1);
            write_mysql_packet(&mut stream, seq, &response).await?;

            loop {
                let (srv_seq, packet) = read_mysql_packet(&mut stream).await?;
                seq = srv_seq;
                if packet.is_empty() {
                    return Err(EtpError::Config(format!(
                        "MySQL '{id}' returned empty handshake packet"
                    )));
                }
                match packet[0] {
                    0x00 => return Ok(stream),
                    0xFF => {
                        let msg = parse_mysql_err(&packet);
                        return Err(EtpError::Config(format!("MySQL '{id}' auth error: {msg}")));
                    }
                    0xFE => {
                        let rest = &packet[1..];
                        let nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
                        active_plugin = String::from_utf8_lossy(&rest[..nul]).into_owned();
                        let scramble_raw = &rest[(nul + 1).min(rest.len())..];
                        let scramble = scramble_raw.strip_suffix(b"\0").unwrap_or(scramble_raw);
                        let reply = compute_auth_token(&active_plugin, password, scramble, id)?;
                        seq = seq.wrapping_add(1);
                        write_mysql_packet(&mut stream, seq, &reply).await?;
                    }
                    0x01 => {
                        if packet.len() >= 2 && packet[1] == 0x03 {
                            continue;
                        }
                        if packet.len() >= 2 && packet[1] == 0x04 {
                            if !has_tls {
                                return Err(EtpError::Config(format!(
                                    "MySQL '{id}' requires TLS for caching_sha2_password full auth"
                                )));
                            }
                            let mut pw_buf = Vec::with_capacity(password.len() + 1);
                            pw_buf.extend_from_slice(password.as_bytes());
                            pw_buf.push(0);
                            seq = seq.wrapping_add(1);
                            write_mysql_packet(&mut stream, seq, &pw_buf).await?;
                            continue;
                        }
                        return Err(EtpError::Config(format!(
                            "MySQL '{id}' sent unsupported AuthMoreData payload"
                        )));
                    }
                    other => {
                        return Err(EtpError::Config(format!(
                            "MySQL '{id}' unexpected handshake header 0x{other:02x}"
                        )));
                    }
                }
            }
        };

        match tokio::time::timeout(connect_timeout, handshake).await {
            Ok(res) => res,
            Err(_) => Err(EtpError::Timeout {
                id: self.config.id.clone(),
                timeout_ms,
            }),
        }
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_authenticated().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<MysqlLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(MysqlLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<MysqlLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_authenticated())
            .await?;
        Ok(MysqlLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "MySQL",
            |p| async move { p.connect_authenticated().await },
        );
    }
}

struct HandshakeV10 {
    scramble: Vec<u8>,
    server_caps: u32,
    auth_plugin_name: String,
}

fn parse_handshake_v10(pkt: &[u8], id: &str) -> Result<HandshakeV10, EtpError> {
    if pkt.is_empty() || pkt[0] != 0x0A {
        return Err(EtpError::Config(format!(
            "MySQL '{id}' expected protocol v10 greeting (0x0a)"
        )));
    }
    let mut pos = 1usize;
    let ver_end = pkt[pos..]
        .iter()
        .position(|&b| b == 0)
        .map(|rel| pos + rel)
        .ok_or_else(|| EtpError::Config(format!("MySQL '{id}' malformed greeting version")))?;
    pos = ver_end + 1;

    if pkt.len() < pos + 31 {
        return Err(EtpError::Config(format!(
            "MySQL '{id}' truncated HandshakeV10 packet"
        )));
    }
    let part1 = &pkt[pos + 4..pos + 12];
    let cap_low = u16::from_le_bytes([pkt[pos + 13], pkt[pos + 14]]) as u32;
    let cap_high = u16::from_le_bytes([pkt[pos + 18], pkt[pos + 19]]) as u32;
    let caps = cap_low | (cap_high << 16);
    let auth_len = pkt[pos + 20] as usize;
    pos += 31;

    let mut scramble = Vec::with_capacity(20);
    scramble.extend_from_slice(part1);

    let part2_len = auth_len.saturating_sub(8).max(13);
    if pkt.len() < pos + part2_len {
        return Err(EtpError::Config(format!(
            "MySQL '{id}' truncated HandshakeV10 scramble"
        )));
    }
    let part2 = &pkt[pos..pos + part2_len];
    let part2_clean = part2.strip_suffix(b"\0").unwrap_or(part2);
    scramble.extend_from_slice(part2_clean);
    pos += part2_len;

    let auth_plugin_name = if (caps & CLIENT_PLUGIN_AUTH) != 0 && pos < pkt.len() {
        let name_end = pkt[pos..]
            .iter()
            .position(|&b| b == 0)
            .map(|rel| pos + rel)
            .unwrap_or(pkt.len());
        String::from_utf8_lossy(&pkt[pos..name_end]).into_owned()
    } else {
        "mysql_native_password".to_string()
    };

    Ok(HandshakeV10 {
        scramble,
        server_caps: caps,
        auth_plugin_name,
    })
}

fn compute_auth_token(
    plugin: &str,
    password: &str,
    scramble: &[u8],
    id: &str,
) -> Result<Vec<u8>, EtpError> {
    if password.is_empty() {
        return Ok(Vec::new());
    }
    match plugin {
        "mysql_native_password" => {
            let s1 = digest(&SHA1_FOR_LEGACY_USE_ONLY, password.as_bytes());
            let s2 = digest(&SHA1_FOR_LEGACY_USE_ONLY, s1.as_ref());
            let mut ctx = ring::digest::Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
            ctx.update(scramble);
            ctx.update(s2.as_ref());
            let mixed = ctx.finish();
            let mut out = vec![0u8; 20];
            for (dst, (a, b)) in out
                .iter_mut()
                .zip(s1.as_ref().iter().zip(mixed.as_ref().iter()))
            {
                *dst = a ^ b;
            }
            Ok(out)
        }
        "caching_sha2_password" => {
            let s1 = digest(&SHA256, password.as_bytes());
            let s2 = digest(&SHA256, s1.as_ref());
            let mut ctx = ring::digest::Context::new(&SHA256);
            ctx.update(s2.as_ref());
            ctx.update(scramble);
            let mixed = ctx.finish();
            let mut out = vec![0u8; 32];
            for (dst, (a, b)) in out
                .iter_mut()
                .zip(s1.as_ref().iter().zip(mixed.as_ref().iter()))
            {
                *dst = a ^ b;
            }
            Ok(out)
        }
        "mysql_clear_password" => {
            let mut out = Vec::with_capacity(password.len() + 1);
            out.extend_from_slice(password.as_bytes());
            out.push(0);
            Ok(out)
        }
        other => Err(EtpError::Config(format!(
            "MySQL '{id}' unsupported auth plugin '{other}'"
        ))),
    }
}

fn build_ssl_request(caps: u32) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0..4].copy_from_slice(&caps.to_le_bytes());
    buf[4..8].copy_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
    buf[8] = 45;
    buf
}

fn build_handshake_response_41(
    caps: u32,
    username: &str,
    auth_token: &[u8],
    database: Option<&str>,
    plugin_name: &str,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(128);
    buf.extend_from_slice(&caps.to_le_bytes());
    buf.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
    buf.push(45);
    buf.extend_from_slice(&[0u8; 23]);
    buf.extend_from_slice(username.as_bytes());
    buf.push(0);
    let auth_len = auth_token.len();
    if auth_len < 251 {
        buf.push(auth_len as u8);
    } else if auth_len <= u16::MAX as usize {
        buf.push(0xfc);
        buf.extend_from_slice(&(auth_len as u16).to_le_bytes());
    } else {
        buf.push(0xfd);
        buf.extend_from_slice(&[
            (auth_len & 0xff) as u8,
            ((auth_len >> 8) & 0xff) as u8,
            ((auth_len >> 16) & 0xff) as u8,
        ]);
    }
    buf.extend_from_slice(auth_token);
    if let Some(db) = database {
        buf.extend_from_slice(db.as_bytes());
        buf.push(0);
    }
    buf.extend_from_slice(plugin_name.as_bytes());
    buf.push(0);
    buf
}

async fn write_mysql_packet<S: AsyncWrite + Unpin>(
    stream: &mut S,
    seq: u8,
    payload: &[u8],
) -> Result<(), EtpError> {
    let len = payload.len() as u32;
    let header = [
        (len & 0xff) as u8,
        ((len >> 8) & 0xff) as u8,
        ((len >> 16) & 0xff) as u8,
        seq,
    ];
    stream.write_all(&header).await?;
    stream.write_all(payload).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_mysql_packet<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(u8, Vec<u8>), EtpError> {
    let mut header = [0u8; 4];
    stream.read_exact(&mut header).await?;
    let len = (header[0] as usize) | ((header[1] as usize) << 8) | ((header[2] as usize) << 16);
    let seq = header[3];
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload).await?;
    }
    Ok((seq, payload))
}

fn parse_mysql_err(packet: &[u8]) -> String {
    if packet.len() < 3 {
        return "unknown mysql error".to_string();
    }
    let code = u16::from_le_bytes([packet[1], packet[2]]);
    let msg_start = if packet.len() > 9 && packet[3] == b'#' {
        9
    } else {
        3
    };
    let msg = String::from_utf8_lossy(&packet[msg_start..]);
    format!("[{code}] {msg}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mysql_native_and_caching_sha2_tokens() {
        let scramble = [0x11u8; 20];
        let native = compute_auth_token("mysql_native_password", "pw123", &scramble, "m").unwrap();
        assert_eq!(native.len(), 20);
        let sha2 = compute_auth_token("caching_sha2_password", "pw123", &scramble, "m").unwrap();
        assert_eq!(sha2.len(), 32);
        let empty = compute_auth_token("mysql_native_password", "", &scramble, "m").unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn test_mysql_clear_password_long_token_uses_lenenc() {
        let token = vec![b't'; 301];
        let pkt = build_handshake_response_41(0, "iam", &token, None, "mysql_clear_password");
        assert_eq!(pkt[36], 0xfc, "expected 2-byte MySQL lenenc prefix 0xfc");
        assert_eq!(u16::from_le_bytes([pkt[37], pkt[38]]), 301);
        assert_eq!(&pkt[39..39 + 301], token.as_slice());
    }
}
