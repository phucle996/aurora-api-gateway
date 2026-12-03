use aurora_engine::lut::HttpMethod;

use crate::metrics::ResponseSource;

pub const MAX_URL_BYTES: usize = 182;

#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryRecord {
    pub request_id: u64,
    pub duration_ns: u64,
    pub peer_ip: u128,
    pub ingress_time_nanos: u64,
    pub bytes_rx: u32,
    pub bytes_tx: u32,
    pub upstream_duration_ns: u64,
    pub route_id: u16,
    pub http_status: u16,
    pub method: HttpMethod,
    pub response_source: ResponseSource,
    pub _cl0_pad: [u8; 2],
    pub gateway_duration_ns: u64,
    pub url_len: u16,
    pub url_bytes: [u8; MAX_URL_BYTES],
}

const _: () = assert!(std::mem::size_of::<TelemetryRecord>() == 256);
const _: () = assert!(std::mem::align_of::<TelemetryRecord>() == 64);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, duration_ns) == 8);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, peer_ip) == 16);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, ingress_time_nanos) == 32);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, bytes_rx) == 40);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, bytes_tx) == 44);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, upstream_duration_ns) == 48);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, route_id) == 56);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, http_status) == 58);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, method) == 60);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, response_source) == 61);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, _cl0_pad) == 62);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, gateway_duration_ns) == 64);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, url_len) == 72);
const _: () = assert!(std::mem::offset_of!(TelemetryRecord, url_bytes) == 74);

impl Default for TelemetryRecord {
    #[inline(always)]
    fn default() -> Self {
        Self::zeroed()
    }
}

impl TelemetryRecord {
    #[inline(always)]
    pub const fn zeroed() -> Self {
        Self {
            request_id: 0,
            duration_ns: 0,
            peer_ip: 0,
            ingress_time_nanos: 0,
            bytes_rx: 0,
            bytes_tx: 0,
            upstream_duration_ns: 0,
            route_id: aurora_engine::UNMATCHED_ROUTE_ID,
            http_status: 200,
            method: HttpMethod::Unknown,
            response_source: ResponseSource::Gateway,
            _cl0_pad: [0; 2],
            gateway_duration_ns: 0,
            url_len: 0,
            url_bytes: [0; MAX_URL_BYTES],
        }
    }

    #[inline(always)]
    pub const fn is_success(&self) -> bool {
        self.http_status < 400
    }

    #[inline(always)]
    pub const fn is_client_error(&self) -> bool {
        self.http_status >= 400 && self.http_status < 500
    }

    #[inline(always)]
    pub const fn is_server_error(&self) -> bool {
        self.http_status >= 500
    }

    #[inline(always)]
    pub const fn trace_id_bytes(&self) -> [u8; 16] {
        (((self.ingress_time_nanos as u128) << 64) | (self.request_id as u128)).to_be_bytes()
    }

    #[inline(always)]
    pub const fn span_id_bytes(&self) -> [u8; 8] {
        self.request_id.to_be_bytes()
    }

    #[inline(always)]
    pub fn url(&self) -> &str {
        if self.url_len == 0 {
            "-"
        } else {
            let len = (self.url_len as usize).min(MAX_URL_BYTES);
            std::str::from_utf8(&self.url_bytes[..len]).unwrap_or("-")
        }
    }

    #[inline(always)]
    pub fn set_url(&mut self, url: &str) {
        let len = url.floor_char_boundary(MAX_URL_BYTES);
        self.url_len = len as u16;
        self.url_bytes[..len].copy_from_slice(&url.as_bytes()[..len]);
        if len < MAX_URL_BYTES {
            self.url_bytes[len..].fill(0);
        }
    }

    #[inline(always)]
    pub fn encode_url(
        is_tls: bool,
        host: Option<&str>,
        path_and_query: &str,
    ) -> (u16, [u8; MAX_URL_BYTES]) {
        let mut bytes = [0u8; MAX_URL_BYTES];
        let mut len = 0usize;

        if let Some(h) = host {
            let scheme: &[u8] = if is_tls { b"https://" } else { b"http://" };
            let copy_s = scheme.len();
            // SAFETY: `scheme.len() <= 8 <= MAX_URL_BYTES` and `len == 0`.
            unsafe {
                std::ptr::copy_nonoverlapping(scheme.as_ptr(), bytes.as_mut_ptr(), copy_s);
            }
            len = copy_s;

            let copy_h = h.floor_char_boundary(MAX_URL_BYTES - len);
            if copy_h > 0 {
                // SAFETY: `len + copy_h <= MAX_URL_BYTES` and buffers do not overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        h.as_bytes().as_ptr(),
                        bytes.as_mut_ptr().add(len),
                        copy_h,
                    );
                }
                len += copy_h;
            }
        }

        let copy_pq = path_and_query.floor_char_boundary(MAX_URL_BYTES - len);
        if copy_pq > 0 {
            // SAFETY: `len + copy_pq <= MAX_URL_BYTES` and buffers do not overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    path_and_query.as_bytes().as_ptr(),
                    bytes.as_mut_ptr().add(len),
                    copy_pq,
                );
            }
            len += copy_pq;
        }

        (len as u16, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_truncate_url() {
        let (len, buf) = TelemetryRecord::encode_url(true, Some("api.test"), "/v1/orders?id=1");
        assert_eq!(&buf[..len as usize], b"https://api.test/v1/orders?id=1");

        let long_path = format!("/{}", "a".repeat(256));
        let (tlen, _) = TelemetryRecord::encode_url(false, Some("h.local"), &long_path);
        assert_eq!(tlen as usize, MAX_URL_BYTES);
    }
}
