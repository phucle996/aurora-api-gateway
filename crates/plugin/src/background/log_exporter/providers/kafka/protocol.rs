use crate::error::PluginError;

pub(super) const API_KEY_PRODUCE: i16 = 0;
pub(super) const API_KEY_METADATA: i16 = 3;

pub(super) const API_VERSION_PRODUCE: i16 = 7;
pub(super) const API_VERSION_METADATA: i16 = 4;

#[cold]
#[inline(never)]
fn eof_err(msg: &'static str) -> PluginError {
    PluginError::Io(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, msg))
}

#[cold]
#[inline(never)]
fn invalid_data_err(msg: &'static str) -> PluginError {
    PluginError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
}

#[cold]
#[inline(never)]
fn invalid_count_err(label: &'static str, len: i32) -> PluginError {
    PluginError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("Invalid negative Kafka {label} count: {len}"),
    ))
}

#[inline]
pub(super) fn write_string(buf: &mut Vec<u8>, s: &str) {
    let len = i16::try_from(s.len()).expect("Kafka string exceeds i16::MAX");
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(s.as_bytes());
}

#[inline]
pub(super) fn write_nullable_string(buf: &mut Vec<u8>, s: Option<&str>) {
    if let Some(str_val) = s {
        write_string(buf, str_val);
    } else {
        buf.extend_from_slice(&(-1i16).to_be_bytes());
    }
}

#[inline]
pub(super) fn read_i16(cur: &mut &[u8]) -> Result<i16, PluginError> {
    if cur.len() < 2 {
        return Err(eof_err("Unexpected end of Kafka wire buffer reading i16"));
    }
    let val = i16::from_be_bytes([cur[0], cur[1]]);
    *cur = &cur[2..];
    Ok(val)
}

#[inline]
pub(super) fn read_i32(cur: &mut &[u8]) -> Result<i32, PluginError> {
    if cur.len() < 4 {
        return Err(eof_err("Unexpected end of Kafka wire buffer reading i32"));
    }
    let val = i32::from_be_bytes([cur[0], cur[1], cur[2], cur[3]]);
    *cur = &cur[4..];
    Ok(val)
}

#[inline]
pub(super) fn read_i64(cur: &mut &[u8]) -> Result<i64, PluginError> {
    if cur.len() < 8 {
        return Err(eof_err("Unexpected end of Kafka wire buffer reading i64"));
    }
    let val = i64::from_be_bytes([
        cur[0], cur[1], cur[2], cur[3], cur[4], cur[5], cur[6], cur[7],
    ]);
    *cur = &cur[8..];
    Ok(val)
}

#[cfg(test)]
#[inline]
pub(super) fn read_u8(cur: &mut &[u8]) -> Result<u8, PluginError> {
    if cur.is_empty() {
        return Err(eof_err("Unexpected end of Kafka wire buffer reading u8"));
    }
    let val = cur[0];
    *cur = &cur[1..];
    Ok(val)
}

#[cfg(not(test))]
#[inline]
fn read_u8(cur: &mut &[u8]) -> Result<u8, PluginError> {
    if cur.is_empty() {
        return Err(eof_err("Unexpected end of Kafka wire buffer reading u8"));
    }
    let val = cur[0];
    *cur = &cur[1..];
    Ok(val)
}

#[inline]
pub(super) fn read_string(cur: &mut &[u8]) -> Result<String, PluginError> {
    let len = read_i16(cur)?;
    if len < 0 {
        return Err(invalid_data_err(
            "Unexpected negative string length in Kafka wire protocol",
        ));
    }
    let usize_len = len as usize;
    if cur.len() < usize_len {
        return Err(eof_err(
            "Unexpected end of Kafka wire buffer reading string",
        ));
    }
    let s = String::from_utf8_lossy(&cur[..usize_len]).to_string();
    *cur = &cur[usize_len..];
    Ok(s)
}

#[inline]
pub(super) fn read_nullable_string(cur: &mut &[u8]) -> Result<Option<String>, PluginError> {
    let len = read_i16(cur)?;
    if len < 0 {
        return Ok(None);
    }
    let usize_len = len as usize;
    if cur.len() < usize_len {
        return Err(eof_err(
            "Unexpected end of Kafka wire buffer reading nullable string",
        ));
    }
    let s = String::from_utf8_lossy(&cur[..usize_len]).to_string();
    *cur = &cur[usize_len..];
    Ok(Some(s))
}

#[inline]
fn skip_string(cur: &mut &[u8]) -> Result<(), PluginError> {
    let len = read_i16(cur)?;
    if len < 0 {
        return Err(invalid_data_err(
            "Unexpected negative string length in Kafka wire protocol",
        ));
    }
    let usize_len = len as usize;
    if cur.len() < usize_len {
        return Err(eof_err(
            "Unexpected end of Kafka wire buffer skipping string",
        ));
    }
    *cur = &cur[usize_len..];
    Ok(())
}

