//! OpenTelemetry ResourceMetrics Protobuf Template & Serializer (`metrics_exporter::providers::otlp::proto::template`).
//!
//! ```text
//!   [Initialization: OtlpProtoTemplate::new(service_name, temporality)]
//!     |-- resource_header + scope_header + metric0_meta + sum_trailer
//!     |-- {gateway,upstream}_fragments[501]: pre-encoded NumberDataPoint slices (100..=599 + other)
//!     '-- static_metrics_wire: bytes_in/out, compression_bytes_saved, upstream_retries, 3 Histograms, 7 Globals
//!
//!   [Runtime: update_and_encode(snapshot, buf)]
//!     |-- 1. Bit-scan exact HTTP status masks -> splice active DPs into `sum_dps_buf` + patch ts/val
//!     |-- 2. Frame ExportMetricsServiceRequest -> ResourceMetrics -> ScopeMetrics
//!     '-- 3. Patch static timestamps, counters, and histogram bucket counts in place
//! ```

use prost::Message;
use aurora_observability::{
    HTTP_STATUS_SLOTS, LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource,
    http_status_to_slot, slot_to_http_status,
};

use super::model::{
    Gauge, InstrumentationScope, KeyValue, Metric, NumberDataPoint, Resource, ScopeMetrics, Sum,
    metric, number_data_point,
};
use crate::background::metrics_exporter::config::OtlpTemporality;

const MAGIC_START_TIMESTAMP: u64 = 0xCAFE_BABE_DEAD_BEEF;
const MAGIC_TIMESTAMP: u64 = 0xFEED_FACE_CAFE_BABE;

#[inline(always)]
fn make_status_marker(source: ResponseSource, slot: usize) -> i64 {
    let tag: u64 = match source {
        ResponseSource::Gateway => 0x51,
        ResponseSource::Upstream => 0x52,
    };
    ((tag << 56) | (slot as u64)) as i64
}

#[inline(always)]
fn make_global_marker(idx: usize) -> i64 {
    ((0x55u64 << 56) | (idx as u64)) as i64
}

#[inline(always)]
fn make_hist_count_marker(hist_idx: usize) -> u64 {
    (0x61u64 << 56) | (hist_idx as u64)
}

#[inline(always)]
fn make_hist_bucket_marker(hist_idx: usize, bucket_idx: usize) -> u64 {
    (0x62u64 << 56) | ((hist_idx as u64) << 8) | (bucket_idx as u64)
}

#[inline(always)]
fn make_hist_sum_marker(hist_idx: usize) -> u64 {
    (0x63u64 << 56) | (hist_idx as u64)
}

#[inline(always)]
fn scalar_dp(value: i64, with_start_ts: bool) -> Vec<NumberDataPoint> {
    vec![NumberDataPoint {
        attributes: Vec::new(),
        start_time_unix_nano: if with_start_ts {
            MAGIC_START_TIMESTAMP
        } else {
            0
        },
        time_unix_nano: MAGIC_TIMESTAMP,
        value: Some(number_data_point::Value::AsInt(value)),
        flags: 0,
    }]
}

#[inline(always)]
fn varint_len(mut v: usize) -> usize {
    let mut len = 1;
    while v >= 0x80 {
        v >>= 7;
        len += 1;
    }
    len
}

