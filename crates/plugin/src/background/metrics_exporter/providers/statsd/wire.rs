use std::sync::Arc;

use aurora_etp::EtpInstance;
use aurora_etp::statsd::StatsdLease;
use aurora_observability::MetricsSnapshot;

use crate::error::PluginError;

use super::dialect::StatsdTemplate;

pub(super) struct StatsdFlushBuffers {
    packet: Vec<u8>,
    packed: Vec<u8>,
    ranges: Vec<(usize, usize)>,
}

impl StatsdFlushBuffers {
    pub(super) fn with_max_packet_size(max_packet_size: usize) -> Self {
        Self {
            packet: Vec::with_capacity(max_packet_size.saturating_add(256)),
            packed: Vec::with_capacity(max_packet_size.saturating_mul(16).max(4096)),
            ranges: Vec::with_capacity(32),
        }
    }
}

async fn send_batch_ranges(
    lease: &mut StatsdLease,
    packed: &[u8],
    ranges: &[(usize, usize)],
) -> Result<usize, PluginError> {
    if ranges.is_empty() {
        return Ok(0);
    }

    #[cfg(target_os = "linux")]
    {
        send_batch_ranges_linux(lease, packed, ranges).await
    }

    #[cfg(not(target_os = "linux"))]
    {
        let mut sent = 0usize;
        for &(start, end) in ranges {
            if let Some(packet) = packed.get(start..end) {
                lease.send(packet).await?;
                sent += 1;
            }
        }
        Ok(sent)
    }
}

