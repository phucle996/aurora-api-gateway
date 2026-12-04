use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_etp::postgres::PostgresStream;
use aurora_etp::{EtpError, EtpInstance};

use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::{
    BakedWire, PG_EXECUTE_SYNC_TAIL, build_pg_parse_sync, build_pg_simple_query,
    pg_parse_sync_len, pg_simple_query_len,
};

const PG_DDL_SQL: &str = "\
CREATE SCHEMA IF NOT EXISTS velda; \
CREATE TABLE IF NOT EXISTS velda.velda_rate_limit (\
k TEXT PRIMARY KEY, cnt BIGINT NOT NULL DEFAULT 0, exp BIGINT NOT NULL)";

const PG_DDL_WIRE: [u8; pg_simple_query_len(PG_DDL_SQL)] = build_pg_simple_query(PG_DDL_SQL);

const PG_UPSERT_CTE_SQL: &str = "\
WITH delta_in AS (SELECT $1::text AS k, $2::bigint AS d, $3::bigint AS exp_ts, $4::bigint AS now_ts) \
INSERT INTO velda.velda_rate_limit (k, cnt, exp) \
SELECT k, d, exp_ts FROM delta_in \
ON CONFLICT (k) DO UPDATE \
  SET cnt = CASE WHEN velda.velda_rate_limit.exp < $4::bigint \
            THEN EXCLUDED.cnt ELSE velda.velda_rate_limit.cnt + EXCLUDED.cnt END, \
      exp = EXCLUDED.exp \
RETURNING cnt;";

const PG_UPSERT_PARSE_SYNC_WIRE: [u8; pg_parse_sync_len(PG_UPSERT_CTE_SQL)] =
    build_pg_parse_sync(PG_UPSERT_CTE_SQL);

struct PgReader {
    buf: Vec<u8>,
}

impl PgReader {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    fn clear(&mut self) {
        self.buf.clear();
    }