#[inline(always)]
fn write_varint(buf: &mut Vec<u8>, mut v: usize) {
    while v >= 0x80 {
        buf.push(((v as u8) & 0x7f) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

#[inline(always)]
fn write_len_field(buf: &mut Vec<u8>, tag: u8, payload_len: usize) {
    buf.push(tag);
    write_varint(buf, payload_len);
}

fn find_fixed64_offset(wire: &[u8], tag: u8, needle: [u8; 8]) -> usize {
    let mut j = 0;
    while j + 9 <= wire.len() {
        if wire[j] == tag && wire[j + 1..j + 9] == needle {
            return j + 1;
        }
        j += 1;
    }
    panic!("Expected pre-baked fixed64 marker offset");
}

fn find_marker_offset(wire: &[u8], needle: [u8; 8]) -> usize {
    let mut j = 0;
    while j + 8 <= wire.len() {
        if wire[j..j + 8] == needle {
            return j;
        }
        j += 1;
    }
    panic!("Expected pre-baked marker offset");
}

fn encode_histogram_metric_framed(
    name: &str,
    description: &str,
    agg_proto: i32,
    hist_idx: usize,
    explicit_bounds: &[f64; 6],
) -> Vec<u8> {
    let mut dp = Vec::with_capacity(176);
    // field 2: start_time_unix_nano (fixed64, tag 0x11)
    dp.push(0x11);
    dp.extend_from_slice(&MAGIC_START_TIMESTAMP.to_le_bytes());
    // field 3: time_unix_nano (fixed64, tag 0x19)
    dp.push(0x19);
    dp.extend_from_slice(&MAGIC_TIMESTAMP.to_le_bytes());
    // field 4: count (fixed64, tag 0x21)
    dp.push(0x21);
    dp.extend_from_slice(&make_hist_count_marker(hist_idx).to_le_bytes());
    // field 5: sum (double, tag 0x29)
    dp.push(0x29);
    dp.extend_from_slice(&make_hist_sum_marker(hist_idx).to_le_bytes());
    // field 6: bucket_counts (packed fixed64, tag 0x32, len 56 = 0x38)
    dp.push(0x32);
    dp.push(56);
    for b in 0..7 {
        dp.extend_from_slice(&make_hist_bucket_marker(hist_idx, b).to_le_bytes());
    }
    // field 7: explicit_bounds (packed double, tag 0x3a, len 48 = 0x30)
    dp.push(0x3a);
    dp.push(48);
    for &bound in explicit_bounds {
        dp.extend_from_slice(&bound.to_le_bytes());
    }

    let mut hist_msg = Vec::with_capacity(dp.len() + 8);
    // Histogram field 1: data_points (tag 0x0a)
    write_len_field(&mut hist_msg, 0x0a, dp.len());
    hist_msg.extend_from_slice(&dp);
    // Histogram field 2: aggregation_temporality (tag 0x10)
    hist_msg.push(0x10);
    write_varint(&mut hist_msg, agg_proto as usize);

    let meta_stub = Metric {
        name: name.to_string(),
        description: description.to_string(),
        unit: "ns".to_string(),
        data: None,
    };
    let mut metric_bytes = Vec::with_capacity(128 + hist_msg.len());
    meta_stub
        .encode(&mut metric_bytes)
        .expect("encode histogram metric meta");
    // Metric field 9: histogram ((9 << 3) | 2 = 0x4a)
    write_len_field(&mut metric_bytes, 0x4a, hist_msg.len());
    metric_bytes.extend_from_slice(&hist_msg);

    // ScopeMetrics field 2: repeated Metric (tag 0x12)
    let mut framed = Vec::with_capacity(metric_bytes.len() + 4);
    write_len_field(&mut framed, 0x12, metric_bytes.len());
    framed.extend_from_slice(&metric_bytes);
    framed
}

struct PrebakedDpFragment {
    raw: Box<[u8]>,
    start_ts_offset: usize,
    ts_offset: usize,
    val_offset: usize,
}

#[derive(Clone, Copy)]
struct HistogramWireOffsets {
    count_offset: usize,
    sum_offset: usize,
    buckets_offset: usize,
}

fn prebake_source_fragments(source: ResponseSource) -> Vec<PrebakedDpFragment> {
    let mut fragments = Vec::with_capacity(HTTP_STATUS_SLOTS);
    let start_ts_needle = MAGIC_START_TIMESTAMP.to_le_bytes();
    let ts_needle = MAGIC_TIMESTAMP.to_le_bytes();
    let mut dp_tmp = Vec::with_capacity(128);
    let source_str = source.as_str();

    for slot in 0..HTTP_STATUS_SLOTS {
        let code = slot_to_http_status(slot);
        let code_str = if code > 0 {
            code.to_string()
        } else {
            "other".to_string()
        };
        let marker = make_status_marker(source, slot);
        let dp = NumberDataPoint {
            attributes: vec![
                KeyValue::new_string("source", source_str),
                KeyValue::new_string("http.response.status_code", code_str),
            ],
            start_time_unix_nano: MAGIC_START_TIMESTAMP,
            time_unix_nano: MAGIC_TIMESTAMP,
            value: Some(number_data_point::Value::AsInt(marker)),
            flags: 0,
        };
        dp_tmp.clear();
        dp.encode(&mut dp_tmp).expect("encode dp");
        let mut framed = Vec::with_capacity(dp_tmp.len() + 3);
        write_len_field(&mut framed, 0x0a, dp_tmp.len());
        framed.extend_from_slice(&dp_tmp);

        let start_ts_offset = find_fixed64_offset(&framed, 0x11, start_ts_needle);
        let ts_offset = find_fixed64_offset(&framed, 0x19, ts_needle);
        let val_offset = find_fixed64_offset(&framed, 0x31, marker.to_le_bytes());

        fragments.push(PrebakedDpFragment {
            raw: framed.into_boxed_slice(),
            start_ts_offset,
            ts_offset,
            val_offset,
        });
    }

    fragments
}

/// Pre-allocated, zero-heap-churn template for OTLP Protobuf metrics export.
pub struct OtlpProtoTemplate {
    resource_header: Vec<u8>,
    scope_header: Vec<u8>,
    metric0_meta: Vec<u8>,
    sum_trailer: Vec<u8>,
    gateway_fragments: Vec<PrebakedDpFragment>,
    upstream_fragments: Vec<PrebakedDpFragment>,
    static_metrics_wire: Vec<u8>,
    static_start_ts_offsets: Vec<usize>,
    static_ts_offsets: Vec<usize>,
    bytes_in_offset: usize,
    bytes_out_offset: usize,
    compression_bytes_saved_offset: usize,
    upstream_retries_offset: usize,
    hist_offsets: [HistogramWireOffsets; 3],
    in_flight_offset: usize,
    ingress_rejected_offset: usize,
    cache_hits_offset: usize,
    ffi_errors_offset: usize,
    config_reloads_offset: usize,
    config_reload_errors_offset: usize,
    active_generation_offset: usize,
    sum_dps_buf: Vec<u8>,
}

impl OtlpProtoTemplate {
    /// Creates a new template pre-populated with metric definitions and static dimension attributes.
    pub fn new(service_name: &str, temporality: OtlpTemporality) -> Self {
        let agg_proto = temporality.as_otlp_proto_int();
        let ts_needle = MAGIC_TIMESTAMP.to_le_bytes();

        // 1. Pre-bake Resource field inside ResourceMetrics (tag 1: 0x0a)
        let resource = Resource {
            attributes: vec![
                KeyValue::new_string("service.name", service_name),
                KeyValue::new_string("telemetry.sdk.name", "aurora-edge"),
                KeyValue::new_string("telemetry.sdk.language", "rust"),
            ],
            dropped_attributes_count: 0,
        };
        let mut res_encoded = Vec::new();
        resource.encode(&mut res_encoded).expect("encode resource");
        let mut resource_header = Vec::with_capacity(res_encoded.len() + 4);
        write_len_field(&mut resource_header, 0x0a, res_encoded.len());
        resource_header.extend_from_slice(&res_encoded);

        // 2. Pre-bake InstrumentationScope field inside ScopeMetrics (tag 1: 0x0a)
        let scope = InstrumentationScope {
            name: "aurora-edge".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            attributes: Vec::new(),
            dropped_attributes_count: 0,
        };
        let mut scope_encoded = Vec::new();
        scope.encode(&mut scope_encoded).expect("encode scope");
        let mut scope_header = Vec::with_capacity(scope_encoded.len() + 4);
        write_len_field(&mut scope_header, 0x0a, scope_encoded.len());
        scope_header.extend_from_slice(&scope_encoded);

        // 3. Pre-bake Metric 0 metadata prefix (`aurora.http_requests_total` sparse exact HTTP Sum)
        let metric0_stub = Metric {
            name: "aurora.http_requests_total".to_string(),
            description: "Total HTTP requests served partitioned by response source and status code"
                .to_string(),
            unit: "1".to_string(),
            data: None,
        };
        let mut metric0_meta = Vec::new();
        metric0_stub
            .encode(&mut metric0_meta)
            .expect("encode metric0 meta");

        // 4. Pre-bake empty Sum trailer (`aggregation_temporality`, `is_monotonic`)
        let empty_sum = Sum {
            data_points: Vec::new(),
            aggregation_temporality: agg_proto,
            is_monotonic: true,
        };
        let mut sum_trailer = Vec::new();
        empty_sum.encode(&mut sum_trailer).expect("encode sum meta");

        // 5. Pre-bake `HTTP_STATUS_SLOTS` (100..=599 + other) NumberDataPoint fragments per source
        let gateway_fragments = prebake_source_fragments(ResponseSource::Gateway);
        let upstream_fragments = prebake_source_fragments(ResponseSource::Upstream);

        // 6. Pre-bake static metrics (bytes_in/out, 6 globals, 3 histograms)
        let static_scope = ScopeMetrics {
            scope: None,
            metrics: vec![
                Metric {
                    name: "aurora.bytes_in_total".to_string(),
                    description: "Total request payload bytes received from downstream clients"
                        .to_string(),
                    unit: "By".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(0), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.bytes_out_total".to_string(),
                    description: "Total response payload bytes transmitted to downstream clients"
                        .to_string(),
                    unit: "By".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(1), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.compression_bytes_saved_total".to_string(),
                    description: "Total response payload bytes saved by egress compression"
                        .to_string(),
                    unit: "By".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(2), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.upstream_retries_total".to_string(),
                    description: "Total upstream peer retry attempts across completed requests"
                        .to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(3), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.requests_in_flight".to_string(),
                    description: "Current number of HTTP requests in flight".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: scalar_dp(make_global_marker(4), false),
                    })),
                },
                Metric {
                    name: "aurora.ingress_rejected_total".to_string(),
                    description: "Total requests terminated by Phase 1 ingress plugins".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(5), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.cache_hits_total".to_string(),
                    description: "Total Phase 1 HTTP cache hits".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(6), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.ffi_errors_total".to_string(),
                    description: "Total FFI boundary errors and caught panics".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(7), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.config_reloads_total".to_string(),
                    description: "Total configuration reload cycles performed".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(8), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.config_reload_errors_total".to_string(),
                    description: "Total failed configuration reload cycles".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(9), true),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "aurora.active_generation".to_string(),
                    description: "Active compiled gateway bundle generation".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: scalar_dp(make_global_marker(10), false),
                    })),
                },
            ],
            schema_url: String::new(),
        };

        let mut static_metrics_wire = Vec::with_capacity(4 * 1024);
        static_scope
            .encode(&mut static_metrics_wire)
            .expect("encode static metrics");

        let ms_bounds = [
            1_000_000.0,
            5_000_000.0,
            10_000_000.0,
            50_000_000.0,
            250_000_000.0,
            1_000_000_000.0,
        ];
        let gw_bounds = [
            100_000.0,
            500_000.0,
            1_000_000.0,
            5_000_000.0,
            10_000_000.0,
            50_000_000.0,
        ];
        static_metrics_wire.extend_from_slice(&encode_histogram_metric_framed(
            "aurora.request_duration_nanoseconds",
            "End-to-end HTTP request duration latency histogram",
            agg_proto,
            0,
            &ms_bounds,
        ));
        static_metrics_wire.extend_from_slice(&encode_histogram_metric_framed(
            "aurora.gateway_duration_nanoseconds",
            "Gateway processing overhead duration latency histogram",
            agg_proto,
            1,
            &gw_bounds,
        ));
        static_metrics_wire.extend_from_slice(&encode_histogram_metric_framed(
            "aurora.upstream_duration_nanoseconds",
            "Upstream peer response duration latency histogram",
            agg_proto,
            2,
            &ms_bounds,
        ));

        let start_ts_needle = MAGIC_START_TIMESTAMP.to_le_bytes();
        let mut static_start_ts_offsets = Vec::with_capacity(12);
        let mut i = 0;
        while i + 9 <= static_metrics_wire.len() {
            if static_metrics_wire[i] == 0x11 && static_metrics_wire[i + 1..i + 9] == start_ts_needle
            {
                static_start_ts_offsets.push(i + 1);
                i += 9;
            } else {
                i += 1;
            }
        }
        assert_eq!(static_start_ts_offsets.len(), 12);

        let mut static_ts_offsets = Vec::with_capacity(14);
        i = 0;
        while i + 9 <= static_metrics_wire.len() {
            if static_metrics_wire[i] == 0x19 && static_metrics_wire[i + 1..i + 9] == ts_needle {
                static_ts_offsets.push(i + 1);
                i += 9;
            } else {
                i += 1;
            }
        }
        assert_eq!(static_ts_offsets.len(), 14);

        let bytes_in_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(0).to_le_bytes(),
        );
        let bytes_out_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(1).to_le_bytes(),
        );
        let compression_bytes_saved_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(2).to_le_bytes(),
        );
        let upstream_retries_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(3).to_le_bytes(),
        );
        let in_flight_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(4).to_le_bytes(),
        );
        let ingress_rejected_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(5).to_le_bytes(),
        );
        let cache_hits_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(6).to_le_bytes(),
        );
        let ffi_errors_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(7).to_le_bytes(),
        );
        let config_reloads_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(8).to_le_bytes(),
        );
        let config_reload_errors_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(9).to_le_bytes(),
        );
        let active_generation_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(10).to_le_bytes(),
        );

        let mut hist_offsets = [HistogramWireOffsets {
            count_offset: 0,
            sum_offset: 0,
            buckets_offset: 0,
        }; 3];
        for (h_idx, h_off) in hist_offsets.iter_mut().enumerate() {
            h_off.count_offset = find_fixed64_offset(
                &static_metrics_wire,
                0x21,
                make_hist_count_marker(h_idx).to_le_bytes(),
            );
            h_off.sum_offset = find_fixed64_offset(
                &static_metrics_wire,
                0x29,
                make_hist_sum_marker(h_idx).to_le_bytes(),
            );
            h_off.buckets_offset = find_marker_offset(
                &static_metrics_wire,
                make_hist_bucket_marker(h_idx, 0).to_le_bytes(),
            );
        }

        Self {
            resource_header,
            scope_header,
            metric0_meta,
            sum_trailer,
            gateway_fragments,
            upstream_fragments,
            static_metrics_wire,
            static_start_ts_offsets,
            static_ts_offsets,
            bytes_in_offset,
            bytes_out_offset,
            compression_bytes_saved_offset,
            upstream_retries_offset,
            hist_offsets,
            in_flight_offset,
            ingress_rejected_offset,
            cache_hits_offset,
            ffi_errors_offset,
            config_reloads_offset,
            config_reload_errors_offset,
            active_generation_offset,
            sum_dps_buf: Vec::with_capacity(4 * 1024),
        }
    }

    /// Encodes `snapshot` into `buf` with sparse bit-scan filtering on exact HTTP status masks.
    #[inline]
    pub fn update_and_encode(
        &mut self,
        snapshot: &MetricsSnapshot,
        start_time_nanos: u64,
        buf: &mut Vec<u8>,
    ) {
        let now_nanos = if snapshot.captured_at_nanos > 0 {
            snapshot.captured_at_nanos
        } else {
            aurora_engine::clock::now_unix_nanos()
        };
        let effective_start_nanos = if start_time_nanos > 0 {
            start_time_nanos
        } else {
            now_nanos
        };
        let start_bytes = effective_start_nanos.to_le_bytes();
        let now_bytes = now_nanos.to_le_bytes();
        let gw = &snapshot.gateway;

        // 1. Assemble active Sum NumberDataPoints via bit-scan on exact HTTP status masks
        self.sum_dps_buf.clear();
        for (source, fragments) in [
            (ResponseSource::Gateway, &self.gateway_fragments),
            (ResponseSource::Upstream, &self.upstream_fragments),
        ] {
            gw.for_each_status(source, |code, count| {
                if let Some(frag) = fragments.get(http_status_to_slot(code)) {
                    let start = self.sum_dps_buf.len();
                    self.sum_dps_buf.extend_from_slice(&frag.raw);
                    self.sum_dps_buf[start + frag.start_ts_offset..start + frag.start_ts_offset + 8]
                        .copy_from_slice(&start_bytes);
                    self.sum_dps_buf[start + frag.ts_offset..start + frag.ts_offset + 8]
                        .copy_from_slice(&now_bytes);
                    self.sum_dps_buf[start + frag.val_offset..start + frag.val_offset + 8]
                        .copy_from_slice(&(count as i64).to_le_bytes());
                }
            });
        }

        let sum_len = self.sum_dps_buf.len() + self.sum_trailer.len();
        let metric0_len = self.metric0_meta.len() + 1 + varint_len(sum_len) + sum_len;
        let scope_len = self.scope_header.len()
            + 1
            + varint_len(metric0_len)
            + metric0_len
            + self.static_metrics_wire.len();
        let rm_len = self.resource_header.len() + 1 + varint_len(scope_len) + scope_len;

        buf.clear();
        buf.reserve(1 + varint_len(rm_len) + rm_len);

        write_len_field(buf, 0x0a, rm_len);
        buf.extend_from_slice(&self.resource_header);
        write_len_field(buf, 0x12, scope_len);
        buf.extend_from_slice(&self.scope_header);
        write_len_field(buf, 0x12, metric0_len);
        buf.extend_from_slice(&self.metric0_meta);
        write_len_field(buf, 0x3a, sum_len);
        buf.extend_from_slice(&self.sum_dps_buf);
        buf.extend_from_slice(&self.sum_trailer);

        let static_base = buf.len();
        buf.extend_from_slice(&self.static_metrics_wire);

        // 2. Patch static metric start/end timestamps, scalar counters, and histograms in place
        let slice = buf.as_mut_slice();
        for &off in &self.static_start_ts_offsets {
            slice[static_base + off..static_base + off + 8].copy_from_slice(&start_bytes);
        }
        for &off in &self.static_ts_offsets {
            slice[static_base + off..static_base + off + 8].copy_from_slice(&now_bytes);
        }

        for &(off, val) in &[
            (self.bytes_in_offset, gw.bytes_in as i64),
            (self.bytes_out_offset, gw.bytes_out as i64),
            (
                self.compression_bytes_saved_offset,
                gw.compression_bytes_saved as i64,
            ),
            (self.upstream_retries_offset, gw.upstream_retries as i64),
            (self.in_flight_offset, snapshot.global.requests_in_flight as i64),
            (self.ingress_rejected_offset, snapshot.global.ingress_rejected_total as i64),
            (self.cache_hits_offset, snapshot.global.cache_hits_total as i64),
            (self.ffi_errors_offset, snapshot.global.ffi_errors_total as i64),
            (self.config_reloads_offset, snapshot.global.config_reloads_total as i64),
            (self.config_reload_errors_offset, snapshot.global.config_reload_errors as i64),
            (self.active_generation_offset, snapshot.global.active_generation as i64),
        ] {
            slice[static_base + off..static_base + off + 8].copy_from_slice(&val.to_le_bytes());
        }

        let hists: [&LatencyHistogramSnapshot; 3] = [
            &gw.request_duration,
            &gw.gateway_duration,
            &gw.upstream_duration,
        ];
        for (h_off, hist) in self.hist_offsets.iter().zip(hists) {
            slice[static_base + h_off.count_offset..static_base + h_off.count_offset + 8]
                .copy_from_slice(&hist.total().to_le_bytes());
            slice[static_base + h_off.sum_offset..static_base + h_off.sum_offset + 8]
                .copy_from_slice(&(hist.sum_ns as f64).to_le_bytes());
            let disjoint = hist.disjoint_buckets();
            for (b, &count) in disjoint.iter().enumerate() {
                let off = static_base + h_off.buckets_offset + b * 8;
                slice[off..off + 8].copy_from_slice(&count.to_le_bytes());
            }
        }
    }
}