#[cfg(target_os = "linux")]
async fn send_batch_ranges_linux(
    lease: &mut StatsdLease,
    packed: &[u8],
    ranges: &[(usize, usize)],
) -> Result<usize, PluginError> {
    use std::os::fd::AsRawFd;

    let fd = lease.as_raw_fd();
    let total = ranges.len();
    let mut total_sent = 0usize;

    while total_sent < total {
        lease.writable().await?;

        let Some(chunk) = ranges.get(total_sent..) else {
            break;
        };
        match lease.try_io(tokio::io::Interest::WRITABLE, || {
            try_sendmmsg_chunk(fd, packed, chunk)
        }) {
            Ok(0) => {
                return Err(PluginError::Http("StatsD UDP sendmmsg returned 0".into()));
            }
            Ok(sent) => {
                total_sent += sent;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(err) => return Err(err.into()),
        }
    }

    Ok(total_sent)
}

#[cfg(target_os = "linux")]
#[inline]
fn try_sendmmsg_chunk(
    fd: std::os::fd::RawFd,
    packed: &[u8],
    chunk: &[(usize, usize)],
) -> Result<usize, std::io::Error> {
    let chunk_len = chunk.len().min(64);
    // SAFETY: `libc::iovec` is a C POD struct where all-zero bits is a valid representation.
    let mut iovecs: [libc::iovec; 64] = unsafe { std::mem::zeroed() };
    for (idx, &(start, end)) in chunk[..chunk_len].iter().enumerate() {
        let slice = packed.get(start..end).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "StatsD packet range out of bounds",
            )
        })?;
        iovecs[idx].iov_base = slice.as_ptr() as *mut libc::c_void;
        iovecs[idx].iov_len = slice.len();
    }

    // SAFETY: `libc::mmsghdr` is a C POD struct where all-zero bits is a valid representation.
    let mut msgs: [libc::mmsghdr; 64] = unsafe { std::mem::zeroed() };
    for (i, msg) in msgs.iter_mut().take(chunk_len).enumerate() {
        msg.msg_hdr.msg_name = std::ptr::null_mut();
        msg.msg_hdr.msg_namelen = 0;
        msg.msg_hdr.msg_iov = &mut iovecs[i] as *mut libc::iovec;
        msg.msg_hdr.msg_iovlen = 1;
        msg.msg_hdr.msg_control = std::ptr::null_mut();
        msg.msg_hdr.msg_controllen = 0;
        msg.msg_hdr.msg_flags = 0;
        msg.msg_len = 0;
    }

    // SAFETY: `msgs` holds `chunk_len <= 64` valid headers referencing live `iovecs` and `packed` slices for the synchronous syscall duration.
    let res = unsafe {
        libc::sendmmsg(
            fd,
            msgs.as_mut_ptr(),
            chunk_len as libc::c_uint,
            libc::MSG_DONTWAIT,
        )
    };

    if res >= 0 {
        Ok(res as usize)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(super) async fn flush_snapshot(
    etp: &Arc<EtpInstance>,
    template: &StatsdTemplate,
    max_packet_size: usize,
    snapshot: &MetricsSnapshot,
    buffers: &mut StatsdFlushBuffers,
) -> Result<(usize, usize), PluginError> {
    buffers.packed.clear();
    buffers.ranges.clear();

    let (packets_emitted, metrics_emitted) =
        template.format(snapshot, &mut buffers.packet, max_packet_size, |pkt| {
            let trimmed = pkt.strip_suffix(b"\n").unwrap_or(pkt);
            if trimmed.is_empty() {
                return;
            }
            let start = buffers.packed.len();
            buffers.packed.extend_from_slice(trimmed);
            buffers.ranges.push((start, buffers.packed.len()));
        });

    if packets_emitted == 0 || buffers.ranges.is_empty() {
        return Ok((0, metrics_emitted));
    }

    let mut etp_lease = etp
        .acquire()
        .await
        .map_err(|e| PluginError::Http(format!("StatsD ETP acquire error: {e}")))?;
    let lease = etp_lease.statsd()?;

    match send_batch_ranges(lease, &buffers.packed, &buffers.ranges).await {
        Ok(sent) => Ok((sent, metrics_emitted)),
        Err(first_err) => {
            tracing::warn!(
                etp_id = %etp.id,
                error = %first_err,
                packets = buffers.ranges.len(),
                "StatsD UDP send error; reconnecting socket and retrying batch"
            );
            if let Err(reconn_err) = lease.reconnect().await {
                lease.recreate_in_background();
                return Err(PluginError::Http(format!(
                    "StatsD UDP reconnect failed after send error ({first_err}): {reconn_err}"
                )));
            }
            match send_batch_ranges(lease, &buffers.packed, &buffers.ranges).await {
                Ok(sent) => Ok((sent, metrics_emitted)),
                Err(retry_err) => {
                    lease.recreate_in_background();
                    Err(retry_err)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::metrics_exporter::config::StatsdDialect;
    use aurora_etp::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};
    use aurora_etp::registry::build_instance;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};
    use tokio::net::UdpSocket;

    fn test_statsd_etp(port: u16) -> Arc<EtpInstance> {
        let entry = EtpEntryConfig {
            id: "test-statsd".into(),
            kind: EtpKind::Statsd,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings: serde_json::json!({
                "host": "127.0.0.1",
                "port": port,
                "flavor": "standard",
                "prefix": "aurora"
            }),
        };
        Arc::new(build_instance(&entry).expect("valid statsd ETP"))
    }

    fn populated_snapshot() -> MetricsSnapshot {
        let store = MetricsStore::with_cores(2);
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                http_status: 200,
                source: ResponseSource::Upstream,
                upstream_retries: 2,
                bytes_in: 120,
                bytes_out: 240,
                request_duration_ns: 1_000_000,
                gateway_duration_ns: 200_000,
                upstream_duration_ns: 800_000,
            },
        );
        store.slot_on_core(0).compression_bytes_saved(512);
        store.slot_on_core(1).ffi_error();
        store.global().request_enter();
        store.global().set_active_generation(5);
        store.snapshot().delta_since(&MetricsSnapshot::zero())
    }

    #[tokio::test]
    async fn flush_udp() {
        let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = receiver.local_addr().unwrap().port();
        let etp = test_statsd_etp(port);
        let snap = populated_snapshot();
        let tpl = StatsdTemplate::new(StatsdDialect::Standard, "aurora");
        let mut buffers = StatsdFlushBuffers::with_max_packet_size(1432);

        let (pkts, metrics) = flush_snapshot(&etp, &tpl, 1432, &snap, &mut buffers)
            .await
            .expect("flush_snapshot succeeds");
        assert_eq!(pkts, buffers.ranges.len());
        assert!(pkts > 0 && metrics > 0);

        let mut recv_buf = vec![0u8; 2048];
        let mut combined = String::new();
        for _ in 0..pkts {
            let n = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                receiver.recv(&mut recv_buf),
            )
            .await
            .expect("udp recv timeout")
            .expect("udp recv ok");
            let dgram = &recv_buf[..n];
            assert!(!dgram.is_empty());
            assert!(!dgram.ends_with(b"\n"));
            combined.push_str(std::str::from_utf8(dgram).unwrap());
            combined.push('\n');
        }

        assert!(combined.contains("aurora.requests.in_flight:1|g"));
        assert!(combined.contains("aurora.ffi.errors:1|c"));
        assert!(combined.contains("aurora.http.requests.upstream.200:1|c"));
        assert!(combined.contains("aurora.bytes.in:120|c"));
        assert!(combined.contains("aurora.bytes.out:240|c"));
    }
}
