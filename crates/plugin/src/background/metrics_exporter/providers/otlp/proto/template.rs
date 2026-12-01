//! OpenTelemetry ResourceMetrics Protobuf Template & Serializer (`metrics_exporter::providers::otlp::proto::template`).
//!
//! ```text
//!   [Initialization: OtlpProtoTemplate::new(service_name, temporality)]
//!     |-- resource_header + scope_header + metric0_meta + sum_trailer
//!     |-- status_fragments[InternalStatus::COUNT]: pre-encoded NumberDataPoint slices
//!     '-- static_metrics_wire: http_requests (8 DPs), bytes_in/out, 3 Histograms, 6 Globals
//!
//!   [Runtime: update_and_encode(snapshot, buf)]
//!     |-- 1. Bit-scan `status_mask` -> splice active DPs into `sum_dps_buf` + patch ts/val
//!     |-- 2. Frame ExportMetricsServiceRequest -> ResourceMetrics -> ScopeMetrics
//!     '-- 3. Patch static timestamps, counters, and histogram bucket counts in place
//! ```

use prost::Message;
use aurora_engine::lut::InternalStatus;
use aurora_observability::{LatencyHistogramSnapshot, MetricsSnapshot};

use super::model::{
    Gauge, InstrumentationScope, KeyValue, Metric, NumberDataPoint, Resource, ScopeMetrics, Sum,
    metric, number_data_point,
};
use crate::background::metrics_exporter::config::OtlpTemporality;

const MAGIC_TIMESTAMP: u64 = 0xFEED_FACE_CAFE_BABE;

#[inline(always)]
fn make_status_marker(idx: usize) -> i64 {
    ((0x51u64 << 56) | (idx as u64)) as i64
}

