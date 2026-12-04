use std::collections::HashMap;
use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::clock::coarse_sec;
use aurora_etp::mysql::MysqlStream;
use aurora_etp::{EtpError, EtpInstance};

use crate::wire_baked::BakedWire;

const MAX_MYSQL_PKT_BYTES: usize = 1024 * 1024;
const MY_SCHEMA_DDL: &str = "CREATE SCHEMA IF NOT EXISTS aurora";
const MY_TABLE_DDL: &str = "\
CREATE TABLE IF NOT EXISTS aurora.aurora_openai_token_quota (\
k VARCHAR(255) PRIMARY KEY, remaining BIGINT NOT NULL DEFAULT 0, updated_at BIGINT NOT NULL)";

struct MysqlReader {
    buf: Vec<u8>,
    pos: usize,
}

impl MysqlReader {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
            pos: 0,
        }
    }

    async fn ensure_bytes(
        &mut self,
        stream: &mut MysqlStream,
        needed: usize,
    ) -> Result<(), EtpError> {
        let mut tmp = [0u8; 4096];
        while self.buf.len() - self.pos < needed {
            if self.pos > 0 && self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "MySQL closed connection mid-packet",
                )));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(())
    }

    async fn read_pkt(&mut self, stream: &mut MysqlStream) -> Result<Vec<u8>, EtpError> {
        self.ensure_bytes(stream, 4).await?;
        let len = (self.buf[self.pos] as usize)
            | ((self.buf[self.pos + 1] as usize) << 8)
            | ((self.buf[self.pos + 2] as usize) << 16);
        if len > MAX_MYSQL_PKT_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("MySQL packet length {len} exceeds 1 MiB"),
            )));
        }
        self.ensure_bytes(stream, 4 + len).await?;
        let body = self.buf[self.pos + 4..self.pos + 4 + len].to_vec();
        self.pos += 4 + len;
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        Ok(body)
    }
}

async fn write_com_query(stream: &mut MysqlStream, sql: &[u8]) -> Result<(), EtpError> {
    let payload_len = (1 + sql.len()) as u32;
    let mut pkt = Vec::with_capacity(5 + sql.len());
    pkt.push((payload_len & 0xFF) as u8);
    pkt.push(((payload_len >> 8) & 0xFF) as u8);
    pkt.push(((payload_len >> 16) & 0xFF) as u8);
    pkt.push(0);
    pkt.push(0x03);
    pkt.extend_from_slice(sql);
    stream.write_all(&pkt).await?;
    stream.flush().await?;
    Ok(())
}

async fn execute_com_query(
    stream: &mut MysqlStream,
    reader: &mut MysqlReader,
    sql: &[u8],
) -> Result<(), EtpError> {
    write_com_query(stream, sql).await?;
    let first = reader.read_pkt(stream).await?;
    if first.first() == Some(&0xFF) {
        return Err(EtpError::Io(Error::other(format!(
            "MySQL query error: {}",
            String::from_utf8_lossy(&first[3.min(first.len())..])
        ))));
    }
    Ok(())
}

async fn execute_select_kv(
    stream: &mut MysqlStream,
    reader: &mut MysqlReader,
    sql: &[u8],
) -> Result<Vec<(String, i64)>, EtpError> {
    write_com_query(stream, sql).await?;
    let first = reader.read_pkt(stream).await?;
    if first.is_empty() {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            "MySQL empty COM_QUERY response",
        )));
    }
    match first[0] {
        0x00 => Ok(Vec::new()),
        0xFF => Err(EtpError::Io(Error::other(format!(
            "MySQL query error: {}",
            String::from_utf8_lossy(&first[3.min(first.len())..])
        )))),
        col_count => {
            for _ in 0..(col_count as usize) {
                let _ = reader.read_pkt(stream).await?;
            }
            let sep = reader.read_pkt(stream).await?;
            if sep.first() != Some(&0xFE) {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "MySQL resultset expected column EOF",
                )));
            }
            let mut out = Vec::new();
            loop {
                let row = reader.read_pkt(stream).await?;
                if row.first() == Some(&0xFE) && row.len() < 9 {
                    break;
                }
                if row.first() == Some(&0xFF) {
                    return Err(EtpError::Io(Error::other("MySQL text row ERR")));
                }
                if let Some((klen, kstart)) = read_lenenc_int(&row, 0)
                    && let Some(key_bytes) = row.get(kstart..kstart + klen)
                    && let Some((vlen, vstart)) = read_lenenc_int(&row, kstart + klen)
                    && let Some(val_bytes) = row.get(vstart..vstart + vlen)
                    && let Ok(val) = std::str::from_utf8(val_bytes)
                        .unwrap_or("")
                        .trim()
                        .parse::<i64>()
                {
                    out.push((String::from_utf8_lossy(key_bytes).into_owned(), val));
                }
            }
            Ok(out)
        }
    }
}

fn append_mysql_escaped_str(buf: &mut Vec<u8>, s: &[u8]) {
    buf.push(b'\'');
    for &b in s {
        match b {
            b'\\' => buf.extend_from_slice(b"\\\\"),
            b'\'' => buf.extend_from_slice(b"\\'"),
            0 => buf.extend_from_slice(b"\\0"),
            b'\n' => buf.extend_from_slice(b"\\n"),
            b'\r' => buf.extend_from_slice(b"\\r"),
            0x1a => buf.extend_from_slice(b"\\Z"),
            _ => buf.push(b),
        }
    }
    buf.push(b'\'');
}

