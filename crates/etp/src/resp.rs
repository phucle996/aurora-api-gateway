use std::collections::HashMap;
use std::fmt;
use std::io::{Error, ErrorKind};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arc_swap::ArcSwap;
use tokio::sync::Mutex;

use crate::arena::ReadyAcquire;
use crate::aws_elasticache::iam::AwsIamSigner;
use crate::config::{
    EtpEntryConfig, EtpPoolSettings, format_host_port, parse_host_port_target,
    resolve_host_port, split_host_port,
};
use crate::error::EtpError;
use crate::gcp_memorystore::iam::GcpTokenProvider;
use crate::pool::PoolCore;
use crate::tls::{CompiledTlsConfig, build_tls_target_for_host};
use crate::transport::{ColdConnectBlueprint, EtpStream};

pub const MAX_INLINE_RANGES: usize = 64;
const UNASSIGNED_U8: u8 = 0xFF;
const MAX_CLUSTER_SLOTS_BULK_BYTES: usize = 1024 * 1024;
const MAX_CLUSTER_SLOTS_ARRAY_LEN: usize = 65_536;

const CRC16_TAB: [u16; 256] = [
    0x0000, 0x1021, 0x2042, 0x3063, 0x4084, 0x50a5, 0x60c6, 0x70e7, 0x8108, 0x9129, 0xa14a, 0xb16b,
    0xc18c, 0xd1ad, 0xe1ce, 0xf1ef, 0x1231, 0x0210, 0x3273, 0x2252, 0x52b5, 0x4294, 0x72f7, 0x62d6,
    0x9339, 0x8318, 0xb37b, 0xa35a, 0xd3bd, 0xc39c, 0xf3ff, 0xe3de, 0x2462, 0x3443, 0x0420, 0x1401,
    0x64e6, 0x74c7, 0x44a4, 0x5485, 0xa56a, 0xb54b, 0x8528, 0x9509, 0xe5ee, 0xf5cf, 0xc5ac, 0xd58d,
    0x3653, 0x2672, 0x1611, 0x0630, 0x76d7, 0x66f6, 0x5695, 0x46b4, 0xb75b, 0xa77a, 0x9719, 0x8738,
    0xf7df, 0xe7fe, 0xd79d, 0xc7bc, 0x48c4, 0x58e5, 0x6886, 0x78a7, 0x0840, 0x1861, 0x2802, 0x3823,
    0xc9cc, 0xd9ed, 0xe98e, 0xf9af, 0x8948, 0x9969, 0xa90a, 0xb92b, 0x5af5, 0x4ad4, 0x7ab7, 0x6a96,
    0x1a71, 0x0a50, 0x3a33, 0x2a12, 0xdbfd, 0xcbdc, 0xfbbf, 0xeb9e, 0x9b79, 0x8b58, 0xbb3b, 0xab1a,
    0x6ca6, 0x7c87, 0x4ce4, 0x5cc5, 0x2c22, 0x3c03, 0x0c60, 0x1c41, 0xedae, 0xfd8f, 0xcdec, 0xddcd,
    0xad2a, 0xbd0b, 0x8d68, 0x9d49, 0x7e97, 0x6eb6, 0x5ed5, 0x4ef4, 0x3e13, 0x2e32, 0x1e51, 0x0e70,
    0xff9f, 0xefbe, 0xdfdd, 0xcffc, 0xbf1b, 0xaf3a, 0x9f59, 0x8f78, 0x9188, 0x81a9, 0xb1ca, 0xa1eb,
    0xd10c, 0xc12d, 0xf14e, 0xe16f, 0x1080, 0x00a1, 0x30c2, 0x20e3, 0x5004, 0x4025, 0x7046, 0x6067,
    0x83b9, 0x9398, 0xa3fb, 0xb3da, 0xc33d, 0xd31c, 0xe37f, 0xf35e, 0x02b1, 0x1290, 0x22f3, 0x32d2,
    0x4235, 0x5214, 0x6277, 0x7256, 0xb5ea, 0xa5cb, 0x95a8, 0x8589, 0xf56e, 0xe54f, 0xd52c, 0xc50d,
    0x34e2, 0x24c3, 0x14a0, 0x0481, 0x7466, 0x6447, 0x5424, 0x4405, 0xa7db, 0xb7fa, 0x8799, 0x97b8,
    0xe75f, 0xf77e, 0xc71d, 0xd73c, 0x26d3, 0x36f2, 0x0691, 0x16b0, 0x6657, 0x7676, 0x4615, 0x5634,
    0xd94c, 0xc96d, 0xf90e, 0xe92f, 0x99c8, 0x89e9, 0xb98a, 0xa9ab, 0x5844, 0x4865, 0x7806, 0x6827,
    0x18c0, 0x08e1, 0x3882, 0x28a3, 0xcb7d, 0xdb5c, 0xeb3f, 0xfb1e, 0x8bf9, 0x9bd8, 0xabbb, 0xbb9a,
    0x4a75, 0x5a54, 0x6a37, 0x7a16, 0x0af1, 0x1ad0, 0x2ab3, 0x3a92, 0xfd2e, 0xed0f, 0xdd6c, 0xcd4d,
    0xbdaa, 0xad8b, 0x9de8, 0x8dc9, 0x7c26, 0x6c07, 0x5c64, 0x4c45, 0x3ca2, 0x2c83, 0x1ce0, 0x0cc1,
    0xef1f, 0xff3e, 0xcf5d, 0xdf7c, 0xaf9b, 0xbfba, 0x8fd9, 0x9ff8, 0x6e17, 0x7e36, 0x4e55, 0x5e74,
    0x2e93, 0x3eb2, 0x0ed1, 0x1ef0,
];

