//! Kafka Binary Wire Protocol Exchange (`log_exporter::providers::kafka::wire`).
//!
//! ```text
//!   Startup & Metadata Topology Sync:
//!     refresh_metadata(&mut self) (retries up to 4x on topic_error 3|5 for auto-created topics)
//!         ├─► etp.acquire() (bootstrap seed pool) ──► Metadata v4 (allow_auto_topic_creation = 1)
//!         ├─► etp.kafka_update_brokers(meta.brokers) ──► ArcSwap<Vec<KafkaBrokerPool>>
//!         '-- self.partitions = [PartitionRoute { partition_id, leader_id }]
//!
//!   Cluster Produce Routing (bounded 1-shot failover):
//!     produce_records(&mut self, records)
//!         ├─► bucket records into partition_buckets[0..partitions.len()]
//!         ├─► group non-empty buckets by unique leader_id
//!         '-- per leader_id:
//!               ├─ frame single Produce v7 with ONLY partitions led by leader_id
//!               ├─ etp.acquire_kafka_broker(leader_id) ──► leader socket (bootstrap if 1 broker)
//!               '-- on error_code 3|5|6 or I/O failure (round 0):
//!                     refresh_metadata() + retry failed partitions once
//! ```

use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::Duration;

use aurora_etp::{EtpError, EtpInstance};
use aurora_observability::TelemetryRecord;

use crate::error::PluginError;

