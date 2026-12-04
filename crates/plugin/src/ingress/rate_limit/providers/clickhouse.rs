use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Error;
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::clickhouse::ClickHouseEtpConfig;
use aurora_etp::{EtpError, EtpInstance};

use super::read_http1_response;
use crate::ingress::rate_limit::store::{DirtyKeyDelta, ReconciledClusterTotal};
use crate::wire_baked::BakedWire;

const TABLE_NAME: &str = "velda_rate_limits";

fn format_auth_headers(cfg: &ClickHouseEtpConfig) -> String {
    let mut auth = String::new();
    if let Some(u) = &cfg.user {
        let _ = write!(auth, "X-ClickHouse-User: {u}\r\n");
    }
    if let Some(p) = &cfg.password {
        let _ = write!(auth, "X-ClickHouse-Key: {p}\r\n");
    }
    auth
}

pub async fn ensure_table(etp: &Arc<EtpInstance>, io_timeout: Duration) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_clickhouse()?;
    let cfg = lease.config().clone();
    let db = &cfg.database;
    let sql = format!(
        "CREATE TABLE IF NOT EXISTS {db}.{TABLE_NAME} \
         (k String, epoch UInt64, delta UInt64) \
         ENGINE = SummingMergeTree(delta) ORDER BY (k, epoch) SETTINGS index_granularity = 8192"
    );
    let auth = format_auth_headers(&cfg);
    let req = format!(
        "POST {}/ HTTP/1.1\r\nHost: {}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         {auth}Connection: keep-alive\r\nContent-Length: {}\r\n\r\n{sql}",
        cfg.base_path,
        cfg.host_header,
        sql.len()
    );
    let mut resp_buf = Vec::with_capacity(1024);
    let res = tokio::time::timeout(io_timeout, async {
        lease.write_all(req.as_bytes()).await?;
        lease.flush().await?;
        let resp = read_http1_response(&mut lease, &mut resp_buf).await?;
        if !(200..300).contains(&resp.status) {
            return Err(EtpError::Io(Error::other(format!(
                "ClickHouse DDL HTTP {}: {}",
                resp.status,
                String::from_utf8_lossy(&resp.body)
            ))));
        }
        Ok(())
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

    let mut lease = etp.acquire().await?.into_clickhouse()?;
    let cfg = lease.config().clone();
    let db = &cfg.database;
    let auth = format_auth_headers(&cfg);
    let safe_prefix: Vec<u8> = key_prefix
        .bytes()
        .filter(|&b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
        .collect();

    let mut tsv_buf = Vec::with_capacity(deltas.len() * (safe_prefix.len() + 48));
    let mut sql_buf = Vec::with_capacity(128 + deltas.len() * (safe_prefix.len() + 36));
    let mut key_map: HashMap<String, usize> = HashMap::with_capacity(deltas.len());
    let min_epoch = deltas.iter().map(|d| d.window_epoch).min().unwrap_or(0);

    {
        let mut tw = BakedWire::new(&mut tsv_buf);
        let mut sw = BakedWire::new(&mut sql_buf);
        sw.push_chunk(b"SELECT k, sum(delta) FROM ");
        sw.push_chunk(db.as_bytes());
        sw.push_byte(b'.');
        sw.push_chunk(TABLE_NAME.as_bytes());
        sw.push_chunk(b" WHERE epoch >= ");
        sw.push_u64(min_epoch);
        sw.push_chunk(b" AND k IN (");

        let mut single_key = Vec::with_capacity(safe_prefix.len() + 40);
        for (idx, d) in deltas.iter().enumerate() {
            {
                let mut kw = BakedWire::cleared(&mut single_key, safe_prefix.len() + 40);
                kw.push_chunk(&safe_prefix);
                kw.push_u64(u64::from(d.tier));
                kw.push_byte(b':');
                kw.push_hex16(d.key_hash);
                kw.push_byte(b':');
                kw.push_u64(d.window_epoch);
            }
            tw.push_chunk(&single_key);
            tw.push_byte(b'\t');
            tw.push_u64(d.window_epoch);
            tw.push_byte(b'\t');
            tw.push_u64(d.delta);
            tw.push_byte(b'\n');

            if idx > 0 {
                sw.push_byte(b',');
            }
            sw.push_byte(b'\'');
            sw.push_chunk(&single_key);
            sw.push_byte(b'\'');
            key_map.insert(String::from_utf8_lossy(&single_key).into_owned(), idx);
        }
        sw.push_chunk(b") GROUP BY k FORMAT TabSeparated");
    }

    let insert_prefix = format!(
        "POST {}/?query=INSERT%20INTO%20{db}.{TABLE_NAME}%20FORMAT%20TabSeparated HTTP/1.1\r\n\
         Host: {}\r\nContent-Type: text/tab-separated-values\r\n\
         {auth}Connection: keep-alive\r\nContent-Length: ",
        cfg.base_path, cfg.host_header
    );
    let select_prefix = format!(
        "POST {}/ HTTP/1.1\r\nHost: {}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         {auth}Connection: keep-alive\r\nContent-Length: ",
        cfg.base_path, cfg.host_header
    );

    let mut insert_head = Vec::with_capacity(insert_prefix.len() + 24);
    {
        let mut hw = BakedWire::new(&mut insert_head);
        hw.push_chunk(insert_prefix.as_bytes());
        hw.push_u64(tsv_buf.len() as u64);
        hw.push_chunk(b"\r\n\r\n");
    }
    let mut select_head = Vec::with_capacity(select_prefix.len() + 24);
    {
        let mut hw = BakedWire::new(&mut select_head);
        hw.push_chunk(select_prefix.as_bytes());
        hw.push_u64(sql_buf.len() as u64);
        hw.push_chunk(b"\r\n\r\n");
    }

    let mut resp_buf = Vec::with_capacity(2048);
    let mut inserted = false;
    let mut last_err = EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
    };

    for attempt in 0..2 {
        let res: Result<Result<Vec<ReconciledClusterTotal>, EtpError>, _> =
            tokio::time::timeout(io_timeout, async {
                if !inserted {
                    lease.write_all(&insert_head).await?;
                    lease.write_all(&tsv_buf).await?;
                    lease.flush().await?;
                    let r1 = read_http1_response(&mut lease, &mut resp_buf).await?;
                    if !(200..300).contains(&r1.status) {
                        return Err(EtpError::Io(Error::other(format!(
                            "ClickHouse INSERT HTTP {}: {}",
                            r1.status,
                            String::from_utf8_lossy(&r1.body)
                        ))));
                    }
                    inserted = true;
                }

                lease.write_all(&select_head).await?;
                lease.write_all(&sql_buf).await?;
                lease.flush().await?;
                let r2 = read_http1_response(&mut lease, &mut resp_buf).await?;
                if !(200..300).contains(&r2.status) {
                    return Err(EtpError::Io(Error::other(format!(
                        "ClickHouse SELECT HTTP {}: {}",
                        r2.status,
                        String::from_utf8_lossy(&r2.body)
                    ))));
                }

                let mut totals: Vec<u64> = deltas.iter().map(|d| d.delta).collect();
                let txt = String::from_utf8_lossy(&r2.body);
                for line in txt.lines() {
                    if let Some((k, sum_str)) = line.split_once('\t')
                        && let Some(&idx) = key_map.get(k.trim())
                        && let Ok(val) = sum_str.trim().parse::<u64>()
                    {
                        totals[idx] = val;
                    }
                }

                Ok(deltas
                    .iter()
                    .enumerate()
                    .map(|(i, d)| ReconciledClusterTotal {
                        key_hash: d.key_hash,
                        tier: d.tier,
                        pushed_delta: d.delta,
                        window_epoch: d.window_epoch,
                        cluster_total: totals[i],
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