#[inline]
pub fn crc16_slot(key: &[u8]) -> u16 {
    let payload = if let Some(open) = key.iter().position(|&b| b == b'{') {
        let rest = &key[open + 1..];
        if let Some(close) = rest.iter().position(|&b| b == b'}')
            && close > 0
        {
            &rest[..close]
        } else {
            key
        }
    } else {
        key
    };
    let mut crc: u16 = 0;
    for &b in payload {
        let idx = ((crc >> 8) as u8 ^ b) as usize;
        crc = (crc << 8) ^ CRC16_TAB[idx];
    }
    crc & 0x3FFF
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct SlotRange(u64);

impl SlotRange {
    #[inline(always)]
    pub const fn new(start: u16, end: u16, node_idx: u16) -> Self {
        Self((start as u64) | ((end as u64) << 16) | ((node_idx as u64) << 32))
    }
    #[inline(always)]
    pub const fn start(self) -> u16 {
        self.0 as u16
    }
    #[inline(always)]
    pub const fn end(self) -> u16 {
        (self.0 >> 16) as u16
    }
    #[inline(always)]
    pub const fn node_idx(self) -> u16 {
        (self.0 >> 32) as u16
    }
}

#[derive(Clone, Debug)]
pub enum SlotMap {
    Ranges(Box<[SlotRange]>),
    Dense4Bit(Box<[u8]>),
    DenseU8(Box<[u8]>),
}

impl Default for SlotMap {
    fn default() -> Self {
        Self::Ranges(Box::new([]))
    }
}

impl SlotMap {
    pub fn from_ranges(mut raw: Vec<(u16, u16, u16)>, total_nodes: usize) -> Self {
        if raw.is_empty() {
            return Self::default();
        }
        raw.sort_unstable_by_key(|r| r.0);
        let mut merged: Vec<SlotRange> = Vec::with_capacity(raw.len());
        for (start, end, node) in raw {
            let s = start.min(16_383);
            let e = end.min(16_383);
            if s > e {
                continue;
            }
            if let Some(last) = merged.last_mut()
                && last.node_idx() == node
                && last.end().saturating_add(1) >= s
            {
                let new_end = last.end().max(e);
                *last = SlotRange::new(last.start(), new_end, node);
                continue;
            }
            merged.push(SlotRange::new(s, e, node));
        }
        if merged.len() <= MAX_INLINE_RANGES {
            Self::Ranges(merged.into_boxed_slice())
        } else {
            build_dense_cold(&merged, total_nodes)
        }
    }

    #[inline]
    pub fn lookup(&self, slot: u16) -> Option<usize> {
        let s = slot & 0x3FFF;
        match self {
            Self::Ranges(ranges) => {
                if ranges.len() <= 8 {
                    for &r in ranges.iter() {
                        if s >= r.start() && s <= r.end() {
                            return Some(r.node_idx() as usize);
                        }
                    }
                    None
                } else {
                    let pos = ranges.partition_point(|r| r.start() <= s);
                    if pos == 0 {
                        return None;
                    }
                    let r = ranges[pos - 1];
                    if s <= r.end() {
                        Some(r.node_idx() as usize)
                    } else {
                        None
                    }
                }
            }
            Self::Dense4Bit(buf) => lookup_dense4_cold(buf, s),
            Self::DenseU8(buf) => lookup_dense8_cold(buf, s),
        }
    }

    pub fn with_moved_slot(&self, slot: u16, node_idx: u16, total_nodes: usize) -> Self {
        let s = slot & 0x3FFF;
        match self {
            Self::Ranges(ranges) => {
                let mut expanded = Vec::with_capacity(ranges.len() + 2);
                let mut placed = false;
                for &r in ranges.iter() {
                    if s < r.start() || s > r.end() {
                        expanded.push((r.start(), r.end(), r.node_idx()));
                    } else {
                        if s > r.start() {
                            expanded.push((r.start(), s - 1, r.node_idx()));
                        }
                        expanded.push((s, s, node_idx));
                        placed = true;
                        if s < r.end() {
                            expanded.push((s + 1, r.end(), r.node_idx()));
                        }
                    }
                }
                if !placed {
                    expanded.push((s, s, node_idx));
                }
                Self::from_ranges(expanded, total_nodes)
            }
            Self::Dense4Bit(buf) => patch_dense4_cold(buf, s, node_idx, total_nodes),
            Self::DenseU8(buf) => patch_dense8_cold(buf, s, node_idx),
        }
    }
}

#[cold]
#[inline(never)]
fn build_dense_cold(ranges: &[SlotRange], total_nodes: usize) -> SlotMap {
    if total_nodes <= 15 && ranges.iter().all(|r| r.node_idx() < 15) {
        let mut buf = vec![0xFFu8; 8192].into_boxed_slice();
        for &r in ranges {
            let val = (r.node_idx() as u8) & 0x0F;
            for s in r.start()..=r.end() {
                let byte_idx = (s >> 1) as usize;
                if (s & 1) == 0 {
                    buf[byte_idx] = (buf[byte_idx] & 0xF0) | val;
                } else {
                    buf[byte_idx] = (buf[byte_idx] & 0x0F) | (val << 4);
                }
            }
        }
        SlotMap::Dense4Bit(buf)
    } else {
        let mut buf = vec![UNASSIGNED_U8; 16_384].into_boxed_slice();
        for &r in ranges {
            let val = (r.node_idx().min(254)) as u8;
            for s in r.start()..=r.end() {
                buf[s as usize] = val;
            }
        }
        SlotMap::DenseU8(buf)
    }
}

#[cold]
#[inline(never)]
fn lookup_dense4_cold(buf: &[u8], slot: u16) -> Option<usize> {
    let byte = *buf.get((slot >> 1) as usize)?;
    let nib = if (slot & 1) == 0 { byte & 0x0F } else { byte >> 4 };
    if nib == 0x0F { None } else { Some(nib as usize) }
}

#[cold]
#[inline(never)]
fn lookup_dense8_cold(buf: &[u8], slot: u16) -> Option<usize> {
    let val = *buf.get(slot as usize)?;
    if val == UNASSIGNED_U8 { None } else { Some(val as usize) }
}

#[cold]
#[inline(never)]
fn patch_dense4_cold(buf: &[u8], slot: u16, node_idx: u16, total_nodes: usize) -> SlotMap {
    if total_nodes <= 15 && node_idx < 15 {
        let mut next = buf.to_vec().into_boxed_slice();
        let byte_idx = (slot >> 1) as usize;
        let val = (node_idx as u8) & 0x0F;
        if (slot & 1) == 0 {
            next[byte_idx] = (next[byte_idx] & 0xF0) | val;
        } else {
            next[byte_idx] = (next[byte_idx] & 0x0F) | (val << 4);
        }
        SlotMap::Dense4Bit(next)
    } else {
        let mut wide = vec![UNASSIGNED_U8; 16_384].into_boxed_slice();
        for s in 0..16_384u16 {
            if let Some(n) = lookup_dense4_cold(buf, s) {
                wide[s as usize] = n as u8;
            }
        }
        wide[slot as usize] = node_idx.min(254) as u8;
        SlotMap::DenseU8(wide)
    }
}

#[cold]
#[inline(never)]
fn patch_dense8_cold(buf: &[u8], slot: u16, node_idx: u16) -> SlotMap {
    let mut next = buf.to_vec().into_boxed_slice();
    next[slot as usize] = node_idx.min(254) as u8;
    SlotMap::DenseU8(next)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredSlotRange {
    pub start: u16,
    pub end: u16,
    pub host: String,
    pub port: u16,
}

#[derive(Debug)]
enum RespValue {
    Simple(String),
    Error(String),
    Integer(i64),
    Bulk(Option<Vec<u8>>),
    Array(Vec<RespValue>),
}

pub(crate) async fn fetch_cluster_slots(
    stream: &mut EtpStream,
    fallback_host: &str,
    id: &str,
) -> Result<Vec<DiscoveredSlotRange>, EtpError> {
    stream
        .write_all(b"*2\r\n$7\r\nCLUSTER\r\n$5\r\nSLOTS\r\n")
        .await?;
    stream.flush().await?;
    let root = read_resp_value(stream, 0).await?;
    let RespValue::Array(items) = root else {
        let msg = match root {
            RespValue::Error(e) => e,
            other => format!("{other:?}"),
        };
        return Err(EtpError::Config(format!(
            "Cluster '{id}' CLUSTER SLOTS failed: {msg}"
        )));
    };
    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        let RespValue::Array(fields) = entry else {
            continue;
        };
        if fields.len() < 3 {
            continue;
        }
        let Some(start) = resp_as_u16(&fields[0]) else {
            continue;
        };
        let Some(end) = resp_as_u16(&fields[1]) else {
            continue;
        };
        let RespValue::Array(master) = &fields[2] else {
            continue;
        };
        if master.len() < 2 {
            continue;
        }
        let mut host = resp_as_str(&master[0])
            .unwrap_or_default()
            .trim()
            .to_string();
        if let Some(h) = extract_hostname_meta(master.get(3)) {
            host = h;
        }
        if host.is_empty() {
            host = fallback_host.to_string();
        }
        let Some(port) = resp_as_u16(&master[1]) else {
            continue;
        };
        if port == 0 {
            continue;
        }
        out.push(DiscoveredSlotRange {
            start,
            end,
            host,
            port,
        });
    }
    if out.is_empty() {
        return Err(EtpError::Config(format!(
            "Cluster '{id}' CLUSTER SLOTS returned no master ranges"
        )));
    }
    Ok(out)
}

fn extract_hostname_meta(meta: Option<&RespValue>) -> Option<String> {
    let Some(RespValue::Array(kv)) = meta else {
        return None;
    };
    for pair in kv.as_chunks::<2>().0 {
        if let Some(k) = resp_as_str(&pair[0])
            && k.eq_ignore_ascii_case("hostname")
            && let Some(v) = resp_as_str(&pair[1])
        {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn resp_as_u16(val: &RespValue) -> Option<u16> {
    match val {
        RespValue::Integer(i) => u16::try_from(*i).ok(),
        _ => None,
    }
}

fn resp_as_str(val: &RespValue) -> Option<&str> {
    match val {
        RespValue::Bulk(Some(b)) => std::str::from_utf8(b).ok(),
        RespValue::Simple(s) => Some(s.as_str()),
        _ => None,
    }
}

fn read_resp_value<'a>(
    stream: &'a mut EtpStream,
    depth: u8,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<RespValue, EtpError>> + Send + 'a>> {
    Box::pin(async move {
        if depth > 8 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "RESP2 CLUSTER SLOTS nesting exceeded max depth",
            )));
        }
        let line = read_resp_line_bounded(stream, 32 * 1024).await?;
        let Some(prefix) = line.as_bytes().first().copied() else {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "Empty RESP2 line",
            )));
        };
        let rest = &line[1..];
        match prefix {
            b'+' => Ok(RespValue::Simple(rest.to_string())),
            b'-' => Ok(RespValue::Error(rest.to_string())),
            b':' => Ok(RespValue::Integer(rest.trim().parse::<i64>().map_err(
                |_| EtpError::Io(Error::new(ErrorKind::InvalidData, "Invalid RESP2 int")),
            )?)),
            b'$' => {
                let len = rest.trim().parse::<isize>().map_err(|_| {
                    EtpError::Io(Error::new(ErrorKind::InvalidData, "Invalid RESP2 bulk len"))
                })?;
                if len < 0 {
                    return Ok(RespValue::Bulk(None));
                }
                let n = usize::try_from(len)
                    .ok()
                    .filter(|&n| n <= MAX_CLUSTER_SLOTS_BULK_BYTES)
                    .ok_or_else(|| {
                        EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            "RESP2 bulk length exceeds CLUSTER SLOTS bound",
                        ))
                    })?;
                let mut buf = vec![0u8; n + 2];
                if !buf.is_empty() {
                    stream.read_exact(&mut buf).await?;
                }
                buf.truncate(n);
                Ok(RespValue::Bulk(Some(buf)))
            }
            b'*' => {
                let count = rest.trim().parse::<isize>().map_err(|_| {
                    EtpError::Io(Error::new(ErrorKind::InvalidData, "Invalid RESP2 array len"))
                })?;
                if count <= 0 {
                    return Ok(RespValue::Array(Vec::new()));
                }
                let count = usize::try_from(count)
                    .ok()
                    .filter(|&c| c <= MAX_CLUSTER_SLOTS_ARRAY_LEN)
                    .ok_or_else(|| {
                        EtpError::Io(Error::new(
                            ErrorKind::InvalidData,
                            "RESP2 array length exceeds CLUSTER SLOTS bound",
                        ))
                    })?;
                let mut arr = Vec::with_capacity(count.min(4096));
                for _ in 0..count {
                    arr.push(read_resp_value(stream, depth + 1).await?);
                }
                Ok(RespValue::Array(arr))
            }
            other => Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Unsupported RESP2 prefix byte 0x{other:02x}"),
            ))),
        }
    })
}

