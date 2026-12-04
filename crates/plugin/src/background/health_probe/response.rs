use super::HealthProbeConfig;
use super::state::HealthState;

pub const RESP_200: &[u8] =
    b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
pub const RESP_503: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
pub const RESP_404: &[u8] =
    b"HTTP/1.1 404 Not Found\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

pub const LEN_200: usize = RESP_200.len();
pub const LEN_503: usize = RESP_503.len();
pub const LEN_404: usize = RESP_404.len();
pub const TOTAL_WIRE_LEN: usize = LEN_200 + LEN_503 + LEN_404;

#[repr(C, align(64))]
pub struct ContiguousWireResponses {
    pub raw: [u8; TOTAL_WIRE_LEN],
}

const fn make_wire_responses() -> ContiguousWireResponses {
    let mut raw = [0u8; TOTAL_WIRE_LEN];
    let mut i = 0;
    let mut j = 0;
    while j < LEN_200 {
        raw[i] = RESP_200[j];
        i += 1;
        j += 1;
    }
    j = 0;
    while j < LEN_503 {
        raw[i] = RESP_503[j];
        i += 1;
        j += 1;
    }
    j = 0;
    while j < LEN_404 {
        raw[i] = RESP_404[j];
        i += 1;
        j += 1;
    }
    ContiguousWireResponses { raw }
}

pub static WIRE_RESPONSES: ContiguousWireResponses = make_wire_responses();

const OFFSETS: [u16; 3] = [0, LEN_200 as u16, (LEN_200 + LEN_503) as u16];
const LENGTHS: [u16; 3] = [LEN_200 as u16, LEN_503 as u16, LEN_404 as u16];

#[inline(always)]
pub fn get_wire_response(index: usize) -> &'static [u8] {
    let idx = index.min(2);
    let start = OFFSETS[idx] as usize;
    let end = start + LENGTHS[idx] as usize;
    &WIRE_RESPONSES.raw[start..end]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwarToken {
    val: u64,
    mask: u64,
    len: u8,
}

impl SwarToken {
    const fn empty() -> Self {
        Self {
            val: 0,
            mask: 0,
            len: 0,
        }
    }
}

fn build_token(path: &str) -> Option<SwarToken> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut val = [0u8; 8];
    val[..bytes.len()].copy_from_slice(bytes);
    let mut mask = [0u8; 8];
    mask[..bytes.len()].fill(0xFF);
    Some(SwarToken {
        val: u64::from_le_bytes(val),
        mask: u64::from_le_bytes(mask),
        len: bytes.len() as u8,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthProbeTokens {
    live: SwarToken,
    ready: SwarToken,
    pub(super) can_use_swar: bool,
}

impl HealthProbeTokens {
    pub fn from_paths(liveness_path: &str, readiness_path: &str) -> Self {
        match (build_token(liveness_path), build_token(readiness_path)) {
            (Some(live), Some(ready)) => Self {
                live,
                ready,
                can_use_swar: true,
            },
            _ => Self {
                live: SwarToken::empty(),
                ready: SwarToken::empty(),
                can_use_swar: false,
            },
        }
    }
}

#[inline(always)]
pub(super) fn strip_probe_method(req_buf: &[u8]) -> Option<&[u8]> {
    if let Some(rest) = req_buf.strip_prefix(b"GET ") {
        Some(rest)
    } else {
        req_buf.strip_prefix(b"HEAD ")
    }
}

#[inline(always)]
pub(super) fn eval_swar_head(
    head: &[u8; 16],
    state: &HealthState,
    tokens: &HealthProbeTokens,
) -> &'static [u8] {
    let word = u64::from_le_bytes([
        head[0], head[1], head[2], head[3], head[4], head[5], head[6], head[7],
    ]);

    let live_delim = head[tokens.live.len as usize];
    let m_live = ((((word ^ tokens.live.val) & tokens.live.mask) == 0)
        & ((live_delim == b' ') | (live_delim == b'?'))) as u32;

    let ready_delim = head[tokens.ready.len as usize];
    let m_ready = ((((word ^ tokens.ready.val) & tokens.ready.mask) == 0)
        & ((ready_delim == b' ') | (ready_delim == b'?'))) as u32;

    let probe_match = m_live | m_ready;
    let bits = state.bits() as u32;
    let live_ok = bits & 1;
    let ready_ok = (bits >> 1) & !(bits >> 2) & 1;
    let probe_ok = (m_live & live_ok) | (m_ready & ready_ok);

    get_wire_response((2 - probe_match - probe_ok) as usize)
}

#[inline]
pub fn eval_fallback(
    req_buf: &[u8],
    state: &HealthState,
    config: &HealthProbeConfig,
) -> &'static [u8] {
    let Some(rest) = strip_probe_method(req_buf) else {
        return get_wire_response(2);
    };
    let line_end = rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(rest.len());
    let line = &rest[..line_end];
    let Some(delim) = line.iter().position(|&b| b == b' ' || b == b'?') else {
        return get_wire_response(2);
    };
    let Ok(path) = std::str::from_utf8(&line[..delim]) else {
        return get_wire_response(2);
    };
    evaluate_path(config, state, path)
}

