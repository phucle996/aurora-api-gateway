//! Kafka Wire Protocol Serialization & Parser (`log_exporter::providers::kafka::protocol`).
//!
//! ```text
//!   Frame Layout (big-endian):
//!   ┌─────────────────────────────────────────────────────────────────────────┐
//!   │ [0..4] frame_len (i32) | [4..6] api_key (i16) | [6..8] api_ver (i16)    │
//!   │ [8..12] correlation_id (i32) | [12..] client_id + API payload           │
//!   └─────────────────────────────────────────────────────────────────────────┘
//!     |-- Metadata API (key=3, ver=4)  --> broker list + active partition leaders
//!     '-- Produce  API (key=0, ver=7)  --> prebaked header in wire.rs + RecordBatch v2
//! ```

use crate::error::PluginError;

pub const API_KEY_PRODUCE: i16 = 0;
pub const API_KEY_METADATA: i16 = 3;

pub const API_VERSION_PRODUCE: i16 = 7;
pub const API_VERSION_METADATA: i16 = 4;

// ── Kafka Wire Primitives ─────────────────────────────────────────────────────

#[inline]
pub fn write_string(buf: &mut Vec<u8>, s: &str) {
    let len = s.len() as i16;
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(s.as_bytes());
}

#[inline]
pub fn write_nullable_string(buf: &mut Vec<u8>, s: Option<&str>) {
    if let Some(str_val) = s {
        write_string(buf, str_val);
    } else {
        buf.extend_from_slice(&(-1i16).to_be_bytes());
    }
}

#[inline]
pub fn write_bytes(buf: &mut Vec<u8>, bytes: &[u8]) {
    let len = bytes.len() as i32;
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(bytes);
}

#[inline]
pub fn write_request_header(
    buf: &mut Vec<u8>,
    api_key: i16,
    api_version: i16,
    correlation_id: i32,
    client_id: &str,
) {
    buf.extend_from_slice(&api_key.to_be_bytes());
    buf.extend_from_slice(&api_version.to_be_bytes());
    buf.extend_from_slice(&correlation_id.to_be_bytes());
    write_string(buf, client_id);
}

#[inline]
pub fn wrap_framed_request(mut body: Vec<u8>) -> Vec<u8> {
    let length = body.len() as i32;
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.append(&mut body);
    frame
}

// ── Stream Reader Helpers ─────────────────────────────────────────────────────

#[inline]
pub fn read_i16(cur: &mut &[u8]) -> Result<i16, PluginError> {
    if cur.len() < 2 {
        return Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Unexpected end of Kafka wire buffer reading i16",
        )));
    }
    let val = i16::from_be_bytes([cur[0], cur[1]]);
    *cur = &cur[2..];
    Ok(val)
}

#[inline]
pub fn read_i32(cur: &mut &[u8]) -> Result<i32, PluginError> {
    if cur.len() < 4 {
        return Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Unexpected end of Kafka wire buffer reading i32",
        )));
    }
    let val = i32::from_be_bytes([cur[0], cur[1], cur[2], cur[3]]);
    *cur = &cur[4..];
    Ok(val)
}

#[inline]
pub fn read_i64(cur: &mut &[u8]) -> Result<i64, PluginError> {
    if cur.len() < 8 {
        return Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Unexpected end of Kafka wire buffer reading i64",
        )));
    }
    let val = i64::from_be_bytes([
        cur[0], cur[1], cur[2], cur[3], cur[4], cur[5], cur[6], cur[7],
    ]);
    *cur = &cur[8..];
    Ok(val)
}

#[inline]
pub fn read_u8(cur: &mut &[u8]) -> Result<u8, PluginError> {
    if cur.is_empty() {
        return Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Unexpected end of Kafka wire buffer reading u8",
        )));
    }
    let val = cur[0];
    *cur = &cur[1..];
    Ok(val)
}

#[inline]
pub fn read_string(cur: &mut &[u8]) -> Result<String, PluginError> {
    let len = read_i16(cur)?;
    if len < 0 {
        return Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Unexpected negative string length in Kafka wire protocol",
        )));
    }
    let usize_len = len as usize;
    if cur.len() < usize_len {
        return Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Unexpected end of Kafka wire buffer reading string",
        )));
    }
    let s = String::from_utf8_lossy(&cur[..usize_len]).to_string();
    *cur = &cur[usize_len..];
    Ok(s)
}

#[inline]
pub fn read_nullable_string(cur: &mut &[u8]) -> Result<Option<String>, PluginError> {
    let len = read_i16(cur)?;
    if len < 0 {
        return Ok(None);
    }
    let usize_len = len as usize;
    if cur.len() < usize_len {
        return Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Unexpected end of Kafka wire buffer reading nullable string",
        )));
    }
    let s = String::from_utf8_lossy(&cur[..usize_len]).to_string();
    *cur = &cur[usize_len..];
    Ok(Some(s))
}

