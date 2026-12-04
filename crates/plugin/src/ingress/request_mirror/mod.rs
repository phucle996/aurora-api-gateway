mod dispatcher;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_engine::{Action, HttpMethod, L7Request};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use self::dispatcher::{MirrorDispatcher, MirrorJob, compile_mirror_tls, parse_endpoint};
use crate::background::BackgroundScope;
use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::{OutboundTlsConfig, PluginConfig};
use crate::error::PluginError;
use crate::ingress::PreUpstreamPlugin;
use crate::task::TaskHandle;

const DEFAULT_SAMPLE_PERCENT: f64 = 100.0;
const DEFAULT_QUEUE_CAPACITY: usize = 1024;
const DEFAULT_CONCURRENCY: usize = 8;
const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 500;
const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 2000;

const MIN_QUEUE_CAPACITY: usize = 64;
const MAX_QUEUE_CAPACITY: usize = 16_384;
const MAX_CONCURRENCY: usize = 64;
const MIN_CONNECT_TIMEOUT_MS: u64 = 50;
const MAX_CONNECT_TIMEOUT_MS: u64 = 10_000;
const MIN_REQUEST_TIMEOUT_MS: u64 = 100;
const MAX_REQUEST_TIMEOUT_MS: u64 = 30_000;
const MAX_ADD_HEADERS: usize = 32;
const MAX_HEADER_NAME_LEN: usize = 256;
const MAX_HEADER_VALUE_LEN: usize = 8_192;

const fn default_sample_percent() -> f64 {
    DEFAULT_SAMPLE_PERCENT
}

const fn default_queue_capacity() -> usize {
    DEFAULT_QUEUE_CAPACITY
}

const fn default_concurrency() -> usize {
    DEFAULT_CONCURRENCY
}

const fn default_connect_timeout_ms() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_MS
}

const fn default_request_timeout_ms() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_MS
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestMirrorConfig {
    pub endpoint: String,
    #[serde(default = "default_sample_percent")]
    pub sample_percent: f64,
    #[serde(default)]
    pub ignore_methods: Vec<String>,
    #[serde(default)]
    pub mirror_body: bool,
    #[serde(default)]
    pub host_override: Option<String>,
    #[serde(default)]
    pub add_headers: HashMap<String, String>,
    #[serde(default = "default_queue_capacity")]
    pub queue_capacity: usize,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default)]
    pub tls: OutboundTlsConfig,
}

#[inline(always)]
const fn method_bit(m: HttpMethod) -> u16 {
    1u16 << (m as u8)
}

fn parse_method_bit(s: &str) -> Option<u16> {
    let b = s.trim().as_bytes();
    if b.eq_ignore_ascii_case(b"GET") {
        Some(method_bit(HttpMethod::Get))
    } else if b.eq_ignore_ascii_case(b"POST") {
        Some(method_bit(HttpMethod::Post))
    } else if b.eq_ignore_ascii_case(b"PUT") {
        Some(method_bit(HttpMethod::Put))
    } else if b.eq_ignore_ascii_case(b"DELETE") {
        Some(method_bit(HttpMethod::Delete))
    } else if b.eq_ignore_ascii_case(b"PATCH") {
        Some(method_bit(HttpMethod::Patch))
    } else if b.eq_ignore_ascii_case(b"HEAD") {
        Some(method_bit(HttpMethod::Head))
    } else if b.eq_ignore_ascii_case(b"OPTIONS") {
        Some(method_bit(HttpMethod::Options))
    } else if b.eq_ignore_ascii_case(b"CONNECT") {
        Some(method_bit(HttpMethod::Connect))
    } else if b.eq_ignore_ascii_case(b"TRACE") {
        Some(method_bit(HttpMethod::Trace))
    } else {
        None
    }
}

#[inline(always)]
const fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