async fn read_resp_line_bounded(stream: &mut EtpStream, limit: usize) -> Result<String, EtpError> {
    let mut buf = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            return Err(EtpError::Io(Error::new(
                ErrorKind::UnexpectedEof,
                "RESP stream closed before completing line",
            )));
        }
        buf.push(byte[0]);
        if buf.len() >= 2 && buf[buf.len() - 2] == b'\r' && buf[buf.len() - 1] == b'\n' {
            buf.truncate(buf.len() - 2);
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        if buf.len() > limit {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                "RESP line exceeded size limit",
            )));
        }
    }
}

pub(crate) async fn read_resp_line(stream: &mut EtpStream) -> Result<String, EtpError> {
    read_resp_line_bounded(stream, 16 * 1024).await
}

pub(crate) fn build_auth_command(username: Option<&str>, password: &str) -> Vec<u8> {
    match username {
        Some(user) => format!(
            "*3\r\n$4\r\nAUTH\r\n${}\r\n{}\r\n${}\r\n{}\r\n",
            user.len(),
            user,
            password.len(),
            password
        )
        .into_bytes(),
        None => format!(
            "*2\r\n$4\r\nAUTH\r\n${}\r\n{}\r\n",
            password.len(),
            password
        )
        .into_bytes(),
    }
}

