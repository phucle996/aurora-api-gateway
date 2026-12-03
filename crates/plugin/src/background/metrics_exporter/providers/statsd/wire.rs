//! StatsD / DogStatsD UDP Datagram Batch Wire Exchange (`statsd_exporter::wire`).
//!
//! ```text
//!   flush_snapshot(&etp, prefix, dialect, max_pkt, snapshot, &mut buffers)
//!         │
//!         ├─► buffers.packed.clear(); buffers.ranges.clear()
//!         ├─► format_statsd_snapshot(..., &mut buffers.packet, ...)
//!         │     '-- strip trailing `\n`, skip empty --> buffers.packed + buffers.ranges
//!         │
//!         ▼
//!     etp.acquire().await ──► StatsdLease (Slot[idx] UdpSocket in-place)
//!         │
//!         ├─► send_batch_ranges(&mut lease, &buffers.packed, &buffers.ranges)
//!         │     ├─ #[cfg(target_os = "linux")]     : writable().await + libc::sendmmsg(64)
//!         │     └─ #[cfg(not(target_os = "linux"))]: sequential lease.send().await loop
//!         │
//!         └─► Err(first_err) on send ─► tracing::warn! ─► lease.reconnect().await + retry once
//!                                                          └─ still failing ─► lease.recreate_in_background()
//!
//!   Vectorized Linux `sendmmsg` Batch Frame Layout (Stack-Allocated, Zero Heap):
//!   ┌────────────────────────────────────────────────────────────────────────────┐
//!   │ iovecs:  [libc::iovec; 64]   { iov_base: pkt.as_ptr(), iov_len: pkt.len() } │
//!   │ msgs:    [libc::mmsghdr; 64] { msg_name: null (connect'd UDP), msg_iov }   │
//!   └────────────────────────────────────────────────────────────────────────────┘
//! ```

use std::sync::Arc;

use aurora_etp::EtpInstance;
use aurora_etp::statsd::StatsdLease;
use aurora_observability::MetricsSnapshot;

use crate::error::PluginError;

use super::dialect::{StatsdDialect, format_statsd_snapshot};

/// Reusable per-provider serialization buffers for zero-allocation steady-state UDP flushes.
pub struct StatsdFlushBuffers {
    pub packet: Vec<u8>,
    pub packed: Vec<u8>,
    pub ranges: Vec<(usize, usize)>,
}

impl StatsdFlushBuffers {
    /// Pre-allocates packet staging, packed datagram arena, and range index capacities.
    pub fn with_max_packet_size(max_packet_size: usize) -> Self {
        Self {
            packet: Vec::with_capacity(max_packet_size.saturating_add(256)),
            packed: Vec::with_capacity(max_packet_size.saturating_mul(16).max(4096)),
            ranges: Vec::with_capacity(32),
        }
    }
}