#[inline]
fn is_stripped_header(name: &[u8]) -> bool {
    match name.len() {
        2 => name.eq_ignore_ascii_case(b"te"),
        4 => name.eq_ignore_ascii_case(b"host"),
        7 => name.eq_ignore_ascii_case(b"upgrade") || name.eq_ignore_ascii_case(b"trailer"),
        10 => name.eq_ignore_ascii_case(b"connection") || name.eq_ignore_ascii_case(b"keep-alive"),
        14 => name.eq_ignore_ascii_case(b"content-length"),
        16 => name.eq_ignore_ascii_case(b"proxy-connection"),
        17 => name.eq_ignore_ascii_case(b"transfer-encoding"),
        _ => false,
    }
}

#[inline]
fn compute_threshold_u64(sample_percent: f64) -> u64 {
    if sample_percent >= 100.0 {
        u64::MAX
    } else {
        let count = ((sample_percent / 100.0) * (u64::MAX as f64)).round() as u64;
        count.saturating_sub(1)
    }
}

pub fn validate_request_mirror_config(
    plugin_id: &str,
    config_val: &serde_json::Value,
) -> Result<RequestMirrorConfig, PluginError> {
    let cfg: RequestMirrorConfig = serde_json::from_value(config_val.clone()).map_err(|e| {
        PluginError::Config(format!(
            "Plugin '{plugin_id}' has invalid request_mirror config: {e}"
        ))
    })?;
    validate_fields(plugin_id, &cfg)?;
    Ok(cfg)
}

fn validate_fields(plugin_id: &str, cfg: &RequestMirrorConfig) -> Result<(), PluginError> {
    let ep = parse_endpoint(plugin_id, &cfg.endpoint)?;
    let _ = compile_mirror_tls(plugin_id, &ep, &cfg.tls)?;

    if !cfg.sample_percent.is_finite() || cfg.sample_percent <= 0.0 || cfg.sample_percent > 100.0 {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': sample_percent ({}) must be in (0.0, 100.0]",
            cfg.sample_percent
        )));
    }
    for m in &cfg.ignore_methods {
        if parse_method_bit(m).is_none() {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': unsupported HTTP method '{m}' in ignore_methods"
            )));
        }
    }
    if let Some(ref h) = cfg.host_override
        && (h.is_empty()
            || h.len() > MAX_HEADER_NAME_LEN
            || !h.bytes().all(|b| (0x21..=0x7E).contains(&b)))
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid host_override '{h}'"
        )));
    }
    if cfg.add_headers.len() > MAX_ADD_HEADERS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': add_headers count ({}) exceeds {MAX_ADD_HEADERS}",
            cfg.add_headers.len()
        )));
    }
    let mut seen = HashSet::with_capacity(cfg.add_headers.len());
    for (k, v) in &cfg.add_headers {
        if k.is_empty() || k.len() > MAX_HEADER_NAME_LEN || !k.bytes().all(is_tchar) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid header name '{k}' in add_headers"
            )));
        }
        if is_stripped_header(k.as_bytes()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': header '{k}' is managed or forbidden in add_headers"
            )));
        }
        if !seen.insert(k.to_ascii_lowercase()) {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': duplicate header '{k}' in add_headers"
            )));
        }
        if v.len() > MAX_HEADER_VALUE_LEN
            || !v.bytes().all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
        {
            return Err(PluginError::Config(format!(
                "Plugin '{plugin_id}': invalid header value for '{k}' in add_headers"
            )));
        }
    }
    if !(MIN_QUEUE_CAPACITY..=MAX_QUEUE_CAPACITY).contains(&cfg.queue_capacity) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': queue_capacity ({}) must be in {MIN_QUEUE_CAPACITY}..={MAX_QUEUE_CAPACITY}",
            cfg.queue_capacity
        )));
    }
    if !(1..=MAX_CONCURRENCY).contains(&cfg.concurrency) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': concurrency ({}) must be in 1..={MAX_CONCURRENCY}",
            cfg.concurrency
        )));
    }
    if !(MIN_CONNECT_TIMEOUT_MS..=MAX_CONNECT_TIMEOUT_MS).contains(&cfg.connect_timeout_ms) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': connect_timeout_ms ({}) must be in {MIN_CONNECT_TIMEOUT_MS}..={MAX_CONNECT_TIMEOUT_MS}",
            cfg.connect_timeout_ms
        )));
    }
    if !(MIN_REQUEST_TIMEOUT_MS..=MAX_REQUEST_TIMEOUT_MS).contains(&cfg.request_timeout_ms) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': request_timeout_ms ({}) must be in {MIN_REQUEST_TIMEOUT_MS}..={MAX_REQUEST_TIMEOUT_MS}",
            cfg.request_timeout_ms
        )));
    }
    Ok(())
}