pub(crate) fn build_select_command(db: u16) -> Vec<u8> {
    let db_str = db.to_string();
    format!("*2\r\n$6\r\nSELECT\r\n${}\r\n{}\r\n", db_str.len(), db_str).into_bytes()
}

pub(crate) fn build_static_auth(
    username: Option<&str>,
    password: Option<&str>,
    db: u16,
    label: &'static str,
) -> RespAuth {
    let mut handshake = Vec::new();
    let mut replies = 0u8;
    if let Some(pw) = password {
        handshake.extend_from_slice(&build_auth_command(username, pw));
        replies += 1;
    }
    if db > 0 {
        handshake.extend_from_slice(&build_select_command(db));
        replies += 1;
    }
    let prebaked = if handshake.is_empty() {
        None
    } else {
        Some(handshake.into_boxed_slice())
    };
    RespAuth::Static {
        prebaked,
        replies,
        label,
    }
}

pub(crate) fn resolve_resp_endpoint_and_seeds(
    entry: &EtpEntryConfig,
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(String, u16, Vec<String>), EtpError> {
    let default_port = if entry.is_tls_transport() { 6380 } else { 6379 };
    let (host, port) = if let Some(hp) = resolve_host_port(entry, default_port)? {
        hp
    } else if let Some(val) = obj.get("seed_nodes") {
        let arr = val.as_array().ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' setting 'seed_nodes' must be a JSON array",
                entry.id
            ))
        })?;
        let first = arr
            .first()
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "ETP '{}' setting 'seed_nodes' must contain at least one non-empty host[:port] string",
                    entry.id
                ))
            })?;
        parse_host_port_target(first, default_port, &entry.id)?
    } else {
        return Err(EtpError::Config(format!(
            "ETP '{}' settings missing host/port target specification",
            entry.id
        )));
    };

    let mut seed_nodes = Vec::new();
    if let Some(arr) = obj.get("seed_nodes").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let (sh, sp) = parse_host_port_target(s, default_port, &entry.id)?;
                seed_nodes.push(format_host_port(&sh, sp));
            }
        }
    }
    if seed_nodes.is_empty() {
        seed_nodes.push(format_host_port(&host, port));
    }
    Ok((host, port, seed_nodes))
}

#[derive(Clone)]
pub(crate) enum RespAuth {
    Static {
        prebaked: Option<Box<[u8]>>,
        replies: u8,
        label: &'static str,
    },
    AwsIam {
        signer: AwsIamSigner,
        db: u16,
    },
    GcpIam {
        tokens: Arc<GcpTokenProvider>,
        db: u16,
    },
}

