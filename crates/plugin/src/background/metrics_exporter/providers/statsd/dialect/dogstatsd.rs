//! Datadog DogStatsD Wire Formatter with Pre-baked Skeletons (`statsd_exporter::dialect::dogstatsd`).
//!
//! ```text
//!   [Initialization: DogStatsdTemplate::new(prefix)]
//!     '-- Pre-bakes metric heads + #tag:val tails for HTTP source/class,
//!         InternalStatus, bytes, 3 latency histograms, and 6 global metrics.
//!
//!   [Runtime: format_with_writer(snapshot, writer)]
//!     '-- Single-pass direct-to-MTU-packet write via StatsdBatchWriter (0 heap allocs)
//! ```

use aurora_engine::lut::InternalStatus;
use aurora_observability::{LatencyHistogramSnapshot, MetricsSnapshot};

use super::StatsdBatchWriter;

#[inline]
fn write_histogram_buckets<F: FnMut(&[u8])>(
    head: &[u8],
    tails: &[Box<[u8]>; 7],
    hist: &LatencyHistogramSnapshot,
    writer: &mut StatsdBatchWriter<'_, F>,
) {
    let disjoint = hist.disjoint_buckets();
    for (tail, &count) in tails.iter().zip(disjoint.iter()) {
        writer.append_metric_u64(head, count, tail);
    }
}

/// Pre-baked DogStatsD Template for high-performance direct-to-packet serialization.
#[derive(Clone)]
pub struct DogStatsdTemplate {
    // 1. Global Metrics Heads
    pub requests_in_flight_head: Box<[u8]>,
    pub ingress_rejected_head: Box<[u8]>,
    pub cache_hits_head: Box<[u8]>,
    pub config_reloads_total_head: Box<[u8]>,
    pub config_reload_errors_head: Box<[u8]>,
    pub active_generation_head: Box<[u8]>,

    // 2. HTTP Source x Status-Class
    pub http_requests_head: Box<[u8]>,
    pub http_tails: [Box<[u8]>; 8],

    // 3. Gateway InternalStatus (sparse bit-scan)
    pub requests_head: Box<[u8]>,
    pub status_tails: Box<[Box<[u8]>]>,

    // 4. Bandwidth
    pub bytes_in_head: Box<[u8]>,
    pub bytes_out_head: Box<[u8]>,

    // 5. 3-Layer Latency Histograms
    pub req_dur_head: Box<[u8]>,
    pub gw_dur_head: Box<[u8]>,
    pub up_dur_head: Box<[u8]>,
    pub ms_bucket_tails: [Box<[u8]>; 7],
    pub us_bucket_tails: [Box<[u8]>; 7],
}

