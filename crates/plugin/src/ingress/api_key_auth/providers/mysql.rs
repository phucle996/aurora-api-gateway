//! MySQL `COM_QUERY` Wire Adapter for `api_key_auth`.
//!
//! ```text
//!   MysqlEtp::acquire() ──► MysqlLease
//!     └─► COM_QUERY (0x03): SELECT payload FROM {table} WHERE key_hash = '{64-hex}' LIMIT 1
//!           ├─► 0 rows / NULL column ──► ColdOutcome::Unauthorized
//!           ├─► Row 0 column 0 bytes ──► eval_record_bytes
//!           └─► ERR packet (0xFF)    ──► ColdOutcome::Unavailable
//! ```

use std::io::{Error, ErrorKind};
use std::time::Duration;

use aurora_etp::mysql::MysqlStream;
use aurora_etp::{EtpError, EtpInstance};

use super::super::cache::ColdOutcome;
use super::record::eval_record_bytes;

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
    if len > 4 * 1024 * 1024 {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            format!("MySQL packet too large: {len}"),
        )));
    }
    let mut body = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut body).await?;
    }
    Ok(body)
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

async fn execute_mysql_select_one(
    stream: &mut MysqlStream,
    sql_bytes: &[u8],
) -> Result<Option<Vec<u8>>, EtpError> {
    let mut payload = Vec::with_capacity(1 + sql_bytes.len());
    payload.push(0x03);
    payload.extend_from_slice(sql_bytes);
    write_mysql_pkt(stream, 0, &payload).await?;

    let first = read_mysql_pkt(stream).await?;
    if first.is_empty() {
        return Err(EtpError::Io(Error::new(
            ErrorKind::InvalidData,
            "MySQL empty COM_QUERY response",
        )));
    }
    match first[0] {
        0x00 => Ok(None),
        0xFF => Err(EtpError::Io(Error::other(format!(
            "MySQL query error: {}",
            String::from_utf8_lossy(&first[3.min(first.len())..])
        )))),
        col_count => {
            let cols = col_count as usize;
            for _ in 0..cols {
                let _ = read_mysql_pkt(stream).await?;
            }
            let sep = read_mysql_pkt(stream).await?;
            if sep.first() != Some(&0xFE) {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    "MySQL resultset missing column EOF",
                )));
            }
            let mut result: Option<Vec<u8>> = None;
            loop {
                let row = read_mysql_pkt(stream).await?;
                if row.first() == Some(&0xFE) && row.len() < 9 {
                    break;
                }
                if row.first() == Some(&0xFF) {
                    return Err(EtpError::Io(Error::other("MySQL row ERR packet")));
                }
                if result.is_none()
                    && row.first() != Some(&0xFB)
                    && let Some((vlen, vstart)) = read_lenenc_int(&row, 0)
                    && let Some(val_bytes) = row.get(vstart..vstart + vlen)
                {
                    result = Some(val_bytes.to_vec());
                }
            }
            Ok(result)
        }
    }
}

/// Fetches an API key JSON payload from a MySQL ETP via `COM_QUERY`.
pub async fn lookup(
    etp: &EtpInstance,
    table_name: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let hex_str = std::str::from_utf8(key_hex).unwrap_or("");
    let sql = format!("SELECT payload FROM {table_name} WHERE key_hash = '{hex_str}' LIMIT 1");
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            tracing::warn!(
                target: "velda_plugin::api_key_auth",
                provider = "mysql",
                error = %e,
                "MySQL acquire failed"
            );
            return (None, ColdOutcome::Unavailable);
        }
        Err(_) => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.mysql() else {
        return (None, ColdOutcome::Unavailable);
    };

    for attempt in 0..2 {
        match tokio::time::timeout(
            timeout,
            execute_mysql_select_one(&mut **lease, sql.as_bytes()),
        )
        .await
        {
            Ok(Ok(None)) => return (None, ColdOutcome::Unauthorized),
            Ok(Ok(Some(payload))) => {
                let now = aurora_engine::clock::coarse_sec();
                return eval_record_bytes(&payload, now, "mysql");
            }
            Ok(Err(e)) => {
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = "mysql",
                    error = %e,
                    "MySQL lookup failed"
                );
                return (None, ColdOutcome::Unavailable);
            }
            Err(_) => {
                lease.recreate_in_background();
                return (None, ColdOutcome::Unavailable);
            }
        }
    }

    (None, ColdOutcome::Unavailable)
}