#[inline]
fn read_array_len(cur: &mut &[u8], label: &'static str) -> Result<usize, PluginError> {
    let len = read_i32(cur)?;
    usize::try_from(len).map_err(|_| invalid_count_err(label, len))
}

pub(super) struct BrokerInfo {
    pub(super) node_id: i32,
    pub(super) host: String,
    pub(super) port: i32,
}

pub(super) struct PartitionInfo {
    pub(super) partition_id: i32,
    pub(super) leader_id: i32,
    pub(super) error_code: i16,
}

pub(super) struct MetadataResponse {
    pub(super) brokers: Vec<BrokerInfo>,
    pub(super) partitions: Vec<PartitionInfo>,
    pub(super) topic_error_code: i16,
}

#[cold]
#[inline(never)]
pub(super) fn encode_metadata_request(correlation_id: i32, client_id: &str, topic: &str) -> Vec<u8> {
    let mut frame = Vec::with_capacity(64);
    frame.extend_from_slice(&0i32.to_be_bytes());
    frame.extend_from_slice(&API_KEY_METADATA.to_be_bytes());
    frame.extend_from_slice(&API_VERSION_METADATA.to_be_bytes());
    frame.extend_from_slice(&correlation_id.to_be_bytes());
    write_string(&mut frame, client_id);
    frame.extend_from_slice(&1i32.to_be_bytes());
    write_string(&mut frame, topic);
    frame.push(1);
    let body_len = i32::try_from(frame.len() - 4).expect("Kafka metadata frame exceeds i32::MAX");
    frame[0..4].copy_from_slice(&body_len.to_be_bytes());
    frame
}

pub(super) fn bake_produce_prefix(
    client_id: &str,
    acks: i16,
    timeout_ms: i32,
    topic: &str,
) -> Vec<u8> {
    let mut prefix = Vec::with_capacity(128);
    prefix.extend_from_slice(&0i32.to_be_bytes());
    prefix.extend_from_slice(&API_KEY_PRODUCE.to_be_bytes());
    prefix.extend_from_slice(&API_VERSION_PRODUCE.to_be_bytes());
    prefix.extend_from_slice(&0i32.to_be_bytes());
    write_string(&mut prefix, client_id);
    write_nullable_string(&mut prefix, None);
    prefix.extend_from_slice(&acks.to_be_bytes());
    prefix.extend_from_slice(&timeout_ms.to_be_bytes());
    prefix.extend_from_slice(&1i32.to_be_bytes());
    write_string(&mut prefix, topic);
    prefix
}

#[cold]
#[inline(never)]
pub(super) fn decode_metadata_response(mut buf: &[u8]) -> Result<MetadataResponse, PluginError> {
    let _correlation_id = read_i32(&mut buf)?;
    let _throttle_time = read_i32(&mut buf)?;

    let broker_count = read_array_len(&mut buf, "broker")?;
    let mut brokers = Vec::with_capacity(broker_count.min(4096));
    for _ in 0..broker_count {
        let node_id = read_i32(&mut buf)?;
        let host = read_string(&mut buf)?;
        let port = read_i32(&mut buf)?;
        let _rack = read_nullable_string(&mut buf)?;
        brokers.push(BrokerInfo {
            node_id,
            host,
            port,
        });
    }

    let _cluster_id = read_nullable_string(&mut buf)?;
    let _controller_id = read_i32(&mut buf)?;

    let topic_count = read_array_len(&mut buf, "topic")?;
    let mut partitions = Vec::new();
    let mut topic_error_code = 0i16;

    for _ in 0..topic_count {
        let topic_error = read_i16(&mut buf)?;
        if topic_error != 0 && topic_error_code == 0 {
            topic_error_code = topic_error;
        }
        skip_string(&mut buf)?;
        let _is_internal = read_u8(&mut buf)?;

        let partition_count = read_array_len(&mut buf, "partition")?;
        partitions.reserve(partition_count.min(4096));
        for _ in 0..partition_count {
            let part_error = read_i16(&mut buf)?;
            let partition_index = read_i32(&mut buf)?;
            let leader_id = read_i32(&mut buf)?;

            let replica_count = read_array_len(&mut buf, "replica")?;
            for _ in 0..replica_count {
                let _ = read_i32(&mut buf)?;
            }

            let isr_count = read_array_len(&mut buf, "isr")?;
            for _ in 0..isr_count {
                let _ = read_i32(&mut buf)?;
            }

            partitions.push(PartitionInfo {
                partition_id: partition_index,
                leader_id,
                error_code: if topic_error != 0 {
                    topic_error
                } else {
                    part_error
                },
            });
        }
    }

    Ok(MetadataResponse {
        brokers,
        partitions,
        topic_error_code,
    })
}

#[derive(Clone, Copy)]
pub(super) struct PartitionProduceResponse {
    pub(super) partition_id: i32,
    pub(super) error_code: i16,
}

