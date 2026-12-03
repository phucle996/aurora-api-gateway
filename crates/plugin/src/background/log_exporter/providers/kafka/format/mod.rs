//! Kafka RecordBatch v2 Wire Formatter & Serialization (`log_exporter::providers::kafka::format`).
//!
//! # Architecture & Kafka RecordBatch v2 Layout
//! ```text
//! ┌────────────────────────────────────────────────────────────────────────┐
//! │                    KAFKA RECORDBATCH V2 (MAGIC = 2)                    │
//! ├────────────────────────┬───────────┬───────────────────────────────────┤
//! │ Field                  │ Type      │ Description                       │
//! ├────────────────────────┼───────────┼───────────────────────────────────┤
//! │ baseOffset             │ INT64     │ First offset in batch (always 0)  │
//! │ batchLength            │ INT32     │ Byte length from epoch to end     │
//! │ partitionLeaderEpoch   │ INT32     │ Leader epoch (default -1)         │
//! │ magic                  │ INT8      │ Magic byte = 2                    │
//! │ crc                    │ UINT32    │ Castagnoli CRC32-C (from attrs)   │
//! │ attributes             │ INT16     │ Bits 0..2: Codec (0, 1=gz, 4=zstd)│
//! │ lastOffsetDelta        │ INT32     │ Record count - 1                  │
//! │ baseTimestamp          │ INT64     │ Earliest record timestamp (ms)    │
//! │ maxTimestamp           │ INT64     │ Maximum record timestamp (ms)     │
//! │ producerId             │ INT64     │ Producer ID (-1)                  │
//! │ producerEpoch          │ INT16     │ Producer epoch (-1)               │
//! │ baseSequence           │ INT32     │ Sequence number (-1)              │
//! │ recordsCount           │ INT32     │ Total records in this batch       │
//! │ records (compressed)   │ [Record]  │ Encoded records array (varints)   │
//! └────────────────────────┴───────────┴───────────────────────────────────┘
//! ```

pub mod binary;
pub mod crc32c;
pub mod json;
pub mod text;

use aurora_observability::TelemetryRecord;

use super::compress::KafkaCompressor;
use crate::background::log_exporter::config::{CompressionCodec, KafkaLogFormat};

// ── Zigzag Varint Encoding ───────────────────────────────────────────────────

/// Helper returning the encoded byte length of a signed 32-bit integer when encoded as a Kafka Zigzag LEB128 varint.
#[inline(always)]
pub fn varint_len(val: i32) -> usize {
    let v = ((val << 1) ^ (val >> 31)) as u32;
    if v < 0x80 {
        1
    } else if v < 0x4000 {
        2
    } else if v < 0x20_0000 {
        3
    } else if v < 0x1000_0000 {
        4
    } else {
        5
    }
}

/// Helper returning the encoded byte length of a signed 64-bit integer when encoded as a Kafka Zigzag LEB128 varlong.
#[inline(always)]
pub fn varlong_len(val: i64) -> usize {
    let v = ((val << 1) ^ (val >> 63)) as u64;
    if v < 0x80 {
        1
    } else if v < 0x4000 {
        2
    } else if v < 0x20_0000 {
        3
    } else if v < 0x1000_0000 {
        4
    } else if v < 0x8_0000_0000 {
        5
    } else if v < 0x400_0000_0000 {
        6
    } else if v < 0x2_0000_0000_0000 {
        7
    } else if v < 0x100_0000_0000_0000 {
        8
    } else if v < 0x8000_0000_0000_0000 {
        9
    } else {
        10
    }
}

