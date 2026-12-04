use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::lut::decimal::fast_write_u64_slice;
use aurora_etp::transport::EtpStream;
use aurora_etp::{EtpError, EtpInstance};

use super::{FlushReport, ProviderState};
use crate::wire_baked::{
    BakedWire, PG_EXECUTE_SYNC_TAIL, build_pg_parse_sync, build_pg_simple_query,
    pg_parse_sync_len, pg_simple_query_len,
};

const MAX_PG_BATCH: usize = 512;
const MAX_PG_FRAME_BYTES: usize = 512 * 1024;

const PG_DDL_SQL: &str = "\
CREATE SCHEMA IF NOT EXISTS aurora; \
CREATE TABLE IF NOT EXISTS aurora.aurora_api_metering (\
k TEXT PRIMARY KEY, consumed BIGINT NOT NULL DEFAULT 0, updated_at BIGINT NOT NULL)";

const PG_DDL_WIRE: [u8; pg_simple_query_len(PG_DDL_SQL)] = build_pg_simple_query(PG_DDL_SQL);

const PG_UPSERT_CTE_SQL: &str = "\
WITH batch AS (\
  SELECT k, SUM(d)::bigint AS d \
  FROM UNNEST($1::text[], $2::bigint[]) AS t(k, d) \
  GROUP BY k\
), \
upserted AS (\
  INSERT INTO aurora.aurora_api_metering (k, consumed, updated_at) \
  SELECT k, d, $3::bigint FROM batch \
  ON CONFLICT (k) DO UPDATE \
    SET consumed = aurora.aurora_api_metering.consumed + EXCLUDED.consumed, \
        updated_at = EXCLUDED.updated_at \
  RETURNING k, consumed\
) \
SELECT k, consumed FROM upserted";

const PG_UPSERT_PARSE_SYNC_WIRE: [u8; pg_parse_sync_len(PG_UPSERT_CTE_SQL)] =
    build_pg_parse_sync(PG_UPSERT_CTE_SQL);

struct PgBufReader<'a> {
    buf: &'a mut Vec<u8>,
    cursor: usize,
}

impl<'a> PgBufReader<'a> {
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
                    "Postgres closed connection mid-response",
                )));
            }
            self.buf.extend_from_slice(&scratch[..n]);
        }
        Ok(())
    }

    async fn read_until_ready(
        &mut self,
        stream: &mut EtpStream,
        key_prefix: &str,
        out: &mut Vec<(u64, i64)>,
    ) -> Result<Option<String>, EtpError> {
        let mut pg_err: Option<String> = None;
        loop {
            self.ensure_bytes(stream, 5).await?;
            let msg_type = self.buf[self.cursor];
            let len = u32::from_be_bytes([
                self.buf[self.cursor + 1],
                self.buf[self.cursor + 2],
                self.buf[self.cursor + 3],
                self.buf[self.cursor + 4],
            ]) as usize;
            if !(4..=MAX_PG_FRAME_BYTES).contains(&len) {
                return Err(EtpError::Io(Error::new(
                    ErrorKind::InvalidData,
                    format!("Postgres invalid frame length {len}"),
                )));
            }
            let frame_total = 1 + len;
            self.ensure_bytes(stream, frame_total).await?;
            let body = &self.buf[self.cursor + 5..self.cursor + frame_total];

            match msg_type {
                b'D' => {
                    if let Some((acc_hash, consumed)) = parse_data_row(body, key_prefix) {
                        out.push((acc_hash, consumed));
                    }
                }
                b'E' => {
                    pg_err = Some(String::from_utf8_lossy(body).into_owned());
                }
                b'Z' => {
                    self.cursor += frame_total;
                    break;
                }
                _ => {}
            }
            self.cursor += frame_total;
        }
        Ok(pg_err)
    }
}

fn parse_data_row(body: &[u8], key_prefix: &str) -> Option<(u64, i64)> {
    if body.len() < 2 {
        return None;
    }
    let col_count = i16::from_be_bytes([body[0], body[1]]);
    if col_count < 2 {
        return None;
    }
    let mut off = 2usize;
    let k_len = i32::from_be_bytes(body.get(off..off + 4)?.try_into().ok()?);
    if k_len < 0 {
        return None;
    }
    off += 4;
    let k_bytes = body.get(off..off + k_len as usize)?;
    off += k_len as usize;

    let v_len = i32::from_be_bytes(body.get(off..off + 4)?.try_into().ok()?);
    if v_len < 0 {
        return None;
    }
    off += 4;
    let v_bytes = body.get(off..off + v_len as usize)?;

    let k_str = std::str::from_utf8(k_bytes).ok()?;
    let acc_str = k_str.strip_prefix(key_prefix)?.strip_prefix(":metering:")?;
    let acc_hash = acc_str.parse::<u64>().ok()?;
    let consumed = std::str::from_utf8(v_bytes).ok()?.trim().parse::<i64>().ok()?;
    Some((acc_hash, consumed))
}