    async fn read_frame(&mut self, stream: &mut PostgresStream) -> Result<(u8, Vec<u8>), EtpError> {
        while self.buf.len() < 5 {
            let mut tmp = [0u8; 4096];
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "Postgres closed connection while reading response header",
                )));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        let msg_type = self.buf[0];
        let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]);
        if !(4..=16 * 1024 * 1024).contains(&len) {
            return Err(EtpError::Io(Error::new(
                ErrorKind::InvalidData,
                format!("Postgres invalid response length {len}"),
            )));
        }
        let frame_total = 1 + (len as usize);
        while self.buf.len() < frame_total {
            let mut tmp = [0u8; 4096];
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::UnexpectedEof,
                    "Postgres closed connection while reading response payload",
                )));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        let body = self.buf[5..frame_total].to_vec();
        self.buf.drain(..frame_total);
        Ok((msg_type, body))
    }

    async fn read_until_ready(
        &mut self,
        stream: &mut PostgresStream,
    ) -> Result<Vec<Option<u64>>, EtpError> {
        let mut results = Vec::new();
        let mut cur_scalar: Option<u64> = None;
        let mut pg_err: Option<String> = None;
        loop {
            let (msg_type, body) = self.read_frame(stream).await?;
            match msg_type {
                b'D' if cur_scalar.is_none() && body.len() >= 6 => {
                    let col_len = i32::from_be_bytes([body[2], body[3], body[4], body[5]]);
                    if col_len > 0 && body.len() >= 6 + col_len as usize {
                        let text =
                            std::str::from_utf8(&body[6..6 + col_len as usize]).unwrap_or("");
                        cur_scalar = text.trim().parse::<u64>().ok();
                    }
                }
                b'C' => results.push(cur_scalar.take()),
                b'E' => pg_err = Some(String::from_utf8_lossy(&body).into_owned()),
                b'Z' => {
                    if let Some(val) = cur_scalar.take() {
                        results.push(Some(val));
                    }
                    break;
                }
                _ => {}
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

fn append_bind_execute(buf: &mut Vec<u8>, params: &[&[u8]]) {
    let params_bytes: usize = params.iter().map(|p| 4 + p.len()).sum();
    let bind_len = 4 + 1 + 1 + 2 + 2 + params_bytes + 2;
    let mut w = BakedWire::new(buf);
    w.push_byte(b'B');
    w.push_chunk(&(bind_len as u32).to_be_bytes());
    w.push_chunk(&[0, 0, 0, 0]);
    w.push_chunk(&(params.len() as i16).to_be_bytes());
    for p in params {
        w.push_chunk(&(p.len() as i32).to_be_bytes());
        w.push_chunk(p);
    }
    w.push_chunk(&[0, 0]);
    w.push_chunk(&PG_EXECUTE_SYNC_TAIL[..10]);
}

pub async fn ensure_table(etp: &Arc<EtpInstance>, io_timeout: Duration) -> Result<(), EtpError> {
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
    let exp = now_unix + 60;
    let mut lease = etp.acquire().await?.into_postgres()?;

    let mut exp_buf = [0u8; 24];
    let exp_len = fast_write_u64_slice(&mut exp_buf, exp);
    let mut now_buf = [0u8; 24];
    let now_len = fast_write_u64_slice(&mut now_buf, now_unix);
    let prefix_b = key_prefix.as_bytes();

    let mut out = Vec::with_capacity(deltas.len());
    let mut reader = PgReader::new();
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let pending = &deltas[out.len()..];
        let res: Result<Result<(), EtpError>, _> = tokio::time::timeout(io_timeout, async {
            let mut wire = Vec::with_capacity(128 * 96);
            let mut key_buf = Vec::with_capacity(prefix_b.len() + 48);
            let mut d_buf = [0u8; 24];

            lease.write_all(&PG_UPSERT_PARSE_SYNC_WIRE).await?;
            lease.flush().await?;
            let _ = reader.read_until_ready(&mut lease).await?;

            for chunk in pending.chunks(128) {
                wire.clear();
                for d in chunk {
                    {
                        let mut kw = BakedWire::cleared(&mut key_buf, prefix_b.len() + 48);
                        kw.push_chunk(prefix_b);
                        kw.push_u64(u64::from(d.tier));
                        kw.push_byte(b':');
                        kw.push_hex16(d.key_hash);
                        kw.push_byte(b':');
                        kw.push_u64(d.window_epoch);
                    }
                    let d_len = fast_write_u64_slice(&mut d_buf, d.delta);
                    append_bind_execute(
                        &mut wire,
                        &[
                            &key_buf,
                            &d_buf[..d_len],
                            &exp_buf[..exp_len],
                            &now_buf[..now_len],
                        ],
                    );
                }
                wire.extend_from_slice(&PG_EXECUTE_SYNC_TAIL[10..]);
                lease.write_all(&wire).await?;
                lease.flush().await?;

                let totals = reader.read_until_ready(&mut lease).await?;
                for (i, d) in chunk.iter().enumerate() {
                    let total = totals.get(i).copied().flatten().unwrap_or(d.delta);
                    out.push(ReconciledClusterTotal {
                        key_hash: d.key_hash,
                        tier: d.tier,
                        pushed_delta: d.delta,
                        window_epoch: d.window_epoch,
                        cluster_total: total,
                    });
                }
            }
            Ok(())
        })
        .await;

        match res {
            Ok(Ok(())) => return Ok(out),
            Ok(Err(err)) => {
                last_err = err;
                reader.clear();
                if attempt == 0 && lease.reconnect().await.is_ok() {
                    continue;
                }
                lease.recreate_in_background();
                return Err(last_err);
            }
            Err(_) => {
                reader.clear();
                lease.recreate_in_background();
                return Err(last_err);
            }
        }
    }

    Err(last_err)
}