pub(super) fn decode_produce_response_v7(
    mut buf: &[u8],
    out: &mut Vec<PartitionProduceResponse>,
) -> Result<(), PluginError> {
    out.clear();
    let _correlation_id = read_i32(&mut buf)?;

    let topic_count = read_array_len(&mut buf, "produce topic")?;
    for _ in 0..topic_count {
        skip_string(&mut buf)?;
        let partition_count = read_array_len(&mut buf, "produce partition")?;
        out.reserve(partition_count.min(4096));

        for _ in 0..partition_count {
            let partition_id = read_i32(&mut buf)?;
            let error_code = read_i16(&mut buf)?;
            let _base_offset = read_i64(&mut buf)?;
            let _log_append_time = read_i64(&mut buf)?;
            let _log_start_offset = read_i64(&mut buf)?;

            out.push(PartitionProduceResponse {
                partition_id,
                error_code,
            });
        }
    }

    let _throttle_time_ms = read_i32(&mut buf).unwrap_or(0);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_codec() {
        let req = encode_metadata_request(7, "aurora-edge", "aurora-logs");
        let frame_len = i32::from_be_bytes([req[0], req[1], req[2], req[3]]) as usize;
        assert_eq!(frame_len, req.len() - 4);
        assert_eq!(i16::from_be_bytes([req[4], req[5]]), API_KEY_METADATA);
        assert_eq!(i16::from_be_bytes([req[6], req[7]]), API_VERSION_METADATA);
        assert_eq!(i32::from_be_bytes([req[8], req[9], req[10], req[11]]), 7);
        assert_eq!(*req.last().unwrap(), 1);

        let mut resp = Vec::new();
        resp.extend_from_slice(&7i32.to_be_bytes());
        resp.extend_from_slice(&0i32.to_be_bytes());
        resp.extend_from_slice(&1i32.to_be_bytes());
        resp.extend_from_slice(&1i32.to_be_bytes());
        write_string(&mut resp, "127.0.0.1");
        resp.extend_from_slice(&9092i32.to_be_bytes());
        write_nullable_string(&mut resp, None);
        write_nullable_string(&mut resp, Some("cluster-1"));
        resp.extend_from_slice(&1i32.to_be_bytes());
        resp.extend_from_slice(&1i32.to_be_bytes());
        resp.extend_from_slice(&0i16.to_be_bytes());
        write_string(&mut resp, "aurora-logs");
        resp.push(0);
        resp.extend_from_slice(&2i32.to_be_bytes());
        for pid in [0i32, 1i32] {
            resp.extend_from_slice(&0i16.to_be_bytes());
            resp.extend_from_slice(&pid.to_be_bytes());
            resp.extend_from_slice(&1i32.to_be_bytes());
            resp.extend_from_slice(&0i32.to_be_bytes());
            resp.extend_from_slice(&0i32.to_be_bytes());
        }

        let meta = decode_metadata_response(&resp).unwrap();
        assert_eq!(meta.topic_error_code, 0);
        assert_eq!(meta.brokers.len(), 1);
        assert_eq!(meta.brokers[0].port, 9092);
        assert_eq!(meta.partitions.len(), 2);
        assert_eq!(meta.partitions[0].partition_id, 0);
        assert_eq!(meta.partitions[1].partition_id, 1);

        let mut err_resp = Vec::new();
        err_resp.extend_from_slice(&8i32.to_be_bytes());
        err_resp.extend_from_slice(&0i32.to_be_bytes());
        err_resp.extend_from_slice(&0i32.to_be_bytes());
        write_nullable_string(&mut err_resp, None);
        err_resp.extend_from_slice(&1i32.to_be_bytes());
        err_resp.extend_from_slice(&1i32.to_be_bytes());
        err_resp.extend_from_slice(&5i16.to_be_bytes());
        write_string(&mut err_resp, "auto-topic");
        err_resp.push(0);
        err_resp.extend_from_slice(&0i32.to_be_bytes());
        let meta_err = decode_metadata_response(&err_resp).unwrap();
        assert_eq!(meta_err.topic_error_code, 5);
        assert!(meta_err.partitions.is_empty());
    }

    #[test]
    fn produce_decode() {
        let mut resp = Vec::new();
        resp.extend_from_slice(&42i32.to_be_bytes());
        resp.extend_from_slice(&1i32.to_be_bytes());
        write_string(&mut resp, "aurora-logs");
        resp.extend_from_slice(&1i32.to_be_bytes());
        resp.extend_from_slice(&0i32.to_be_bytes());
        resp.extend_from_slice(&0i16.to_be_bytes());
        resp.extend_from_slice(&128i64.to_be_bytes());
        resp.extend_from_slice(&(-1i64).to_be_bytes());
        resp.extend_from_slice(&0i64.to_be_bytes());
        resp.extend_from_slice(&5i32.to_be_bytes());

        let mut partitions = Vec::new();
        decode_produce_response_v7(&resp, &mut partitions).unwrap();
        assert_eq!(partitions.len(), 1);
        assert_eq!(partitions[0].partition_id, 0);
        assert_eq!(partitions[0].error_code, 0);
    }
}
