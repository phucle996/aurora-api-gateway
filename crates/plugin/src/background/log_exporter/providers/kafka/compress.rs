//! Kafka RecordBatch Compression Engine (`log_exporter::providers::kafka::compress`).
//!
//! ```text
//!   raw_records ──► KafkaCompressor::compress(raw, codec, scratch)
//!         ├─ None ──► (CompressionCodec::None, raw) [0 copy]
//!         ├─ Gzip ──► scratch <- GzEncoder(fast) ──► Ok: (Gzip, scratch) | Err: (None, raw)
//!         '-- Zstd ──► scratch <- reusable Compressor(level 1) ──► Ok: (Zstd, scratch) | Err: (None, raw)
//! ```

use std::io::Write;

use crate::background::log_exporter::config::CompressionCodec;

/// Reusable per-writer compressor avoiding per-batch `ZSTD_CCtx` setup and heap buffers.
pub struct KafkaCompressor {
    zstd: Option<zstd::bulk::Compressor<'static>>,
}

impl KafkaCompressor {
    pub fn new(codec: CompressionCodec) -> Self {
        let zstd = match codec {
            CompressionCodec::Zstd => zstd::bulk::Compressor::new(1).ok(),
            _ => None,
        };
        Self { zstd }
    }

    /// Compresses `raw` into `scratch` (if applicable) and returns `(actual_codec, slice)` so
    /// RecordBatch v2 `attributes` always match the bytes placed on wire.
    pub fn compress<'a>(
        &mut self,
        raw: &'a [u8],
        codec: CompressionCodec,
        scratch: &'a mut Vec<u8>,
    ) -> (CompressionCodec, &'a [u8]) {
        match codec {
            CompressionCodec::None => (CompressionCodec::None, raw),
            CompressionCodec::Gzip => {
                scratch.clear();
                let mut encoder = flate2::write::GzEncoder::new(
                    &mut *scratch,
                    flate2::Compression::fast(),
                );
                if encoder.write_all(raw).is_ok() && encoder.finish().is_ok() {
                    (CompressionCodec::Gzip, scratch.as_slice())
                } else {
                    (CompressionCodec::None, raw)
                }
            }
            CompressionCodec::Zstd => {
                if self.zstd.is_none() {
                    self.zstd = zstd::bulk::Compressor::new(1).ok();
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

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn test_compress_records_all_codecs() {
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
}