impl RespAuth {
    fn label(&self) -> &'static str {
        match self {
            Self::Static { label, .. } => label,
            Self::AwsIam { .. } => "AwsElastiCache",
            Self::GcpIam { .. } => "GcpMemorystore",
        }
    }

    fn as_cluster_auth(&self) -> Self {
        match self {
            Self::Static { .. } => self.clone(),
            Self::AwsIam { signer, .. } => Self::AwsIam {
                signer: signer.clone(),
                db: 0,
            },
            Self::GcpIam { tokens, .. } => Self::GcpIam {
                tokens: Arc::clone(tokens),
                db: 0,
            },
        }
    }
}

pub(crate) struct RespNodeSpec<'a> {
    pub id: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub seed_ip: Option<[u8; 16]>,
    pub auth: RespAuth,
    pub pool: &'a EtpPoolSettings,
    pub tls: Option<&'a CompiledTlsConfig>,
}

async fn connect_resp_authenticated(
    id: &str,
    blueprint: &ColdConnectBlueprint,
    auth: &RespAuth,
) -> Result<EtpStream, EtpError> {
    let mut stream = blueprint.connect_stream().await?;
    let (frame, replies_expected, label): (Vec<u8>, u8, &'static str) = match auth {
        RespAuth::Static {
            prebaked: None,
            ..
        } => return Ok(stream),
        RespAuth::Static {
            prebaked: Some(frame),
            replies,
            label,
        } => {
            let timeout_ms = u64::try_from(blueprint.connect_timeout.as_millis()).unwrap_or(u64::MAX);
            let handshake = async {
                stream.write_all(frame).await?;
                stream.flush().await?;
                for step in 0..*replies {
                    let reply = read_resp_line(&mut stream).await?;
                    if !reply.starts_with("+OK") {
                        return Err(EtpError::Config(format!(
                            "{label} '{id}' handshake step {step} failed: {reply}"
                        )));
                    }
                }
                Ok(stream)
            };
            return tokio::time::timeout(blueprint.connect_timeout, handshake)
                .await
                .map_err(|_| EtpError::Timeout {
                    id: id.to_string(),
                    timeout_ms,
                })?;
        }
        RespAuth::AwsIam { signer, db } => {
            let token = signer.sign_auth_token(aurora_engine::clock::coarse_sec());
            let mut f = build_auth_command(Some(&signer.username), &token);
            let mut replies = 1u8;
            if *db > 0 {
                f.extend_from_slice(&build_select_command(*db));
                replies = 2;
            }
            (f, replies, "AwsElastiCache")
        }
        RespAuth::GcpIam { tokens, db } => {
            let token = tokens.get_token().await?;
            let mut f = build_auth_command(Some(&tokens.username), &token);
            let mut replies = 1u8;
            if *db > 0 {
                f.extend_from_slice(&build_select_command(*db));
                replies = 2;
            }
            (f, replies, "GcpMemorystore")
        }
    };

    let timeout_ms = u64::try_from(blueprint.connect_timeout.as_millis()).unwrap_or(u64::MAX);
    let handshake = async {
        stream.write_all(&frame).await?;
        stream.flush().await?;
        for step in 0..replies_expected {
            let reply = read_resp_line(&mut stream).await?;
            if !reply.starts_with("+OK") {
                return Err(EtpError::Config(format!(
                    "{label} '{id}' IAM AUTH step {step} failed: {reply}"
                )));
            }
        }
        Ok(stream)
    };
    tokio::time::timeout(blueprint.connect_timeout, handshake)
        .await
        .map_err(|_| EtpError::Timeout {
            id: id.to_string(),
            timeout_ms,
        })?
}

pub struct RespNodePool {
    id: Box<str>,
    blueprint: ColdConnectBlueprint,
    auth: RespAuth,
    core: PoolCore<EtpStream>,
}

impl fmt::Debug for RespNodePool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RespNodePool")
            .field("id", &self.id)
            .field("baseline_slots", &self.core.baseline_slots())
            .field("total_slots", &self.core.total_slots())
            .field("idle_len", &self.core.ready_count())
            .finish()
    }
}

impl RespNodePool {
    pub(crate) fn new(spec: RespNodeSpec<'_>) -> Result<Self, EtpError> {
        let tls_target = spec
            .tls
            .map(|c| build_tls_target_for_host(spec.id, spec.host, c))
            .transpose()?;
        let core = PoolCore::new(spec.pool);
        let blueprint = ColdConnectBlueprint::new_with_seed(
            spec.id,
            spec.host,
            spec.port,
            spec.seed_ip,
            tls_target,
            core.connect_timeout(),
        );
        Ok(Self {
            id: spec.id.into(),
            blueprint,
            auth: spec.auth,
            core,
        })
    }

    #[cold]
    #[inline(never)]
    async fn connect_authenticated(&self) -> Result<EtpStream, EtpError> {
        connect_resp_authenticated(&self.id, &self.blueprint, &self.auth).await
    }

    pub async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_authenticated().await
        })
        .await
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<RespLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(RespLease {
                pool: Arc::clone(self),
                slot_idx,
                broken: false,
            }),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    pub async fn acquire(self: &Arc<Self>) -> Result<RespLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.id, || self.connect_authenticated())
            .await?;
        Ok(RespLease {
            pool: Arc::clone(self),
            slot_idx,
            broken: false,
        })
    }

    #[cold]
    #[inline(never)]
    fn trigger_replenish(self: &Arc<Self>) {
        let label = self.auth.label();
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.id,
            label,
            |p| async move { p.connect_authenticated().await },
        );
    }
}