// ── Metadata API (Key 3, Version 4) ───────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerInfo {
    pub node_id: i32,
    pub host: String,
    pub port: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionInfo {
    pub partition_id: i32,
    pub leader_id: i32,
    pub error_code: i16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataResponse {
    pub brokers: Vec<BrokerInfo>,
    pub partitions: Vec<PartitionInfo>,
    pub topic_error_code: i16,
}

/// Encodes Metadata Request v4 for the specified topic (`allow_auto_topic_creation = 1`).
pub fn encode_metadata_request(correlation_id: i32, client_id: &str, topic: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(64);
    write_request_header(
        &mut body,
        API_KEY_METADATA,
        API_VERSION_METADATA,
        correlation_id,
        client_id,
    );

    // Topics array: count = 1
    body.extend_from_slice(&1i32.to_be_bytes());
    write_string(&mut body, topic);

    // allow_auto_topic_creation = true
    body.push(1);

    wrap_framed_request(body)
}

/// Decodes Metadata Response v4.
pub fn decode_metadata_response(mut buf: &[u8]) -> Result<MetadataResponse, PluginError> {
    let _correlation_id = read_i32(&mut buf)?;
    let _throttle_time = read_i32(&mut buf)?;

    let broker_count = read_i32(&mut buf)?;
    let mut brokers = Vec::with_capacity(broker_count.max(0) as usize);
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

    let topic_count = read_i32(&mut buf)?;
    let mut partitions = Vec::new();
    let mut topic_error_code = 0i16;

    for _ in 0..topic_count {
        let topic_error = read_i16(&mut buf)?;
        if topic_error != 0 && topic_error_code == 0 {
            topic_error_code = topic_error;
        }
        let _name = read_string(&mut buf)?;
        let _is_internal = read_u8(&mut buf)?;

        let partition_count = read_i32(&mut buf)?;
        for _ in 0..partition_count {
            let part_error = read_i16(&mut buf)?;
            let partition_index = read_i32(&mut buf)?;
            let leader_id = read_i32(&mut buf)?;

            let replica_count = read_i32(&mut buf)?;
            for _ in 0..replica_count {
                let _ = read_i32(&mut buf)?;
            }

            let isr_count = read_i32(&mut buf)?;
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

// ── Produce API Response (Key 0, Versions 0..=8) ──────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionProduceResponse {
    pub partition_id: i32,
    pub error_code: i16,
    pub base_offset: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProduceResponse {
    pub partitions: Vec<PartitionProduceResponse>,
    pub throttle_time_ms: i32,
}

/// Decodes Produce Response across API versions `0..=8` matching the prebaked request version.
pub fn decode_produce_response(
    mut buf: &[u8],
    api_version: i16,
) -> Result<ProduceResponse, PluginError> {
    let _correlation_id = read_i32(&mut buf)?;

    let topic_count = read_i32(&mut buf)?;
    let mut partitions = Vec::new();

    for _ in 0..topic_count {
        let _topic_name = read_string(&mut buf)?;
        let partition_count = read_i32(&mut buf)?;

        for _ in 0..partition_count {
            let partition_id = read_i32(&mut buf)?;
            let error_code = read_i16(&mut buf)?;
            let base_offset = read_i64(&mut buf)?;
            if api_version >= 2 {
                let _log_append_time = read_i64(&mut buf)?;
            }
            if api_version >= 5 {
                let _log_start_offset = read_i64(&mut buf)?;
            }
            if api_version >= 8 {
                let rec_err_count = read_i32(&mut buf)?;
                for _ in 0..rec_err_count {
                    let _batch_index = read_i32(&mut buf)?;
                    let _error_message = read_nullable_string(&mut buf)?;
                }
                let _error_message = read_nullable_string(&mut buf)?;
            }

            partitions.push(PartitionProduceResponse {
                partition_id,
                error_code,
                base_offset,
            });
        }
    }

    let throttle_time_ms = if api_version >= 1 {
        read_i32(&mut buf).unwrap_or(0)
    } else {
        0
    };

    Ok(ProduceResponse {
        partitions,
        throttle_time_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_metadata_request_framing_and_response_decode() {
        let req = encode_metadata_request(7, "aurora-edge", "aurora-logs");
        let frame_len = i32::from_be_bytes([req[0], req[1], req[2], req[3]]) as usize;
        assert_eq!(frame_len, req.len() - 4);
        assert_eq!(i16::from_be_bytes([req[4], req[5]]), API_KEY_METADATA);
        assert_eq!(i16::from_be_bytes([req[6], req[7]]), API_VERSION_METADATA);
        assert_eq!(i32::from_be_bytes([req[8], req[9], req[10], req[11]]), 7);
        assert_eq!(*req.last().unwrap(), 1); // allow_auto_topic_creation = 1

        // Synthetic Metadata Response v4 (1 broker, 1 topic with 2 partitions)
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

        // Topic-level LEADER_NOT_AVAILABLE (5) during initial auto-creation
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
    fn test_produce_response_v7_decode() {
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

        let parsed = decode_produce_response(&resp, API_VERSION_PRODUCE).unwrap();
        assert_eq!(parsed.throttle_time_ms, 5);
        assert_eq!(parsed.partitions.len(), 1);
        assert_eq!(parsed.partitions[0].error_code, 0);
        assert_eq!(parsed.partitions[0].base_offset, 128);
    }
}