fn read_lenenc_int(buf: &[u8], pos: usize) -> Option<(usize, usize)> {
    let first = *buf.get(pos)?;
    match first {
        0..=250 => Some((first as usize, pos + 1)),
        0xFC => {
            let b = buf.get(pos + 1..pos + 3)?;
            Some((u16::from_le_bytes([b[0], b[1]]) as usize, pos + 3))
        }
        0xFD => {
            let b = buf.get(pos + 1..pos + 4)?;
            Some((
                (b[0] as usize) | ((b[1] as usize) << 8) | ((b[2] as usize) << 16),
                pos + 4,
            ))
        }
        0xFE => {
            let b = buf.get(pos + 1..pos + 9)?;
            Some((u64::from_le_bytes(b.try_into().ok()?) as usize, pos + 9))
        }
        _ => None,
    }
}

pub(crate) async fn ensure_table(
    etp: &Arc<EtpInstance>,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_mysql()?;
    let mut reader = MysqlReader::new();
    let res = tokio::time::timeout(io_timeout, async {
        execute_com_query(&mut lease, &mut reader, MY_SCHEMA_DDL.as_bytes()).await?;
        execute_com_query(&mut lease, &mut reader, MY_TABLE_DDL.as_bytes()).await?;
        Ok::<(), EtpError>(())
    })
    .await;

    match res {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            lease.recreate_in_background();
            Err(e)
        }
        Err(_) => {
            lease.recreate_in_background();
            Err(EtpError::Timeout {
                id: etp.id.clone(),
                timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
            })
        }
    }
}

pub(crate) async fn flush_batch(
    etp: &Arc<EtpInstance>,
    batch: &[(usize, String)],
    batch_i64: i64,
    io_timeout: Duration,
) -> Result<Vec<(usize, i64)>, EtpError> {
    let now_u64 = coarse_sec();
    let mut sorted_keys: Vec<&str> = batch.iter().map(|(_, k)| k.as_str()).collect();
    sorted_keys.sort_unstable();
    sorted_keys.dedup();

    let mut select_sql = Vec::with_capacity(128 + sorted_keys.len() * 64);
    select_sql.extend_from_slice(
        b"SELECT k, CAST(remaining AS SIGNED) FROM aurora.aurora_openai_token_quota WHERE k IN (",
    );
    for (i, k) in sorted_keys.iter().enumerate() {
        if i > 0 {
            select_sql.push(b',');
        }
        append_mysql_escaped_str(&mut select_sql, k.as_bytes());
    }
    select_sql.extend_from_slice(b") ORDER BY k FOR UPDATE");

    let mut lease = etp.acquire().await?.into_mysql()?;
    let mut reader = MysqlReader::new();

    let res = tokio::time::timeout(io_timeout, async {
        execute_com_query(&mut lease, &mut reader, b"START TRANSACTION").await?;
        let rows = execute_select_kv(&mut lease, &mut reader, &select_sql).await?;

        let mut leased_by_key: HashMap<String, i64> = HashMap::with_capacity(rows.len());
        let mut to_deduct: Vec<(&str, i64)> = Vec::with_capacity(rows.len());
        for (k, rem) in &rows {
            if *rem > 0 {
                let leased = (*rem).min(batch_i64);
                leased_by_key.insert(k.clone(), leased);
                to_deduct.push((k.as_str(), leased));
            }
        }

        if to_deduct.is_empty() {
            execute_com_query(&mut lease, &mut reader, b"ROLLBACK").await?;
        } else {
            let mut upd_sql = Vec::with_capacity(160 + to_deduct.len() * 96);
            upd_sql.extend_from_slice(
                b"UPDATE aurora.aurora_openai_token_quota SET remaining = remaining - CASE k",
            );
            for (k, leased) in &to_deduct {
                upd_sql.extend_from_slice(b" WHEN ");
                append_mysql_escaped_str(&mut upd_sql, k.as_bytes());
                upd_sql.extend_from_slice(b" THEN ");
                let mut w = BakedWire::new(&mut upd_sql);
                w.push_i64(*leased);
            }
            {
                let mut w = BakedWire::new(&mut upd_sql);
                w.push_chunk(b" END, updated_at = ");
                w.push_u64(now_u64);
                w.push_chunk(b" WHERE k IN (");
            }
            for (i, (k, _)) in to_deduct.iter().enumerate() {
                if i > 0 {
                    upd_sql.push(b',');
                }
                append_mysql_escaped_str(&mut upd_sql, k.as_bytes());
            }
            upd_sql.push(b')');

            execute_com_query(&mut lease, &mut reader, &upd_sql).await?;
            execute_com_query(&mut lease, &mut reader, b"COMMIT").await?;
        }

        let mut out = Vec::with_capacity(batch.len());
        for (slot_idx, key) in batch {
            let leased = leased_by_key.get(key).copied().unwrap_or(0);
            out.push((*slot_idx, leased));
        }
        Ok::<Vec<(usize, i64)>, EtpError>(out)
    })
    .await;

    match res {
        Ok(Ok(vals)) => Ok(vals),
        Ok(Err(err)) => {
            lease.recreate_in_background();
            Err(err)
        }
        Err(_) => {
            lease.recreate_in_background();
            Err(EtpError::Timeout {
                id: etp.id.clone(),
                timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
            })
        }
    }
}
