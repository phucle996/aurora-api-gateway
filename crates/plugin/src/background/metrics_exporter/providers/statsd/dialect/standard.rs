use std::fmt::Write as _;

use aurora_observability::{
    LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource, http_status_to_slot,
    slot_to_http_status,
};

use super::{
    CommonHeads, HttpStatusSpans, NS_GW_SUFFIXES, NS_MS_SUFFIXES, SlabSpan, StatsdBatchWriter,
    build_status_span_table, has_delta_activity, push_slab_bytes, write_status_code_suffix,
};

pub(in crate::background::metrics_exporter) struct StandardTemplate {
    common: CommonHeads,
    gw_http_heads: HttpStatusSpans,
    up_http_heads: HttpStatusSpans,
    req_dur_heads: [SlabSpan; 7],
    gw_dur_heads: [SlabSpan; 7],
    up_dur_heads: [SlabSpan; 7],
}

impl StandardTemplate {
    pub(in crate::background::metrics_exporter) fn new(prefix: &str) -> Self {
        let pfx = prefix.trim();
        let mut slab = Vec::with_capacity(40 * 1024);
        let mut common = CommonHeads::new(pfx, &mut slab);

        let gw_http_heads = build_status_span_table(&mut slab, |slot, buf| {
            let _ = write!(buf, "{pfx}.http.requests.{}.", ResponseSource::Gateway.as_str());
            write_status_code_suffix(buf, slot_to_http_status(slot));
            buf.push(':');
        });
        let up_http_heads = build_status_span_table(&mut slab, |slot, buf| {
            let _ = write!(buf, "{pfx}.http.requests.{}.", ResponseSource::Upstream.as_str());
            write_status_code_suffix(buf, slot_to_http_status(slot));
            buf.push(':');
        });

        let mut head_tmp = String::with_capacity(48);
        let req_dur_heads = NS_MS_SUFFIXES.map(|b| {
            head_tmp.clear();
            let _ = write!(head_tmp, "{pfx}.request_duration_ns.{b}:");
            push_slab_bytes(&mut slab, head_tmp.as_bytes())
        });
        let gw_dur_heads = NS_GW_SUFFIXES.map(|b| {
            head_tmp.clear();
            let _ = write!(head_tmp, "{pfx}.gateway_duration_ns.{b}:");
            push_slab_bytes(&mut slab, head_tmp.as_bytes())
        });
        let up_dur_heads = NS_MS_SUFFIXES.map(|b| {
            head_tmp.clear();
            let _ = write!(head_tmp, "{pfx}.upstream_duration_ns.{b}:");
            push_slab_bytes(&mut slab, head_tmp.as_bytes())
        });

        common.slab = slab.into_boxed_slice();

        Self {
            common,
            gw_http_heads,
            up_http_heads,
            req_dur_heads,
            gw_dur_heads,
            up_dur_heads,
        }
    }

    #[inline(always)]
    pub(super) fn format_with_writer<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        writer: &mut StatsdBatchWriter<'_, F>,
    ) {
        if !has_delta_activity(snapshot) {
            self.common.emit_idle_gauges(snapshot, writer);
            return;
        }

        let slab = &self.common.slab;
        let gw = &snapshot.gateway;
        self.common.emit_global_and_gateway_scalars(snapshot, writer);

        gw.for_each_status(ResponseSource::Gateway, |code, count| {
            if let Some(&head) = self.gw_http_heads.get(http_status_to_slot(code)) {
                writer.append_metric_u64(head.slice(slab), count, b"|c\n");
            }
        });
        gw.for_each_status(ResponseSource::Upstream, |code, count| {
            if let Some(&head) = self.up_http_heads.get(http_status_to_slot(code)) {
                writer.append_metric_u64(head.slice(slab), count, b"|c\n");
            }
        });

        write_histogram_buckets(
            slab,
            &self.req_dur_heads,
            self.common.req_dur_sum,
            &gw.request_duration,
            writer,
        );
        write_histogram_buckets(
            slab,
            &self.gw_dur_heads,
            self.common.gw_dur_sum,
            &gw.gateway_duration,
            writer,
        );
        write_histogram_buckets(
            slab,
            &self.up_dur_heads,
            self.common.up_dur_sum,
            &gw.upstream_duration,
            writer,
        );
    }

    #[cfg(test)]
    pub(super) fn format<F: FnMut(&[u8])>(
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

#[inline]
fn write_histogram_buckets<F: FnMut(&[u8])>(
    slab: &[u8],
    heads: &[SlabSpan; 7],
    sum_head: SlabSpan,
    hist: &LatencyHistogramSnapshot,
    writer: &mut StatsdBatchWriter<'_, F>,
) {
    let disjoint = hist.disjoint_buckets();
    for (&head, &count) in heads.iter().zip(disjoint.iter()) {
        writer.append_metric_u64(head.slice(slab), count, b"|c\n");
    }
    writer.append_metric_u128(sum_head.slice(slab), hist.sum_ns, b"|c\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_observability::{MetricsStore, RequestMetricsSample, ResponseSource};

    #[test]
    fn format_delta() {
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
}
