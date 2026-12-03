mod batch;
mod crc32c;
mod format;
mod protocol;
mod wire;

use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_engine::catalog::UNMATCHED_ROUTE_HASH;
use aurora_etp::EtpInstance;
use aurora_observability::{TelemetryBatch, TelemetryRecord};

use crate::background::log_exporter::config::{
    CompressionCodec, KafkaAckMode, KafkaLogFormat, KafkaTargetConfig, PartitionStrategy,
};
use crate::background::wire::prefetch_telemetry_record;
use crate::error::PluginError;

#[derive(Clone, Copy)]
struct PartitionRoute {
    partition_id: i32,
    leader_id: i32,
}

#[derive(Clone, Copy)]
struct SentPartition {
    partition_id: i32,
    bucket_idx: u32,
    count: u32,
}

#[cold]
#[inline(never)]
fn grow_partition_buckets(partition_buckets: &mut Vec<Vec<u32>>, part_count: usize) {
    partition_buckets.resize_with(part_count, Vec::new);
}

#[cold]
#[inline(never)]
fn assign_by_route_mod(
    active_records: &[TelemetryRecord],
    buckets: &mut [Vec<u32>],
    part_count: usize,
) {
    aurora_engine::catalog::with_route_catalog(|catalog| {
        for (rec_idx, rec) in active_records.iter().enumerate() {
            prefetch_telemetry_record(active_records, rec_idx);
            let h = catalog.map_or(UNMATCHED_ROUTE_HASH, |c| c.route_hash(rec.route_id)) as usize;
            buckets[h % part_count].push(rec_idx as u32);
        }
    });
}

#[cold]
#[inline(never)]
fn assign_by_peer_ip_mod(
    active_records: &[TelemetryRecord],
    buckets: &mut [Vec<u32>],
    part_count: usize,
) {
    for (rec_idx, rec) in active_records.iter().enumerate() {
        prefetch_telemetry_record(active_records, rec_idx);
        buckets[(rec.peer_ip as usize) % part_count].push(rec_idx as u32);
    }
}

#[cold]
#[inline(never)]
fn collect_failover_bucket(
    partition_buckets: &[Vec<u32>],
    b_idx: usize,
    active_records: &[TelemetryRecord],
    next_retry: &mut Vec<TelemetryRecord>,
) {
    for &rec_idx in &partition_buckets[b_idx] {
        next_retry.push(active_records[rec_idx as usize]);
    }
}

pub(in crate::background::log_exporter) struct KafkaLogProvider {
    pub(super) flush_interval_ms: u64,
    max_batch_size: usize,
    etp: Arc<EtpInstance>,
    topic: String,
    format: KafkaLogFormat,
    compression: CompressionCodec,
    acks: KafkaAckMode,
    partition_strategy: PartitionStrategy,
    request_timeout: Duration,
    metadata_refresh_interval: Duration,
    last_metadata_refresh: tokio::time::Instant,
    correlation_id: i32,
    round_robin_counter: u64,
    partitions: Vec<PartitionRoute>,
    prebaked_produce_prefix: Box<[u8]>,
    prebaked_metadata_frame: Box<[u8]>,
    batch_scratch: batch::KafkaBatchScratch,
    partition_buckets: Vec<Vec<u32>>,
    leader_ids: Vec<i32>,
    sent_parts: Vec<SentPartition>,
    produce_resp_parts: Vec<protocol::PartitionProduceResponse>,
    records_buf: Vec<TelemetryRecord>,
    req_buf: Vec<u8>,
    resp_buf: Vec<u8>,
}

impl KafkaLogProvider {
    pub(super) fn new(etp: Arc<EtpInstance>, cfg: &KafkaTargetConfig) -> Result<Self, PluginError> {
        let etp_cfg = etp.kafka_config()?;
        let client_id = etp_cfg.client_id.as_str();
        if client_id.len() > i16::MAX as usize {
            return Err(PluginError::Config(format!(
                "Kafka client_id exceeds {} bytes on ETP '{}'",
                i16::MAX,
                etp.id
            )));
        }
        if cfg.topic.len() > i16::MAX as usize {
            return Err(PluginError::Config(format!(
                "Kafka topic exceeds {} bytes on ETP '{}'",
                i16::MAX,
                etp.id
            )));
        }
        let timeout_ms = cfg.request_timeout_ms.min(i32::MAX as u64) as i32;
        let prebaked_produce_prefix = protocol::bake_produce_prefix(
            client_id,
            cfg.acks.to_wire_value(),
            timeout_ms,
            &cfg.topic,
        )
        .into_boxed_slice();
        let prebaked_metadata_frame =
            protocol::encode_metadata_request(0, client_id, &cfg.topic).into_boxed_slice();

        let now = tokio::time::Instant::now();
        let last_metadata_refresh = now.checked_sub(Duration::from_secs(3600)).unwrap_or(now);

        Ok(Self {
            flush_interval_ms: cfg.flush_interval_ms.max(100),
            max_batch_size: cfg.max_batch_size.clamp(1, i32::MAX as usize),
            etp,
            topic: cfg.topic.clone(),
            format: cfg.format,
            compression: cfg.compression,
            acks: cfg.acks,
            partition_strategy: cfg.partitioner,
            request_timeout: Duration::from_millis(cfg.request_timeout_ms),
            metadata_refresh_interval: Duration::from_millis(cfg.metadata_refresh_ms),
            last_metadata_refresh,
            correlation_id: 1,
            round_robin_counter: 0,
            partitions: Vec::new(),
            prebaked_produce_prefix,
            prebaked_metadata_frame,
            batch_scratch: batch::KafkaBatchScratch::new(cfg.compression),
            partition_buckets: Vec::new(),
            leader_ids: Vec::new(),
            sent_parts: Vec::new(),
            produce_resp_parts: Vec::new(),
            records_buf: Vec::new(),
            req_buf: Vec::with_capacity(64 * 1024),
            resp_buf: Vec::with_capacity(4096),
        })
    }