pub struct RespLease {
    pool: Arc<RespNodePool>,
    slot_idx: usize,
    broken: bool,
}

const _: () = assert!(std::mem::size_of::<RespLease>() == 24);

impl fmt::Debug for RespLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RespLease")
            .field("id", &self.pool.id)
            .field("slot_idx", &self.slot_idx)
            .field("broken", &self.broken)
            .finish()
    }
}

impl Deref for RespLease {
    type Target = EtpStream;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `RespLease` exclusively owns initialized `self.slot_idx` until `Drop`.
        unsafe { self.pool.core.slot_ref(self.slot_idx) }
    }
}

impl DerefMut for RespLease {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: `&mut self` proves unique mutable access to exclusively owned `self.slot_idx`.
        unsafe { &mut *self.pool.core.slot_mut_ptr(self.slot_idx) }
    }
}

impl RespLease {
    #[inline(always)]
    pub fn id(&self) -> &str {
        &self.pool.id
    }

    #[cold]
    #[inline(never)]
    pub async fn reconnect(&mut self) -> Result<(), EtpError> {
        self.broken = true;
        let fresh = self.pool.connect_authenticated().await?;
        self.pool.core.replace_slot(self.slot_idx, fresh);
        self.broken = false;
        Ok(())
    }

    #[inline]
    pub fn recreate_in_background(&mut self) {
        self.broken = true;
    }
}

impl Drop for RespLease {
    fn drop(&mut self) {
        if self.pool.core.release_on_drop(self.slot_idx, self.broken) {
            let label = self.pool.auth.label();
            PoolCore::spawn_replenish(
                &self.pool,
                |p| &p.core,
                |p| &p.id,
                label,
                |p| async move { p.connect_authenticated().await },
            );
        }
    }
}

#[derive(Debug, Clone)]
struct ClusterNode {
    addr: String,
    pool: Arc<RespNodePool>,
}

#[derive(Debug, Default)]
struct ClusterTopology {
    slot_map: SlotMap,
    nodes: Vec<ClusterNode>,
}

pub(crate) struct RespClusterSpec {
    pub id: String,
    pub default_port: u16,
    pub seed_nodes: Vec<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    pub auth: RespAuth,
}

pub struct RespClusterPool {
    spec: RespClusterSpec,
    topology: ArcSwap<ClusterTopology>,
    refresh_lock: Mutex<()>,
    rr_cursor: AtomicUsize,
}

impl fmt::Debug for RespClusterPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let topo = self.topology.load();
        f.debug_struct("RespClusterPool")
            .field("id", &self.spec.id)
            .field("seed_nodes", &self.spec.seed_nodes)
            .field("node_count", &topo.nodes.len())
            .finish()
    }
}

impl RespClusterPool {
    pub(crate) fn new(mut spec: RespClusterSpec) -> Self {
        spec.auth = spec.auth.as_cluster_auth();
        Self {
            spec,
            topology: ArcSwap::from_pointee(ClusterTopology::default()),
            refresh_lock: Mutex::new(()),
            rr_cursor: AtomicUsize::new(0),
        }
    }

    pub async fn warm(&self, count: usize) -> Result<(), EtpError> {
        if count == 0 {
            return Ok(());
        }
        self.refresh_slots().await?;
        let topo = self.topology.load();
        let mut set = tokio::task::JoinSet::new();
        for node in &topo.nodes {
            let pool = Arc::clone(&node.pool);
            set.spawn(async move { pool.warm(count).await });
        }
        while let Some(joined) = set.join_next().await {
            joined.map_err(|e| {
                EtpError::Io(Error::other(format!("Cluster warm task panicked: {e}")))
            })??;
        }
        Ok(())
    }

    #[inline]
    pub async fn ensure_initialized(&self) -> Result<(), EtpError> {
        if !self.topology.load().nodes.is_empty() {
            return Ok(());
        }
        self.refresh_slots().await
    }

    #[inline]
    pub fn node_for_slot(&self, slot: u16) -> Option<usize> {
        self.topology.load().slot_map.lookup(slot)
    }

    pub async fn acquire_for_node(&self, node_idx: usize) -> Result<RespLease, EtpError> {
        self.ensure_initialized().await?;
        let pool = {
            let topo = self.topology.load();
            topo.nodes.get(node_idx).map(|n| Arc::clone(&n.pool))
        };
        match pool {
            Some(p) => p.acquire().await,
            None => self.acquire_any().await,
        }
    }

    pub async fn acquire_for_slot(&self, slot: u16) -> Result<RespLease, EtpError> {
        self.ensure_initialized().await?;
        let pool = {
            let topo = self.topology.load();
            topo.slot_map
                .lookup(slot)
                .and_then(|idx| topo.nodes.get(idx))
                .map(|n| Arc::clone(&n.pool))
        };
        if let Some(p) = pool {
            return p.acquire().await;
        }
        self.refresh_slots().await?;
        let retry_pool = {
            let topo = self.topology.load();
            topo.slot_map
                .lookup(slot)
                .and_then(|idx| topo.nodes.get(idx))
                .map(|n| Arc::clone(&n.pool))
                .or_else(|| topo.nodes.first().map(|n| Arc::clone(&n.pool)))
        };
        match retry_pool {
            Some(p) => p.acquire().await,
            None => Err(EtpError::Config(format!(
                "Cluster '{}' has no available master nodes for slot {slot}",
                self.spec.id
            ))),
        }
    }

