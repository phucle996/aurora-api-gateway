//! Classic Etsy / Graphite StatsD Wire Formatter with Dot-Notation Skeletons (`statsd_exporter::dialect::standard`).
//!
//! ```text
//!   [Initialization: StandardTemplate::new(prefix)]
//!     '-- Pre-bakes dot-path heads for exact HTTP status codes (100..=599 + other) per
//!         ResponseSource, bytes, 3 latency histograms, and 6 global process metrics.
//!
//!   [Runtime: format_with_writer(snapshot, writer)]
//!     '-- Single-pass direct-to-MTU-packet write via StatsdBatchWriter (0 heap allocs)
//! ```

use aurora_observability::{
    HTTP_STATUS_SLOTS, LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource,
    http_status_to_slot, slot_to_http_status,
};

use super::StatsdBatchWriter;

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
    hist: &LatencyHistogramSnapshot,
    writer: &mut StatsdBatchWriter<'_, F>,
) {
    let disjoint = hist.disjoint_buckets();
    for (head, &count) in heads.iter().zip(disjoint.iter()) {
        writer.append_metric_u64(head, count, b"|c\n");
    }
}

/// Pre-baked Standard StatsD Template for dot-notation serialization.
#[derive(Clone)]
pub struct StandardTemplate {
    // 1. Global Metrics Heads
    pub requests_in_flight_head: Box<[u8]>,
    pub ingress_rejected_head: Box<[u8]>,
    pub cache_hits_head: Box<[u8]>,
    pub config_reloads_total_head: Box<[u8]>,
    pub config_reload_errors_head: Box<[u8]>,
    pub active_generation_head: Box<[u8]>,

    // 2. Exact HTTP Status Heads per ResponseSource (sparse bit-scan)
    pub gw_http_heads: Box<[Box<[u8]>]>,
    pub up_http_heads: Box<[Box<[u8]>]>,

    // 3. Bandwidth Heads
    pub bytes_in_head: Box<[u8]>,
    pub bytes_out_head: Box<[u8]>,

    // 5. 3-Layer Latency Histogram Heads
    pub req_dur_heads: [Box<[u8]>; 7],
    pub gw_dur_heads: [Box<[u8]>; 7],
    pub up_dur_heads: [Box<[u8]>; 7],
}

impl StandardTemplate {
    /// Pre-bakes all skeletons with the declared metric prefix.
    pub fn new(prefix: &str) -> Self {
        let pfx = prefix.trim();

        let gw_http_heads = build_http_heads(pfx, ResponseSource::Gateway);
        let up_http_heads = build_http_heads(pfx, ResponseSource::Upstream);

        let ms_suffixes = ["1", "5", "10", "50", "250", "1000", "inf"];
        let us_suffixes = ["100", "500", "1000", "5000", "10000", "50000", "inf"];

        let req_dur_heads = ms_suffixes.map(|b| {
            format!("{pfx}.request_duration_ms.{b}:")
                .into_bytes()
                .into_boxed_slice()
        });
        let gw_dur_heads = us_suffixes.map(|b| {
            format!("{pfx}.gateway_duration_us.{b}:")
                .into_bytes()
                .into_boxed_slice()
        });
        let up_dur_heads = ms_suffixes.map(|b| {
            format!("{pfx}.upstream_duration_ms.{b}:")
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
            req_dur_heads,
            gw_dur_heads,
            up_dur_heads,
        }
    }

    /// Formats all metrics from a [`MetricsSnapshot`] directly into the batch writer.
    #[inline(always)]
    pub fn format_with_writer<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        writer: &mut StatsdBatchWriter<'_, F>,
    ) {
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

        // 3. Bandwidth
        writer.append_metric_u64(&self.bytes_in_head, gw.bytes_in, b"|c\n");
        writer.append_metric_u64(&self.bytes_out_head, gw.bytes_out, b"|c\n");

        // 5. 3-Layer Latency Histograms
        write_histogram_buckets(&self.req_dur_heads, &gw.request_duration, writer);
        write_histogram_buckets(&self.gw_dur_heads, &gw.gateway_duration, writer);
        write_histogram_buckets(&self.up_dur_heads, &gw.upstream_duration, writer);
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
                bytes_in: 120,
                bytes_out: 240,
                request_duration_ns: 1_000_000,
                gateway_duration_ns: 200_000,
                upstream_duration_ns: 800_000,
            },
        );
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
        assert!(out.contains("aurora.config.active_generation:5|g\n"));
        assert!(out.contains("aurora.http.requests.upstream.200:1|c\n"));
        assert!(!out.contains("aurora.requests.completed"));
        assert!(!out.contains("2xx"));
        assert!(out.contains("aurora.bytes.in:120|c\n"));
        assert!(out.contains("aurora.bytes.out:240|c\n"));
        assert!(out.contains("aurora.request_duration_ms.1:1|c\n"));
        assert!(out.contains("aurora.gateway_duration_us.500:1|c\n"));
        assert!(out.contains("aurora.upstream_duration_ms.1:1|c\n"));
    }
}
