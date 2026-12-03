//! Classic Etsy / Graphite StatsD Wire Formatter with Dot-Notation Skeletons (`statsd_exporter::dialect::standard`).
//!
//! ```text
//!   [Initialization: StandardTemplate::new(prefix)]
//!     '-- Pre-bakes dot-path heads for exact HTTP status codes (100..=599 + other) per
//!         ResponseSource, bytes, compression savings, upstream retries, 3 latency histograms, and 7 globals.
//!
//!   [Runtime: format_with_writer(snapshot, writer)]
//!     |-- !has_delta_activity(snapshot) --> #[cold] format_idle_gauges (2 gauges only, skips 33 zero counters)
//!     '-- active delta --> Single-pass direct-to-MTU-packet write via StatsdBatchWriter (0 extra branches)
//! ```

use aurora_observability::{
    HTTP_STATUS_SLOTS, LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource,
    http_status_to_slot, slot_to_http_status,
};

use super::{StatsdBatchWriter, has_delta_activity};

fn build_http_heads(pfx: &str, source: ResponseSource) -> Box<[Box<[u8]>]> {
    let source_str = source.as_str();
    (0..HTTP_STATUS_SLOTS)
        .map(|slot| {
            let code = slot_to_http_status(slot);
            if code > 0 {
                format!("{pfx}.http.requests.{source_str}.{code}:")
            } else {
                format!("{pfx}.http.requests.{source_str}.other:")
            }
            .into_bytes()
            .into_boxed_slice()
        })
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[inline]
fn write_histogram_buckets<F: FnMut(&[u8])>(
    heads: &[Box<[u8]>; 7],
    sum_head: &[u8],
    hist: &LatencyHistogramSnapshot,
    writer: &mut StatsdBatchWriter<'_, F>,
) {
    let disjoint = hist.disjoint_buckets();
    for (head, &count) in heads.iter().zip(disjoint.iter()) {
        writer.append_metric_u64(head, count, b"|c\n");
    }
    writer.append_metric_u128(sum_head, hist.sum_ns, b"|c\n");
}

/// Pre-baked Standard StatsD Template for dot-notation serialization.
#[derive(Clone)]
pub struct StandardTemplate {
    // 1. Global Metrics Heads
    pub requests_in_flight_head: Box<[u8]>,
    pub ingress_rejected_head: Box<[u8]>,
    pub cache_hits_head: Box<[u8]>,
    pub ffi_errors_head: Box<[u8]>,
    pub config_reloads_total_head: Box<[u8]>,
    pub config_reload_errors_head: Box<[u8]>,
    pub active_generation_head: Box<[u8]>,

    // 2. Exact HTTP Status Heads per ResponseSource (sparse bit-scan)
    pub gw_http_heads: Box<[Box<[u8]>]>,
    pub up_http_heads: Box<[Box<[u8]>]>,

    // 3. Bandwidth, compression savings & upstream retries Heads
    pub bytes_in_head: Box<[u8]>,
    pub bytes_out_head: Box<[u8]>,
    pub compression_bytes_saved_head: Box<[u8]>,
    pub upstream_retries_head: Box<[u8]>,

    // 5. 3-Layer Latency Histogram Heads (nanoseconds)
    pub req_dur_heads: [Box<[u8]>; 7],
    pub gw_dur_heads: [Box<[u8]>; 7],
    pub up_dur_heads: [Box<[u8]>; 7],
    pub req_dur_sum_head: Box<[u8]>,
    pub gw_dur_sum_head: Box<[u8]>,
    pub up_dur_sum_head: Box<[u8]>,
}

impl StandardTemplate {
    /// Pre-bakes all skeletons with the declared metric prefix.
    pub fn new(prefix: &str) -> Self {
        let pfx = prefix.trim();

        let gw_http_heads = build_http_heads(pfx, ResponseSource::Gateway);
        let up_http_heads = build_http_heads(pfx, ResponseSource::Upstream);

        let ns_ms_suffixes = [
            "1000000",
            "5000000",
            "10000000",
            "50000000",
            "250000000",
            "1000000000",
            "inf",
        ];
        let ns_gw_suffixes = [
            "100000",
            "500000",
            "1000000",
            "5000000",
            "10000000",
            "50000000",
            "inf",
        ];

        let req_dur_heads = ns_ms_suffixes.map(|b| {
            format!("{pfx}.request_duration_ns.{b}:")
                .into_bytes()
                .into_boxed_slice()
        });
        let gw_dur_heads = ns_gw_suffixes.map(|b| {
            format!("{pfx}.gateway_duration_ns.{b}:")
                .into_bytes()
                .into_boxed_slice()
        });
        let up_dur_heads = ns_ms_suffixes.map(|b| {
            format!("{pfx}.upstream_duration_ns.{b}:")
                .into_bytes()
                .into_boxed_slice()
        });

        Self {
            requests_in_flight_head: format!("{pfx}.requests.in_flight:")
                .into_bytes()
                .into_boxed_slice(),
            ingress_rejected_head: format!("{pfx}.ingress.rejected:")
                .into_bytes()
                .into_boxed_slice(),
            cache_hits_head: format!("{pfx}.cache.hits:")
                .into_bytes()
                .into_boxed_slice(),
            ffi_errors_head: format!("{pfx}.ffi.errors:")
                .into_bytes()
                .into_boxed_slice(),
            config_reloads_total_head: format!("{pfx}.config.reloads.total:")
                .into_bytes()
                .into_boxed_slice(),
            config_reload_errors_head: format!("{pfx}.config.reloads.errors:")
                .into_bytes()
                .into_boxed_slice(),
            active_generation_head: format!("{pfx}.config.active_generation:")
                .into_bytes()
                .into_boxed_slice(),

            gw_http_heads,
            up_http_heads,
            bytes_in_head: format!("{pfx}.bytes.in:")
                .into_bytes()
                .into_boxed_slice(),
            bytes_out_head: format!("{pfx}.bytes.out:")
                .into_bytes()
                .into_boxed_slice(),
            compression_bytes_saved_head: format!("{pfx}.compression.bytes_saved:")
                .into_bytes()
                .into_boxed_slice(),
            upstream_retries_head: format!("{pfx}.upstream.retries:")
                .into_bytes()
                .into_boxed_slice(),
            req_dur_heads,
            gw_dur_heads,
            up_dur_heads,
            req_dur_sum_head: format!("{pfx}.request_duration_ns.sum:")
                .into_bytes()
                .into_boxed_slice(),
            gw_dur_sum_head: format!("{pfx}.gateway_duration_ns.sum:")
                .into_bytes()
                .into_boxed_slice(),
            up_dur_sum_head: format!("{pfx}.upstream_duration_ns.sum:")
                .into_bytes()
                .into_boxed_slice(),
        }
    }

    /// Emits only instantaneous gauges on idle zero-delta ticks so active traffic formatting stays branchless.
    #[cold]
    #[inline(never)]
    fn format_idle_gauges<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        writer: &mut StatsdBatchWriter<'_, F>,
    ) {
        writer.append_metric_u64(
            &self.requests_in_flight_head,
            snapshot.global.requests_in_flight,
            b"|g\n",
        );
        writer.append_metric_u64(
            &self.active_generation_head,
            snapshot.global.active_generation,
            b"|g\n",
        );
    }

    /// Formats all metrics from a [`MetricsSnapshot`] directly into the batch writer.
    #[inline(always)]
    pub fn format_with_writer<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        writer: &mut StatsdBatchWriter<'_, F>,
    ) {
        if !has_delta_activity(snapshot) {
            self.format_idle_gauges(snapshot, writer);
            return;
        }

        let gw = &snapshot.gateway;

        // 1. Global Metrics
        writer.append_metric_u64(
            &self.requests_in_flight_head,
            snapshot.global.requests_in_flight,
            b"|g\n",
        );
        writer.append_metric_u64(
            &self.ingress_rejected_head,
            snapshot.global.ingress_rejected_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            &self.cache_hits_head,
            snapshot.global.cache_hits_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            &self.ffi_errors_head,
            snapshot.global.ffi_errors_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            &self.config_reloads_total_head,
            snapshot.global.config_reloads_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            &self.config_reload_errors_head,
            snapshot.global.config_reload_errors,
            b"|c\n",
        );
        writer.append_metric_u64(
            &self.active_generation_head,
            snapshot.global.active_generation,
            b"|g\n",
        );

        // 2. Exact HTTP Status Counters (sparse bit-scan per ResponseSource)
        gw.for_each_status(ResponseSource::Gateway, |code, count| {
            if let Some(head) = self.gw_http_heads.get(http_status_to_slot(code)) {
                writer.append_metric_u64(head, count, b"|c\n");
            }
        });
        gw.for_each_status(ResponseSource::Upstream, |code, count| {
            if let Some(head) = self.up_http_heads.get(http_status_to_slot(code)) {
                writer.append_metric_u64(head, count, b"|c\n");
            }
        });

        // 3. Bandwidth, compression savings & upstream retries
        writer.append_metric_u64(&self.bytes_in_head, gw.bytes_in, b"|c\n");
        writer.append_metric_u64(&self.bytes_out_head, gw.bytes_out, b"|c\n");
        writer.append_metric_u64(
            &self.compression_bytes_saved_head,
            gw.compression_bytes_saved,
            b"|c\n",
        );
        writer.append_metric_u64(&self.upstream_retries_head, gw.upstream_retries, b"|c\n");

        // 5. 3-Layer Latency Histograms
        write_histogram_buckets(
            &self.req_dur_heads,
            &self.req_dur_sum_head,
            &gw.request_duration,
            writer,
        );
        write_histogram_buckets(
            &self.gw_dur_heads,
            &self.gw_dur_sum_head,
            &gw.gateway_duration,
            writer,
        );
        write_histogram_buckets(
            &self.up_dur_heads,
            &self.up_dur_sum_head,
            &gw.upstream_duration,
            writer,
        );
    }

    /// Serializes snapshot directly into MTU packets with callback.
    pub fn format<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        packet_buf: &mut Vec<u8>,
        max_packet_size: usize,
        on_packet: F,
    ) -> (usize, usize) {
        let mut writer = StatsdBatchWriter::new(packet_buf, max_packet_size, on_packet);
        self.format_with_writer(snapshot, &mut writer);
        writer.flush();
        (writer.packets_emitted(), writer.metrics_emitted())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};

    #[test]
    fn test_standard_statsd_format_and_delta() {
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
        store.slot_on_core(0).compression_bytes_saved(512);
        store.slot_on_core(1).ffi_error();
        store.global().request_enter();
        store.global().set_active_generation(5);

        let snap1 = store.snapshot();
        let delta = snap1.delta_since(&MetricsSnapshot::zero());

        let tpl = StandardTemplate::new("aurora");
        let mut buf = Vec::with_capacity(2048);
        let mut out = String::new();
        let (_pkts, metrics) = tpl.format(&delta, &mut buf, 1432, |pkt| {
            out.push_str(std::str::from_utf8(pkt).unwrap());
        });
        assert!(metrics > 0);
        assert!(out.contains("aurora.requests.in_flight:1|g\n"));
        assert!(out.contains("aurora.ffi.errors:1|c\n"));
        assert!(out.contains("aurora.config.active_generation:5|g\n"));
        assert!(out.contains("aurora.http.requests.upstream.200:1|c\n"));
        assert!(!out.contains("aurora.requests.completed"));
        assert!(!out.contains("2xx"));
        assert!(out.contains("aurora.bytes.in:120|c\n"));
        assert!(out.contains("aurora.bytes.out:240|c\n"));
        assert!(out.contains("aurora.compression.bytes_saved:512|c\n"));
        assert!(out.contains("aurora.upstream.retries:2|c\n"));
        assert!(out.contains("aurora.request_duration_ns.1000000:1|c\n"));
        assert!(out.contains("aurora.request_duration_ns.sum:1000000|c\n"));
        assert!(out.contains("aurora.gateway_duration_ns.500000:1|c\n"));
        assert!(out.contains("aurora.gateway_duration_ns.sum:200000|c\n"));
        assert!(out.contains("aurora.upstream_duration_ns.1000000:1|c\n"));
        assert!(out.contains("aurora.upstream_duration_ns.sum:800000|c\n"));
    }

    #[test]
    fn test_standard_statsd_idle_cold_path_emits_only_gauges() {
        let mut snap = MetricsSnapshot::zero();
        snap.global.requests_in_flight = 3;
        snap.global.active_generation = 7;

        let tpl = StandardTemplate::new("aurora");
        let mut buf = Vec::with_capacity(256);
        let mut out = String::new();
        let (pkts, metrics) = tpl.format(&snap, &mut buf, 1432, |pkt| {
            out.push_str(std::str::from_utf8(pkt).unwrap());
        });

        assert_eq!(pkts, 1);
        assert_eq!(metrics, 2);
        assert_eq!(
            out,
            "aurora.requests.in_flight:3|g\naurora.config.active_generation:7|g\n"
        );
    }

    #[test]
    fn test_standard_statsd_single_global_counter_activates_full_emit() {
        let mut snap = MetricsSnapshot::zero();
        snap.global.ffi_errors_total = 1;

        let tpl = StandardTemplate::new("aurora");
        let mut buf = Vec::with_capacity(2048);
        let mut out = String::new();
        let (_pkts, metrics) = tpl.format(&snap, &mut buf, 1432, |pkt| {
            out.push_str(std::str::from_utf8(pkt).unwrap());
        });

        assert_eq!(metrics, 35);
        assert!(out.contains("aurora.ffi.errors:1|c\n"));
        assert!(out.contains("aurora.bytes.in:0|c\n"));
    }
}
