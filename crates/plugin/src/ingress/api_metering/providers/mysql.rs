use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpError, EtpInstance};

use super::{FlushReport, ProviderState};
use crate::wire_baked::BakedWire;

const MAX_MYSQL_BATCH: usize = 256;
const MAX_MYSQL_PKT_BYTES: usize = 512 * 1024;

const MY_SCHEMA_DDL: &str = "CREATE SCHEMA IF NOT EXISTS aurora";
const MY_TABLE_DDL: &str = "\
CREATE TABLE IF NOT EXISTS aurora.aurora_api_metering (\
k VARCHAR(255) PRIMARY KEY, consumed BIGINT NOT NULL DEFAULT 0, updated_at BIGINT NOT NULL)";

struct MysqlBufReader<'a> {
    buf: &'a mut Vec<u8>,
    cursor: usize,
}

impl<'a> MysqlBufReader<'a> {
    fn new(buf: &'a mut Vec<u8>) -> Self {
        buf.clear();
        Self { buf, cursor: 0 }
    }

    async fn ensure_bytes(&mut self, stream: &mut EtpStream, needed: usize) -> Result<(), EtpError> {
        let mut scratch = [0u8; 4096];
        while self.buf.len().saturating_sub(self.cursor) < needed {
            if self.cursor == self.buf.len() {
                self.buf.clear();
                self.cursor = 0;
            } else if self.cursor > 32 * 1024 {
                self.buf.copy_within(self.cursor.., 0);
                let rem = self.buf.len() - self.cursor;
                self.buf.truncate(rem);
                self.cursor = 0;
            }
            let n = stream.read(&mut scratch).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "MySQL closed connection mid-packet",
                )));
            }
            self.buf.extend_from_slice(&scratch[..n]);
        }
        Ok(())
    }

    async fn next_packet_range(&mut self, stream: &mut EtpStream) -> Result<(usize, usize), EtpError> {
        self.ensure_bytes(stream, 4).await?;
        let len = (self.buf[self.cursor] as usize)
            | ((self.buf[self.cursor + 1] as usize) << 8)
            | ((self.buf[self.cursor + 2] as usize) << 16);
        if len > MAX_MYSQL_PKT_BYTES {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("MySQL packet length {len} exceeded 512 KiB cap"),
            )));
        }
        let total = 4 + len;
        self.ensure_bytes(stream, total).await?;
        let start = self.cursor + 4;
        let end = start + len;
        self.cursor += total;
        Ok((start, end))
    }
}

fn encode_com_query_pkt(sql: &[u8], out: &mut Vec<u8>) {
    let payload_len = (1 + sql.len()) as u32;
    let mut w = BakedWire::cleared(out, 5 + sql.len());
    w.push_byte((payload_len & 0xFF) as u8);
    w.push_byte(((payload_len >> 8) & 0xFF) as u8);
    w.push_byte(((payload_len >> 16) & 0xFF) as u8);
    w.push_byte(0);
    w.push_byte(0x03);
    w.push_chunk(sql);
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

async fn read_ok_or_err(
    stream: &mut EtpStream,
    reader: &mut MysqlBufReader<'_>,
) -> Result<Result<(), String>, EtpError> {
    let (s, e) = reader.next_packet_range(stream).await?;
    let pkt = &reader.buf[s..e];
    if pkt.first() == Some(&0xFF) {
        let msg = String::from_utf8_lossy(&pkt[3.min(pkt.len())..]).into_owned();
        return Ok(Err(msg));
    }
    Ok(Ok(()))
}

async fn read_kv_rows(
    stream: &mut EtpStream,
    reader: &mut MysqlBufReader<'_>,
    key_prefix: &str,
    out: &mut Vec<(u64, i64)>,
) -> Result<(), EtpError> {
    let (s, e) = reader.next_packet_range(stream).await?;
    let first = &reader.buf[s..e];
    if first.is_empty() {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            "MySQL empty COM_QUERY response",
        )));
    }
    match first[0] {
        0x00 => Ok(()),
        0xFF => Err(EtpError::Io(Error::other(format!(
            "MySQL SELECT error: {}",
            String::from_utf8_lossy(&first[3.min(first.len())..])
        )))),
        col_count => {
            for _ in 0..(col_count as usize) {
                let _ = reader.next_packet_range(stream).await?;
            }
            let (es, ee) = reader.next_packet_range(stream).await?;
            if reader.buf[es..ee].first() != Some(&0xFE) {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "MySQL text resultset expected column EOF",
                )));
            }
            loop {
                let (rs, re) = reader.next_packet_range(stream).await?;
                let row = &reader.buf[rs..re];
                if row.first() == Some(&0xFE) && row.len() < 9 {
                    break;
                }
                if row.first() == Some(&0xFF) {
                    return Err(EtpError::Io(Error::other("MySQL text row ERR")));
                }
                if let Some((klen, kstart)) = read_lenenc_int(row, 0)
                    && let Some(key_bytes) = row.get(kstart..kstart + klen)
                    && let Some((vlen, vstart)) = read_lenenc_int(row, kstart + klen)
                    && let Some(val_bytes) = row.get(vstart..vstart + vlen)
                    && let Ok(k_str) = std::str::from_utf8(key_bytes)
                    && let Some(acc_str) = k_str
                        .strip_prefix(key_prefix)
                        .and_then(|s| s.strip_prefix(":metering:"))
                    && let Ok(acc_hash) = acc_str.parse::<u64>()
                    && let Ok(val) = std::str::from_utf8(val_bytes)
                        .unwrap_or("")
                        .trim()
                        .parse::<i64>()
                {
                    out.push((acc_hash, val));
                }
            }
            Ok(())
        }
    }
}