#[inline]
pub fn eval_probe_request(
    req_buf: &[u8],
    state: &HealthState,
    tokens: &HealthProbeTokens,
    config: &HealthProbeConfig,
) -> &'static [u8] {
    if !tokens.can_use_swar {
        return eval_fallback(req_buf, state, config);
    }
    let Some(rest) = strip_probe_method(req_buf) else {
        return get_wire_response(2);
    };
    let mut head = [0u8; 16];
    let n = rest.len().min(16);
    head[..n].copy_from_slice(&rest[..n]);
    eval_swar_head(&head, state, tokens)
}

#[inline(always)]
pub fn evaluate_path(
    config: &HealthProbeConfig,
    state: &HealthState,
    path: &str,
) -> &'static [u8] {
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    if path == config.liveness_path {
        if state.is_live() {
            get_wire_response(0)
        } else {
            get_wire_response(1)
        }
    } else if path == config.readiness_path {
        if state.is_ready() && !state.is_draining() {
            get_wire_response(0)
        } else {
            get_wire_response(1)
        }
    } else {
        get_wire_response(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_responses() {
        assert_eq!(get_wire_response(0), RESP_200);
        assert_eq!(get_wire_response(1), RESP_503);
        assert_eq!(get_wire_response(2), RESP_404);
        assert_eq!(get_wire_response(99), RESP_404);
        for resp in [RESP_200, RESP_503, RESP_404] {
            assert!(
                std::str::from_utf8(resp)
                    .unwrap()
                    .contains("Cache-Control: no-store\r\n")
            );
        }
    }

    #[test]
    fn eval_swar_and_fallback() {
        let cfg = HealthProbeConfig {
            liveness_path: "/healthz".into(),
            readiness_path: "/readyz".into(),
            ..Default::default()
        };
        let tokens = HealthProbeTokens::from_paths(&cfg.liveness_path, &cfg.readiness_path);
        assert!(tokens.can_use_swar);
        let state = HealthState::live_and_ready();

        assert_eq!(
            eval_probe_request(b"GET /healthz HTTP/1.1\r\n\r\n", &state, &tokens, &cfg),
            RESP_200
        );
        assert_eq!(
            eval_probe_request(
                b"HEAD /healthz?verbose HTTP/1.1\r\n\r\n",
                &state,
                &tokens,
                &cfg
            ),
            RESP_200
        );
        assert_eq!(
            eval_probe_request(b"HEAD /readyz?foo=1 HTTP/1.1\r\n\r\n", &state, &tokens, &cfg),
            RESP_200
        );
        assert_eq!(
            eval_probe_request(b"GET /healthz/sub HTTP/1.1\r\n\r\n", &state, &tokens, &cfg),
            RESP_404
        );
        assert_eq!(
            eval_probe_request(b"GET /healthz", &state, &tokens, &cfg),
            RESP_404
        );
        assert_eq!(
            eval_probe_request(b"POST /healthz HTTP/1.1\r\n\r\n", &state, &tokens, &cfg),
            RESP_404
        );

        state.set_draining(true);
        assert_eq!(
            eval_probe_request(b"GET /readyz HTTP/1.1\r\n\r\n", &state, &tokens, &cfg),
            RESP_503
        );
        state.set_live(false);
        assert_eq!(
            eval_probe_request(b"GET /healthz HTTP/1.1\r\n\r\n", &state, &tokens, &cfg),
            RESP_503
        );

        let long_cfg = HealthProbeConfig {
            liveness_path: "/custom/liveness/probe".into(),
            readiness_path: "/custom/readiness/probe".into(),
            ..Default::default()
        };
        let long_tokens =
            HealthProbeTokens::from_paths(&long_cfg.liveness_path, &long_cfg.readiness_path);
        assert!(!long_tokens.can_use_swar);
        let healthy = HealthState::live_and_ready();
        assert_eq!(
            eval_probe_request(
                b"HEAD /custom/liveness/probe?verbose HTTP/1.1\r\n\r\n",
                &healthy,
                &long_tokens,
                &long_cfg
            ),
            RESP_200
        );
        assert_eq!(
            eval_probe_request(b"GET /other HTTP/1.1\r\n\r\n", &healthy, &long_tokens, &long_cfg),
            RESP_404
        );
    }
}