    pub(super) fn name(&self) -> &'static str {
        "kafka"
    }

    pub(super) async fn prepare(&mut self) -> Result<(), PluginError> {
        if let Err(e) = self.refresh_metadata().await {
            tracing::warn!(
                etp_id = %self.etp.id,
                error = %e,
                topic = %self.topic,
                "Could not fetch Kafka topic metadata on startup (will retry during push)"
            );
        }
        Ok(())
    }

    pub(super) async fn flush_batches(
        &mut self,
        batches: &[TelemetryBatch],
    ) -> Result<usize, PluginError> {
        if batches.len() == 1 {
            let mut total_shipped = 0usize;
            for chunk in batches[0].as_ref().chunks(self.max_batch_size) {
                total_shipped += self.produce_records(chunk).await?;
            }
            return Ok(total_shipped);
        }

        let mut records_buf = std::mem::take(&mut self.records_buf);
        records_buf.clear();
        let res = self.flush_coalesced(batches, &mut records_buf).await;
        records_buf.clear();
        self.records_buf = records_buf;
        res
    }

    async fn flush_coalesced(
        &mut self,
        batches: &[TelemetryBatch],
        records_buf: &mut Vec<TelemetryRecord>,
    ) -> Result<usize, PluginError> {
        let mut total_shipped = 0usize;
        for b in batches {
            let mut slice = b.as_ref();
            while !slice.is_empty() {
                if records_buf.is_empty() && slice.len() >= self.max_batch_size {
                    let (head, tail) = slice.split_at(self.max_batch_size);
                    total_shipped += self.produce_records(head).await?;
                    slice = tail;
                    continue;
                }
                let room = self.max_batch_size.saturating_sub(records_buf.len());
                let take = room.min(slice.len());
                records_buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if records_buf.len() >= self.max_batch_size {
                    total_shipped += self.produce_records(records_buf).await?;
                    records_buf.clear();
                }
            }
        }

        if !records_buf.is_empty() {
            total_shipped += self.produce_records(records_buf).await?;
        }

        Ok(total_shipped)
    }

    #[cold]
    async fn refresh_metadata(&mut self) -> Result<(), PluginError> {
        for attempt in 0..4 {
            let cid = self.correlation_id;
            self.correlation_id = self.correlation_id.wrapping_add(1);
            self.req_buf.clear();
            self.req_buf.extend_from_slice(&self.prebaked_metadata_frame);
            if let Some(cid_slot) = self.req_buf.get_mut(8..12) {
                cid_slot.copy_from_slice(&cid.to_be_bytes());
            }

            wire::send_kafka_frame(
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
                .filter_map(|b| {
                    u16::try_from(b.port)
                        .ok()
                        .filter(|&p| p > 0)
                        .map(|p| (b.node_id, b.host.clone(), p))
                })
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
        self.leader_ids.clear();
        if part_count == 0 || active_records.is_empty() {
            return;
        }
        if self.partition_buckets.len() < part_count {
            grow_partition_buckets(&mut self.partition_buckets, part_count);
        }
        let per_bucket = active_records.len() / part_count + 1;
        let buckets = &mut self.partition_buckets[..part_count];
        for bucket in buckets.iter_mut() {
            bucket.clear();
            bucket.reserve(per_bucket);
        }

        if part_count == 1 {
            buckets[0].extend(0..active_records.len() as u32);
            self.leader_ids.push(self.partitions[0].leader_id);
            return;
        }

        match self.partition_strategy {
            PartitionStrategy::RoundRobin => {
                let mut rr = (self.round_robin_counter as usize) % part_count;
                self.round_robin_counter = self
                    .round_robin_counter
                    .wrapping_add(active_records.len() as u64);
                for rec_idx in 0..active_records.len() as u32 {
                    buckets[rr].push(rec_idx);
                    rr += 1;
                    if rr == part_count {
                        rr = 0;
                    }
                }
            }
            PartitionStrategy::Route => {
                if part_count.is_power_of_two() {
                    let mask = part_count - 1;
                    aurora_engine::catalog::with_route_catalog(|catalog| {
                        for (rec_idx, rec) in active_records.iter().enumerate() {
                            prefetch_telemetry_record(active_records, rec_idx);
                            let h = catalog
                                .map_or(UNMATCHED_ROUTE_HASH, |c| c.route_hash(rec.route_id))
                                as usize;
                            buckets[h & mask].push(rec_idx as u32);
                        }
                    });
                } else {
                    assign_by_route_mod(active_records, buckets, part_count);
                }
            }
            PartitionStrategy::PeerIp => {
                if part_count.is_power_of_two() {
                    let mask = part_count - 1;
                    for (rec_idx, rec) in active_records.iter().enumerate() {
                        prefetch_telemetry_record(active_records, rec_idx);
                        buckets[(rec.peer_ip as usize) & mask].push(rec_idx as u32);
                    }
                } else {
                    assign_by_peer_ip_mod(active_records, buckets, part_count);
                }
            }
        }

        for (bucket, route) in buckets.iter().zip(&self.partitions) {
            if !bucket.is_empty() {
                self.leader_ids.push(route.leader_id);
            }
        }
        self.leader_ids.sort_unstable();
        self.leader_ids.dedup();
    }

    fn encode_leader_produce_frame(&mut self, active_records: &[TelemetryRecord], leader_id: i32) {
        let part_count = self.partitions.len();
        let cid = self.correlation_id;
        self.correlation_id = self.correlation_id.wrapping_add(1);

        self.req_buf.clear();
        self.req_buf.extend_from_slice(&self.prebaked_produce_prefix);
        if let Some(cid_slot) = self.req_buf.get_mut(8..12) {
            cid_slot.copy_from_slice(&cid.to_be_bytes());
        }

        let count_offset = self.req_buf.len();
        self.req_buf.extend_from_slice(&0i32.to_be_bytes());

        self.sent_parts.clear();
        for idx in 0..part_count {
            let route = self.partitions[idx];
            if route.leader_id != leader_id {
                continue;
            }
            let part_indices = &self.partition_buckets[idx];
            if part_indices.is_empty() {
                continue;
            }
            self.req_buf
                .extend_from_slice(&route.partition_id.to_be_bytes());
            let batch_len_offset = self.req_buf.len();
            self.req_buf.extend_from_slice(&0i32.to_be_bytes());
            let batch_written = batch::encode_record_batch(
                active_records,
                part_indices,
                self.compression,
                self.format,
                &mut self.batch_scratch,
                &mut self.req_buf,
            );
            let batch_written_i32 =
                i32::try_from(batch_written).expect("Kafka partition batch exceeds i32::MAX");
            if let Some(len_slot) = self.req_buf.get_mut(batch_len_offset..batch_len_offset + 4) {
                len_slot.copy_from_slice(&batch_written_i32.to_be_bytes());
            }
            self.sent_parts.push(SentPartition {
                partition_id: route.partition_id,
                bucket_idx: idx as u32,
                count: part_indices.len() as u32,
            });
        }

        let sent_count_i32 =
            i32::try_from(self.sent_parts.len()).expect("Kafka partition count exceeds i32::MAX");
        if let Some(count_slot) = self.req_buf.get_mut(count_offset..count_offset + 4) {
            count_slot.copy_from_slice(&sent_count_i32.to_be_bytes());
        }
        let frame_len =
            i32::try_from(self.req_buf.len() - 4).expect("Kafka produce frame exceeds i32::MAX");
        if let Some(len_slot) = self.req_buf.get_mut(0..4) {
            len_slot.copy_from_slice(&frame_len.to_be_bytes());
        }
    }

    async fn produce_records(&mut self, records: &[TelemetryRecord]) -> Result<usize, PluginError> {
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
                self.encode_leader_produce_frame(active_records, leader_id);
                if self.sent_parts.is_empty() {
                    continue;
                }

                let send_res = wire::send_kafka_frame(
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
                        for i in 0..self.sent_parts.len() {
                            collect_failover_bucket(
                                &self.partition_buckets,
                                self.sent_parts[i].bucket_idx as usize,
                                active_records,
                                &mut next_retry,
                            );
                        }
                    }
                    continue;
                }

                if !expect_resp {
                    total_shipped += self.sent_parts.iter().map(|s| s.count as usize).sum::<usize>();
                    continue;
                }

                protocol::decode_produce_response_v7(
                    &self.resp_buf,
                    &mut self.produce_resp_parts,
                )?;

                for i in 0..self.produce_resp_parts.len() {
                    let p = self.produce_resp_parts[i];
                    let Some(sent) = self
                        .sent_parts
                        .iter()
                        .find(|s| s.partition_id == p.partition_id)
                    else {
                        continue;
                    };
                    let b_idx = sent.bucket_idx as usize;
                    let count = sent.count as usize;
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
                                collect_failover_bucket(
                                    &self.partition_buckets,
                                    b_idx,
                                    active_records,
                                    &mut next_retry,
                                );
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

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