#[repr(C, align(64))]
pub struct RequestMirrorPlugin {
    threshold_u64: u64,
    ignore_bits: u16,
    mirror_body: bool,
    tx: mpsc::Sender<MirrorJob>,
    dropped: AtomicU64,
    base_path: Box<[u8]>,
    prebaked_headers: Box<[u8]>,
    override_keys: Box<[Box<[u8]>]>,
    dispatcher: Arc<MirrorDispatcher>,
    rx: Mutex<Option<mpsc::Receiver<MirrorJob>>>,
    id: Box<str>,
}

impl RequestMirrorPlugin {
    pub fn new(id: impl Into<String>, cfg: RequestMirrorConfig) -> Result<Self, PluginError> {
        let id = id.into();
        validate_fields(&id, &cfg)?;

        let ep = parse_endpoint(&id, &cfg.endpoint)?;
        let tls = compile_mirror_tls(&id, &ep, &cfg.tls)?;

        let mut ignore_bits = 0u16;
        for m in &cfg.ignore_methods {
            if let Some(bit) = parse_method_bit(m) {
                ignore_bits |= bit;
            }
        }

        let host_hdr = cfg
            .host_override
            .as_deref()
            .unwrap_or(ep.host_header.as_ref());
        let mut add_sorted: Vec<(&str, &str)> = cfg
            .add_headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        add_sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut prebaked = Vec::with_capacity(64 + host_hdr.len());
        prebaked.extend_from_slice(b"Host: ");
        prebaked.extend_from_slice(host_hdr.as_bytes());
        prebaked.extend_from_slice(b"\r\nConnection: keep-alive\r\n");
        let mut override_keys = Vec::with_capacity(add_sorted.len());
        for (k, v) in add_sorted {
            prebaked.extend_from_slice(k.as_bytes());
            prebaked.extend_from_slice(b": ");
            prebaked.extend_from_slice(v.as_bytes());
            prebaked.extend_from_slice(b"\r\n");
            override_keys.push(k.to_ascii_lowercase().into_bytes().into_boxed_slice());
        }

        let (tx, rx) = mpsc::channel(cfg.queue_capacity);
        let dispatcher = Arc::new(MirrorDispatcher::new(
            ep.connect_addr,
            tls,
            cfg.concurrency,
            Duration::from_millis(cfg.connect_timeout_ms),
            Duration::from_millis(cfg.request_timeout_ms),
        ));

        Ok(Self {
            threshold_u64: compute_threshold_u64(cfg.sample_percent),
            ignore_bits,
            mirror_body: cfg.mirror_body,
            tx,
            dropped: AtomicU64::new(0),
            base_path: ep.base_path.as_bytes().to_vec().into_boxed_slice(),
            prebaked_headers: prebaked.into_boxed_slice(),
            override_keys: override_keys.into_boxed_slice(),
            dispatcher,
            rx: Mutex::new(Some(rx)),
            id: id.into_boxed_str(),
        })
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_request_mirror_config(&config.id, &config.config)?;
        Self::new(&config.id, cfg)
    }

    #[inline(always)]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    #[inline(never)]
    fn enqueue_mirror(&self, req: &L7Request<'_>) {
        let Ok(permit) = self.tx.try_reserve() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };

        let (path, query) = match &req.rewrite_uri {
            Some(rw) => (rw.path(), rw.query()),
            None => (req.path, req.query),
        };
        let body = if self.mirror_body { req.body } else { &[] };
        let cap = 64
            + self.base_path.len()
            + path.len()
            + query.len()
            + self.prebaked_headers.len()
            + body.len()
            + 256;
        let mut wire = Vec::with_capacity(cap);

