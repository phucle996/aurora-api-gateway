//! PostgreSQL Wire v3 Single-RTT Extended Query Adapter for `api_key_auth`.
//!
//! ```text
//!   PostgresEtp::acquire() ──► PostgresLease (single 1-RTT P+B+E+S pipeline)
//!     ├─► Parse ('P'):   SELECT payload::text FROM {table} WHERE key_hash = $1 LIMIT 1
//!     ├─► Bind  ('B'):   $1 = 64-byte lowercase SHA-256 hex digest
//!     ├─► Exec  ('E') + Sync ('S')
//!     └─► Drain frames cleanly until ReadyForQuery ('Z'):
//!           ├─► No DataRow ('D') / NULL  ──► ColdOutcome::Unauthorized
//!           ├─► DataRow ('D') JSON bytes ──► eval_record_bytes
//!           └─► ErrorResponse ('E')      ──► ColdOutcome::Unavailable
//! ```

use std::io::{Error, ErrorKind};
use std::time::Duration;

use aurora_etp::postgres::PostgresStream;
use aurora_etp::{EtpError, EtpInstance};

use super::super::cache::ColdOutcome;
use super::record::eval_record_bytes;
use crate::wire_baked::PG_EXECUTE_SYNC_TAIL;

fn encode_pg_1rtt_lookup(table_name: &str, key_hex: &[u8; 64]) -> Vec<u8> {
    let sql = format!("SELECT payload::text FROM {table_name} WHERE key_hash = $1 LIMIT 1");
    let sql_bytes = sql.as_bytes();
    // 'P' | len(4) | stmt=""\0 | sql\0 | n_types(i16=0)
    let parse_len = 4 + 1 + sql_bytes.len() + 1 + 2;
    // 'B' | len(4) | portal=""\0 | stmt=""\0 | n_fmts(0) | n_params(1) | p_len(64) | 64B | n_res_fmts(0)
    let bind_len = 4 + 1 + 1 + 2 + 2 + 4 + 64 + 2;

    let mut wire = Vec::with_capacity(1 + parse_len + 1 + bind_len + PG_EXECUTE_SYNC_TAIL.len());
    wire.push(b'P');
    wire.extend_from_slice(&(parse_len as u32).to_be_bytes());
    wire.push(0);
    wire.extend_from_slice(sql_bytes);
    wire.push(0);
    wire.extend_from_slice(&0i16.to_be_bytes());

    wire.push(b'B');
    wire.extend_from_slice(&(bind_len as u32).to_be_bytes());
    wire.extend_from_slice(&[0, 0, 0, 0]);
    wire.extend_from_slice(&1i16.to_be_bytes());
    wire.extend_from_slice(&(key_hex.len() as i32).to_be_bytes());
    wire.extend_from_slice(key_hex);
    wire.extend_from_slice(&0i16.to_be_bytes());

    wire.extend_from_slice(&PG_EXECUTE_SYNC_TAIL);
    wire
}

async fn read_pg_lookup_until_ready(stream: &mut PostgresStream) -> Result<Option<Vec<u8>>, EtpError> {
    let mut hdr = [0u8; 5];
    let mut row_payload: Option<Vec<u8>> = None;
    let mut pg_err: Option<String> = None;

    loop {
        stream.read_exact(&mut hdr).await?;
        let msg_type = hdr[0];
        let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
        if !(4..=4 * 1024 * 1024).contains(&len) {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Postgres invalid message length {len}"),
            )));
        }
        let body_len = (len as usize) - 4;
        let mut body = vec![0u8; body_len];
        if body_len > 0 {
            stream.read_exact(&mut body).await?;
        }

        match msg_type {
            b'D' if row_payload.is_none() && body.len() >= 6 => {
                let col_len = i32::from_be_bytes([body[2], body[3], body[4], body[5]]);
                if col_len > 0 && body.len() >= 6 + (col_len as usize) {
                    row_payload = Some(body[6..6 + (col_len as usize)].to_vec());
                }
            }
            b'E' => {
                pg_err = Some(String::from_utf8_lossy(&body).into_owned());
            }
            b'Z' => break,
            _ => {}
        }
    }

    if let Some(err) = pg_err {
        return Err(EtpError::Io(Error::other(format!("Postgres error: {err}"))));
    }
    Ok(row_payload)
}

/// Executes a single-RTT parameterized `SELECT` over PostgreSQL Wire v3.
pub async fn lookup(
    etp: &EtpInstance,
    table_name: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    let wire = encode_pg_1rtt_lookup(table_name, key_hex);
    let mut etp_lease = match tokio::time::timeout(timeout, etp.acquire()).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            tracing::warn!(
                target: "velda_plugin::api_key_auth",
                provider = "postgres",
                error = %e,
                "Postgres acquire failed"
            );
            return (None, ColdOutcome::Unavailable);
        }
        Err(_) => return (None, ColdOutcome::Unavailable),
    };
    let Ok(lease) = etp_lease.postgres() else {
        return (None, ColdOutcome::Unavailable);
    };

    for attempt in 0..2 {
        let io_res: Result<Result<Option<Vec<u8>>, EtpError>, _> =
            tokio::time::timeout(timeout, async {
                lease.write_all(&wire).await?;
                lease.flush().await?;
                read_pg_lookup_until_ready(&mut **lease).await
            })
            .await;

        match io_res {
            Ok(Ok(None)) => return (None, ColdOutcome::Unauthorized),
            Ok(Ok(Some(payload))) => {
                let now = aurora_engine::clock::coarse_sec();
                return eval_record_bytes(&payload, now, "postgres");
            }
            Ok(Err(e)) => {
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                tracing::warn!(
                    target: "velda_plugin::api_key_auth",
                    provider = "postgres",
                    error = %e,
                    "Postgres lookup failed"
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
