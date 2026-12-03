use std::io::Error;
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::clickhouse::ClickHouseEtpConfig;
use aurora_etp::{EtpError, EtpInstance};

use crate::background::log_exporter::config::{AURORA_ACCESS_LOGS_TABLE, ClickHouseFormat};
use crate::background::wire::{Http1Outcome, exchange_http1, validate_http_header_pair};
use crate::error::PluginError;

fn format_auth_headers(etp_cfg: &ClickHouseEtpConfig) -> Result<String, PluginError> {
    let mut auth = String::new();
    if let Some(user) = &etp_cfg.user {
        validate_http_header_pair("X-ClickHouse-User", user, "ClickHouse")?;
        auth.push_str("X-ClickHouse-User: ");
        auth.push_str(user);
        auth.push_str("\r\n");
    }
    if let Some(password) = &etp_cfg.password {
        validate_http_header_pair("X-ClickHouse-Key", password, "ClickHouse")?;
        auth.push_str("X-ClickHouse-Key: ");
        auth.push_str(password);
        auth.push_str("\r\n");
    }
    Ok(auth)
}

pub(super) fn bake_insert_prefix(
    etp_cfg: &ClickHouseEtpConfig,
    database: &str,
    format: ClickHouseFormat,
) -> Result<Vec<u8>, PluginError> {
    let auth = format_auth_headers(etp_cfg)?;
    Ok(format!(
        "POST {}/?query=INSERT%20INTO%20{}.{}%20FORMAT%20{} HTTP/1.1\r\n\
         Host: {}\r\nContent-Type: {}\r\nConnection: keep-alive\r\n{}Content-Length: ",
        etp_cfg.base_path,
        database,
        AURORA_ACCESS_LOGS_TABLE,
        format.as_clickhouse_format_str(),
        etp_cfg.host_header,
        format.content_type(),
        auth,
    )
    .into_bytes())
}

pub(super) fn bake_ddl_request(
    etp_cfg: &ClickHouseEtpConfig,
    database: &str,
) -> Result<Vec<u8>, PluginError> {
    let auth = format_auth_headers(etp_cfg)?;
    let ddl_body = format!(
        "CREATE TABLE IF NOT EXISTS {database}.{AURORA_ACCESS_LOGS_TABLE} (\
            timestamp DateTime64(9) CODEC(DoubleDelta, ZSTD(1)),\
            request_id FixedString(32) CODEC(ZSTD(1)),\
            duration_ns UInt64 CODEC(T64, ZSTD(1)),\
            gateway_duration_ns UInt64 CODEC(T64, ZSTD(1)),\
            upstream_duration_ns UInt64 CODEC(T64, ZSTD(1)),\
            peer_ip String CODEC(ZSTD(1)),\
            route LowCardinality(String) CODEC(ZSTD(1)),\
            http_status UInt16 CODEC(T64, ZSTD(1)),\
            source LowCardinality(String) CODEC(ZSTD(1)),\
            method LowCardinality(String) CODEC(ZSTD(1)),\
            url String CODEC(ZSTD(3)),\
            bytes_rx UInt32 CODEC(T64, ZSTD(1)),\
            bytes_tx UInt32 CODEC(T64, ZSTD(1))\
        ) ENGINE = MergeTree() PARTITION BY toYYYYMM(timestamp) \
        ORDER BY (route, http_status, timestamp) SETTINGS index_granularity = 8192"
    );
    let mut ddl_request = format!(
        "POST {}/ HTTP/1.1\r\nHost: {}\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: keep-alive\r\n{}Content-Length: ",
        etp_cfg.base_path,
        etp_cfg.host_header,
        auth,
    )
    .into_bytes();
    aurora_engine::lut::decimal::fast_write_u64(&mut ddl_request, ddl_body.len() as u64);
    ddl_request.extend_from_slice(b"\r\n\r\n");
    ddl_request.extend_from_slice(ddl_body.as_bytes());
    Ok(ddl_request)
}