pub(crate) async fn ensure_table(
    etp: &Arc<EtpInstance>,
    read_buf: &mut Vec<u8>,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_mysql()?;
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);
    let mut pkt = Vec::with_capacity(256);
    let res = tokio::time::timeout(io_timeout, async {
        for ddl in [MY_SCHEMA_DDL.as_bytes(), MY_TABLE_DDL.as_bytes()] {
            encode_com_query_pkt(ddl, &mut pkt);
            lease.write_all(&pkt).await?;
            lease.flush().await?;
            let mut reader = MysqlBufReader::new(read_buf);
            if let Err(msg) = read_ok_or_err(&mut lease, &mut reader).await? {
                return Err(EtpError::Io(Error::other(format!("MySQL DDL error: {msg}"))));
            }
        }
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
                timeout_ms,
            })
        }
    }
}

pub(crate) async fn flush_deltas(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[(u64, i64)],
    state: &mut ProviderState,
    io_timeout: Duration,
) -> FlushReport {
    let now_u64 = aurora_engine::clock::coarse_sec();
    let prefix_b = key_prefix.as_bytes();
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);

    let mut report = FlushReport::with_capacity(deltas.len());
    let mut upsert_sql = Vec::with_capacity(4096);
    let mut select_sql = Vec::with_capacity(2048);
    let mut key_buf = Vec::with_capacity(prefix_b.len() + 32);
    let chunks: Vec<&[(u64, i64)]> = deltas.chunks(MAX_MYSQL_BATCH).collect();

    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        upsert_sql.clear();
        select_sql.clear();
        upsert_sql.extend_from_slice(
            b"INSERT INTO aurora.aurora_api_metering (k, consumed, updated_at) VALUES ",
        );
        select_sql.extend_from_slice(
            b"SELECT k, CAST(consumed AS SIGNED) FROM aurora.aurora_api_metering WHERE k IN (",
        );

        for (i, &(acc_hash, delta)) in chunk.iter().enumerate() {
            {
                let mut kw = BakedWire::cleared(&mut key_buf, prefix_b.len() + 32);
                kw.push_chunk(prefix_b);
                kw.push_chunk(b":metering:");
                kw.push_u64(acc_hash);
            }
            if i > 0 {
                upsert_sql.push(b',');
                select_sql.push(b',');
            }
            upsert_sql.push(b'(');
            append_mysql_escaped_str(&mut upsert_sql, &key_buf);
            {
                let mut uw = BakedWire::new(&mut upsert_sql);
                uw.push_byte(b',');
                uw.push_i64(delta);
                uw.push_byte(b',');
                uw.push_u64(now_u64);
                uw.push_byte(b')');
            }
            append_mysql_escaped_str(&mut select_sql, &key_buf);
        }
        upsert_sql.extend_from_slice(
            b" ON DUPLICATE KEY UPDATE consumed = consumed + VALUES(consumed), updated_at = VALUES(updated_at)",
        );
        select_sql.push(b')');

        let mut lease = match etp.acquire().await.and_then(|l| l.into_mysql()) {
            Ok(l) => l,
            Err(err) => {
                for rem in &chunks[chunk_idx..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(err);
                return report;
            }
        };

        encode_com_query_pkt(&upsert_sql, &mut state.cmd_buf);
        let mut written = false;
        let mut pre_err: Option<EtpError> = None;
        for attempt in 0..2 {
            let write_res = tokio::time::timeout(io_timeout, async {
                lease.write_all(&state.cmd_buf).await?;
                lease.flush().await
            })
            .await;

            match write_res {
                Ok(Ok(())) => {
                    written = true;
                    break;
                }
                Ok(Err(EtpError::Io(io_err)))
                    if attempt == 0
                        && matches!(
                            io_err.kind(),
                            ErrorKind::BrokenPipe
                                | ErrorKind::ConnectionReset
                                | ErrorKind::UnexpectedEof
                        ) =>
                {
                    if let Err(rec_err) = lease.reconnect().await {
                        pre_err = Some(rec_err);
                        break;
                    }
                }
                Ok(Err(err)) => {
                    pre_err = Some(err);
                    break;
                }
                Err(_) => {
                    lease.recreate_in_background();
                    report.ambiguous.extend_from_slice(chunk);
                    for rem in &chunks[chunk_idx + 1..] {
                        report.retryable.extend_from_slice(rem);
                    }
                    report.error = Some(EtpError::Timeout {
                        id: etp.id.clone(),
                        timeout_ms,
                    });
                    return report;
                }
            }
        }

        if !written {
            lease.recreate_in_background();
            for rem in &chunks[chunk_idx..] {
                report.retryable.extend_from_slice(rem);
            }
            report.error = pre_err.or(Some(EtpError::Timeout {
                id: etp.id.clone(),
                timeout_ms,
            }));
            return report;
        }

        let insert_res = tokio::time::timeout(io_timeout, async {
            let mut reader = MysqlBufReader::new(&mut state.read_buf);
            read_ok_or_err(&mut lease, &mut reader).await
        })
        .await;

        match insert_res {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(msg))) => {
                report.retryable.extend_from_slice(chunk);
                for rem in &chunks[chunk_idx + 1..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(EtpError::Io(Error::other(format!(
                    "MySQL INSERT error: {msg}"
                ))));
                return report;
            }
            Ok(Err(err)) => {
                lease.recreate_in_background();
                report.ambiguous.extend_from_slice(chunk);
                for rem in &chunks[chunk_idx + 1..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(err);
                return report;
            }
            Err(_) => {
                lease.recreate_in_background();
                report.ambiguous.extend_from_slice(chunk);
                for rem in &chunks[chunk_idx + 1..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(EtpError::Timeout {
                    id: etp.id.clone(),
                    timeout_ms,
                });
                return report;
            }
        }

        // QUIRK: INSERT already committed on MySQL; only the read-only SELECT may retry on disconnect.
        encode_com_query_pkt(&select_sql, &mut state.cmd_buf);
        let mut rows = Vec::with_capacity(chunk.len());
        let mut select_ok = false;
        let mut select_err: Option<EtpError> = None;

        for attempt in 0..2 {
            rows.clear();
            let sel_res = tokio::time::timeout(io_timeout, async {
                lease.write_all(&state.cmd_buf).await?;
                lease.flush().await?;
                let mut reader = MysqlBufReader::new(&mut state.read_buf);
                read_kv_rows(&mut lease, &mut reader, key_prefix, &mut rows).await
            })
            .await;

            match sel_res {
                Ok(Ok(())) => {
                    select_ok = true;
                    break;
                }
                Ok(Err(err)) => {
                    select_err = Some(err);
                    if attempt == 0 && lease.reconnect().await.is_ok() {
                        continue;
                    }
                    break;
                }
                Err(_) => {
                    select_err = Some(EtpError::Timeout {
                        id: etp.id.clone(),
                        timeout_ms,
                    });
                    break;
                }
            }
        }

        if select_ok {
            report.committed.extend(rows);
        } else {
            lease.recreate_in_background();
            report.ambiguous.extend_from_slice(chunk);
            for rem in &chunks[chunk_idx + 1..] {
                report.retryable.extend_from_slice(rem);
            }
            report.error = select_err;
            return report;
        }
    }

    report
}