impl DogStatsdTemplate {
    /// Pre-bakes all skeletons with the declared metric prefix.
    pub fn new(prefix: &str) -> Self {
        let pfx = prefix.trim();

        let status_tails = InternalStatus::ALL
            .iter()
            .map(|s| {
                let name = s.as_str();
                format!("|c|#internal_status:{name}\n")
                    .into_bytes()
                    .into_boxed_slice()
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();

        let http_tails = [
            b"|c|#source:gateway,status_class:2xx\n".to_vec().into_boxed_slice(),
            b"|c|#source:gateway,status_class:3xx\n".to_vec().into_boxed_slice(),
            b"|c|#source:gateway,status_class:4xx\n".to_vec().into_boxed_slice(),
            b"|c|#source:gateway,status_class:5xx\n".to_vec().into_boxed_slice(),
            b"|c|#source:upstream,status_class:2xx\n".to_vec().into_boxed_slice(),
            b"|c|#source:upstream,status_class:3xx\n".to_vec().into_boxed_slice(),
            b"|c|#source:upstream,status_class:4xx\n".to_vec().into_boxed_slice(),
            b"|c|#source:upstream,status_class:5xx\n".to_vec().into_boxed_slice(),
        ];

        let ms_suffixes = ["1", "5", "10", "50", "250", "1000", "inf"];
        let us_suffixes = ["100", "500", "1000", "5000", "10000", "50000", "inf"];
        let ms_bucket_tails = ms_suffixes.map(|b| {
            format!("|c|#le:{b}\n")
                .into_bytes()
                .into_boxed_slice()
        });
        let us_bucket_tails = us_suffixes.map(|b| {
            format!("|c|#le:{b}\n")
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

            http_requests_head: format!("{pfx}.http.requests.total:")
                .into_bytes()
                .into_boxed_slice(),
            http_tails,

            requests_head: format!("{pfx}.requests.total:")
                .into_bytes()
                .into_boxed_slice(),
            status_tails,

            bytes_in_head: format!("{pfx}.bytes.in:")
                .into_bytes()
                .into_boxed_slice(),
            bytes_out_head: format!("{pfx}.bytes.out:")
                .into_bytes()
                .into_boxed_slice(),

            req_dur_head: format!("{pfx}.request_duration_ms.bucket:")
                .into_bytes()
                .into_boxed_slice(),
            gw_dur_head: format!("{pfx}.gateway_duration_us.bucket:")
                .into_bytes()
                .into_boxed_slice(),
            up_dur_head: format!("{pfx}.upstream_duration_ms.bucket:")
                .into_bytes()
                .into_boxed_slice(),
            ms_bucket_tails,
            us_bucket_tails,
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

        // 2. HTTP Source x Status-Class Counters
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
        for (val, tail) in http_vals.into_iter().zip(self.http_tails.iter()) {
            writer.append_metric_u64(&self.http_requests_head, val, tail);
        }

        // 3. Gateway InternalStatus Counters (sparse bit-scan)
        let mut mask = gw.status_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(tail) = self.status_tails.get(idx) {
                writer.append_metric_u64(&self.requests_head, gw.status_counts[idx], tail);
            }
        }

        // 4. Bandwidth
        writer.append_metric_u64(&self.bytes_in_head, gw.bytes_in, b"|c\n");
        writer.append_metric_u64(&self.bytes_out_head, gw.bytes_out, b"|c\n");

        // 5. 3-Layer Latency Histograms
        write_histogram_buckets(
            &self.req_dur_head,
            &self.ms_bucket_tails,
            &gw.request_duration,
            writer,
        );
        write_histogram_buckets(
            &self.gw_dur_head,
            &self.us_bucket_tails,
            &gw.gateway_duration,
            writer,
        );
        write_histogram_buckets(
            &self.up_dur_head,
            &self.ms_bucket_tails,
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
    fn test_dogstatsd_format_and_delta() {
        let store = MetricsStore::with_cores(2);
        store.record_request_on_core(
            0,
            &RequestMetricsSample {
                internal_status: InternalStatus::IpBlocked,
                http_status: 403,
                source: ResponseSource::Gateway,
                bytes_in: 64,
                bytes_out: 128,
                request_duration_ns: 400_000,
                gateway_duration_ns: 400_000,
                upstream_duration_ns: 0,
            },
        );
        store.global().ingress_reject();
        store.global().cache_hit();

        let snap1 = store.snapshot();
        let delta = snap1.delta_since(&MetricsSnapshot::zero());

        let tpl = DogStatsdTemplate::new("velda");
        let mut buf = Vec::with_capacity(2048);
        let mut out = String::new();
        let (_pkts, metrics) = tpl.format(&delta, &mut buf, 1432, |pkt| {
            out.push_str(std::str::from_utf8(pkt).unwrap());
        });
        assert!(metrics > 0);
        assert!(out.contains("velda.ingress.rejected:1|c\n"));
        assert!(out.contains("velda.cache.hits:1|c\n"));
        assert!(out.contains("velda.http.requests.total:1|c|#source:gateway,status_class:4xx\n"));
        assert!(out.contains("velda.requests.total:1|c|#internal_status:ip_blocked\n"));
        assert!(out.contains("velda.bytes.in:64|c\n"));
        assert!(out.contains("velda.bytes.out:128|c\n"));
        assert!(out.contains("velda.request_duration_ms.bucket:1|c|#le:1\n"));
        assert!(out.contains("velda.gateway_duration_us.bucket:1|c|#le:500\n"));
        assert!(out.contains("velda.upstream_duration_ms.bucket:0|c|#le:1\n"));
    }
}
