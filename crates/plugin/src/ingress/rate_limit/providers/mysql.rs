use std::collections::HashMap;
use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::mysql::MysqlStream;
use aurora_etp::{EtpError, EtpInstance};

use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::BakedWire;

const MY_SCHEMA_DDL: &str = "CREATE SCHEMA IF NOT EXISTS velda";
const MY_TABLE_DDL: &str = "\
CREATE TABLE IF NOT EXISTS velda.velda_rate_limit (\
k VARCHAR(255) PRIMARY KEY, cnt BIGINT NOT NULL DEFAULT 0, exp BIGINT NOT NULL)";

pub async fn ensure_table(etp: &Arc<EtpInstance>, io_timeout: Duration) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_mysql()?;
    let res = tokio::time::timeout(io_timeout, async {
        execute_com_query(&mut lease, MY_SCHEMA_DDL).await?;
        execute_com_query(&mut lease, MY_TABLE_DDL).await?;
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

pub async fn push_and_read_totals(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    deltas: &[DirtyKeyDelta],
    io_timeout: Duration,
) -> Result<Vec<ReconciledClusterTotal>, EtpError> {
    if deltas.is_empty() {
        return Ok(Vec::new());
    }

    let now_unix = aurora_engine::clock::coarse_sec();
    let exp_u64 = now_unix + 60;
    let prefix_b = key_prefix.as_bytes();

    let mut upsert_sql = Vec::with_capacity(256 + deltas.len() * (prefix_b.len() + 72));
    let mut select_sql = Vec::with_capacity(96 + deltas.len() * (prefix_b.len() + 48));
    let mut key_buf = Vec::with_capacity(prefix_b.len() + 48);
    let mut key_map: HashMap<String, usize> = HashMap::with_capacity(deltas.len());

    upsert_sql.extend_from_slice(b"INSERT INTO velda.velda_rate_limit (k, cnt, exp) VALUES ");
    select_sql.extend_from_slice(
        b"SELECT k, CAST(cnt AS UNSIGNED) FROM velda.velda_rate_limit WHERE k IN (",
    );

    for (idx, d) in deltas.iter().enumerate() {
        {
            let mut kw = BakedWire::cleared(&mut key_buf, prefix_b.len() + 48);
            kw.push_chunk(prefix_b);
            kw.push_u64(u64::from(d.tier));
            kw.push_byte(b':');
            kw.push_hex16(d.key_hash);
            kw.push_byte(b':');
            kw.push_u64(d.window_epoch);
        }
        if idx > 0 {
            upsert_sql.push(b',');
            select_sql.push(b',');
        }
        upsert_sql.push(b'(');
        append_mysql_escaped_str(&mut upsert_sql, &key_buf);
        {
            let mut uw = BakedWire::new(&mut upsert_sql);
            uw.push_byte(b',');
            uw.push_u64(d.delta);
            uw.push_byte(b',');
            uw.push_u64(exp_u64);
            uw.push_byte(b')');
        }
        append_mysql_escaped_str(&mut select_sql, &key_buf);
        key_map.insert(String::from_utf8_lossy(&key_buf).into_owned(), idx);
    }

    upsert_sql.extend_from_slice(b" ON DUPLICATE KEY UPDATE cnt = IF(exp < ");
    {
        let mut uw = BakedWire::new(&mut upsert_sql);
        uw.push_u64(now_unix);
        uw.push_chunk(b", VALUES(cnt), cnt + VALUES(cnt)), exp = VALUES(exp)");
    }
    select_sql.push(b')');

    let upsert_str = std::str::from_utf8(&upsert_sql).unwrap_or("");
    let select_str = std::str::from_utf8(&select_sql).unwrap_or("");
    let mut lease = etp.acquire().await?.into_mysql()?;
    let mut inserted = false;
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let res: Result<Result<Vec<ReconciledClusterTotal>, EtpError>, _> =
            tokio::time::timeout(io_timeout, async {
                if !inserted {
                    execute_com_query(&mut lease, upsert_str).await?;
                    inserted = true;
                }
                let rows = execute_com_query_kv_rows(&mut lease, select_str).await?;
                let mut totals: Vec<u64> = deltas.iter().map(|d| d.delta).collect();
                for (k, val) in rows {
                    if let Some(&idx) = key_map.get(&k) {
                        totals[idx] = val;
                    }
                }
                Ok(deltas
                    .iter()
                    .enumerate()
                    .map(|(idx, d)| ReconciledClusterTotal {
                        key_hash: d.key_hash,
                        tier: d.tier,
                        pushed_delta: d.delta,
                        window_epoch: d.window_epoch,
                        cluster_total: totals[idx],
                    })
                    .collect())
            })
            .await;

        match res {
            Ok(Ok(totals)) => return Ok(totals),
            Ok(Err(err)) => {
                last_err = err;
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                break;
            }
            Err(_) => {
                lease.recreate_in_background();
                break;
            }
        }
    }

    if inserted {
        return Ok(deltas
            .iter()
            .map(|d| ReconciledClusterTotal {
                key_hash: d.key_hash,
                tier: d.tier,
                pushed_delta: d.delta,
                window_epoch: d.window_epoch,
                cluster_total: d.delta,
            })
            .collect());
    }

    Err(last_err)
}

async fn execute_com_query(stream: &mut MysqlStream, sql: &str) -> Result<(), EtpError> {
    let mut payload = Vec::with_capacity(1 + sql.len());
    payload.push(0x03);
    payload.extend_from_slice(sql.as_bytes());
    write_mysql_pkt(stream, 0, &payload).await?;
    let first = read_mysql_pkt(stream).await?;
    if first.first() == Some(&0xFF) {
        return Err(EtpError::Io(Error::other(format!(
            "MySQL query error: {}",
            String::from_utf8_lossy(&first[3.min(first.len())..])
        ))));
    }
    Ok(())
}

async fn execute_com_query_kv_rows(
    stream: &mut MysqlStream,
    sql: &str,
) -> Result<Vec<(String, u64)>, EtpError> {
    let mut payload = Vec::with_capacity(1 + sql.len());
    payload.push(0x03);
    payload.extend_from_slice(sql.as_bytes());
    write_mysql_pkt(stream, 0, &payload).await?;

    let first = read_mysql_pkt(stream).await?;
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
                let _ = read_mysql_pkt(stream).await?;
            }
            let sep = read_mysql_pkt(stream).await?;
            if sep.first() != Some(&0xFE) {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "MySQL text resultset expected column EOF",
                )));
            }
            let mut out = Vec::new();
            loop {
                let row = read_mysql_pkt(stream).await?;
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
                        .parse::<u64>()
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

async fn write_mysql_pkt(stream: &mut MysqlStream, seq: u8, payload: &[u8]) -> Result<(), EtpError> {
    let len = payload.len() as u32;
    let mut pkt = Vec::with_capacity(4 + payload.len());
    pkt.push((len & 0xFF) as u8);
    pkt.push(((len >> 8) & 0xFF) as u8);
    pkt.push(((len >> 16) & 0xFF) as u8);
    pkt.push(seq);
    pkt.extend_from_slice(payload);
    stream.write_all(&pkt).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_mysql_pkt(stream: &mut MysqlStream) -> Result<Vec<u8>, EtpError> {
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr).await?;
    let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
    let mut body = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut body).await?;
    }
    Ok(body)
}
