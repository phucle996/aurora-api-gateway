use std::io::Write;

use aurora_observability::TelemetryRecord;

use super::crc32c;
use super::format::{
    format_single_record_binary, format_single_record_json, format_single_record_text,
};
use crate::background::log_exporter::config::{CompressionCodec, KafkaLogFormat};
use crate::background::wire::prefetch_telemetry_record;

#[cold]
#[inline(never)]
fn init_zstd() -> Option<zstd::bulk::Compressor<'static>> {
    zstd::bulk::Compressor::new(1).ok()
}

struct KafkaCompressor {
    zstd: Option<zstd::bulk::Compressor<'static>>,
}

impl KafkaCompressor {
    fn new(codec: CompressionCodec) -> Self {
        let zstd = match codec {
            CompressionCodec::Zstd => init_zstd(),
            _ => None,
        };
        Self { zstd }
    }

    #[inline(never)]
    fn compress<'a>(
        &mut self,
        raw: &'a [u8],
        codec: CompressionCodec,
        scratch: &'a mut Vec<u8>,
    ) -> (CompressionCodec, &'a [u8]) {
        match codec {
            CompressionCodec::None => (CompressionCodec::None, raw),
            CompressionCodec::Gzip => {
                scratch.clear();
                let mut encoder =
                    flate2::write::GzEncoder::new(&mut *scratch, flate2::Compression::fast());
                if encoder.write_all(raw).is_ok() && encoder.finish().is_ok() {
                    (CompressionCodec::Gzip, scratch.as_slice())
                } else {
                    (CompressionCodec::None, raw)
                }
            }
            CompressionCodec::Zstd => {
                if self.zstd.is_none() {
                    self.zstd = init_zstd();
                }
                let Some(ref mut comp) = self.zstd else {
                    return (CompressionCodec::None, raw);
                };
                let bound = zstd::zstd_safe::compress_bound(raw.len());
                scratch.resize(bound, 0);
                match comp.compress_to_buffer(raw, scratch) {
                    Ok(written) => {
                        scratch.truncate(written);
                        (CompressionCodec::Zstd, scratch.as_slice())
                    }
                    Err(_) => (CompressionCodec::None, raw),
                }
            }
        }
    }
}

