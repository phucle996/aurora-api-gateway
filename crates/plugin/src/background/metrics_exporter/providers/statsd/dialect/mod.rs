pub(crate) mod dogstatsd;
pub(crate) mod standard;

use std::fmt::Write as _;

use aurora_engine::lut::decimal::{
    fast_format_u128_into, fast_write_u64, fast_write_u64_slice, fast_write_u128,
};
use aurora_observability::{HTTP_STATUS_SLOTS, MetricsSnapshot};

use crate::background::metrics_exporter::config::StatsdDialect;

pub(in crate::background::metrics_exporter) use self::dogstatsd::DogStatsdTemplate;
pub(in crate::background::metrics_exporter) use self::standard::StandardTemplate;

pub(super) const NS_MS_SUFFIXES: [&str; 7] = [
    "1000000",
    "5000000",
    "10000000",
    "50000000",
    "250000000",
    "1000000000",
    "inf",
];

pub(super) const NS_GW_SUFFIXES: [&str; 7] = [
    "100000",
    "500000",
    "1000000",
    "5000000",
    "10000000",
    "50000000",
    "inf",
];

#[derive(Clone, Copy)]
pub(super) struct SlabSpan {
    off: u32,
    len: u16,
}

impl SlabSpan {
    #[inline(always)]
    pub(super) fn slice(self, slab: &[u8]) -> &[u8] {
        let start = self.off as usize;
        &slab[start..start + self.len as usize]
    }
}

pub(super) struct CommonHeads {
    pub(super) slab: Box<[u8]>,
    pub(super) requests_in_flight: SlabSpan,
    pub(super) ingress_rejected: SlabSpan,
    pub(super) cache_hits: SlabSpan,
    pub(super) ffi_errors: SlabSpan,
    pub(super) config_reloads_total: SlabSpan,
    pub(super) config_reload_errors: SlabSpan,
    pub(super) active_generation: SlabSpan,
    pub(super) bytes_in: SlabSpan,
    pub(super) bytes_out: SlabSpan,
    pub(super) compression_bytes_saved: SlabSpan,
    pub(super) upstream_retries: SlabSpan,
    pub(super) req_dur_sum: SlabSpan,
    pub(super) gw_dur_sum: SlabSpan,
    pub(super) up_dur_sum: SlabSpan,
}

pub(super) fn push_slab_bytes(slab: &mut Vec<u8>, bytes: &[u8]) -> SlabSpan {
    let off = slab.len() as u32;
    let len = bytes.len() as u16;
    slab.extend_from_slice(bytes);
    SlabSpan { off, len }
}

pub(super) fn push_prefixed_head(slab: &mut Vec<u8>, pfx: &str, name: &str) -> SlabSpan {
    let off = slab.len();
    slab.extend_from_slice(pfx.as_bytes());
    slab.push(b'.');
    slab.extend_from_slice(name.as_bytes());
    slab.push(b':');
    SlabSpan {
        off: off as u32,
        len: (slab.len() - off) as u16,
    }
}