pub(super) async fn push_batch(
    etp: &Arc<EtpInstance>,
    prebaked_prefix: &[u8],
    head_buf: &mut Vec<u8>,
    payload: &[u8],
    resp_buf: &mut Vec<u8>,
    request_timeout: Duration,
) -> Result<u16, EtpError> {
    head_buf.clear();
    head_buf.extend_from_slice(prebaked_prefix);
    aurora_engine::lut::decimal::fast_write_u64(head_buf, payload.len() as u64);
    head_buf.extend_from_slice(b"\r\n\r\n");
    send_clickhouse_request(etp, head_buf, payload, resp_buf, request_timeout).await
}

pub(super) async fn send_clickhouse_request(
    etp: &Arc<EtpInstance>,
    req_head: &[u8],
    req_body: &[u8],
    resp_buf: &mut Vec<u8>,
    request_timeout: Duration,
) -> Result<u16, EtpError> {
    let mut etp_lease = etp.acquire().await?;
    let lease = etp_lease.clickhouse()?;
    let timeout_ms = u64::try_from(request_timeout.as_millis()).unwrap_or(u64::MAX);

    for attempt in 0..2 {
        let mut err_snippet = [0u8; 512];
        let mut err_len = 0usize;

        let outcome = exchange_http1(
            &mut **lease,
            req_head,
            req_body,
            resp_buf,
            request_timeout,
            "ClickHouse",
            |status, chunk| {
                if status >= 400 && err_len < err_snippet.len() {
                    let take = chunk.len().min(err_snippet.len() - err_len);
                    err_snippet[err_len..err_len + take].copy_from_slice(&chunk[..take]);
                    err_len += take;
                }
            },
        )
        .await;

        match outcome {
            Http1Outcome::Response { status, close_after } => {
                if close_after || status >= 500 {
                    lease.recreate_in_background();
                }
                resp_buf.clear();
                if status >= 400 {
                    resp_buf.extend_from_slice(&err_snippet[..err_len]);
                }
                return Ok(status);
            }
            Http1Outcome::RetryableIo(_) if attempt == 0 => {
                if let Err(err) = lease.reconnect().await {
                    lease.recreate_in_background();
                    return Err(err);
                }
            }
            Http1Outcome::RetryableIo(err) => {
                lease.recreate_in_background();
                return Err(EtpError::Io(err));
            }
            Http1Outcome::Protocol(msg) => {
                lease.recreate_in_background();
                return Err(EtpError::Io(Error::new(std::io::ErrorKind::InvalidData, msg)));
            }
            Http1Outcome::Timeout => {
                lease.recreate_in_background();
                return Err(EtpError::Timeout {
                    id: etp.id.clone(),
                    timeout_ms,
                });
            }
        }
    }

    lease.recreate_in_background();
    Err(EtpError::Timeout {
        id: etp.id.clone(),
        timeout_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_etp::config::EtpPoolSettings;

    fn sample_cfg() -> ClickHouseEtpConfig {
        ClickHouseEtpConfig {
            id: "ch-test".to_string(),
            host: "127.0.0.1".to_string(),
            port: 8123,
            host_header: "127.0.0.1:8123".to_string(),
            base_path: String::new(),
            database: "default".to_string(),
            user: None,
            password: None,
            pool: EtpPoolSettings::default(),
            tls: None,
            seed_ip: None,
        }
    }

    #[test]
    fn bake_prefix() {
        let cfg = sample_cfg();
        let ddl = String::from_utf8(bake_ddl_request(&cfg, "aurora_analytics").unwrap()).unwrap();
        assert!(ddl.contains("CREATE TABLE IF NOT EXISTS aurora_analytics.aurora_access_logs ("));
        assert!(ddl.contains("timestamp DateTime64(9) CODEC(DoubleDelta, ZSTD(1))"));
        assert!(ddl.contains("request_id FixedString(32) CODEC(ZSTD(1))"));
        assert!(ddl.contains("route LowCardinality(String) CODEC(ZSTD(1))"));
        assert!(ddl.contains("ORDER BY (route, http_status, timestamp)"));
        assert!(!ddl.contains("velda"));
        assert!(!ddl.contains("route_id"));

        let prefix = String::from_utf8(
            bake_insert_prefix(&cfg, "aurora_analytics", ClickHouseFormat::RowBinary).unwrap(),
        )
        .unwrap();
        assert!(prefix.contains(
            "POST /?query=INSERT%20INTO%20aurora_analytics.aurora_access_logs%20FORMAT%20RowBinary HTTP/1.1"
        ));
    }
}