    pub async fn acquire_any(&self) -> Result<RespLease, EtpError> {
        self.ensure_initialized().await?;
        let pool = {
            let topo = self.topology.load();
            let len = topo.nodes.len();
            if len == 0 {
                None
            } else {
                let idx = self.rr_cursor.fetch_add(1, Ordering::Relaxed) % len;
                Some(Arc::clone(&topo.nodes[idx].pool))
            }
        };
        match pool {
            Some(p) => p.acquire().await,
            None => Err(EtpError::Config(format!(
                "Cluster '{}' failed to discover master shards",
                self.spec.id
            ))),
        }
    }

    pub fn try_acquire_any(&self) -> Option<RespLease> {
        let topo = self.topology.load();
        let nodes = &topo.nodes;
        let len = nodes.len();
        if len == 0 {
            return None;
        }
        let mut idx = self.rr_cursor.fetch_add(1, Ordering::Relaxed) % len;
        for _ in 0..len {
            if let Some(node) = nodes.get(idx)
                && let Some(lease) = node.pool.try_acquire()
            {
                return Some(lease);
            }
            idx += 1;
            if idx >= len {
                idx = 0;
            }
        }
        None
    }

    pub async fn acquire_for_addr(&self, host_port: &str) -> Result<RespLease, EtpError> {
        let canonical = host_port.trim();
        if let Some(existing) = {
            let topo = self.topology.load();
            topo.nodes
                .iter()
                .find(|n| n.addr == canonical)
                .map(|n| Arc::clone(&n.pool))
        } {
            return existing.acquire().await;
        }

        let (host, port) = split_host_port(canonical, self.spec.default_port, &self.spec.id)?;
        let temp_pool = Arc::new(self.build_node_pool(&host, port)?);
        temp_pool.acquire().await
    }

    pub fn report_moved(
        self: &Arc<Self>,
        slot: u16,
        target_host_port: &str,
    ) -> Result<usize, EtpError> {
        let canonical = target_host_port.trim();
        let (host, port) = split_host_port(canonical, self.spec.default_port, &self.spec.id)?;
        let current = self.topology.load();

        let (mut next_nodes, target_idx) =
            if let Some(idx) = current.nodes.iter().position(|n| n.addr == canonical) {
                (current.nodes.clone(), idx)
            } else {
                let mut cloned = current.nodes.clone();
                let new_pool = Arc::new(self.build_node_pool(&host, port)?);
                let idx = cloned.len();
                cloned.push(ClusterNode {
                    addr: canonical.to_string(),
                    pool: new_pool,
                });
                (cloned, idx)
            };

        let target_u16 = u16::try_from(target_idx).map_err(|_| {
            EtpError::Config(format!(
                "Cluster '{}' exceeded u16 node count limit",
                self.spec.id
            ))
        })?;
        let next_slot_map = current
            .slot_map
            .with_moved_slot(slot, target_u16, next_nodes.len());
        let swapped = ClusterTopology {
            slot_map: next_slot_map,
            nodes: std::mem::take(&mut next_nodes),
        };
        self.topology.store(Arc::new(swapped));

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(self);
            handle.spawn(async move {
                if let Some(cluster) = weak.upgrade() {
                    let _ = cluster.refresh_slots().await;
                }
            });
        }

