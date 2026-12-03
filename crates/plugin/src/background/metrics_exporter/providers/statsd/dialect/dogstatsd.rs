use std::fmt::Write as _;

use aurora_observability::{
    LatencyHistogramSnapshot, MetricsSnapshot, ResponseSource, http_status_to_slot,
    slot_to_http_status,
};

use super::{
    CommonHeads, HttpStatusSpans, NS_GW_SUFFIXES, NS_MS_SUFFIXES, SlabSpan, StatsdBatchWriter,
    build_status_span_table, has_delta_activity, push_prefixed_head, push_slab_bytes,
    write_status_code_suffix,
};

pub(in crate::background::metrics_exporter) struct DogStatsdTemplate {
    common: CommonHeads,
    http_requests_head: SlabSpan,
    gw_http_tails: HttpStatusSpans,
    up_http_tails: HttpStatusSpans,
    req_dur_head: SlabSpan,
    gw_dur_head: SlabSpan,
    up_dur_head: SlabSpan,
    ms_bucket_tails: [SlabSpan; 7],
    us_bucket_tails: [SlabSpan; 7],
}

impl DogStatsdTemplate {
    pub(in crate::background::metrics_exporter) fn new(prefix: &str) -> Self {
        let pfx = prefix.trim();
        let mut slab = Vec::with_capacity(32 * 1024);
        let mut common = CommonHeads::new(pfx, &mut slab);

        let gw_http_tails = build_status_span_table(&mut slab, |slot, buf| {
            let _ = write!(buf, "|c|#source:{},code:", ResponseSource::Gateway.as_str());
            write_status_code_suffix(buf, slot_to_http_status(slot));
            buf.push('\n');
        });
        let up_http_tails = build_status_span_table(&mut slab, |slot, buf| {
            let _ = write!(buf, "|c|#source:{},code:", ResponseSource::Upstream.as_str());
            write_status_code_suffix(buf, slot_to_http_status(slot));
            buf.push('\n');
        });

        let mut tail_tmp = String::with_capacity(24);
        let ms_bucket_tails = NS_MS_SUFFIXES.map(|b| {
            tail_tmp.clear();
            let _ = writeln!(tail_tmp, "|c|#le:{b}");
            push_slab_bytes(&mut slab, tail_tmp.as_bytes())
        });
        let us_bucket_tails = NS_GW_SUFFIXES.map(|b| {
            tail_tmp.clear();
            let _ = writeln!(tail_tmp, "|c|#le:{b}");
            push_slab_bytes(&mut slab, tail_tmp.as_bytes())
        });

        let http_requests_head = push_prefixed_head(&mut slab, pfx, "http.requests");
        let req_dur_head = push_prefixed_head(&mut slab, pfx, "request_duration_ns.bucket");
        let gw_dur_head = push_prefixed_head(&mut slab, pfx, "gateway_duration_ns.bucket");
        let up_dur_head = push_prefixed_head(&mut slab, pfx, "upstream_duration_ns.bucket");
        common.slab = slab.into_boxed_slice();

        Self {
            common,
            http_requests_head,
            gw_http_tails,
            up_http_tails,
            req_dur_head,
            gw_dur_head,
            up_dur_head,
            ms_bucket_tails,
            us_bucket_tails,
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

        let req_head = self.http_requests_head.slice(slab);
        gw.for_each_status(ResponseSource::Gateway, |code, count| {
            if let Some(&tail) = self.gw_http_tails.get(http_status_to_slot(code)) {
                writer.append_metric_u64(req_head, count, tail.slice(slab));
            }
        });
        gw.for_each_status(ResponseSource::Upstream, |code, count| {
            if let Some(&tail) = self.up_http_tails.get(http_status_to_slot(code)) {
                writer.append_metric_u64(req_head, count, tail.slice(slab));
            }
        });

        write_histogram_buckets(
            slab,
            self.req_dur_head,
            self.common.req_dur_sum,
            &self.ms_bucket_tails,
            &gw.request_duration,
            writer,
        );
        write_histogram_buckets(
            slab,
            self.gw_dur_head,
            self.common.gw_dur_sum,
            &self.us_bucket_tails,
            &gw.gateway_duration,
            writer,
        );
        write_histogram_buckets(
            slab,
            self.up_dur_head,
            self.common.up_dur_sum,
            &self.ms_bucket_tails,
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
    head: SlabSpan,
    sum_head: SlabSpan,
    tails: &[SlabSpan; 7],
    hist: &LatencyHistogramSnapshot,
    writer: &mut StatsdBatchWriter<'_, F>,
) {
    let head_bytes = head.slice(slab);
    let disjoint = hist.disjoint_buckets();
    for (&tail, &count) in tails.iter().zip(disjoint.iter()) {
        writer.append_metric_u64(head_bytes, count, tail.slice(slab));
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
                http_status: 403,
                source: ResponseSource::Gateway,
                upstream_retries: 2,
                bytes_in: 64,
                bytes_out: 128,
                request_duration_ns: 400_000,
                gateway_duration_ns: 400_000,
                upstream_duration_ns: 0,
            },
        );
        store.slot_on_core(0).compression_bytes_saved(256);
        store.slot_on_core(1).ffi_error();
        store.global().ingress_reject();
        store.global().cache_hit();

        let snap1 = store.snapshot();
        let delta = snap1.delta_since(&MetricsSnapshot::zero());

        let tpl = DogStatsdTemplate::new("aurora");
        let mut buf = Vec::with_capacity(2048);
        let mut out = String::new();
        let (_pkts, metrics) = tpl.format(&delta, &mut buf, 1432, |pkt| {
            out.push_str(std::str::from_utf8(pkt).unwrap());
        });
        assert!(metrics > 0);
        assert!(out.contains("aurora.ingress.rejected:1|c\n"));
        assert!(out.contains("aurora.cache.hits:1|c\n"));
        assert!(out.contains("aurora.ffi.errors:1|c\n"));
        assert!(out.contains("aurora.http.requests:1|c|#source:gateway,code:403\n"));
        assert!(!out.contains("internal_status"));
        assert!(!out.contains("status_class"));
        assert!(out.contains("aurora.bytes.in:64|c\n"));
        assert!(out.contains("aurora.bytes.out:128|c\n"));
        assert!(out.contains("aurora.compression.bytes_saved:256|c\n"));
        assert!(out.contains("aurora.upstream.retries:2|c\n"));
        assert!(out.contains("aurora.request_duration_ns.bucket:1|c|#le:1000000\n"));
        assert!(out.contains("aurora.request_duration_ns.sum:400000|c\n"));
        assert!(out.contains("aurora.gateway_duration_ns.bucket:1|c|#le:500000\n"));
        assert!(out.contains("aurora.gateway_duration_ns.sum:400000|c\n"));
        assert!(out.contains("aurora.upstream_duration_ns.bucket:0|c|#le:1000000\n"));
        assert!(out.contains("aurora.upstream_duration_ns.sum:0|c\n"));
    }
}