        wire.extend_from_slice(req.method.as_bytes());
        wire.push(b' ');
        wire.extend_from_slice(&self.base_path);
        wire.extend_from_slice(path);
        if !query.is_empty() {
            wire.push(b'?');
            wire.extend_from_slice(query);
        }
        wire.extend_from_slice(b" HTTP/1.1\r\n");
        wire.extend_from_slice(&self.prebaked_headers);

        for (name, val) in req.headers.iter() {
            if is_stripped_header(name)
                || self
                    .override_keys
                    .iter()
                    .any(|ok| name.eq_ignore_ascii_case(ok))
                || val.iter().any(|&b| b == b'\r' || b == b'\n')
            {
                continue;
            }
            wire.extend_from_slice(name);
            wire.extend_from_slice(b": ");
            wire.extend_from_slice(val);
            wire.extend_from_slice(b"\r\n");
        }

        if !body.is_empty() {
            let mut itoa_buf = itoa::Buffer::new();
            wire.extend_from_slice(b"Content-Length: ");
            wire.extend_from_slice(itoa_buf.format(body.len()).as_bytes());
            wire.extend_from_slice(b"\r\n\r\n");
            wire.extend_from_slice(body);
        } else {
            wire.extend_from_slice(b"\r\n");
        }

        permit.send(MirrorJob {
            wire,
            is_head: req.method == HttpMethod::Head,
        });
    }
}