        Ok(target_idx)
    }

    pub async fn refresh_slots(&self) -> Result<(), EtpError> {
        let _guard = self.refresh_lock.lock().await;

        let mut candidates = self.spec.seed_nodes.clone();
        {
            let existing = self.topology.load();
            for n in &existing.nodes {
                if !candidates.contains(&n.addr) {
                    candidates.push(n.addr.clone());
                }
            }
        }

        let connect_timeout =
            std::time::Duration::from_millis(self.spec.pool.connect_timeout_ms.max(1));
        let mut last_err: Option<EtpError> = None;
        let mut discovered = None;
        for addr in &candidates {
            let Ok((host, port)) = split_host_port(addr, self.spec.default_port, &self.spec.id)
            else {
                continue;
            };
            let tls_target = match self
                .spec
                .tls
                .as_ref()
                .map(|c| build_tls_target_for_host(&self.spec.id, &host, c))
                .transpose()
            {
                Ok(t) => t,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            let blueprint =
                ColdConnectBlueprint::new(&self.spec.id, &host, port, tls_target, connect_timeout);
            match connect_resp_authenticated(&self.spec.id, &blueprint, &self.spec.auth).await {
                Ok(mut stream) => {
                    match fetch_cluster_slots(&mut stream, &host, &self.spec.id).await {
                        Ok(ranges) => {
                            discovered = Some(ranges);
                            break;
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }

        let ranges = discovered.ok_or_else(|| {
            last_err.unwrap_or_else(|| {
                EtpError::Config(format!(
                    "Cluster '{}' could not query CLUSTER SLOTS from any seed node",
                    self.spec.id
                ))
            })
        })?;

        let existing = self.topology.load();
        let existing_by_addr: HashMap<&str, &Arc<RespNodePool>> = existing
            .nodes
            .iter()
            .map(|n| (n.addr.as_str(), &n.pool))
            .collect();

        let mut nodes: Vec<ClusterNode> = Vec::new();
        let mut node_index_map: HashMap<String, u16> = HashMap::new();
        let mut raw_slots: Vec<(u16, u16, u16)> = Vec::with_capacity(ranges.len());

        for span in ranges {
            let addr = format_host_port(&span.host, span.port);
            let idx = if let Some(&existing_idx) = node_index_map.get(&addr) {
                existing_idx
            } else {
                let pool = if let Some(&reused) = existing_by_addr.get(addr.as_str()) {
                    Arc::clone(reused)
                } else {
                    Arc::new(self.build_node_pool(&span.host, span.port)?)
                };
                let new_idx = u16::try_from(nodes.len()).map_err(|_| {
                    EtpError::Config(format!(
                        "Cluster '{}' exceeded u16 master shard count",
                        self.spec.id
                    ))
                })?;
                nodes.push(ClusterNode {
                    addr: addr.clone(),
                    pool,
                });
                node_index_map.insert(addr, new_idx);
                new_idx
            };
            raw_slots.push((span.start, span.end, idx));
        }

        let slot_map = SlotMap::from_ranges(raw_slots, nodes.len());
        self.topology
            .store(Arc::new(ClusterTopology { slot_map, nodes }));
        Ok(())
    }

    fn build_node_pool(&self, host: &str, port: u16) -> Result<RespNodePool, EtpError> {
        RespNodePool::new(RespNodeSpec {
            id: &self.spec.id,
            host,
            port,
            seed_ip: None,
            auth: self.spec.auth.as_cluster_auth(),
            pool: &self.spec.pool,
            tls: self.spec.tls.as_ref(),
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RespBranch {
    Standalone(Arc<RespNodePool>),
    Cluster(Arc<RespClusterPool>),
}

impl RespBranch {
    #[inline(always)]
    pub const fn is_cluster(&self) -> bool {
        matches!(self, Self::Cluster(_))
    }

    pub async fn ensure_initialized(&self) -> Result<(), EtpError> {
        if let Self::Cluster(pool) = self {
            pool.ensure_initialized().await?;
        }
        Ok(())
    }

    pub async fn warm(&self, count: usize) -> Result<(), EtpError> {
        match self {
            Self::Standalone(pool) => pool.warm(count).await,
            Self::Cluster(pool) => pool.warm(count).await,
        }
    }

    #[inline]
    pub fn try_acquire(&self) -> Option<RespLease> {
        match self {
            Self::Standalone(pool) => pool.try_acquire(),
            Self::Cluster(pool) => pool.try_acquire_any(),
        }
    }

    #[inline]
    pub async fn acquire(&self) -> Result<RespLease, EtpError> {
        match self {
            Self::Standalone(pool) => pool.acquire().await,
            Self::Cluster(pool) => pool.acquire_any().await,
        }
    }

    #[inline]
    pub fn cluster_node_for_slot(&self, slot: u16) -> Option<usize> {
        match self {
            Self::Standalone(_) => None,
            Self::Cluster(pool) => pool.node_for_slot(slot),
        }
    }

    #[inline]
    pub async fn acquire_for_node(&self, node_idx: usize) -> Result<RespLease, EtpError> {
        match self {
            Self::Standalone(pool) => pool.acquire().await,
            Self::Cluster(pool) => pool.acquire_for_node(node_idx).await,
        }
    }

    #[inline]
    pub async fn acquire_for_slot(&self, slot: u16) -> Result<RespLease, EtpError> {
        match self {
            Self::Standalone(pool) => pool.acquire().await,
            Self::Cluster(pool) => pool.acquire_for_slot(slot).await,
        }
    }

    #[inline]
    pub async fn acquire_for_addr(&self, host_port: &str) -> Result<RespLease, EtpError> {
        match self {
            Self::Standalone(pool) => pool.acquire().await,
            Self::Cluster(pool) => pool.acquire_for_addr(host_port).await,
        }
    }

    #[inline]
    pub fn report_moved(
        &self,
        id: &str,
        kind_label: &str,
        slot: u16,
        target_host_port: &str,
    ) -> Result<usize, EtpError> {
        match self {
            Self::Standalone(_) => Err(EtpError::Config(format!(
                "{kind_label} ETP '{id}' received cluster -MOVED redirect while configured with mode='standalone'; set mode='cluster' in etp.json",
            ))),
            Self::Cluster(pool) => pool.report_moved(slot, target_host_port),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_crc16_slot_and_hash_tags() {
        assert_eq!(crc16_slot(b"123456789"), 12739);
        assert_eq!(
            crc16_slot(b"user:{123456789}:a"),
            crc16_slot(b"rate:{123456789}:b")
        );
        assert_ne!(crc16_slot(b"foo{}bar"), crc16_slot(b""));
    }

    #[test]
    fn test_hybrid_slot_map_ranges_and_cold_dense_fallback() {
        let map = SlotMap::from_ranges(
            vec![
                (0, 2000, 0),
                (2001, 5460, 0),
                (5461, 10922, 1),
                (10923, 16383, 2),
            ],
            3,
        );
        assert!(matches!(map, SlotMap::Ranges(ref r) if r.len() == 3));
        assert_eq!(map.lookup(0), Some(0));
        assert_eq!(map.lookup(5461), Some(1));
        assert_eq!(map.lookup(16383), Some(2));

        let moved = map.with_moved_slot(2500, 2, 3);
        assert_eq!(moved.lookup(2499), Some(0));
        assert_eq!(moved.lookup(2500), Some(2));

        let mut frag = Vec::new();
        for i in 0..80u16 {
            frag.push((i * 10, i * 10 + 5, i % 3));
        }
        let dense4 = SlotMap::from_ranges(frag.clone(), 3);
        assert!(matches!(dense4, SlotMap::Dense4Bit(ref b) if b.len() == 8192));
        let dense8 = SlotMap::from_ranges(frag, 20);
        assert!(matches!(dense8, SlotMap::DenseU8(ref b) if b.len() == 16_384));
    }

    #[tokio::test]
    async fn test_cluster_slots_rejects_oversized_bulk_without_panic() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = sock.write_all(b"*1\r\n$9223372036854775807\r\n").await;
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut stream = EtpStream::Plain(tcp);
        let res = fetch_cluster_slots(&mut stream, "127.0.0.1", "redis-trap").await;
        assert!(
            res.is_err(),
            "oversized RESP2 bulk string must return Err cleanly"
        );
        let _ = srv.await;
    }
}