/// Encodes a [`MetricsSnapshot`] into compliant OpenTelemetry binary Protobuf bytes.
pub fn format_otlp_metrics_proto(
    snapshot: &MetricsSnapshot,
    start_time_nanos: u64,
    service_name: &str,
    temporality: OtlpTemporality,
) -> Vec<u8> {
    let mut template = OtlpProtoTemplate::new(service_name, temporality);
    let mut buf = Vec::with_capacity(8 * 1024);
    template.update_and_encode(snapshot, start_time_nanos, &mut buf);
    buf
}

/// In-place updates an existing [`OtlpProtoTemplate`] and encodes into `buf`.
pub fn format_otlp_metrics_proto_into(
    template: &mut OtlpProtoTemplate,
    snapshot: &MetricsSnapshot,
    start_time_nanos: u64,
    buf: &mut Vec<u8>,
) {
    template.update_and_encode(snapshot, start_time_nanos, buf);
}

#[cfg(test)]
mod tests {
    use super::super::model::{ExportMetricsServiceRequest, any_value};
    use super::*;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};

    #[test]
    fn test_format_otlp_metrics_proto() {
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
        store.record_request_on_core(
            1,
            &RequestMetricsSample {
                http_status: 504,
                source: ResponseSource::Gateway,
                upstream_retries: 0,
                bytes_in: 10,
                bytes_out: 0,
                request_duration_ns: 5_000_000,
                gateway_duration_ns: 5_000_000,
                upstream_duration_ns: 0,
            },
        );
        store.slot_on_core(0).compression_bytes_saved(640);
        store.slot_on_core(1).ffi_error();
        store.global().request_enter();
        store.global().config_reload();
        store.global().set_active_generation(11);

        let snapshot = store.snapshot();
        let start_ns = snapshot.captured_at_nanos.saturating_sub(1_000_000_000);
        let bytes =
            format_otlp_metrics_proto(&snapshot, start_ns, "test-service", OtlpTemporality::Delta);
        assert!(!bytes.is_empty());

        let decoded =
            ExportMetricsServiceRequest::decode(&bytes[..]).expect("Must decode successfully");
        let rm = &decoded.resource_metrics[0];
        assert_eq!(
            rm.resource.as_ref().unwrap().attributes[0]
                .value
                .as_ref()
                .unwrap()
                .value,
            Some(any_value::Value::StringValue("test-service".to_string()))
        );

        let official = <opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest as prost_otlp::Message>::decode(&bytes[..])
            .expect("OTLP Proto metrics must decode against official opentelemetry-proto schema");
        let off_metrics = &official.resource_metrics[0].scope_metrics[0].metrics;
        assert_eq!(off_metrics.len(), 15);
        assert_eq!(off_metrics[0].name, "aurora.http_requests_total");
        assert_eq!(off_metrics[1].name, "aurora.bytes_in_total");
        assert_eq!(off_metrics[2].name, "aurora.bytes_out_total");
        assert_eq!(off_metrics[3].name, "aurora.compression_bytes_saved_total");
        assert_eq!(off_metrics[4].name, "aurora.upstream_retries_total");
        assert_eq!(off_metrics[5].name, "aurora.requests_in_flight");
        assert_eq!(off_metrics[6].name, "aurora.ingress_rejected_total");
        assert_eq!(off_metrics[7].name, "aurora.cache_hits_total");
        assert_eq!(off_metrics[8].name, "aurora.ffi_errors_total");
        assert_eq!(off_metrics[9].name, "aurora.config_reloads_total");
        assert_eq!(off_metrics[10].name, "aurora.config_reload_errors_total");
        assert_eq!(off_metrics[11].name, "aurora.active_generation");
        assert_eq!(off_metrics[12].name, "aurora.request_duration_nanoseconds");
        assert_eq!(off_metrics[12].unit, "ns");
        assert_eq!(off_metrics[13].name, "aurora.gateway_duration_nanoseconds");
        assert_eq!(off_metrics[13].unit, "ns");
        assert_eq!(off_metrics[14].name, "aurora.upstream_duration_nanoseconds");
        assert_eq!(off_metrics[14].unit, "ns");

        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum(sum)) =
            &off_metrics[0].data
        {
            assert_eq!(sum.aggregation_temporality, 1);
            assert_eq!(sum.data_points.len(), 2);
            assert_eq!(sum.data_points[0].start_time_unix_nano, start_ns);
            assert_eq!(sum.data_points[0].attributes[0].key, "source");
            assert_eq!(
                sum.data_points[0].attributes[1].key,
                "http.response.status_code"
            );
        } else {
            panic!("Expected Sum metric");
        }
        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Histogram(hist)) =
            &off_metrics[14].data
        {
            assert_eq!(hist.aggregation_temporality, 1);
            assert_eq!(hist.data_points[0].start_time_unix_nano, start_ns);
            assert_eq!(hist.data_points[0].count, 1);
            assert_eq!(hist.data_points[0].sum, Some(800_000.0));
            assert_eq!(hist.data_points[0].bucket_counts, vec![1, 0, 0, 0, 0, 0, 0]);
        } else {
            panic!("Expected upstream Histogram metric");
        }
    }

    #[test]
    fn test_proto_template_reuse() {
        let store = MetricsStore::new();
        let mut template = OtlpProtoTemplate::new("reuse-service", OtlpTemporality::Cumulative);
        let mut buf = Vec::with_capacity(8 * 1024);

        let snap1 = store.snapshot();
        template.update_and_encode(&snap1, snap1.captured_at_nanos, &mut buf);
        let len1 = buf.len();

        let snap2 = store.snapshot();
        template.update_and_encode(&snap2, snap1.captured_at_nanos, &mut buf);
        assert_eq!(buf.len(), len1);
    }
}