fn append_pg_text_array_elem(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'"');
    for &b in s {
        if b == b'\\' || b == b'"' {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b'"');
}

fn encode_unnest_batch(
    key_prefix: &str,
    deltas: &[(u64, i64)],
    now_bytes: &[u8],
    out: &mut Vec<u8>,
) {
    let prefix_b = key_prefix.as_bytes();
    let mut keys_param = Vec::with_capacity(2 + deltas.len() * (prefix_b.len() + 34));
    let mut deltas_param = Vec::with_capacity(2 + deltas.len() * 22);
    let mut key_buf = Vec::with_capacity(prefix_b.len() + 32);

    keys_param.push(b'{');
    deltas_param.push(b'{');
    for (i, &(acc_hash, delta)) in deltas.iter().enumerate() {
        if i > 0 {
            keys_param.push(b',');
            deltas_param.push(b',');
        }
        {
            let mut kw = BakedWire::cleared(&mut key_buf, prefix_b.len() + 32);
            kw.push_chunk(prefix_b);
            kw.push_chunk(b":metering:");
            kw.push_u64(acc_hash);
        }
        append_pg_text_array_elem(&mut keys_param, &key_buf);
        let mut dw = BakedWire::new(&mut deltas_param);
        dw.push_i64(delta);
    }
    keys_param.push(b'}');
    deltas_param.push(b'}');

    let parse_only = &PG_UPSERT_PARSE_SYNC_WIRE[..PG_UPSERT_PARSE_SYNC_WIRE.len() - 5];
    let params: [&[u8]; 3] = [&keys_param, &deltas_param, now_bytes];
    let params_bytes: usize = params.iter().map(|p| 4 + p.len()).sum();
    let bind_len = 4 + 1 + 1 + 2 + 2 + params_bytes + 2;

    let mut w = BakedWire::cleared(out, parse_only.len() + 1 + bind_len + PG_EXECUTE_SYNC_TAIL.len());
    w.push_chunk(parse_only);
    w.push_byte(b'B');
    w.push_chunk(&(bind_len as u32).to_be_bytes());
    w.push_chunk(&[0, 0, 0, 0]);
    w.push_chunk(&(params.len() as i16).to_be_bytes());
    for p in params {
        w.push_chunk(&(p.len() as i32).to_be_bytes());
        w.push_chunk(p);
    }
    w.push_chunk(&[0, 0]);
    w.push_chunk(&PG_EXECUTE_SYNC_TAIL);
}

pub(crate) async fn ensure_table(
    etp: &Arc<EtpInstance>,
    read_buf: &mut Vec<u8>,
    io_timeout: Duration,
) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_postgres()?;
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);
    let mut unused = Vec::new();
    let res = tokio::time::timeout(io_timeout, async {
        lease.write_all(&PG_DDL_WIRE).await?;
        lease.flush().await?;
        let mut reader = PgBufReader::new(read_buf);
        if let Some(pg_err) = reader.read_until_ready(&mut lease, "", &mut unused).await? {
            return Err(EtpError::Io(Error::other(format!(
                "Postgres DDL error: {pg_err}"
            ))));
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
    let now_unix = aurora_engine::clock::coarse_sec();
    let mut now_buf = [0u8; 24];
    let now_len = fast_write_u64_slice(&mut now_buf, now_unix);
    let now_bytes = &now_buf[..now_len];

    let mut report = FlushReport::with_capacity(deltas.len());
    let timeout_ms = u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX);
    let chunks: Vec<&[(u64, i64)]> = deltas.chunks(MAX_PG_BATCH).collect();

    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        encode_unnest_batch(key_prefix, chunk, now_bytes, &mut state.cmd_buf);

        let mut lease = match etp.acquire().await.and_then(|l| l.into_postgres()) {
            Ok(l) => l,
            Err(err) => {
                for rem in &chunks[chunk_idx..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(err);
                return report;
            }
        };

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

        let mut rows = Vec::with_capacity(chunk.len());
        let read_res = tokio::time::timeout(io_timeout, async {
            let mut reader = PgBufReader::new(&mut state.read_buf);
            reader.read_until_ready(&mut lease, key_prefix, &mut rows).await
        })
        .await;

        match read_res {
            Ok(Ok(None)) => {
                report.committed.extend(rows);
            }
            Ok(Ok(Some(pg_err))) => {
                // QUIRK: Postgres rolls back the entire single-statement UNNEST CTE on ErrorResponse.
                report.retryable.extend_from_slice(chunk);
                for rem in &chunks[chunk_idx + 1..] {
                    report.retryable.extend_from_slice(rem);
                }
                report.error = Some(EtpError::Io(Error::other(format!(
                    "Postgres upsert error: {pg_err}"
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
    }

    report
}