#[inline(always)]
fn varint_len(val: i32) -> usize {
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

#[inline(always)]
fn varlong_len(val: i64) -> usize {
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

/// # Safety
///
/// Caller must ensure `ptr` has at least `varint_len(val)` writable bytes (up to 5).
#[inline(always)]
unsafe fn write_varint_ptr(mut ptr: *mut u8, val: i32) -> *mut u8 {
    let mut v = ((val << 1) ^ (val >> 31)) as u32;
    // SAFETY: Caller guarantees `varint_len(val)` writable bytes at `ptr`.
    unsafe {
        while v >= 0x80 {
            *ptr = (v as u8 & 0x7f) | 0x80;
            ptr = ptr.add(1);
            v >>= 7;
        }
        *ptr = v as u8;
        ptr.add(1)
    }
}

/// # Safety
///
/// Caller must ensure `ptr` has at least `varlong_len(val)` writable bytes (up to 10).
#[inline(always)]
unsafe fn write_varlong_ptr(mut ptr: *mut u8, val: i64) -> *mut u8 {
    let mut v = ((val << 1) ^ (val >> 63)) as u64;
    // SAFETY: Caller guarantees `varlong_len(val)` writable bytes at `ptr`.
    unsafe {
        while v >= 0x80 {
            *ptr = (v as u8 & 0x7f) | 0x80;
            ptr = ptr.add(1);
            v >>= 7;
        }
        *ptr = v as u8;
        ptr.add(1)
    }
}

const RECORDBATCH_HEADER_LEN: usize = 61;
const RECORDBATCH_HEADER_SKELETON: [u8; RECORDBATCH_HEADER_LEN] = [
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0,
    0xFF, 0xFF, 0xFF, 0xFF,
    2,
    0, 0, 0, 0,
    0, 0,
    0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    0xFF, 0xFF,
    0xFF, 0xFF, 0xFF, 0xFF,
    0, 0, 0, 0,
];

#[inline(always)]
fn encode_kafka_record(
    timestamp_delta: i64,
    offset_delta: i32,
    value: &[u8],
    record_buf: &mut Vec<u8>,
) {
    let value_len_i32 = i32::try_from(value.len()).expect("Kafka record exceeds i32::MAX");
    let body_len = 1
        + varlong_len(timestamp_delta)
        + varint_len(offset_delta)
        + 1
        + varint_len(value_len_i32)
        + value.len()
        + 1;
    let body_len_i32 = i32::try_from(body_len).expect("Kafka record body exceeds i32::MAX");
    let total_len = varint_len(body_len_i32) + body_len;

    record_buf.reserve(total_len);
    // SAFETY: `record_buf.reserve(total_len)` reserves exact encoded byte count `total_len`
    // (varint_len(body_len_i32) + 1 attr + varlong(ts) + varint(off) + 1 key + varint(val_len) + value.len() + 1 hdrs),
    // and `value` cannot overlap owned heap storage of `record_buf`.
    unsafe {
        let base = record_buf.as_mut_ptr();
        let mut ptr = base.add(record_buf.len());
        ptr = write_varint_ptr(ptr, body_len_i32);
        *ptr = 0;
        ptr = ptr.add(1);
        ptr = write_varlong_ptr(ptr, timestamp_delta);
        ptr = write_varint_ptr(ptr, offset_delta);
        *ptr = 0x01;
        ptr = ptr.add(1);
        ptr = write_varint_ptr(ptr, value_len_i32);
        core::ptr::copy_nonoverlapping(value.as_ptr(), ptr, value.len());
        ptr = ptr.add(value.len());
        *ptr = 0;
        ptr = ptr.add(1);
        record_buf.set_len(ptr as usize - base as usize);
    }
}

#[inline(never)]
fn encode_records_json(
    records: &[TelemetryRecord],
    indices: &[u32],
    base_ts_ms: i64,
    scratch: &mut KafkaBatchScratch,
) -> i64 {
    let mut max_ts_ms = base_ts_ms;
    aurora_engine::catalog::with_route_catalog(|catalog| {
        for (batch_pos, &rec_idx) in indices.iter().enumerate() {
            if let Some(&next_idx) = indices.get(batch_pos + 4) {
                let next = next_idx as usize;
                if next >= 4 {
                    prefetch_telemetry_record(records, next - 4);
                }
            }
            let rec = &records[rec_idx as usize];
            let rec_ts_ms = (rec.ingress_time_nanos / 1_000_000) as i64;
            if rec_ts_ms > max_ts_ms {
                max_ts_ms = rec_ts_ms;
            }
            let route_bytes = catalog.map_or(b"unmatched".as_slice(), |c| c.route_bytes(rec.route_id));
            scratch.val_buf.clear();
            format_single_record_json(rec, route_bytes, &mut scratch.val_buf);
            encode_kafka_record(
                rec_ts_ms - base_ts_ms,
                batch_pos as i32,
                &scratch.val_buf,
                &mut scratch.raw_records,
            );
        }
    });
    max_ts_ms
}

#[inline(never)]
fn encode_records_text(
    records: &[TelemetryRecord],
    indices: &[u32],
    base_ts_ms: i64,
    scratch: &mut KafkaBatchScratch,
) -> i64 {
    let mut max_ts_ms = base_ts_ms;
    aurora_engine::catalog::with_route_catalog(|catalog| {
        for (batch_pos, &rec_idx) in indices.iter().enumerate() {
            if let Some(&next_idx) = indices.get(batch_pos + 4) {
                let next = next_idx as usize;
                if next >= 4 {
                    prefetch_telemetry_record(records, next - 4);
                }
            }
            let rec = &records[rec_idx as usize];
            let rec_ts_ms = (rec.ingress_time_nanos / 1_000_000) as i64;
            if rec_ts_ms > max_ts_ms {
                max_ts_ms = rec_ts_ms;
            }
            let route_bytes = catalog.map_or(b"unmatched".as_slice(), |c| c.route_bytes(rec.route_id));
            scratch.val_buf.clear();
            format_single_record_text(rec, route_bytes, &mut scratch.val_buf);
            encode_kafka_record(
                rec_ts_ms - base_ts_ms,
                batch_pos as i32,
                &scratch.val_buf,
                &mut scratch.raw_records,
            );
        }
    });
    max_ts_ms
}

#[inline(never)]
fn encode_records_binary(
    records: &[TelemetryRecord],
    indices: &[u32],
    base_ts_ms: i64,
    scratch: &mut KafkaBatchScratch,
) -> i64 {
    let mut max_ts_ms = base_ts_ms;
    for (batch_pos, &rec_idx) in indices.iter().enumerate() {
        if let Some(&next_idx) = indices.get(batch_pos + 4) {
            let next = next_idx as usize;
            if next >= 4 {
                prefetch_telemetry_record(records, next - 4);
            }
        }
        let rec = &records[rec_idx as usize];
        let rec_ts_ms = (rec.ingress_time_nanos / 1_000_000) as i64;
        if rec_ts_ms > max_ts_ms {
            max_ts_ms = rec_ts_ms;
        }
        scratch.val_buf.clear();
        format_single_record_binary(rec, &mut scratch.val_buf);
        encode_kafka_record(
            rec_ts_ms - base_ts_ms,
            batch_pos as i32,
            &scratch.val_buf,
            &mut scratch.raw_records,
        );
    }
    max_ts_ms
}

pub(super) struct KafkaBatchScratch {
    raw_records: Vec<u8>,
    val_buf: Vec<u8>,
    comp_buf: Vec<u8>,
    compressor: KafkaCompressor,
}

impl KafkaBatchScratch {
    pub(super) fn new(codec: CompressionCodec) -> Self {
        let comp_buf = match codec {
            CompressionCodec::None => Vec::new(),
            CompressionCodec::Gzip | CompressionCodec::Zstd => Vec::with_capacity(64 * 1024),
        };
        Self {
            raw_records: Vec::with_capacity(64 * 1024),
            val_buf: Vec::with_capacity(512),
            comp_buf,
            compressor: KafkaCompressor::new(codec),
        }
    }
}

pub(super) fn encode_record_batch(
    records: &[TelemetryRecord],
    indices: &[u32],
    codec: CompressionCodec,
    format: KafkaLogFormat,
    scratch: &mut KafkaBatchScratch,
    out: &mut Vec<u8>,
) -> usize {
    if indices.is_empty() {
        return 0;
    }

    let first_rec = &records[indices[0] as usize];
    let base_ts_ms = (first_rec.ingress_time_nanos / 1_000_000) as i64;
    scratch.raw_records.clear();

    let max_ts_ms = match format {
        KafkaLogFormat::Json => encode_records_json(records, indices, base_ts_ms, scratch),
        KafkaLogFormat::Text => encode_records_text(records, indices, base_ts_ms, scratch),
        KafkaLogFormat::Binary => encode_records_binary(records, indices, base_ts_ms, scratch),
    };

    let (actual_codec, payload) =
        scratch
            .compressor
            .compress(&scratch.raw_records, codec, &mut scratch.comp_buf);

    let mut header = RECORDBATCH_HEADER_SKELETON;
    let attrs = actual_codec.attribute_bits();
    header[21..23].copy_from_slice(&attrs.to_be_bytes());
    let count = i32::try_from(indices.len()).expect("Kafka batch count exceeds i32::MAX");
    let last_offset_delta = count - 1;
    header[23..27].copy_from_slice(&last_offset_delta.to_be_bytes());
    header[27..35].copy_from_slice(&base_ts_ms.to_be_bytes());
    header[35..43].copy_from_slice(&max_ts_ms.to_be_bytes());
    header[57..61].copy_from_slice(&count.to_be_bytes());

    let start_pos = out.len();
    out.reserve(RECORDBATCH_HEADER_LEN + payload.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(payload);

    let batch_length =
        i32::try_from(out.len() - (start_pos + 12)).expect("Kafka RecordBatch exceeds i32::MAX");
    let crc_val = crc32c::crc32c(&out[start_pos + 21..]);
    out[start_pos + 8..start_pos + 12].copy_from_slice(&batch_length.to_be_bytes());
    out[start_pos + 17..start_pos + 21].copy_from_slice(&crc_val.to_be_bytes());

    out.len() - start_pos
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use aurora_engine::HttpMethod;
    use aurora_observability::ResponseSource;

    use super::*;

    #[test]
    fn compress_codecs() {
        let sample = b"hello aurora kafka compression test data 1234567890".repeat(20);
        let mut scratch = Vec::new();

        let mut comp_none = KafkaCompressor::new(CompressionCodec::None);
        let (codec_none, out_none) =
            comp_none.compress(&sample, CompressionCodec::None, &mut scratch);
        assert_eq!(codec_none, CompressionCodec::None);
        assert_eq!(out_none, sample.as_slice());

        let mut comp_gzip = KafkaCompressor::new(CompressionCodec::Gzip);
        let (codec_gzip, out_gzip) =
            comp_gzip.compress(&sample, CompressionCodec::Gzip, &mut scratch);
        assert_eq!(codec_gzip, CompressionCodec::Gzip);
        assert!(out_gzip.len() < sample.len());
        assert_eq!(&out_gzip[0..2], &[0x1f, 0x8b]);
        let mut dec = flate2::read::GzDecoder::new(out_gzip);
        let mut decoded = Vec::new();
        dec.read_to_end(&mut decoded).unwrap();
        assert_eq!(decoded, sample);

        let mut comp_zstd = KafkaCompressor::new(CompressionCodec::Zstd);
        let (codec_zstd, out_zstd) =
            comp_zstd.compress(&sample, CompressionCodec::Zstd, &mut scratch);
        assert_eq!(codec_zstd, CompressionCodec::Zstd);
        assert!(out_zstd.len() < sample.len());
        assert_eq!(&out_zstd[0..4], &[0x28, 0xb5, 0x2f, 0xfd]);
        let zdecoded = zstd::decode_all(out_zstd).unwrap();
        assert_eq!(zdecoded, sample);
    }

    #[test]
    fn zigzag_varint() {
        let mut buf = Vec::new();
        for (val, expected) in [(0, &[0x00][..]), (-1, &[0x01]), (1, &[0x02]), (-2, &[0x03])] {
            buf.clear();
            // SAFETY: Single-byte varint fits well inside 5 reserved bytes.
            unsafe {
                buf.reserve(5);
                let base = buf.as_mut_ptr();
                let end = write_varint_ptr(base, val);
                buf.set_len(end as usize - base as usize);
            }
            assert_eq!(buf.as_slice(), expected);
            assert_eq!(varint_len(val), 1);
        }

        for val in [128, 1000, 65535, -32768, 1_000_000, -1_000_000] {
            buf.clear();
            // SAFETY: `buf.reserve(5)` guarantees 5 writable bytes for `write_varint_ptr`.
            unsafe {
                buf.reserve(5);
                let base = buf.as_mut_ptr();
                let end = write_varint_ptr(base, val);
                buf.set_len(end as usize - base as usize);
            }
            assert_eq!(varint_len(val), buf.len());
        }

        let mut lbuf = Vec::new();
        for val in [0i64, -1, 1, 100, 1000, 1_000_000, 1_000_000_000_000] {
            lbuf.clear();
            // SAFETY: `lbuf.reserve(10)` guarantees 10 writable bytes for `write_varlong_ptr`.
            unsafe {
                lbuf.reserve(10);
                let base = lbuf.as_mut_ptr();
                let end = write_varlong_ptr(base, val);
                lbuf.set_len(end as usize - base as usize);
            }
            assert_eq!(varlong_len(val), lbuf.len());
        }
    }

    #[test]
    fn encode_batch() {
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
        let indices = [0u32, 1u32];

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
                let n =
                    encode_record_batch(&records, &indices, codec, fmt, &mut scratch, &mut batch);
                assert_eq!(n, batch.len());
                assert!(batch.len() > RECORDBATCH_HEADER_LEN);
                assert_eq!(batch[16], 2);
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
