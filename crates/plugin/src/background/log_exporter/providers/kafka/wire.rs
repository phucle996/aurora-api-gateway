use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::{EtpError, EtpInstance};

use crate::error::PluginError;

#[cold]
#[inline(never)]
fn acquire_err(err: EtpError) -> PluginError {
    PluginError::Http(format!("Kafka ETP acquire error: {err}"))
}

#[cold]
#[inline(never)]
fn invalid_frame_len_err(len: i32) -> EtpError {
    Error::new(
        ErrorKind::InvalidData,
        format!("Invalid Kafka response frame length: {len} bytes"),
    )
    .into()
}

#[cold]
#[inline(never)]
fn cid_mismatch_err() -> EtpError {
    Error::new(
        ErrorKind::InvalidData,
        "Kafka response correlation_id mismatch",
    )
    .into()
}

#[cold]
#[inline(never)]
fn reconnect_err(err: EtpError) -> PluginError {
    PluginError::Io(Error::other(format!("Kafka reconnect failed: {err}")))
}

#[cold]
#[inline(never)]
fn etp_err(err: EtpError) -> PluginError {
    PluginError::Http(format!("Kafka ETP error: {err}"))
}

#[cold]
#[inline(never)]
fn timeout_err(request_timeout: Duration) -> PluginError {
    PluginError::Io(Error::new(
        ErrorKind::TimedOut,
        format!(
            "Kafka request timed out after {} ms",
            request_timeout.as_millis()
        ),
    ))
}

#[cold]
#[inline(never)]
fn exhausted_err(etp_id: &str) -> PluginError {
    PluginError::Io(Error::new(
        ErrorKind::ConnectionReset,
        format!("Kafka request failed after reconnect retry on ETP '{etp_id}'"),
    ))
}

pub(super) async fn send_kafka_frame(
    etp: &Arc<EtpInstance>,
    broker_node_id: Option<i32>,
    frame: &[u8],
    expect_response: bool,
    resp_buf: &mut Vec<u8>,
    request_timeout: Duration,
) -> Result<(), PluginError> {
    let mut etp_lease = match broker_node_id {
        Some(node_id) => etp.acquire_kafka_broker(node_id).await,
        None => etp.acquire().await,
    }
    .map_err(acquire_err)?;
    let lease = etp_lease.kafka()?;

    for attempt in 0..2 {
        let exchange: Result<Result<(), EtpError>, _> =
            tokio::time::timeout(request_timeout, async {
                lease.write_all(frame).await?;
                lease.flush().await?;
                if expect_response {
                    let mut len_buf = [0u8; 4];
                    lease.read_exact(&mut len_buf).await?;
                    let len = i32::from_be_bytes(len_buf);
                    if !(4..=64 * 1024 * 1024).contains(&len) {
                        return Err(invalid_frame_len_err(len));
                    }
                    resp_buf.resize(len as usize, 0);
                    lease.read_exact(resp_buf).await?;
                    if resp_buf.get(..4) != frame.get(8..12) {
                        return Err(cid_mismatch_err());
                    }
                }
                Ok(())
            })
            .await;

        match exchange {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(EtpError::Io(ref err)))
                if attempt == 0 && err.kind() != ErrorKind::InvalidData =>
            {
                if let Err(reconn_err) = lease.reconnect().await {
                    lease.recreate_in_background();
                    return Err(reconnect_err(reconn_err));
                }
            }
            Ok(Err(EtpError::Io(err))) => {
                lease.recreate_in_background();
                return Err(PluginError::Io(err));
            }
            Ok(Err(err)) => {
                lease.recreate_in_background();
                return Err(etp_err(err));
            }
            Err(_) => {
                lease.recreate_in_background();
                return Err(timeout_err(request_timeout));
            }
        }
    }

    lease.recreate_in_background();
    Err(exhausted_err(&etp.id))
}
