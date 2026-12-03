use aurora_observability::{
    HTTP_STATUS_SLOTS, LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource,
    http_status_to_slot, slot_to_http_status,
};
use prost::Message;

use super::model::{
    Gauge, InstrumentationScope, KeyValue, Metric, NumberDataPoint, Resource, ScopeMetrics, Sum,
    metric, number_data_point,
};
use crate::background::metrics_exporter::config::OtlpTemporality;
use crate::background::wire::{varint_len, write_varint};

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
    dp.push(0x11);
    dp.extend_from_slice(&MAGIC_START_TIMESTAMP.to_le_bytes());
    dp.push(0x19);
    dp.extend_from_slice(&MAGIC_TIMESTAMP.to_le_bytes());
    dp.push(0x21);
    dp.extend_from_slice(&make_hist_count_marker(hist_idx).to_le_bytes());
    dp.push(0x29);
    dp.extend_from_slice(&make_hist_sum_marker(hist_idx).to_le_bytes());
    dp.push(0x32);
    dp.push(56);
    for b in 0..7 {
        dp.extend_from_slice(&make_hist_bucket_marker(hist_idx, b).to_le_bytes());
    }
    dp.push(0x3a);
    dp.push(48);
    for &bound in explicit_bounds {
        dp.extend_from_slice(&bound.to_le_bytes());
    }

    let mut hist_msg = Vec::with_capacity(dp.len() + 8);
    write_len_field(&mut hist_msg, 0x0a, dp.len());
    hist_msg.extend_from_slice(&dp);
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
    write_len_field(&mut metric_bytes, 0x4a, hist_msg.len());
    metric_bytes.extend_from_slice(&hist_msg);

    let mut framed = Vec::with_capacity(metric_bytes.len() + 4);
    write_len_field(&mut framed, 0x12, metric_bytes.len());
    framed.extend_from_slice(&metric_bytes);
    framed
}

#[derive(Clone, Copy)]
struct DpFrag {
    off: u32,
    len: u16,
    start_ts_off: u8,
    ts_off: u8,
    val_off: u8,
}

#[derive(Clone, Copy)]
struct HistogramWireOffsets {
    count_offset: usize,
    sum_offset: usize,
    buckets_offset: usize,
}

fn prebake_source_fragments(
    source: ResponseSource,
    slab: &mut Vec<u8>,
) -> Box<[DpFrag; HTTP_STATUS_SLOTS]> {
    let start_ts_needle = MAGIC_START_TIMESTAMP.to_le_bytes();
    let ts_needle = MAGIC_TIMESTAMP.to_le_bytes();
    let mut dp_tmp = Vec::with_capacity(128);
    let mut framed = Vec::with_capacity(128);
    let source_str = source.as_str();
    let mut frags = vec![
        DpFrag {
            off: 0,
            len: 0,
            start_ts_off: 0,
            ts_off: 0,
            val_off: 0,
        };
        HTTP_STATUS_SLOTS
    ]
    .into_boxed_slice();

    for (slot, dst) in frags.iter_mut().enumerate() {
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
        framed.clear();
        write_len_field(&mut framed, 0x0a, dp_tmp.len());
        framed.extend_from_slice(&dp_tmp);

        let start_ts_off = find_fixed64_offset(&framed, 0x11, start_ts_needle) as u8;
        let ts_off = find_fixed64_offset(&framed, 0x19, ts_needle) as u8;
        let val_off = find_fixed64_offset(&framed, 0x31, marker.to_le_bytes()) as u8;

        let off = slab.len() as u32;
        let len = framed.len() as u16;
        slab.extend_from_slice(&framed);
        *dst = DpFrag {
            off,
            len,
            start_ts_off,
            ts_off,
            val_off,
        };
    }

    // SAFETY: `frags` was allocated with exact length `HTTP_STATUS_SLOTS`.
    unsafe {
        let ptr = Box::into_raw(frags) as *mut [DpFrag; HTTP_STATUS_SLOTS];
        Box::from_raw(ptr)
    }
}

fn scalar_sum_metric(name: &str, description: &str, unit: &str, idx: usize, agg_proto: i32) -> Metric {
    Metric {
        name: name.to_string(),
        description: description.to_string(),
        unit: unit.to_string(),
        data: Some(metric::Data::Sum(Sum {
            data_points: scalar_dp(make_global_marker(idx), true),
            aggregation_temporality: agg_proto,
            is_monotonic: true,
        })),
    }
}