#[inline(always)]
fn make_http_marker(idx: usize) -> i64 {
    ((0x52u64 << 56) | (idx as u64)) as i64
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
fn scalar_dp(value: i64) -> Vec<NumberDataPoint> {
    vec![NumberDataPoint {
        attributes: Vec::new(),
        start_time_unix_nano: 0,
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
    let mut dp = Vec::with_capacity(160);
    // field 3: time_unix_nano (fixed64, tag 0x19)
    dp.push(0x19);
    dp.extend_from_slice(&MAGIC_TIMESTAMP.to_le_bytes());
    // field 4: count (fixed64, tag 0x21)
    dp.push(0x21);
    dp.extend_from_slice(&make_hist_count_marker(hist_idx).to_le_bytes());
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
        unit: "s".to_string(),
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
    ts_offset: usize,
    val_offset: usize,
}

#[derive(Clone, Copy)]
struct HistogramWireOffsets {
    count_offset: usize,
    buckets_offset: usize,
}

/// Pre-allocated, zero-heap-churn template for OTLP Protobuf metrics export.
pub struct OtlpProtoTemplate {
    resource_header: Vec<u8>,
    scope_header: Vec<u8>,
    metric0_meta: Vec<u8>,
    sum_trailer: Vec<u8>,
    status_fragments: Vec<PrebakedDpFragment>,
    static_metrics_wire: Vec<u8>,
    static_ts_offsets: Vec<usize>,
    http_offsets: [usize; 8],
    bytes_in_offset: usize,
    bytes_out_offset: usize,
    hist_offsets: [HistogramWireOffsets; 3],
    in_flight_offset: usize,
    ingress_rejected_offset: usize,
    cache_hits_offset: usize,
    config_reloads_offset: usize,
    config_reload_errors_offset: usize,
    active_generation_offset: usize,
    sum_dps_buf: Vec<u8>,
}

impl OtlpProtoTemplate {
    /// Creates a new template pre-populated with metric definitions and static dimension attributes.
    pub fn new(service_name: &str, temporality: OtlpTemporality) -> Self {
        let agg_proto = temporality.as_otlp_proto_int();

        // 1. Pre-bake Resource field inside ResourceMetrics (tag 1: 0x0a)
        let resource = Resource {
            attributes: vec![
                KeyValue::new_string("service.name", service_name),
                KeyValue::new_string("telemetry.sdk.name", "velda-edge"),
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
            name: "velda-edge".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            attributes: Vec::new(),
            dropped_attributes_count: 0,
        };
        let mut scope_encoded = Vec::new();
        scope.encode(&mut scope_encoded).expect("encode scope");
        let mut scope_header = Vec::with_capacity(scope_encoded.len() + 4);
        write_len_field(&mut scope_header, 0x0a, scope_encoded.len());
        scope_header.extend_from_slice(&scope_encoded);

        // 3. Pre-bake Metric 0 metadata prefix (`velda.requests.total` sparse InternalStatus Sum)
        let metric0_stub = Metric {
            name: "velda.requests.total".to_string(),
            description: "Total gateway requests processed by canonical internal outcome"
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

        // 5. Pre-bake `InternalStatus::COUNT` repeated field-1 NumberDataPoint fragments
        let mut status_fragments = Vec::with_capacity(InternalStatus::COUNT);
        let ts_needle = MAGIC_TIMESTAMP.to_le_bytes();
        let mut dp_tmp = Vec::with_capacity(96);

        for (status_idx, &status) in InternalStatus::ALL.iter().enumerate() {
            let dp = NumberDataPoint {
                attributes: vec![KeyValue::new_string("internal_status", status.as_str())],
                start_time_unix_nano: 0,
                time_unix_nano: MAGIC_TIMESTAMP,
                value: Some(number_data_point::Value::AsInt(make_status_marker(
                    status_idx,
                ))),
                flags: 0,
            };
            dp_tmp.clear();
            dp.encode(&mut dp_tmp).expect("encode dp");
            let mut framed = Vec::with_capacity(dp_tmp.len() + 3);
            write_len_field(&mut framed, 0x0a, dp_tmp.len());
            framed.extend_from_slice(&dp_tmp);

            let ts_offset = find_fixed64_offset(&framed, 0x19, ts_needle);
            let val_offset = find_fixed64_offset(
                &framed,
                0x31,
                make_status_marker(status_idx).to_le_bytes(),
            );

            status_fragments.push(PrebakedDpFragment {
                raw: framed.into_boxed_slice(),
                ts_offset,
                val_offset,
            });
        }

        // 6. Pre-bake static metrics (HTTP source x status_class, bytes_in/out, 6 globals, 3 histograms)
        let http_dims = [
            ("gateway", "2xx"),
            ("gateway", "3xx"),
            ("gateway", "4xx"),
            ("gateway", "5xx"),
            ("upstream", "2xx"),
            ("upstream", "3xx"),
            ("upstream", "4xx"),
            ("upstream", "5xx"),
        ];
        let http_dps = http_dims
            .iter()
            .enumerate()
            .map(|(i, &(source, class))| NumberDataPoint {
                attributes: vec![
                    KeyValue::new_string("source", source),
                    KeyValue::new_string("status_class", class),
                ],
                start_time_unix_nano: 0,
                time_unix_nano: MAGIC_TIMESTAMP,
                value: Some(number_data_point::Value::AsInt(make_http_marker(i))),
                flags: 0,
            })
            .collect();

        let static_scope = ScopeMetrics {
            scope: None,
            metrics: vec![
                Metric {
                    name: "velda.http.requests.total".to_string(),
                    description:
                        "Total HTTP requests served partitioned by response source and status class"
                            .to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: http_dps,
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "velda.bytes_in_total".to_string(),
                    description: "Total request payload bytes received from downstream clients"
                        .to_string(),
                    unit: "By".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(0)),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "velda.bytes_out_total".to_string(),
                    description: "Total response payload bytes transmitted to downstream clients"
                        .to_string(),
                    unit: "By".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(1)),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "velda.requests_in_flight".to_string(),
                    description: "Current number of HTTP requests in flight".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: scalar_dp(make_global_marker(2)),
                    })),
                },
                Metric {
                    name: "velda.ingress_rejected_total".to_string(),
                    description: "Total requests terminated by Phase 1 ingress plugins".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(3)),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "velda.cache_hits_total".to_string(),
                    description: "Total Phase 1 HTTP cache hits".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(4)),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "velda.config_reloads_total".to_string(),
                    description: "Total configuration reload cycles performed".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(5)),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "velda.config_reload_errors_total".to_string(),
                    description: "Total failed configuration reload cycles".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Sum(Sum {
                        data_points: scalar_dp(make_global_marker(6)),
                        aggregation_temporality: agg_proto,
                        is_monotonic: true,
                    })),
                },
                Metric {
                    name: "velda.active_generation".to_string(),
                    description: "Active compiled gateway bundle generation".to_string(),
                    unit: "1".to_string(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: scalar_dp(make_global_marker(7)),
                    })),
                },
            ],
            schema_url: String::new(),
        };

        let mut static_metrics_wire = Vec::with_capacity(4 * 1024);
        static_scope
            .encode(&mut static_metrics_wire)
            .expect("encode static metrics");

        let ms_bounds = [0.001, 0.005, 0.01, 0.05, 0.25, 1.0];
        let gw_bounds = [0.0001, 0.0005, 0.001, 0.005, 0.01, 0.05];
        static_metrics_wire.extend_from_slice(&encode_histogram_metric_framed(
            "velda.request_duration_seconds",
            "End-to-end HTTP request duration latency histogram",
            agg_proto,
            0,
            &ms_bounds,
        ));
        static_metrics_wire.extend_from_slice(&encode_histogram_metric_framed(
            "velda.gateway_duration_seconds",
            "Gateway processing overhead duration latency histogram",
            agg_proto,
            1,
            &gw_bounds,
        ));
        static_metrics_wire.extend_from_slice(&encode_histogram_metric_framed(
            "velda.upstream_duration_seconds",
            "Upstream peer response duration latency histogram",
            agg_proto,
            2,
            &ms_bounds,
        ));

        let mut static_ts_offsets = Vec::with_capacity(19);
        let mut i = 0;
        while i + 9 <= static_metrics_wire.len() {
            if static_metrics_wire[i] == 0x19 && static_metrics_wire[i + 1..i + 9] == ts_needle {
                static_ts_offsets.push(i + 1);
                i += 9;
            } else {
                i += 1;
            }
        }
        assert_eq!(static_ts_offsets.len(), 19);

        let mut http_offsets = [0usize; 8];
        for (idx, off) in http_offsets.iter_mut().enumerate() {
            *off = find_fixed64_offset(
                &static_metrics_wire,
                0x31,
                make_http_marker(idx).to_le_bytes(),
            );
        }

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
        let in_flight_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(2).to_le_bytes(),
        );
        let ingress_rejected_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(3).to_le_bytes(),
        );
        let cache_hits_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(4).to_le_bytes(),
        );
        let config_reloads_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(5).to_le_bytes(),
        );
        let config_reload_errors_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(6).to_le_bytes(),
        );
        let active_generation_offset = find_fixed64_offset(
            &static_metrics_wire,
            0x31,
            make_global_marker(7).to_le_bytes(),
        );

        let mut hist_offsets = [HistogramWireOffsets {
            count_offset: 0,
            buckets_offset: 0,
        }; 3];
        for (h_idx, h_off) in hist_offsets.iter_mut().enumerate() {
            h_off.count_offset = find_fixed64_offset(
                &static_metrics_wire,
                0x21,
                make_hist_count_marker(h_idx).to_le_bytes(),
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
            status_fragments,
            static_metrics_wire,
            static_ts_offsets,
            http_offsets,
            bytes_in_offset,
            bytes_out_offset,
            hist_offsets,
            in_flight_offset,
            ingress_rejected_offset,
            cache_hits_offset,
            config_reloads_offset,
            config_reload_errors_offset,
            active_generation_offset,
            sum_dps_buf: Vec::with_capacity(4 * 1024),
        }
    }

    /// Encodes `snapshot` into `buf` with bit-scan filtering on `status_mask`.
    #[inline]
    pub fn update_and_encode(&mut self, snapshot: &MetricsSnapshot, buf: &mut Vec<u8>) {
        let now_nanos = if snapshot.captured_at_nanos > 0 {
            snapshot.captured_at_nanos
        } else {
            aurora_engine::clock::now_unix_nanos()
        };
        let now_bytes = now_nanos.to_le_bytes();
        let gw = &snapshot.gateway;

        // 1. Assemble active Sum NumberDataPoints via bit-scan on status_mask
        self.sum_dps_buf.clear();
        let mut mask = gw.status_mask;
        while mask != 0 {
            let status_idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(frag) = self.status_fragments.get(status_idx) {
                let start = self.sum_dps_buf.len();
                self.sum_dps_buf.extend_from_slice(&frag.raw);
                self.sum_dps_buf[start + frag.ts_offset..start + frag.ts_offset + 8]
                    .copy_from_slice(&now_bytes);
                self.sum_dps_buf[start + frag.val_offset..start + frag.val_offset + 8]
                    .copy_from_slice(&(gw.status_counts[status_idx] as i64).to_le_bytes());
            }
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

        // 2. Patch static metric timestamps, scalar counters, HTTP breakdown, and histograms in place
        let slice = buf.as_mut_slice();
        for &off in &self.static_ts_offsets {
            slice[static_base + off..static_base + off + 8].copy_from_slice(&now_bytes);
        }

        let http_vals = [
            gw.http_gateway_2xx,
            gw.http_gateway_3xx,
            gw.http_gateway_4xx,
            gw.http_gateway_5xx,
            gw.http_upstream_2xx,
            gw.http_upstream_3xx,
            gw.http_upstream_4xx,
            gw.http_upstream_5xx,
        ];
        for (off, val) in self.http_offsets.iter().zip(http_vals) {
            slice[static_base + off..static_base + off + 8]
                .copy_from_slice(&(val as i64).to_le_bytes());
        }

        for &(off, val) in &[
            (self.bytes_in_offset, gw.bytes_in as i64),
            (self.bytes_out_offset, gw.bytes_out as i64),
            (self.in_flight_offset, snapshot.global.requests_in_flight as i64),
            (self.ingress_rejected_offset, snapshot.global.ingress_rejected_total as i64),
            (self.cache_hits_offset, snapshot.global.cache_hits_total as i64),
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
    service_name: &str,
    temporality: OtlpTemporality,
) -> Vec<u8> {
    let mut template = OtlpProtoTemplate::new(service_name, temporality);
    let mut buf = Vec::with_capacity(8 * 1024);
    template.update_and_encode(snapshot, &mut buf);
    buf
}

/// In-place updates an existing [`OtlpProtoTemplate`] and encodes into `buf`.
pub fn format_otlp_metrics_proto_into(
    template: &mut OtlpProtoTemplate,
    snapshot: &MetricsSnapshot,
    buf: &mut Vec<u8>,
) {
    template.update_and_encode(snapshot, buf);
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
                internal_status: InternalStatus::Completed,
                http_status: 200,
                source: ResponseSource::Upstream,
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
                internal_status: InternalStatus::UpstreamTimeout,
                http_status: 504,
                source: ResponseSource::Gateway,
                bytes_in: 10,
                bytes_out: 0,
                request_duration_ns: 5_000_000,
                gateway_duration_ns: 5_000_000,
                upstream_duration_ns: 0,
            },
        );
        store.global().request_enter();
        store.global().config_reload();
        store.global().set_active_generation(11);

        let snapshot = store.snapshot();
        let bytes = format_otlp_metrics_proto(&snapshot, "test-service", OtlpTemporality::Delta);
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
        assert_eq!(off_metrics.len(), 13);
        assert_eq!(off_metrics[0].name, "velda.requests.total");
        assert_eq!(off_metrics[1].name, "velda.http.requests.total");
        assert_eq!(off_metrics[2].name, "velda.bytes_in_total");
        assert_eq!(off_metrics[3].name, "velda.bytes_out_total");
        assert_eq!(off_metrics[4].name, "velda.requests_in_flight");
        assert_eq!(off_metrics[5].name, "velda.ingress_rejected_total");
        assert_eq!(off_metrics[6].name, "velda.cache_hits_total");
        assert_eq!(off_metrics[7].name, "velda.config_reloads_total");
        assert_eq!(off_metrics[8].name, "velda.config_reload_errors_total");
        assert_eq!(off_metrics[9].name, "velda.active_generation");
        assert_eq!(off_metrics[10].name, "velda.request_duration_seconds");
        assert_eq!(off_metrics[11].name, "velda.gateway_duration_seconds");
        assert_eq!(off_metrics[12].name, "velda.upstream_duration_seconds");

        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum(sum)) =
            &off_metrics[0].data
        {
            assert_eq!(sum.aggregation_temporality, 1);
            assert_eq!(sum.data_points.len(), 2);
            assert_eq!(sum.data_points[0].attributes[0].key, "internal_status");
        } else {
            panic!("Expected Sum metric");
        }
        if let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Histogram(hist)) =
            &off_metrics[12].data
        {
            assert_eq!(hist.aggregation_temporality, 1);
            assert_eq!(hist.data_points[0].count, 1);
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
        template.update_and_encode(&snap1, &mut buf);
        let len1 = buf.len();

        let snap2 = store.snapshot();
        template.update_and_encode(&snap2, &mut buf);
        assert_eq!(buf.len(), len1);
    }
}