impl CommonHeads {
    pub(super) fn new(pfx: &str, slab: &mut Vec<u8>) -> Self {
        Self {
            requests_in_flight: push_prefixed_head(slab, pfx, "requests.in_flight"),
            ingress_rejected: push_prefixed_head(slab, pfx, "ingress.rejected"),
            cache_hits: push_prefixed_head(slab, pfx, "cache.hits"),
            ffi_errors: push_prefixed_head(slab, pfx, "ffi.errors"),
            config_reloads_total: push_prefixed_head(slab, pfx, "config.reloads.total"),
            config_reload_errors: push_prefixed_head(slab, pfx, "config.reloads.errors"),
            active_generation: push_prefixed_head(slab, pfx, "config.active_generation"),
            bytes_in: push_prefixed_head(slab, pfx, "bytes.in"),
            bytes_out: push_prefixed_head(slab, pfx, "bytes.out"),
            compression_bytes_saved: push_prefixed_head(slab, pfx, "compression.bytes_saved"),
            upstream_retries: push_prefixed_head(slab, pfx, "upstream.retries"),
            req_dur_sum: push_prefixed_head(slab, pfx, "request_duration_ns.sum"),
            gw_dur_sum: push_prefixed_head(slab, pfx, "gateway_duration_ns.sum"),
            up_dur_sum: push_prefixed_head(slab, pfx, "upstream_duration_ns.sum"),
            slab: Box::new([]),
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn emit_idle_gauges<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        writer: &mut StatsdBatchWriter<'_, F>,
    ) {
        let s = &self.slab;
        writer.append_metric_u64(
            self.requests_in_flight.slice(s),
            snapshot.global.requests_in_flight,
            b"|g\n",
        );
        writer.append_metric_u64(
            self.active_generation.slice(s),
            snapshot.global.active_generation,
            b"|g\n",
        );
    }

    #[inline(always)]
    pub(super) fn emit_global_and_gateway_scalars<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        writer: &mut StatsdBatchWriter<'_, F>,
    ) {
        let s = &self.slab;
        let gw = &snapshot.gateway;
        writer.append_metric_u64(
            self.requests_in_flight.slice(s),
            snapshot.global.requests_in_flight,
            b"|g\n",
        );
        writer.append_metric_u64(
            self.ingress_rejected.slice(s),
            snapshot.global.ingress_rejected_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            self.cache_hits.slice(s),
            snapshot.global.cache_hits_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            self.ffi_errors.slice(s),
            snapshot.global.ffi_errors_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            self.config_reloads_total.slice(s),
            snapshot.global.config_reloads_total,
            b"|c\n",
        );
        writer.append_metric_u64(
            self.config_reload_errors.slice(s),
            snapshot.global.config_reload_errors,
            b"|c\n",
        );
        writer.append_metric_u64(
            self.active_generation.slice(s),
            snapshot.global.active_generation,
            b"|g\n",
        );
        writer.append_metric_u64(self.bytes_in.slice(s), gw.bytes_in, b"|c\n");
        writer.append_metric_u64(self.bytes_out.slice(s), gw.bytes_out, b"|c\n");
        writer.append_metric_u64(
            self.compression_bytes_saved.slice(s),
            gw.compression_bytes_saved,
            b"|c\n",
        );
        writer.append_metric_u64(self.upstream_retries.slice(s), gw.upstream_retries, b"|c\n");
    }
}

pub(super) type HttpStatusSpans = Box<[SlabSpan; HTTP_STATUS_SLOTS]>;

pub(super) fn build_status_span_table<F>(
    slab: &mut Vec<u8>,
    mut format_slot: F,
) -> HttpStatusSpans
where
    F: FnMut(usize, &mut String),
{
    let mut tmp = String::with_capacity(64);
    let mut spans = vec![SlabSpan { off: 0, len: 0 }; HTTP_STATUS_SLOTS].into_boxed_slice();
    for (slot, dst) in spans.iter_mut().enumerate() {
        tmp.clear();
        format_slot(slot, &mut tmp);
        *dst = push_slab_bytes(slab, tmp.as_bytes());
    }
    // SAFETY: `spans` was constructed with length `HTTP_STATUS_SLOTS`.
    unsafe {
        let ptr = Box::into_raw(spans) as *mut [SlabSpan; HTTP_STATUS_SLOTS];
        Box::from_raw(ptr)
    }
}

pub(super) fn write_status_code_suffix(buf: &mut String, code: u16) {
    if code > 0 {
        let _ = write!(buf, "{code}");
    } else {
        buf.push_str("other");
    }
}

#[inline(always)]
pub(crate) fn has_delta_activity(snapshot: &MetricsSnapshot) -> bool {
    let gw = &snapshot.gateway;
    let gl = &snapshot.global;

    let mut mask_bits = 0u64;
    for (&gm, &um) in gw
        .gateway_status_mask
        .iter()
        .zip(gw.upstream_status_mask.iter())
    {
        mask_bits |= gm | um;
    }

    let scalar_bits = gw.bytes_in
        | gw.bytes_out
        | gw.compression_bytes_saved
        | gw.upstream_retries
        | gw.request_duration.total()
        | gw.gateway_duration.total()
        | gw.upstream_duration.total()
        | gl.ingress_rejected_total
        | gl.cache_hits_total
        | gl.ffi_errors_total
        | gl.config_reloads_total
        | gl.config_reload_errors;

    let sum_bits =
        gw.request_duration.sum_ns | gw.gateway_duration.sum_ns | gw.upstream_duration.sum_ns;

    (mask_bits | scalar_bits | (sum_bits as u64) | ((sum_bits >> 64) as u64)) != 0
}