fn scalar_gauge_metric(name: &str, description: &str, idx: usize) -> Metric {
    Metric {
        name: name.to_string(),
        description: description.to_string(),
        unit: "1".to_string(),
        data: Some(metric::Data::Gauge(Gauge {
            data_points: scalar_dp(make_global_marker(idx), false),
        })),
    }
}

pub(in crate::background::metrics_exporter) struct OtlpProtoTemplate {
    resource_header: Box<[u8]>,
    scope_header: Box<[u8]>,
    metric0_meta: Box<[u8]>,
    sum_trailer: Box<[u8]>,
    dp_slab: Box<[u8]>,
    gateway_frags: Box<[DpFrag; HTTP_STATUS_SLOTS]>,
    upstream_frags: Box<[DpFrag; HTTP_STATUS_SLOTS]>,
    static_metrics_wire: Box<[u8]>,
    static_start_ts_offsets: [usize; 12],
    static_ts_offsets: [usize; 14],
    global_offsets: [usize; 11],
    hist_offsets: [HistogramWireOffsets; 3],
    sum_dps_buf: Vec<u8>,
}

impl OtlpProtoTemplate {
    pub(in crate::background::metrics_exporter) fn new(
        service_name: &str,
        temporality: OtlpTemporality,
    ) -> Self {
        let agg_proto = temporality.as_otlp_proto_int();
        let ts_needle = MAGIC_TIMESTAMP.to_le_bytes();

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

        let empty_sum = Sum {
            data_points: Vec::new(),
            aggregation_temporality: agg_proto,
            is_monotonic: true,
        };
        let mut sum_trailer = Vec::new();
        empty_sum.encode(&mut sum_trailer).expect("encode sum meta");

        let mut dp_slab = Vec::with_capacity(64 * 1024);
        let gateway_frags = prebake_source_fragments(ResponseSource::Gateway, &mut dp_slab);
        let upstream_frags = prebake_source_fragments(ResponseSource::Upstream, &mut dp_slab);

        let static_scope = ScopeMetrics {
            scope: None,
            metrics: vec![
                scalar_sum_metric(
                    "aurora.bytes_in_total",
                    "Total request payload bytes received from downstream clients",
                    "By",
                    0,
                    agg_proto,
                ),
                scalar_sum_metric(
                    "aurora.bytes_out_total",
                    "Total response payload bytes transmitted to downstream clients",
                    "By",
                    1,
                    agg_proto,
                ),
                scalar_sum_metric(
                    "aurora.compression_bytes_saved_total",
                    "Total response payload bytes saved by egress compression",
                    "By",
                    2,
                    agg_proto,
                ),
                scalar_sum_metric(
                    "aurora.upstream_retries_total",
                    "Total upstream peer retry attempts across completed requests",
                    "1",
                    3,
                    agg_proto,
                ),
                scalar_gauge_metric(
                    "aurora.requests_in_flight",
                    "Current number of HTTP requests in flight",
                    4,
                ),
                scalar_sum_metric(
                    "aurora.ingress_rejected_total",
                    "Total requests terminated by Phase 1 ingress plugins",
                    "1",
                    5,
                    agg_proto,
                ),
                scalar_sum_metric(
                    "aurora.cache_hits_total",
                    "Total Phase 1 HTTP cache hits",
                    "1",
                    6,
                    agg_proto,
                ),
                scalar_sum_metric(
                    "aurora.ffi_errors_total",
                    "Total FFI boundary errors and caught panics",
                    "1",
                    7,
                    agg_proto,
                ),
                scalar_sum_metric(
                    "aurora.config_reloads_total",
                    "Total configuration reload cycles performed",
                    "1",
                    8,
                    agg_proto,
                ),
                scalar_sum_metric(
                    "aurora.config_reload_errors_total",
                    "Total failed configuration reload cycles",
                    "1",
                    9,
                    agg_proto,
                ),
                scalar_gauge_metric(
                    "aurora.active_generation",
                    "Active compiled gateway bundle generation",
                    10,
                ),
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
        let mut static_start_ts_offsets = [0usize; 12];
        let mut start_count = 0usize;
        let mut i = 0usize;
        while i + 9 <= static_metrics_wire.len() {
            if static_metrics_wire[i] == 0x11 && static_metrics_wire[i + 1..i + 9] == start_ts_needle
            {
                static_start_ts_offsets[start_count] = i + 1;
                start_count += 1;
                i += 9;
            } else {
                i += 1;
            }
        }
        assert_eq!(start_count, 12);

        let mut static_ts_offsets = [0usize; 14];
        let mut ts_count = 0usize;
        i = 0;
        while i + 9 <= static_metrics_wire.len() {
            if static_metrics_wire[i] == 0x19 && static_metrics_wire[i + 1..i + 9] == ts_needle {
                static_ts_offsets[ts_count] = i + 1;
                ts_count += 1;
                i += 9;
            } else {
                i += 1;
            }
        }
        assert_eq!(ts_count, 14);

        let global_offsets = core::array::from_fn(|idx| {
            find_fixed64_offset(
                &static_metrics_wire,
                0x31,
                make_global_marker(idx).to_le_bytes(),
            )
        });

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
            resource_header: resource_header.into_boxed_slice(),
            scope_header: scope_header.into_boxed_slice(),
            metric0_meta: metric0_meta.into_boxed_slice(),
            sum_trailer: sum_trailer.into_boxed_slice(),
            dp_slab: dp_slab.into_boxed_slice(),
            gateway_frags,
            upstream_frags,
            static_metrics_wire: static_metrics_wire.into_boxed_slice(),
            static_start_ts_offsets,
            static_ts_offsets,
            global_offsets,
            hist_offsets,
            sum_dps_buf: Vec::with_capacity(4 * 1024),
        }
    }

    #[inline]
    pub(in crate::background::metrics_exporter) fn update_and_encode(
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

        self.sum_dps_buf.clear();
        for (source, frags) in [
            (ResponseSource::Gateway, &*self.gateway_frags),
            (ResponseSource::Upstream, &*self.upstream_frags),
        ] {
            gw.for_each_status(source, |code, count| {
                if let Some(&frag) = frags.get(http_status_to_slot(code)) {
                    let start = self.sum_dps_buf.len();
                    let raw_start = frag.off as usize;
                    let raw = &self.dp_slab[raw_start..raw_start + frag.len as usize];
                    self.sum_dps_buf.extend_from_slice(raw);
                    let s_off = start + frag.start_ts_off as usize;
                    let t_off = start + frag.ts_off as usize;
                    let v_off = start + frag.val_off as usize;
                    self.sum_dps_buf[s_off..s_off + 8].copy_from_slice(&start_bytes);
                    self.sum_dps_buf[t_off..t_off + 8].copy_from_slice(&now_bytes);
                    self.sum_dps_buf[v_off..v_off + 8].copy_from_slice(&(count as i64).to_le_bytes());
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

        let slice = buf.as_mut_slice();
        for &off in &self.static_start_ts_offsets {
            slice[static_base + off..static_base + off + 8].copy_from_slice(&start_bytes);
        }
        for &off in &self.static_ts_offsets {
            slice[static_base + off..static_base + off + 8].copy_from_slice(&now_bytes);
        }

        let vals: [i64; 11] = [
            gw.bytes_in as i64,
            gw.bytes_out as i64,
            gw.compression_bytes_saved as i64,
            gw.upstream_retries as i64,
            snapshot.global.requests_in_flight as i64,
            snapshot.global.ingress_rejected_total as i64,
            snapshot.global.cache_hits_total as i64,
            snapshot.global.ffi_errors_total as i64,
            snapshot.global.config_reloads_total as i64,
            snapshot.global.config_reload_errors as i64,
            snapshot.global.active_generation as i64,
        ];
        for (&off, val) in self.global_offsets.iter().zip(vals) {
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

#[cfg(test)]
mod tests {
    use super::super::model::{ExportMetricsServiceRequest, any_value};
    use super::*;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};

    #[test]
    fn format_proto() {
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
        let mut template = OtlpProtoTemplate::new("test-service", OtlpTemporality::Delta);
        let mut bytes = Vec::with_capacity(8 * 1024);
        template.update_and_encode(&snapshot, start_ns, &mut bytes);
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
            Some(any_value::Value::String("test-service".to_string()))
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
}