use super::format;
use super::protocol;
use crate::background::log_exporter::config::{
    CompressionCodec, KafkaAckMode, KafkaLogFormat, KafkaTargetConfig, PartitionStrategy,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartitionRoute {
    pub partition_id: i32,
    pub leader_id: i32,
}

/// Reusable Kafka wire framing state backed by an attached [`EtpInstance`] (`kafka`).
pub struct KafkaWireState {
    pub etp: Arc<EtpInstance>,
    pub topic: String,
    pub format: KafkaLogFormat,
    pub compression: CompressionCodec,
    pub acks: KafkaAckMode,
    pub partition_strategy: PartitionStrategy,
    pub request_timeout: Duration,
    pub metadata_refresh_interval: Duration,
    pub last_metadata_refresh: tokio::time::Instant,
    pub correlation_id: AtomicI32,
    pub round_robin_counter: AtomicU64,
    pub produce_version: i16,
    pub partitions: Vec<PartitionRoute>,
    pub prebaked_produce_prefix: Vec<u8>,
    pub prebaked_metadata_frame: Vec<u8>,
    pub batch_scratch: format::KafkaBatchScratch,
    pub partition_buckets: Vec<Vec<usize>>,
    pub leader_ids: Vec<i32>,
    pub batch_buf: Vec<u8>,
    pub req_buf: Vec<u8>,
    pub resp_buf: Vec<u8>,
}

impl KafkaWireState {
    /// Pre-bakes Metadata v4 and Produce v7 wire prefixes from Kafka config and plugin config.
    pub fn new(etp: Arc<EtpInstance>, cfg: &KafkaTargetConfig) -> Result<Self, PluginError> {
        let etp_cfg = etp.kafka_config()?;
        let format = cfg.format;
        let compression = cfg.compression;
        let acks = cfg.acks;
        let partition_strategy = cfg.partitioner;
        let request_timeout = Duration::from_millis(cfg.request_timeout_ms);
        let metadata_refresh_interval = Duration::from_millis(cfg.metadata_refresh_ms);
        let client_id = etp_cfg.client_id.as_str();

        // Prebake Produce Request v7 prefix up to `partitions_count`.
        let mut prebaked_produce_prefix = Vec::with_capacity(128);
        prebaked_produce_prefix.extend_from_slice(&0i32.to_be_bytes());
        prebaked_produce_prefix.extend_from_slice(&protocol::API_KEY_PRODUCE.to_be_bytes());
        prebaked_produce_prefix.extend_from_slice(&protocol::API_VERSION_PRODUCE.to_be_bytes());
        prebaked_produce_prefix.extend_from_slice(&0i32.to_be_bytes());
        protocol::write_string(&mut prebaked_produce_prefix, client_id);
        protocol::write_nullable_string(&mut prebaked_produce_prefix, None);
        prebaked_produce_prefix.extend_from_slice(&acks.to_wire_value().to_be_bytes());
        prebaked_produce_prefix.extend_from_slice(&(cfg.request_timeout_ms as i32).to_be_bytes());
        prebaked_produce_prefix.extend_from_slice(&1i32.to_be_bytes());
        protocol::write_string(&mut prebaked_produce_prefix, &cfg.topic);

        // Prebake Metadata Request v4 frame (`allow_auto_topic_creation = 1`).
        let prebaked_metadata_frame = protocol::encode_metadata_request(0, client_id, &cfg.topic);

        let now = tokio::time::Instant::now();
        let last_metadata_refresh = now.checked_sub(Duration::from_secs(3600)).unwrap_or(now);

        Ok(Self {
            etp,
            topic: cfg.topic.clone(),
            format,
            compression,
            acks,
            partition_strategy,
            request_timeout,
            metadata_refresh_interval,
            last_metadata_refresh,
            correlation_id: AtomicI32::new(1),
            round_robin_counter: AtomicU64::new(0),
            produce_version: protocol::API_VERSION_PRODUCE,
            partitions: Vec::new(),
            prebaked_produce_prefix,
            prebaked_metadata_frame,
            batch_scratch: format::KafkaBatchScratch::new(compression),
            partition_buckets: Vec::new(),
            leader_ids: Vec::new(),
            batch_buf: Vec::with_capacity(64 * 1024),
            req_buf: Vec::with_capacity(64 * 1024),
            resp_buf: Vec::with_capacity(4096),
        })
    }

    /// Queries Kafka broker Metadata API v4 using a pooled bootstrap [`KafkaLease`], updates
    /// per-broker sub-pools on the underlying [`EtpInstance`], and populates partition leaders.
    ///
    /// Retries briefly if a newly auto-created topic reports `UNKNOWN_TOPIC_OR_PARTITION (3)` or
    /// `LEADER_NOT_AVAILABLE (5)` before partitions complete initial leader election.
    pub async fn refresh_metadata(&mut self) -> Result<(), PluginError> {
        for attempt in 0..4 {
            let cid = self.correlation_id.fetch_add(1, Ordering::Relaxed);
            self.req_buf.clear();
            self.req_buf
                .extend_from_slice(&self.prebaked_metadata_frame);
            if let Some(cid_slot) = self.req_buf.get_mut(8..12) {
                cid_slot.copy_from_slice(&cid.to_be_bytes());
            }

            send_kafka_frame(
                &self.etp,
                None,
                &self.req_buf,
                true,
                &mut self.resp_buf,
                self.request_timeout,
            )
            .await?;

            let meta = protocol::decode_metadata_response(&self.resp_buf)?;
            let broker_endpoints: Vec<(i32, String, u16)> = meta
                .brokers
                .iter()
                .filter_map(|b| u16::try_from(b.port).ok().filter(|&p| p > 0).map(|p| (b.node_id, b.host.clone(), p)))
                .collect();
            self.etp
                .kafka_update_brokers(&broker_endpoints)
                .map_err(|e| PluginError::Config(format!("Kafka broker pool sync error: {e}")))?;

            self.partitions.clear();
            for p in &meta.partitions {
                if p.error_code == 0 && p.leader_id >= 0 {
                    self.partitions.push(PartitionRoute {
                        partition_id: p.partition_id,
                        leader_id: p.leader_id,
                    });
                }
            }
            self.partitions.sort_unstable_by_key(|p| p.partition_id);
            self.partitions.dedup_by_key(|p| p.partition_id);
            self.last_metadata_refresh = tokio::time::Instant::now();

            if !self.partitions.is_empty() {
                tracing::info!(
                    topic = %self.topic,
                    brokers = meta.brokers.len(),
                    partitions = self.partitions.len(),
                    "Refreshed Kafka topic partition-leader topology"
                );
                return Ok(());
            }

            let transient_topic_init = meta.topic_error_code == 3
                || meta.topic_error_code == 5
                || meta
                    .partitions
                    .iter()
                    .any(|p| p.error_code == 3 || p.error_code == 5 || p.leader_id < 0);
            if attempt < 3 && transient_topic_init {
                tokio::time::sleep(Duration::from_millis(150)).await;
                continue;
            }
            break;
        }
        Ok(())
    }

    fn assign_partitions_and_leaders(&mut self, active_records: &[TelemetryRecord]) {
        let part_count = self.partitions.len();
        if self.partition_buckets.len() < part_count {
            self.partition_buckets.resize_with(part_count, Vec::new);
        }
        for bucket in &mut self.partition_buckets[..part_count] {
            bucket.clear();
        }

        for (rec_idx, rec) in active_records.iter().enumerate() {
            let idx = match self.partition_strategy {
                PartitionStrategy::RoundRobin => {
                    (self.round_robin_counter.fetch_add(1, Ordering::Relaxed) as usize)
                        % part_count
                }
                PartitionStrategy::RouteId => (rec.route_id as usize) % part_count,
                PartitionStrategy::PeerIp => (rec.peer_ip as usize) % part_count,
            };
            if let Some(bucket) = self.partition_buckets.get_mut(idx) {
                bucket.push(rec_idx);
            }
        }

        self.leader_ids.clear();
        for idx in 0..part_count {
            if !self.partition_buckets[idx].is_empty() {
                self.leader_ids.push(self.partitions[idx].leader_id);
            }
        }
        self.leader_ids.sort_unstable();
        self.leader_ids.dedup();
    }

    fn encode_leader_produce_frame(
        &mut self,
        active_records: &[TelemetryRecord],
        leader_id: i32,
    ) -> Vec<(i32, usize, usize)> {
        let part_count = self.partitions.len();
        let cid = self.correlation_id.fetch_add(1, Ordering::Relaxed);
        self.req_buf.clear();
        self.req_buf
            .extend_from_slice(&self.prebaked_produce_prefix);
        if let Some(cid_slot) = self.req_buf.get_mut(8..12) {
            cid_slot.copy_from_slice(&cid.to_be_bytes());
        }

        let count_offset = self.req_buf.len();
        self.req_buf.extend_from_slice(&0i32.to_be_bytes());

        let mut sent_parts: Vec<(i32, usize, usize)> = Vec::with_capacity(part_count);
        for idx in 0..part_count {
            let route = self.partitions[idx];
            if route.leader_id != leader_id {
                continue;
            }
            let part_indices = &self.partition_buckets[idx];
            if part_indices.is_empty() {
                continue;
            }
            self.batch_buf.clear();
            format::encode_record_batch(
                active_records,
                part_indices,
                self.compression,
                self.format,
                None,
                &mut self.batch_scratch,
                &mut self.batch_buf,
            );
            self.req_buf
                .extend_from_slice(&route.partition_id.to_be_bytes());
            protocol::write_bytes(&mut self.req_buf, &self.batch_buf);
            sent_parts.push((route.partition_id, idx, part_indices.len()));
        }

        if let Some(count_slot) = self.req_buf.get_mut(count_offset..count_offset + 4) {
            count_slot.copy_from_slice(&(sent_parts.len() as i32).to_be_bytes());
        }
        let frame_len = (self.req_buf.len().saturating_sub(4)) as i32;
        if let Some(len_slot) = self.req_buf.get_mut(0..4) {
            len_slot.copy_from_slice(&frame_len.to_be_bytes());
        }
        sent_parts
    }

    /// Encodes `records` into RecordBatch v2 partitions grouped by each partition's leader broker,
    /// dispatches Produce v7 directly to each leader's ETP sub-pool, and performs a single bounded
    /// metadata refresh + failover retry for partitions returning `3 | 5 | 6` or leader I/O failure.
    pub async fn produce_records(
        &mut self,
        records: &[TelemetryRecord],
    ) -> Result<usize, PluginError> {
        if records.is_empty() {
            return Ok(0);
        }

        let mut total_shipped = 0usize;
        let mut last_err: Option<PluginError> = None;
        let mut failover_buf: Vec<TelemetryRecord> = Vec::new();
        let expect_resp = self.acks != KafkaAckMode::None;

        for failover_round in 0..2 {
            let active_records: &[TelemetryRecord] = if failover_round == 0 {
                records
            } else {
                &failover_buf
            };
            if active_records.is_empty() {
                break;
            }

            if self.partitions.is_empty()
                || self.last_metadata_refresh.elapsed() >= self.metadata_refresh_interval
            {
                self.refresh_metadata().await?;
            }
            if self.partitions.is_empty() {
                return Err(PluginError::Config(format!(
                    "No active partitions available for Kafka topic '{}'",
                    self.topic
                )));
            }

            self.assign_partitions_and_leaders(active_records);
            if self.leader_ids.is_empty() {
                break;
            }

            let mut need_metadata_refresh = false;
            let mut next_retry: Vec<TelemetryRecord> = Vec::new();

            for l_idx in 0..self.leader_ids.len() {
                let leader_id = self.leader_ids[l_idx];
                let sent_parts = self.encode_leader_produce_frame(active_records, leader_id);
                if sent_parts.is_empty() {
                    continue;
                }

                let send_res = send_kafka_frame(
                    &self.etp,
                    Some(leader_id),
                    &self.req_buf,
                    expect_resp,
                    &mut self.resp_buf,
                    self.request_timeout,
                )
                .await;

                if let Err(err) = send_res {
                    last_err = Some(err);
                    need_metadata_refresh = true;
                    if failover_round == 0 {
                        for &(_, b_idx, _) in &sent_parts {
                            for &rec_idx in &self.partition_buckets[b_idx] {
                                next_retry.push(active_records[rec_idx]);
                            }
                        }
                    }
                    continue;
                }

                if !expect_resp {
                    total_shipped += sent_parts.iter().map(|&(_, _, c)| c).sum::<usize>();
                    continue;
                }

                let resp =
                    protocol::decode_produce_response(&self.resp_buf, self.produce_version)?;

                for p in resp.partitions {
                    let Some(&(_, b_idx, count)) = sent_parts
                        .iter()
                        .find(|&&(id, _, _)| id == p.partition_id)
                    else {
                        continue;
                    };
                    match p.error_code {
                        0 => total_shipped += count,
                        3 | 5 | 6 => {
                            need_metadata_refresh = true;
                            tracing::warn!(
                                leader_id,
                                partition = p.partition_id,
                                error_code = p.error_code,
                                "Kafka partition leader changed; refreshing metadata"
                            );
                            if failover_round == 0 {
                                for &rec_idx in &self.partition_buckets[b_idx] {
                                    next_retry.push(active_records[rec_idx]);
                                }
                            }
                        }
                        other => {
                            tracing::warn!(
                                leader_id,
                                partition = p.partition_id,
                                error_code = other,
                                "Kafka broker returned produce error"
                            );
                        }
                    }
                }
            }

            if need_metadata_refresh {
                let _ = self.refresh_metadata().await;
            }
            if next_retry.is_empty() || failover_round == 1 {
                break;
            }
            failover_buf = next_retry;
        }

        if total_shipped > 0 {
            Ok(total_shipped)
        } else {
            Err(last_err.unwrap_or_else(|| {
                PluginError::Io(Error::new(
                    ErrorKind::ConnectionReset,
                    format!("Failed to produce records to Kafka topic '{}'", self.topic),
                ))
            }))
        }
    }
}

/// Sends a framed Kafka request over a pooled bootstrap or leader-specific [`KafkaLease`]
/// and optionally reads the `[4B len BE] + [payload]` response.
async fn send_kafka_frame(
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
    .map_err(|e| PluginError::Http(format!("Kafka ETP acquire error: {e}")))?;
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
                    if len <= 0 || len > 64 * 1024 * 1024 {
                        return Err(Error::new(
                            ErrorKind::InvalidData,
                            format!("Invalid Kafka response frame length: {len} bytes"),
                        )
                        .into());
                    }
                    resp_buf.resize(len as usize, 0);
                    lease.read_exact(resp_buf).await?;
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
                    return Err(PluginError::Io(Error::other(format!(
                        "Kafka reconnect failed: {reconn_err}"
                    ))));
                }
            }
            Ok(Err(EtpError::Io(err))) => {
                lease.recreate_in_background();
                return Err(PluginError::Io(err));
            }
            Ok(Err(err)) => {
                lease.recreate_in_background();
                return Err(PluginError::Http(format!("Kafka ETP error: {err}")));
            }
            Err(_) => {
                lease.recreate_in_background();
                return Err(PluginError::Io(Error::new(
                    ErrorKind::TimedOut,
                    format!(
                        "Kafka request timed out after {} ms",
                        request_timeout.as_millis()
                    ),
                )));
            }
        }
    }

    lease.recreate_in_background();
    Err(PluginError::Io(Error::new(
        ErrorKind::ConnectionReset,
        format!(
            "Kafka request failed after reconnect retry on ETP '{}'",
            etp.id
        ),
    )))
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