pub(super) enum StatsdTemplate {
    DogStatsd(DogStatsdTemplate),
    Standard(StandardTemplate),
}

impl StatsdTemplate {
    pub(super) fn new(dialect: StatsdDialect, prefix: &str) -> Self {
        match dialect {
            StatsdDialect::DogStatsd => Self::DogStatsd(DogStatsdTemplate::new(prefix)),
            StatsdDialect::Standard => Self::Standard(StandardTemplate::new(prefix)),
        }
    }

    #[inline(never)]
    pub(super) fn format<F: FnMut(&[u8])>(
        &self,
        snapshot: &MetricsSnapshot,
        packet_buf: &mut Vec<u8>,
        max_packet_size: usize,
        on_packet: F,
    ) -> (usize, usize) {
        let mut writer = StatsdBatchWriter::new(packet_buf, max_packet_size, on_packet);
        match self {
            Self::DogStatsd(t) => t.format_with_writer(snapshot, &mut writer),
            Self::Standard(t) => t.format_with_writer(snapshot, &mut writer),
        }
        writer.flush();
        (writer.packets_emitted(), writer.metrics_emitted())
    }
}

pub(super) struct StatsdBatchWriter<'a, F: FnMut(&[u8])> {
    packet_buffer: &'a mut Vec<u8>,
    max_packet_size: usize,
    on_packet: F,
    packets_emitted: usize,
    metrics_emitted: usize,
}

impl<'a, F: FnMut(&[u8])> StatsdBatchWriter<'a, F> {
    pub(super) fn new(
        packet_buffer: &'a mut Vec<u8>,
        max_packet_size: usize,
        on_packet: F,
    ) -> Self {
        packet_buffer.clear();
        Self {
            packet_buffer,
            max_packet_size,
            on_packet,
            packets_emitted: 0,
            metrics_emitted: 0,
        }
    }

    #[inline(always)]
    fn push_formatted_num(&mut self, head: &[u8], num: &[u8], tail: &[u8]) {
        let line_len = head.len() + num.len() + tail.len();
        if self.packet_buffer.len() + line_len > self.max_packet_size
            && !self.packet_buffer.is_empty()
        {
            (self.on_packet)(self.packet_buffer);
            self.packet_buffer.clear();
            self.packets_emitted += 1;
        }
        self.packet_buffer.extend_from_slice(head);
        self.packet_buffer.extend_from_slice(num);
        self.packet_buffer.extend_from_slice(tail);
        self.metrics_emitted += 1;
    }

    #[inline(always)]
    pub(super) fn append_metric_u64(&mut self, head: &[u8], val: u64, tail: &[u8]) {
        if self.packet_buffer.len() + head.len() + 21 + tail.len() <= self.max_packet_size {
            self.packet_buffer.extend_from_slice(head);
            fast_write_u64(self.packet_buffer, val);
            self.packet_buffer.extend_from_slice(tail);
            self.metrics_emitted += 1;
        } else {
            let mut num_buf = [0u8; 24];
            let num_len = fast_write_u64_slice(&mut num_buf, val);
            self.push_formatted_num(head, &num_buf[..num_len], tail);
        }
    }

    #[inline(always)]
    pub(super) fn append_metric_u128(&mut self, head: &[u8], val: u128, tail: &[u8]) {
        if self.packet_buffer.len() + head.len() + 40 + tail.len() <= self.max_packet_size {
            self.packet_buffer.extend_from_slice(head);
            fast_write_u128(self.packet_buffer, val);
            self.packet_buffer.extend_from_slice(tail);
            self.metrics_emitted += 1;
        } else {
            let mut num_buf = [0u8; 40];
            let num_len = fast_format_u128_into(&mut num_buf, val);
            self.push_formatted_num(head, &num_buf[..num_len], tail);
        }
    }

    pub(super) fn flush(&mut self) {
        if !self.packet_buffer.is_empty() {
            (self.on_packet)(self.packet_buffer);
            self.packet_buffer.clear();
            self.packets_emitted += 1;
        }
    }

    pub(super) fn packets_emitted(&self) -> usize {
        self.packets_emitted
    }

    pub(super) fn metrics_emitted(&self) -> usize {
        self.metrics_emitted
    }
}