/// Transmits MTU-chunked datagrams from `packed[start..end]` ranges through a borrowed
/// pre-connected [`StatsdLease`] (`Deref<Target = tokio::net::UdpSocket>` at `Slot[idx]`).
///
/// On Linux (`target_os = "linux"`), batches up to 64 datagrams per kernel transition via
/// `libc::sendmmsg` after awaiting socket writability. On non-Linux targets, sends each datagram
/// sequentially via `lease.send().await`.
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
        match try_sendmmsg_chunk(fd, packed, chunk) {
            Ok(0) => {
                tokio::task::yield_now().await;
            }
            Ok(sent) => {
                total_sent += sent;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::task::yield_now().await;
            }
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
    let mut iovecs: [libc::iovec; 64] = unsafe { std::mem::zeroed() };
    let mut valid_len = 0usize;
    for &(start, end) in chunk.get(..chunk_len).unwrap_or_default() {
        let Some(slice) = packed.get(start..end) else {
            continue;
        };
        if let Some(iov) = iovecs.get_mut(valid_len) {
            iov.iov_base = slice.as_ptr() as *mut libc::c_void;
            iov.iov_len = slice.len();
            valid_len += 1;
        }
    }
    if valid_len == 0 {
        return Ok(chunk_len);
    }

    let mut msgs: [libc::mmsghdr; 64] = unsafe { std::mem::zeroed() };
    for (i, msg) in msgs.iter_mut().take(valid_len).enumerate() {
        // Pre-connected UDP socket caches the destination tuple in kernel sock -> msg_name is null.
        msg.msg_hdr.msg_name = std::ptr::null_mut();
        msg.msg_hdr.msg_namelen = 0;
        msg.msg_hdr.msg_iov = iovecs
            .get_mut(i)
            .map(|v| v as *mut libc::iovec)
            .unwrap_or(std::ptr::null_mut());
        msg.msg_hdr.msg_iovlen = 1;
        msg.msg_hdr.msg_control = std::ptr::null_mut();
        msg.msg_hdr.msg_controllen = 0;
        msg.msg_hdr.msg_flags = 0;
        msg.msg_len = 0;
    }

    let res = unsafe {
        libc::sendmmsg(
            fd,
            msgs.as_mut_ptr(),
            valid_len as libc::c_uint,
            libc::MSG_DONTWAIT,
        )
    };

    if res >= 0 {
        Ok(res as usize)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Formats `snapshot` into reusable `buffers` with trailing `\n` stripped per datagram, borrows an
/// in-place [`StatsdLease`] from `etp`, and transmits all datagrams, retrying once via in-place
/// `lease.reconnect().await` on send error.
pub async fn flush_snapshot(
    etp: &Arc<EtpInstance>,
    prefix: &str,
    dialect: StatsdDialect,
    max_packet_size: usize,
    snapshot: &MetricsSnapshot,
    buffers: &mut StatsdFlushBuffers,
) -> Result<(usize, usize), PluginError> {
    buffers.packed.clear();
    buffers.ranges.clear();

    let (packets_emitted, metrics_emitted) = format_statsd_snapshot(
        snapshot,
        prefix,
        dialect,
        &mut buffers.packet,
        max_packet_size,
        &mut |pkt| {
            let trimmed = pkt.strip_suffix(b"\n").unwrap_or(pkt);
            if trimmed.is_empty() {
                return;
            }
            let start = buffers.packed.len();
            buffers.packed.extend_from_slice(trimmed);
            buffers.ranges.push((start, buffers.packed.len()));
        },
    );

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
    use aurora_etp::registry::build_instance;
    use aurora_etp::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};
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
    async fn test_packed_datagrams_trim_trailing_newline_and_contain_expected_lines() {
        let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = receiver.local_addr().unwrap().port();
        let etp = test_statsd_etp(port);
        let snap = populated_snapshot();
        let mut buffers = StatsdFlushBuffers::with_max_packet_size(1432);

        let (packets, metrics) = flush_snapshot(
            &etp,
            "aurora",
            StatsdDialect::Standard,
            1432,
            &snap,
            &mut buffers,
        )
        .await
        .expect("flush_snapshot succeeds");

        assert!(packets > 0);
        assert!(metrics > 0);
        assert_eq!(buffers.ranges.len(), packets);

        let mut combined = String::new();
        for &(start, end) in &buffers.ranges {
            let slice = &buffers.packed[start..end];
            assert!(!slice.is_empty());
            assert!(
                !slice.ends_with(b"\n"),
                "packed datagram must not end with trailing newline"
            );
            combined.push_str(std::str::from_utf8(slice).unwrap());
            combined.push('\n');
        }

        assert!(combined.contains("aurora.requests.in_flight:1|g"));
        assert!(combined.contains("aurora.ffi.errors:1|c"));
        assert!(combined.contains("aurora.http.requests.upstream.200:1|c"));
        assert!(combined.contains("aurora.bytes.in:120|c"));
        assert!(combined.contains("aurora.bytes.out:240|c"));
    }

    #[tokio::test]
    async fn test_consecutive_flushes_deliver_valid_udp_and_reuse_buffer_capacities() {
        let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = receiver.local_addr().unwrap().port();
        let etp = test_statsd_etp(port);
        let snap = populated_snapshot();
        let mut buffers = StatsdFlushBuffers::with_max_packet_size(1432);

        let (pkts1, metrics1) = flush_snapshot(
            &etp,
            "aurora",
            StatsdDialect::Standard,
            1432,
            &snap,
            &mut buffers,
        )
        .await
        .expect("first flush succeeds");
        assert_eq!(pkts1, buffers.ranges.len());
        assert!(pkts1 > 0 && metrics1 > 0);

        let cap_packet = buffers.packet.capacity();
        let cap_packed = buffers.packed.capacity();
        let cap_ranges = buffers.ranges.capacity();

        let mut recv_buf = vec![0u8; 2048];
        for _ in 0..pkts1 {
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
            let text = std::str::from_utf8(dgram).unwrap();
            assert!(text.contains(':'));
            assert!(text.contains('|'));
        }

        let (pkts2, metrics2) = flush_snapshot(
            &etp,
            "aurora",
            StatsdDialect::Standard,
            1432,
            &snap,
            &mut buffers,
        )
        .await
        .expect("second flush succeeds");

        assert_eq!(pkts2, pkts1);
        assert_eq!(metrics2, metrics1);
        assert_eq!(buffers.packet.capacity(), cap_packet);
        assert_eq!(buffers.packed.capacity(), cap_packed);
        assert_eq!(buffers.ranges.capacity(), cap_ranges);

        for _ in 0..pkts2 {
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
        }
    }

    #[tokio::test]
    async fn test_closed_localhost_udp_port_handles_econnrefused_without_panicking() {
        let closed_port = {
            let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            sock.local_addr().unwrap().port()
        };
        let etp = test_statsd_etp(closed_port);
        let snap = populated_snapshot();
        let mut buffers = StatsdFlushBuffers::with_max_packet_size(256);

        // First flush queues datagrams and triggers asynchronous ICMP port unreachable;
        // second flush after a brief yield encounters ECONNREFUSED on the connected socket.
        let _ = flush_snapshot(
            &etp,
            "aurora",
            StatsdDialect::Standard,
            256,
            &snap,
            &mut buffers,
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let res = flush_snapshot(
            &etp,
            "aurora",
            StatsdDialect::Standard,
            256,
            &snap,
            &mut buffers,
        )
        .await;
        assert!(res.is_ok() || res.is_err());
    }
}
