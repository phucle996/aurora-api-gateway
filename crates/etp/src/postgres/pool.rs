use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ring::digest::{SHA256, digest};
use ring::hmac;
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};

use crate::arena::ReadyAcquire;
use crate::config::EtpTransportSecurity;
use crate::error::EtpError;
use crate::pool::PoolCore;
use crate::postgres::config::PostgresEtpConfig;
use crate::postgres::lease::PostgresLease;
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream};

pub struct PostgresEtp {
    pub config: PostgresEtpConfig,
    blueprint: ColdConnectBlueprint,
    startup_packet: Box<[u8]>,
    pub(crate) core: PoolCore<EtpStream>,
}

impl fmt::Debug for PostgresEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresEtp")
            .field("id", &self.config.id)
            .field("host", &self.config.host)
            .field("port", &self.config.port)
            .field("database", &self.config.database)
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl PostgresEtp {
    pub fn from_compiled(config: PostgresEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: PostgresEtpConfig) -> Result<Self, EtpError> {
        let tls_target = config
            .tls
            .as_ref()
            .map(|c| build_tls_target_for_host(&config.id, &config.host, c))
            .transpose()?;
        let core = PoolCore::new(&config.pool);
        let blueprint = ColdConnectBlueprint::new_with_seed(
            &config.id,
            &config.host,
            config.port,
            config.seed_ip,
            tls_target,
            core.connect_timeout(),
        );
        let startup_packet = build_startup_packet(
            &config.username,
            &config.database,
            config.application_name.as_deref(),
        )
        .into_boxed_slice();

        Ok(Self {
            config,
            blueprint,
            startup_packet,
            core,
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_authenticated(&self) -> Result<EtpStream, EtpError> {
        const PG_SSL_REQUEST: [u8; 8] = [0x00, 0x00, 0x00, 0x08, 0x04, 0xd2, 0x16, 0x2f];
        let id = &self.config.id;
        let connect_timeout = self.core.connect_timeout();
        let timeout_ms = u64::try_from(connect_timeout.as_millis()).unwrap_or(u64::MAX);

        let mut stream = match self.config.security {
            EtpTransportSecurity::Plain => self.blueprint.connect_stream().await?,
            EtpTransportSecurity::StartTls => {
                let mut tcp = self.blueprint.connect_tcp().await?;
                let negotiate = async {
                    tcp.write_all(&PG_SSL_REQUEST).await?;
                    tcp.flush().await?;
                    let mut reply = [0u8; 1];
                    tcp.read_exact(&mut reply).await?;
                    if reply[0] != b'S' {
                        return Err(EtpError::Tls(format!(
                            "Postgres '{id}' server rejected StartTLS SSLRequest (reply: {:?})",
                            char::from(reply[0])
                        )));
                    }
                    Ok(())
                };
                match tokio::time::timeout(connect_timeout, negotiate).await {
                    Ok(res) => res?,
                    Err(_) => {
                        return Err(EtpError::Timeout {
                            id: id.clone(),
                            timeout_ms,
                        });
                    }
                }
                self.blueprint.upgrade_tls(tcp).await?
            }
            other => {
                return Err(EtpError::Config(format!(
                    "Postgres '{id}' unsupported transport security '{other}'"
                )));
            }
        };

        let username = &self.config.username;
        let password = self.config.password.as_deref();
        let startup = &self.startup_packet;

        let handshake = async {
            stream.write_all(startup).await?;
            stream.flush().await?;

            let mut scram_state: Option<ScramClientState> = None;

            loop {
                let (msg_type, payload) = read_pg_message(&mut stream).await?;
                match msg_type {
                    b'R' => {
                        if payload.len() < 4 {
                            return Err(EtpError::Config(format!(
                                "Postgres '{id}' sent truncated Auth packet"
                            )));
                        }
                        let auth_code =
                            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                        match auth_code {
                            0 => {}
                            3 => {
                                let pw = password.ok_or_else(|| {
                                    EtpError::Config(format!(
                                        "Postgres '{id}' requires Cleartext password"
                                    ))
                                })?;
                                let mut body = Vec::with_capacity(pw.len() + 1);
                                body.extend_from_slice(pw.as_bytes());
                                body.push(0);
                                write_pg_message(&mut stream, b'p', &body).await?;
                            }
                            5 => {
                                if payload.len() < 8 {
                                    return Err(EtpError::Config(format!(
                                        "Postgres '{id}' sent truncated MD5 salt"
                                    )));
                                }
                                let pw = password.ok_or_else(|| {
                                    EtpError::Config(format!(
                                        "Postgres '{id}' requires MD5 password"
                                    ))
                                })?;
                                let salt = [payload[4], payload[5], payload[6], payload[7]];
                                let digest_str = pg_md5_password(username, pw, salt);
                                let mut body = Vec::with_capacity(digest_str.len() + 1);
                                body.extend_from_slice(digest_str.as_bytes());
                                body.push(0);
                                write_pg_message(&mut stream, b'p', &body).await?;
                            }
                            10 => {
                                let pw = password.ok_or_else(|| {
                                    EtpError::Config(format!(
                                        "Postgres '{id}' requires SCRAM-SHA-256 password"
                                    ))
                                })?;
                                let mechs = &payload[4..];
                                if !contains_mech(mechs, b"SCRAM-SHA-256") {
                                    return Err(EtpError::Config(format!(
                                        "Postgres '{id}' offered unsupported SASL mechanisms"
                                    )));
                                }
                                let (state, client_first) = ScramClientState::start(pw)?;
                                scram_state = Some(state);

                                let mech_name = b"SCRAM-SHA-256\0";
                                let mut body =
                                    Vec::with_capacity(mech_name.len() + 4 + client_first.len());
                                body.extend_from_slice(mech_name);
                                body.extend_from_slice(&(client_first.len() as i32).to_be_bytes());
                                body.extend_from_slice(client_first.as_bytes());
                                write_pg_message(&mut stream, b'p', &body).await?;
                            }
                            11 => {
                                let state = scram_state.as_mut().ok_or_else(|| {
                                    EtpError::Config(format!(
                                        "Postgres '{id}' sent unexpected SASLContinue"
                                    ))
                                })?;
                                let server_first =
                                    std::str::from_utf8(&payload[4..]).map_err(|_| {
                                        EtpError::Config(format!(
                                            "Postgres '{id}' sent invalid UTF-8 SCRAM challenge"
                                        ))
                                    })?;
                                let client_final = state.handle_server_first(server_first, id)?;
                                write_pg_message(&mut stream, b'p', client_final.as_bytes())
                                    .await?;
                            }
                            12 => {
                                let state = scram_state.take().ok_or_else(|| {
                                    EtpError::Config(format!(
                                        "Postgres '{id}' sent unexpected SASLFinal"
                                    ))
                                })?;
                                let server_final =
                                    std::str::from_utf8(&payload[4..]).map_err(|_| {
                                        EtpError::Config(format!(
                                            "Postgres '{id}' sent invalid UTF-8 SCRAM final"
                                        ))
                                    })?;
                                state.verify_server_final(server_final, id)?;
                            }
                            other => {
                                return Err(EtpError::Config(format!(
                                    "Postgres '{id}' requested unsupported auth method {other}"
                                )));
                            }
                        }
                    }
                    b'Z' => return Ok(stream),
                    b'S' | b'K' | b'N' => {}
                    b'E' => {
                        let msg = parse_pg_error(&payload);
                        return Err(EtpError::Config(format!("Postgres '{id}' error: {msg}")));
                    }
                    other => {
                        return Err(EtpError::Config(format!(
                            "Postgres '{id}' unexpected startup frame type '{}'",
                            char::from(other)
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

    pub fn try_acquire(self: &Arc<Self>) -> Option<PostgresLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(PostgresLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<PostgresLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_authenticated())
            .await?;
        Ok(PostgresLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "Postgres",
            |p| async move { p.connect_authenticated().await },
        );
    }
}

fn build_startup_packet(username: &str, database: &str, application_name: Option<&str>) -> Vec<u8> {
    let mut params = Vec::with_capacity(128);
    params.extend_from_slice(&[0u8; 4]);
    params.extend_from_slice(&196_608u32.to_be_bytes());

    let push_kv = |buf: &mut Vec<u8>, k: &[u8], v: &[u8]| {
        buf.extend_from_slice(k);
        buf.push(0);
        buf.extend_from_slice(v);
        buf.push(0);
    };
    push_kv(&mut params, b"user", username.as_bytes());
    push_kv(&mut params, b"database", database.as_bytes());
    push_kv(&mut params, b"client_encoding", b"UTF8");
    if let Some(app) = application_name {
        push_kv(&mut params, b"application_name", app.as_bytes());
    }
    params.push(0);

    let len = params.len() as u32;
    params[0..4].copy_from_slice(&len.to_be_bytes());
    params
}

async fn write_pg_message(
    stream: &mut EtpStream,
    msg_type: u8,
    body: &[u8],
) -> Result<(), EtpError> {
    let total_len = (4 + body.len()) as u32;
    let mut header = [0u8; 5];
    header[0] = msg_type;
    header[1..5].copy_from_slice(&total_len.to_be_bytes());
    stream.write_all(&header).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_pg_message(stream: &mut EtpStream) -> Result<(u8, Vec<u8>), EtpError> {
    let mut header = [0u8; 5];
    stream.read_exact(&mut header).await?;
    let msg_type = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    if !(4..=16 * 1024 * 1024).contains(&len) {
        return Err(EtpError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Postgres frame length out of bounds: {len}"),
        )));
    }
    let payload_len = (len - 4) as usize;
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        stream.read_exact(&mut payload).await?;
    }
    Ok((msg_type, payload))
}

fn parse_pg_error(payload: &[u8]) -> String {
    let mut idx = 0usize;
    let mut message = None;
    let mut code = None;
    while idx < payload.len() {
        let tag = payload[idx];
        idx += 1;
        if tag == 0 {
            break;
        }
        let end = payload[idx..]
            .iter()
            .position(|&b| b == 0)
            .map(|rel| idx + rel)
            .unwrap_or(payload.len());
        let val = String::from_utf8_lossy(&payload[idx..end]).into_owned();
        idx = (end + 1).min(payload.len());
        match tag {
            b'M' => message = Some(val),
            b'C' => code = Some(val),
            _ => {}
        }
    }
    match (code, message) {
        (Some(c), Some(m)) => format!("[{c}] {m}"),
        (None, Some(m)) => m,
        (Some(c), None) => c,
        (None, None) => "unknown postgresql error".to_string(),
    }
}

fn contains_mech(mut mechs: &[u8], target: &[u8]) -> bool {
    while !mechs.is_empty() {
        if mechs[0] == 0 {
            break;
        }
        let end = mechs.iter().position(|&b| b == 0).unwrap_or(mechs.len());
        if &mechs[..end] == target {
            return true;
        }
        mechs = &mechs[(end + 1).min(mechs.len())..];
    }
    false
}

struct ScramClientState {
    password: String,
    client_nonce: String,
    client_first_bare: String,
    expected_server_sig: Option<Vec<u8>>,
}

impl ScramClientState {
    fn start(password: &str) -> Result<(Self, String), EtpError> {
        let mut nonce_bytes = [0u8; 18];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| EtpError::Config("SCRAM nonce CSPRNG failure".to_string()))?;
        let client_nonce = B64.encode(nonce_bytes);
        let client_first_bare = format!("n=,r={client_nonce}");
        let client_first = format!("n,,{client_first_bare}");
        Ok((
            Self {
                password: password.to_string(),
                client_nonce,
                client_first_bare,
                expected_server_sig: None,
            },
            client_first,
        ))
    }

    fn handle_server_first(&mut self, server_first: &str, id: &str) -> Result<String, EtpError> {
        let mut nonce = None;
        let mut salt_b64 = None;
        let mut iter = None;
        for part in server_first.split(',') {
            if let Some(v) = part.strip_prefix("r=") {
                nonce = Some(v);
            } else if let Some(v) = part.strip_prefix("s=") {
                salt_b64 = Some(v);
            } else if let Some(v) = part.strip_prefix("i=") {
                iter = v.parse::<u32>().ok();
            }
        }
        let full_nonce = nonce.ok_or_else(|| {
            EtpError::Config(format!("Postgres '{id}' SCRAM server-first missing nonce"))
        })?;
        if !full_nonce.starts_with(&self.client_nonce) {
            return Err(EtpError::Config(format!(
                "Postgres '{id}' SCRAM server nonce mismatch"
            )));
        }
        let salt = B64
            .decode(salt_b64.unwrap_or_default())
            .map_err(|_| EtpError::Config(format!("Postgres '{id}' invalid SCRAM salt")))?;
        let iterations = NonZeroU32::new(iter.unwrap_or(0)).ok_or_else(|| {
            EtpError::Config(format!("Postgres '{id}' invalid SCRAM iteration count"))
        })?;

        let mut salted_password = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            iterations,
            &salt,
            self.password.as_bytes(),
            &mut salted_password,
        );

        let sp_key = hmac::Key::new(hmac::HMAC_SHA256, &salted_password);
        let client_key = hmac::sign(&sp_key, b"Client Key");
        let server_key = hmac::sign(&sp_key, b"Server Key");

        let stored_key = digest(&SHA256, client_key.as_ref());
        let client_final_without_proof = format!("c=biws,r={full_nonce}");
        let auth_message = format!(
            "{},{},{}",
            self.client_first_bare, server_first, client_final_without_proof
        );

        let sk_hmac = hmac::Key::new(hmac::HMAC_SHA256, stored_key.as_ref());
        let client_sig = hmac::sign(&sk_hmac, auth_message.as_bytes());
        let mut proof = [0u8; 32];
        for (dst, (ck, cs)) in proof
            .iter_mut()
            .zip(client_key.as_ref().iter().zip(client_sig.as_ref().iter()))
        {
            *dst = ck ^ cs;
        }

        let srv_hmac = hmac::Key::new(hmac::HMAC_SHA256, server_key.as_ref());
        let expected_srv = hmac::sign(&srv_hmac, auth_message.as_bytes());
        self.expected_server_sig = Some(expected_srv.as_ref().to_vec());

        Ok(format!(
            "{client_final_without_proof},p={}",
            B64.encode(proof)
        ))
    }

    fn verify_server_final(self, server_final: &str, id: &str) -> Result<(), EtpError> {
        let Some(expected) = self.expected_server_sig else {
            return Err(EtpError::Config(format!(
                "Postgres '{id}' invalid SCRAM state on server-final"
            )));
        };
        let sig_b64 = server_final.strip_prefix("v=").ok_or_else(|| {
            EtpError::Config(format!(
                "Postgres '{id}' SCRAM server-final error: {server_final}"
            ))
        })?;
        let actual = B64.decode(sig_b64).map_err(|_| {
            EtpError::Config(format!("Postgres '{id}' invalid SCRAM server signature"))
        })?;
        if actual != expected {
            return Err(EtpError::Config(format!(
                "Postgres '{id}' SCRAM server signature verification failed"
            )));
        }
        Ok(())
    }
}

fn pg_md5_password(username: &str, password: &str, salt: [u8; 4]) -> String {
    let mut inner_in = Vec::with_capacity(password.len() + username.len());
    inner_in.extend_from_slice(password.as_bytes());
    inner_in.extend_from_slice(username.as_bytes());
    let inner_hex = md5_hex(&inner_in);

    let mut outer_in = Vec::with_capacity(36);
    outer_in.extend_from_slice(inner_hex.as_bytes());
    outer_in.extend_from_slice(&salt);
    let outer_hex = md5_hex(&outer_in);
    format!("md5{outer_hex}")
}

fn md5_hex(input: &[u8]) -> String {
    let digest = md5_rfc1321(input);
    let mut hex = String::with_capacity(32);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn md5_rfc1321(data: &[u8]) -> [u8; 16] {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const TABLE: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut acc_a: u32 = 0x6745_2301;
    let mut acc_b: u32 = 0xefcd_ab89;
    let mut acc_c: u32 = 0x98ba_dcfe;
    let mut acc_d: u32 = 0x1032_5476;

    for chunk in padded.as_chunks::<64>().0 {
        let mut block = [0u32; 16];
        for (idx, word) in block.iter_mut().enumerate() {
            let off = idx * 4;
            *word =
                u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut state_a, mut state_b, mut state_c, mut state_d) = (acc_a, acc_b, acc_c, acc_d);
        for step in 0..64 {
            let (mix, word_idx) = match step {
                0..=15 => ((state_b & state_c) | ((!state_b) & state_d), step),
                16..=31 => ((state_d & state_b) | ((!state_d) & state_c), (5 * step + 1) % 16),
                32..=47 => (state_b ^ state_c ^ state_d, (3 * step + 5) % 16),
                _ => (state_c ^ (state_b | (!state_d)), (7 * step) % 16),
            };
            let next_a = state_d;
            state_d = state_c;
            state_c = state_b;
            state_b = state_b.wrapping_add(
                state_a
                    .wrapping_add(mix)
                    .wrapping_add(TABLE[step])
                    .wrapping_add(block[word_idx])
                    .rotate_left(SHIFTS[step]),
            );
            state_a = next_a;
        }
        acc_a = acc_a.wrapping_add(state_a);
        acc_b = acc_b.wrapping_add(state_b);
        acc_c = acc_c.wrapping_add(state_c);
        acc_d = acc_d.wrapping_add(state_d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&acc_a.to_le_bytes());
    out[4..8].copy_from_slice(&acc_b.to_le_bytes());
    out[8..12].copy_from_slice(&acc_c.to_le_bytes());
    out[12..16].copy_from_slice(&acc_d.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pg_md5_rfc_and_pg_vector() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        let salt = [0x01, 0x02, 0x03, 0x04];
        let res = pg_md5_password("postgres", "secret", salt);
        assert!(res.starts_with("md5"));
        assert_eq!(res.len(), 35);
    }
}