impl PreUpstreamPlugin for RequestMirrorPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        10
    }

    #[inline(always)]
    fn background_scope(&self) -> BackgroundScope {
        BackgroundScope::PerWorker
    }

    #[inline(always)]
    fn needs_full_body(&self) -> bool {
        self.mirror_body
    }

    fn spawn_task(
        self: Arc<Self>,
        handle: &TaskHandle,
        shutdown: watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let rx = self.rx.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Some(Arc::clone(&self.dispatcher).spawn(rx, handle, shutdown))
    }

    fn on_upstream_request(&self, req: &mut L7Request<'_>, _targets: &mut u32) -> Action {
        if (self.ignore_bits & method_bit(req.method)) == 0
            && aurora_engine::request_id::entropy(req.state.request_id) <= self.threshold_u64
        {
            self.enqueue_mirror(req);
        }
        Action::Continue
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        if self.mirror_body {
            PluginCapability::new(AccessLevel::Read, AccessLevel::Read)
        } else {
            PluginCapability::header_only(AccessLevel::Read)
        }
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{HeaderView, HttpVersion, RawHeader};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn validate_config() {
        let ok = validate_request_mirror_config(
            "m1",
            &json!({
                "endpoint": "http://127.0.0.1:8083/shadow",
                "sample_percent": 25.0,
                "ignore_methods": ["DELETE", "PUT"],
                "mirror_body": true,
                "add_headers": {"X-Aurora-Mirror": "1"}
            }),
        )
        .unwrap();
        assert_eq!(ok.queue_capacity, DEFAULT_QUEUE_CAPACITY);
        assert!(ok.mirror_body);

        assert!(validate_request_mirror_config("m2", &json!({"endpoint": "ftp://bad"})).is_err());
        assert!(validate_request_mirror_config("m3", &json!({"endpoint": "http://a:80", "sample_percent": 0.0})).is_err());
        assert!(validate_request_mirror_config("m4", &json!({"endpoint": "http://a:80", "ignore_methods": ["CUSTOM"]})).is_err());
        assert!(validate_request_mirror_config("m5", &json!({"endpoint": "http://a:80", "add_headers": {"Host": "evil"}})).is_err());
        assert!(validate_request_mirror_config("m6", &json!({"endpoint": "http://a:80", "unknown": 1})).is_err());
    }

    #[tokio::test]
    async fn mirror_end_to_end_full_body_and_keepalive() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut buf = [0u8; 4096];
            for _ in 0..2 {
                let mut req_buf = Vec::new();
                loop {
                    let n = sock.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    req_buf.extend_from_slice(&buf[..n]);
                    if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = std::str::from_utf8(&req_buf[..pos]).unwrap();
                        let cl = head
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("Content-Length: ")
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if req_buf.len() >= pos + 4 + cl {
                            break;
                        }
                    }
                }
                received.push(String::from_utf8(req_buf).unwrap());
                sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await
                    .unwrap();
            }
            received
        });

        let plugin = Arc::new(
            RequestMirrorPlugin::from_config(&PluginConfig {
                id: "mirror_e2e".into(),
                kind: "request_mirror".into(),
                config: json!({
                    "endpoint": format!("http://{addr}/shadow"),
                    "sample_percent": 100.0,
                    "ignore_methods": ["DELETE"],
                    "mirror_body": true,
                    "add_headers": {"X-Mirror": "yes"},
                    "concurrency": 1
                }),
            })
            .unwrap(),
        );
        assert!(plugin.needs_full_body());

        let (tx_shut, rx_shut) = watch::channel(false);
        let handle = crate::task::current_task_handle();
        let bg = Arc::clone(&plugin).spawn_task(&handle, rx_shut).unwrap();

        let big_body = vec![b'A'; 40_000];
        let hdrs = [
            RawHeader::with_lowcase(b"Host", b"host", b"prod.example"),
            RawHeader::with_lowcase(b"X-Trace", b"x-trace", b"abc"),
        ];
        let mut req1 = L7Request::new(
            HttpMethod::Post,
            b"/orders",
            HttpVersion::Http11,
            HeaderView::new(&hdrs),
            &big_body,
        );
        req1.query = b"v=2";
        let mut targets = 0u32;
        assert!(matches!(plugin.on_upstream_request(&mut req1, &mut targets), Action::Continue));

        let mut req_del = L7Request::new(
            HttpMethod::Delete,
            b"/orders/1",
            HttpVersion::Http11,
            HeaderView::new(&hdrs),
            &[],
        );
        assert!(matches!(plugin.on_upstream_request(&mut req_del, &mut targets), Action::Continue));

        let mut req2 = L7Request::new(
            HttpMethod::Get,
            b"/health",
            HttpVersion::Http11,
            HeaderView::new(&hdrs),
            &[],
        );
        assert!(matches!(plugin.on_upstream_request(&mut req2, &mut targets), Action::Continue));

        let received = tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received.len(), 2);
        assert!(received[0].starts_with("POST /shadow/orders?v=2 HTTP/1.1\r\n"));
        assert!(received[0].contains("X-Mirror: yes\r\n"));
        assert!(received[0].contains("Content-Length: 40000\r\n"));
        assert!(received[0].ends_with(&"A".repeat(40_000)));
        assert!(received[1].starts_with("GET /shadow/health HTTP/1.1\r\n"));

        let _ = tx_shut.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), bg).await;
    }

    #[test]
    fn sampling_accuracy() {
        let plugin = RequestMirrorPlugin::from_config(&PluginConfig {
            id: "m_samp".into(),
            kind: "request_mirror".into(),
            config: json!({
                "endpoint": "http://127.0.0.1:18083",
                "sample_percent": 10.0,
                "queue_capacity": 16384
            }),
        })
        .unwrap();

        let mut z: u64 = 0x1234_5678_9ABC_DEF0;
        let mut req = L7Request::new(
            HttpMethod::Get,
            b"/ok",
            HttpVersion::Http11,
            HeaderView::empty(),
            &[],
        );
        let mut targets = 0u32;
        for i in 0..10_000u64 {
            z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut h = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            req.state.request_id = ((i as u128) << 64) | ((h ^ (h >> 31)) as u128).max(1);
            plugin.on_upstream_request(&mut req, &mut targets);
        }

        let mut rx = plugin.rx.lock().unwrap().take().unwrap();
        let mut count = 0usize;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        assert!((850..=1150).contains(&count), "expected ~1000, got {count}");
    }
}