/// Writes a signed 32-bit integer as a Kafka Zigzag-encoded LEB128 varint.
#[inline(always)]
pub fn write_varint(buf: &mut Vec<u8>, val: i32) {
    let mut v = ((val << 1) ^ (val >> 31)) as u32;
    if v < 0x80 {
        buf.push(v as u8);
        return;
    }
    while v >= 0x80 {
        buf.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

/// Writes a signed 64-bit integer as a Kafka Zigzag-encoded LEB128 varlong.
#[inline(always)]
pub fn write_varlong(buf: &mut Vec<u8>, val: i64) {
    let mut v = ((val << 1) ^ (val >> 63)) as u64;
    if v < 0x80 {
        buf.push(v as u8);
        return;
    }
    while v >= 0x80 {
        buf.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

// ── RecordBatch v2 Construction ──────────────────────────────────────────────

/// Pre-baked 61-byte skeleton for Kafka RecordBatch v2 (Magic = 2).
///
/// Contains fixed invariant protocol markers:
/// - `baseOffset = 0` (offset 0..8)
/// - `partitionLeaderEpoch = -1` (offset 12..16)
/// - `magic = 2` (offset 16)
/// - `producerId = -1` (offset 43..51)
/// - `producerEpoch = -1` (offset 51..53)
/// - `baseSequence = -1` (offset 53..57)
pub const RECORDBATCH_HEADER_LEN: usize = 61;
pub const RECORDBATCH_HEADER_SKELETON: [u8; RECORDBATCH_HEADER_LEN] = [
    0, 0, 0, 0, 0, 0, 0, 0, // 0..8: baseOffset = 0
    0, 0, 0, 0, // 8..12: batchLength placeholder
    0xFF, 0xFF, 0xFF, 0xFF, // 12..16: partitionLeaderEpoch = -1
    2,    // 16: magic = 2
    0, 0, 0, 0, // 17..21: crc placeholder
    0, 0, // 21..23: attributes
    0, 0, 0, 0, // 23..27: lastOffsetDelta
    0, 0, 0, 0, 0, 0, 0, 0, // 27..35: baseTimestamp
    0, 0, 0, 0, 0, 0, 0, 0, // 35..43: maxTimestamp
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // 43..51: producerId = -1
    0xFF, 0xFF, // 51..53: producerEpoch = -1
    0xFF, 0xFF, 0xFF, 0xFF, // 53..57: baseSequence = -1
    0, 0, 0, 0, // 57..61: recordsCount
];

/// Encodes an individual Kafka Record within a RecordBatch directly into `record_buf`.
///
/// Computes exact body length upfront and writes directly into the output buffer with
/// ZERO intermediate heap allocations.
#[inline]
pub fn encode_kafka_record(
    timestamp_delta: i64,
    offset_delta: i32,
    key: Option<&[u8]>,
    value: &[u8],
    record_buf: &mut Vec<u8>,
) {
    let key_part_len = match key {
        Some(k) => varint_len(k.len() as i32) + k.len(),
        None => 1, // -1 encoded as varint is 0x01
    };
    let value_part_len = varint_len(value.len() as i32) + value.len();

    // Body contains:
    // attributes (1B = 0) + timestampDelta + offsetDelta + key + value + headersCount (1B = 0)
    let body_len = 1
        + varlong_len(timestamp_delta)
        + varint_len(offset_delta)
        + key_part_len
        + value_part_len
        + 1;

    record_buf.reserve(varint_len(body_len as i32) + body_len);

    // Record framing: length varint + body directly
    write_varint(record_buf, body_len as i32);
    record_buf.push(0); // attributes
    write_varlong(record_buf, timestamp_delta);
    write_varint(record_buf, offset_delta);
    if let Some(k) = key {
        write_varint(record_buf, k.len() as i32);
        record_buf.extend_from_slice(k);
    } else {
        write_varint(record_buf, -1);
    }
    write_varint(record_buf, value.len() as i32);
    record_buf.extend_from_slice(value);
    write_varint(record_buf, 0); // headersCount
}

/// Reusable encoding and compression scratch space across batches.
pub struct KafkaBatchScratch {
    raw_records: Vec<u8>,
    val_buf: Vec<u8>,
    comp_buf: Vec<u8>,
    compressor: KafkaCompressor,
}

impl KafkaBatchScratch {
    pub fn new(codec: CompressionCodec) -> Self {
        Self {
            raw_records: Vec::with_capacity(64 * 1024),
            val_buf: Vec::with_capacity(512),
            comp_buf: Vec::with_capacity(64 * 1024),
            compressor: KafkaCompressor::new(codec),
        }
    }
}

/// Encodes a complete Kafka RecordBatch v2 from `records` selected by `indices`.
pub fn encode_record_batch(
    records: &[TelemetryRecord],
    indices: &[usize],
    codec: CompressionCodec,
    format: KafkaLogFormat,
    record_key: Option<&[u8]>,
    scratch: &mut KafkaBatchScratch,
    out: &mut Vec<u8>,
) -> usize {
    if indices.is_empty() {
        return 0;
    }

    let first_rec = &records[indices[0]];
    let base_ts_ms = (first_rec.ingress_time_nanos / 1_000_000) as i64;
    let mut max_ts_ms = base_ts_ms;

    scratch.raw_records.clear();

    for (batch_pos, &rec_idx) in indices.iter().enumerate() {
        let rec = &records[rec_idx];
        let rec_ts_ms = (rec.ingress_time_nanos / 1_000_000) as i64;
        if rec_ts_ms > max_ts_ms {
            max_ts_ms = rec_ts_ms;
        }

        scratch.val_buf.clear();
        match format {
            KafkaLogFormat::Json => json::format_single_record_json(rec, &mut scratch.val_buf),
            KafkaLogFormat::Text => text::format_single_record_text(rec, &mut scratch.val_buf),
            KafkaLogFormat::Binary => {
                binary::format_single_record_binary(rec, &mut scratch.val_buf);
            }
        }

        let ts_delta = rec_ts_ms - base_ts_ms;
        let offset_delta = batch_pos as i32;

        encode_kafka_record(
            ts_delta,
            offset_delta,
            record_key,
            &scratch.val_buf,
            &mut scratch.raw_records,
        );
    }

    // Stamp the actual codec bits returned by compressor so fallback to None never mismatches header attrs.
    let (actual_codec, payload) =
        scratch
            .compressor
            .compress(&scratch.raw_records, codec, &mut scratch.comp_buf);

    let mut header = RECORDBATCH_HEADER_SKELETON;
    let attrs = actual_codec.attribute_bits();
    header[21..23].copy_from_slice(&attrs.to_be_bytes());
    let last_offset_delta = (indices.len() - 1) as i32;
    header[23..27].copy_from_slice(&last_offset_delta.to_be_bytes());
    header[27..35].copy_from_slice(&base_ts_ms.to_be_bytes());
    header[35..43].copy_from_slice(&max_ts_ms.to_be_bytes());
    let count = indices.len() as i32;
    header[57..61].copy_from_slice(&count.to_be_bytes());

    let start_pos = out.len();
    out.reserve(RECORDBATCH_HEADER_LEN + payload.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(payload);

    let batch_length = (out.len() - (start_pos + 12)) as i32;

    // Safety: out was extended by RECORDBATCH_HEADER_LEN (61 bytes), so start_pos + 21 <= out.len().
    let crc_val = unsafe {
        let crc_ptr = out.as_ptr().add(start_pos + 21);
        let crc_len = out.len() - (start_pos + 21);
        crc32c::crc32c(core::slice::from_raw_parts(crc_ptr, crc_len))
    };

    // Safety: offsets 8..12 and 17..21 are strictly within the newly appended 61-byte header.
    unsafe {
        let base = out.as_mut_ptr().add(start_pos);
        (base.add(8) as *mut i32).write_unaligned(batch_length.to_be());
        (base.add(17) as *mut u32).write_unaligned(crc_val.to_be());
    }

    out.len() - start_pos
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    #[test]
    fn test_zigzag_varint() {
        let mut buf = Vec::new();

        write_varint(&mut buf, 0);
        assert_eq!(buf, vec![0x00]);
        assert_eq!(varint_len(0), 1);

        buf.clear();
        write_varint(&mut buf, -1);
        assert_eq!(buf, vec![0x01]);
        assert_eq!(varint_len(-1), 1);

        buf.clear();
        write_varint(&mut buf, 1);
        assert_eq!(buf, vec![0x02]);
        assert_eq!(varint_len(1), 1);

        buf.clear();
        write_varint(&mut buf, -2);
        assert_eq!(buf, vec![0x03]);
        assert_eq!(varint_len(-2), 1);

        // Multi-byte varint checks
        for val in [128, 1000, 65535, -32768, 1_000_000, -1_000_000] {
            buf.clear();
            write_varint(&mut buf, val);
            assert_eq!(varint_len(val), buf.len(), "Varint len mismatch for {val}");
        }

        let mut lbuf = Vec::new();
        for val in [0i64, -1, 1, 100, 1000, 1_000_000, 1_000_000_000_000] {
            lbuf.clear();
            write_varlong(&mut lbuf, val);
            assert_eq!(
                varlong_len(val),
                lbuf.len(),
                "Varlong len mismatch for {val}"
            );
        }
    }

    #[test]
    fn test_encode_record_batch_framing_all_formats_and_codecs() {
        let mut r0 = TelemetryRecord::zeroed();
        r0.ingress_time_nanos = 1_700_000_000_000_000_000;
        r0.http_status = 200;
        r0.response_source = ResponseSource::Upstream;
        r0.method = HttpMethod::Get;
        r0.set_url("/r000");

        let mut r1 = r0;
        r1.ingress_time_nanos = 1_700_000_000_500_000_000;
        r1.http_status = 404;
        r1.set_url("/r001");

        let records = [r0, r1];
        let indices = [0usize, 1usize];

        for codec in [
            CompressionCodec::None,
            CompressionCodec::Gzip,
            CompressionCodec::Zstd,
        ] {
            for fmt in [
                KafkaLogFormat::Json,
                KafkaLogFormat::Text,
                KafkaLogFormat::Binary,
            ] {
                let mut scratch = KafkaBatchScratch::new(codec);
                let mut batch = Vec::new();
                let n = encode_record_batch(
                    &records,
                    &indices,
                    codec,
                    fmt,
                    None,
                    &mut scratch,
                    &mut batch,
                );
                assert_eq!(n, batch.len());
                assert!(batch.len() > RECORDBATCH_HEADER_LEN);
                assert_eq!(batch[16], 2); // magic == 2
                let batch_len = i32::from_be_bytes([batch[8], batch[9], batch[10], batch[11]]);
                assert_eq!(batch_len as usize, batch.len() - 12);
                let stored_crc = u32::from_be_bytes([batch[17], batch[18], batch[19], batch[20]]);
                assert_eq!(stored_crc, crc32c::crc32c(&batch[21..]));
                let attrs = i16::from_be_bytes([batch[21], batch[22]]);
                assert_eq!(attrs, codec.attribute_bits());
                let last_offset_delta =
                    i32::from_be_bytes([batch[23], batch[24], batch[25], batch[26]]);
                assert_eq!(last_offset_delta, 1);
                let records_count =
                    i32::from_be_bytes([batch[57], batch[58], batch[59], batch[60]]);
                assert_eq!(records_count, 2);
            }
        }
    }
}
