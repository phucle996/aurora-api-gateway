use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::clock::coarse_sec;
use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_etp::postgres::PostgresStream;
use aurora_etp::{EtpError, EtpInstance};

use crate::wire_baked::{
    BakedWire, PG_EXECUTE_SYNC_TAIL, build_pg_simple_query, pg_simple_query_len,
};

const MAX_PG_FRAME_LEN: u32 = 4 * 1024 * 1024;

const PG_DDL_SQL: &str = "\
CREATE SCHEMA IF NOT EXISTS aurora; \
CREATE TABLE IF NOT EXISTS aurora.aurora_openai_token_quota (\
k TEXT PRIMARY KEY, remaining BIGINT NOT NULL DEFAULT 0, updated_at BIGINT NOT NULL)";

const PG_DDL_WIRE: [u8; pg_simple_query_len(PG_DDL_SQL)] = build_pg_simple_query(PG_DDL_SQL);

const PG_LEASE_CTE: &str = "\
WITH locked AS (\
    SELECT k, remaining FROM aurora.aurora_openai_token_quota WHERE k = $1::text FOR UPDATE\
), updated AS (\
    UPDATE aurora.aurora_openai_token_quota AS t \
    SET remaining = GREATEST(0, locked.remaining - $2::bigint), \
        updated_at = $3::bigint \
    FROM locked \
    WHERE t.k = locked.k AND locked.remaining > 0 \
    RETURNING LEAST(locked.remaining, $2::bigint) AS leased\
) \
SELECT leased FROM updated;";

const fn pg_parse_only_len(sql: &str) -> usize {
    1 + 4 + 1 + sql.len() + 1 + 2
}

const fn build_pg_parse_only<const N: usize>(sql: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let sql_b = sql.as_bytes();
    let parse_len = (4 + 1 + sql_b.len() + 1 + 2) as u32;
    let be = parse_len.to_be_bytes();
    out[0] = b'P';
    out[1] = be[0];
    out[2] = be[1];
    out[3] = be[2];
    out[4] = be[3];
    out[5] = 0;
    let mut i = 0usize;
    while i < sql_b.len() {
        out[6 + i] = sql_b[i];
        i += 1;
    }
    let off = 6 + sql_b.len();
    out[off] = 0;
    out[off + 1] = 0;
    out[off + 2] = 0;
    out
}

const PG_LEASE_PARSE_WIRE: [u8; pg_parse_only_len(PG_LEASE_CTE)] =
    build_pg_parse_only(PG_LEASE_CTE);

struct PgReader {
    buf: Vec<u8>,
    pos: usize,
}

impl PgReader {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
            pos: 0,
        }
    }

    async fn ensure_bytes(
        &mut self,
        stream: &mut PostgresStream,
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
                    "Postgres closed connection mid-frame",
                )));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(())
    }

    async fn read_until_ready(
        &mut self,
        stream: &mut PostgresStream,
    ) -> Result<Vec<Option<i64>>, EtpError> {
        let mut results = Vec::new();
        let mut cur_scalar: Option<i64> = None;
        let mut pg_err: Option<String> = None;

        loop {
            self.ensure_bytes(stream, 5).await?;
            let msg_type = self.buf[self.pos];
            let len = u32::from_be_bytes([
                self.buf[self.pos + 1],
                self.buf[self.pos + 2],
                self.buf[self.pos + 3],
                self.buf[self.pos + 4],
            ]);
            if !(4..=MAX_PG_FRAME_LEN).contains(&len) {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("Postgres invalid response length {len}"),
                )));
            }
            let frame_total = 1 + (len as usize);
            self.ensure_bytes(stream, frame_total).await?;
            let body = &self.buf[self.pos + 5..self.pos + frame_total];

            match msg_type {
                b'D' if cur_scalar.is_none() && body.len() >= 6 => {
                    let col_len = i32::from_be_bytes([body[2], body[3], body[4], body[5]]);
                    if col_len > 0 && body.len() >= 6 + col_len as usize {
                        let text =
                            std::str::from_utf8(&body[6..6 + col_len as usize]).unwrap_or("");
                        cur_scalar = text.trim().parse::<i64>().ok();
                    }
                }
                b'C' => results.push(cur_scalar.take()),
                b'E' => pg_err = Some(String::from_utf8_lossy(body).into_owned()),
                b'Z' => {
                    self.pos += frame_total;
                    if self.pos == self.buf.len() {
                        self.buf.clear();
                        self.pos = 0;
                    }
                    break;
                }
                _ => {}
            }
            self.pos += frame_total;
            if self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
        }

        if let Some(err) = pg_err {
            return Err(EtpError::Io(Error::other(format!(
                "Postgres wire query error: {err}"
            ))));
        }
        Ok(results)
    }
}

fn append_bind_execute(buf: &mut Vec<u8>, key: &[u8], batch: &[u8], now: &[u8]) {
    let bind_len = 4 + 1 + 1 + 2 + 2 + (4 + key.len()) + (4 + batch.len()) + (4 + now.len()) + 2;
    let mut w = BakedWire::new(buf);
    w.push_byte(b'B');
    w.push_chunk(&(bind_len as u32).to_be_bytes());
    w.push_chunk(&[0, 0, 0, 0, 0, 3]);
    w.push_chunk(&(key.len() as i32).to_be_bytes());
    w.push_chunk(key);
    w.push_chunk(&(batch.len() as i32).to_be_bytes());
    w.push_chunk(batch);
    w.push_chunk(&(now.len() as i32).to_be_bytes());
    w.push_chunk(now);
    w.push_chunk(&[0, 0]);
    w.push_chunk(&PG_EXECUTE_SYNC_TAIL[..10]);
}

pub(crate) async fn ensure_table(
    etp: &Arc<EtpInstance>,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_postgres()?;
    let mut reader = PgReader::new();
    let res = tokio::time::timeout(io_timeout, async {
        lease.write_all(&PG_DDL_WIRE).await?;
        lease.flush().await?;
        let _ = reader.read_until_ready(&mut lease).await?;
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
    let now_unix = coarse_sec();
    let mut now_buf = [0u8; 24];
    let now_len = fast_write_u64_slice(&mut now_buf, now_unix);
    let mut batch_num = itoa::Buffer::new();
    let batch_bytes = batch_num.format(batch_i64).as_bytes();

    let mut wire = Vec::with_capacity(PG_LEASE_PARSE_WIRE.len() + batch.len() * 128 + 8);
    wire.extend_from_slice(&PG_LEASE_PARSE_WIRE);
    for (_, key) in batch {
        append_bind_execute(&mut wire, key.as_bytes(), batch_bytes, &now_buf[..now_len]);
    }
    wire.extend_from_slice(&PG_EXECUTE_SYNC_TAIL[10..]);

    let mut lease = etp.acquire().await?.into_postgres()?;
    let mut reader = PgReader::new();
    let res = tokio::time::timeout(io_timeout, async {
        lease.write_all(&wire).await?;
        lease.flush().await?;
        let leased_vals = reader.read_until_ready(&mut lease).await?;
        let mut out = Vec::with_capacity(batch.len());
        for (i, (slot_idx, _)) in batch.iter().enumerate() {
            let leased = leased_vals.get(i).copied().flatten().unwrap_or(0).max(0);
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
