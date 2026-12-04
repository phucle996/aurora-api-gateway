use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use aurora_engine::clock::coarse_sec;
use aurora_engine::request_id::format_hex_16;
use aurora_engine::{HeaderKey, HeaderView, L7Response};
use aurora_etp::EtpInstance;
use http::header::HeaderName;
use tokio::sync::Notify;

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::egress::PostResponsePlugin;
use crate::egress::openai_token_quota::arena::{
    Fnv1aHasher, MAX_CONSUMER_KEY_LEN, SharedUsageArena, fnv1a_64,
};
use crate::egress::openai_token_quota::providers::validate_etp_instance;
use crate::egress::openai_token_quota::scanner::scan_token_usage;
use crate::egress::openai_token_quota::sync::{QuotaSyncCtx, run_sync_loop};
use crate::egress::openai_token_quota::{QuotaMode, validate_openai_token_quota_config};
use crate::error::PluginError;

const HDR_PROMPT: HeaderKey = HeaderKey::from_static("x-ai-prompt-tokens");
const HDR_COMPLETION: HeaderKey = HeaderKey::from_static("x-ai-completion-tokens");
const HDR_TOTAL: HeaderKey = HeaderKey::from_static("x-ai-total-tokens");
const HDR_CACHED: HeaderKey = HeaderKey::from_static("x-ai-cached-tokens");
const HDR_CONTENT_ENCODING: HeaderKey = HeaderKey::from_static("content-encoding");
const HDR_CONTENT_TYPE: HeaderKey = HeaderKey::from_static("content-type");
const CONSUMER_SEP: u8 = 0x1f;
const OVERFLOW_TAG: u8 = 0x1e;
const OVERFLOW_HASH_BYTES: usize = 33;
const FNV_SEED_ALT: u64 = 0x9e37_79b9_7f4a_7c15;

pub struct OpenAiTokenQuotaPlugin {
    pub id: String,
    pub mode: QuotaMode,
    pub consumer_id_headers: Vec<HeaderName>,
    pub ledger: Arc<SharedUsageArena>,
    pub refill_notify: Arc<Notify>,
    pub connected: Arc<AtomicBool>,
    pub etp_id: Option<String>,
    pub etp: OnceLock<Arc<EtpInstance>>,
    pub micro_quota_batch: u64,
    pub batch_users: usize,
    pub sync_interval_ms: u64,
    pub shadow_weight: u32,
    pub counted_requests_total: Arc<AtomicU64>,
    pub counted_tokens_total: Arc<AtomicU64>,
}

impl OpenAiTokenQuotaPlugin {
    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = validate_openai_token_quota_config(&config.id, &config.config)?;

        let mut consumer_id_headers = Vec::with_capacity(cfg.consumer_id_headers.len());
        for h in &cfg.consumer_id_headers {
            let name = HeaderName::from_str(h).map_err(|e| {
                PluginError::Config(format!(
                    "Plugin '{}': invalid header name '{h}': {e}",
                    config.id
                ))
            })?;
            consumer_id_headers.push(name);
        }

        let initial_quota = match cfg.mode {
            QuotaMode::Local => cfg.local_default_quota,
            QuotaMode::Distributed => 0,
        };
        let ledger = Arc::new(SharedUsageArena::new(
            cfg.mode,
            cfg.ledger_slots,
            initial_quota,
            cfg.refill_watermark,
        ));

        Ok(Self {
            id: config.id.clone(),
            mode: cfg.mode,
            consumer_id_headers,
            ledger,
            refill_notify: Arc::new(Notify::new()),
            connected: Arc::new(AtomicBool::new(false)),
            etp_id: cfg.etp_id,
            etp: OnceLock::new(),
            micro_quota_batch: cfg.micro_quota_batch,
            batch_users: cfg.batch_users,
            sync_interval_ms: cfg.sync_interval_ms,
            shadow_weight: cfg.shadow_weight,
            counted_requests_total: Arc::new(AtomicU64::new(0)),
            counted_tokens_total: Arc::new(AtomicU64::new(0)),
        })
    }

    #[inline]
    fn extract_consumer<'a>(
        &self,
        req_headers: &HeaderView<'_>,
        key_buf: &'a mut [u8; MAX_CONSUMER_KEY_LEN],
    ) -> (u64, &'a [u8]) {
        let mut h1 = Fnv1aHasher::new();
        let mut h2 = Fnv1aHasher::with_seed(FNV_SEED_ALT);
        let mut key_len = 0usize;
        let mut overflow = false;
        let mut has_segment = false;

        for h in &self.consumer_id_headers {
            let Some(trimmed) = req_headers
                .get(h.as_str())
                .and_then(|v| std::str::from_utf8(v).ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };

            if has_segment {
                h1.write_byte(CONSUMER_SEP);
                h2.write_byte(CONSUMER_SEP);
                if let Some(slot) = key_buf.get_mut(key_len) {
                    *slot = CONSUMER_SEP;
                    key_len += 1;
                } else {
                    overflow = true;
                }
            }

            let bytes = trimmed.as_bytes();
            h1.write_bytes(bytes);
            h2.write_bytes(bytes);
            let avail = MAX_CONSUMER_KEY_LEN.saturating_sub(key_len);
            if bytes.len() > avail {
                overflow = true;
            }
            let copy_len = bytes.len().min(avail);
            if let (Some(dst), Some(src)) = (
                key_buf.get_mut(key_len..key_len + copy_len),
                bytes.get(..copy_len),
            ) {
                dst.copy_from_slice(src);
                key_len += copy_len;
            }
            has_segment = true;
        }

        if !has_segment {
            return (fnv1a_64(b"anonymous"), b"anonymous");
        }

        let hash1 = h1.finish_non_zero();
        if !overflow {
            return (hash1, &key_buf[..key_len]);
        }

        let hash2 = h2.finish_non_zero();
        let mut prefix_len = MAX_CONSUMER_KEY_LEN - OVERFLOW_HASH_BYTES;
        while prefix_len > 0 && std::str::from_utf8(&key_buf[..prefix_len]).is_err() {
            prefix_len -= 1;
        }
        key_buf[prefix_len] = OVERFLOW_TAG;
        let mut hex1 = [0u8; 16];
        let mut hex2 = [0u8; 16];
        format_hex_16(hash1, &mut hex1);
        format_hex_16(hash2, &mut hex2);
        key_buf[prefix_len + 1..prefix_len + 17].copy_from_slice(&hex1);
        key_buf[prefix_len + 17..prefix_len + 33].copy_from_slice(&hex2);
        (hash1, &key_buf[..prefix_len + OVERFLOW_HASH_BYTES])
    }
}

impl PostResponsePlugin for OpenAiTokenQuotaPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        match self.mode {
            QuotaMode::Local => 0,
            QuotaMode::Distributed => self.shadow_weight.min(100) as u8,
        }
    }

    #[inline(always)]
    fn etp_id(&self) -> Option<&str> {
        if self.mode == QuotaMode::Distributed {
            self.etp_id.as_deref()
        } else {
            None
        }
    }

    fn attach_etp(&self, instance: &EtpInstance) -> Result<(), PluginError> {
        validate_etp_instance(&self.id, self.etp_id.as_deref(), instance)?;
        let _ = self.etp.set(Arc::new(instance.clone()));
        Ok(())
    }

    fn spawn_task(
        self: Arc<Self>,
        handle: &crate::task::TaskHandle,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let weight = self.task_weight();
        if self.mode != QuotaMode::Distributed || weight == 0 {
            return None;
        }
        let Some(etp) = self.etp.get().cloned() else {
            tracing::error!(
                plugin = %self.id,
                etp_id = %self.etp_id.as_deref().unwrap_or(""),
                "openai_token_quota plugin has no attached ETP"
            );
            return None;
        };
        let plugin_id = self.id.clone();
        let ctx = QuotaSyncCtx {
            plugin_id: plugin_id.clone(),
            arena: Arc::clone(&self.ledger),
            notify: Arc::clone(&self.refill_notify),
            connected: Arc::clone(&self.connected),
            etp,
            micro_quota_batch: self.micro_quota_batch,
            batch_users: self.batch_users,
            sync_interval_ms: self.sync_interval_ms,
            task_weight: self.shadow_weight,
        };
        Some(crate::task::spawn_task(
            handle,
            crate::task::Task {
                name: "openai_token_quota_sync",
                task_weight: weight,
                fut: async move {
                    if let Err(e) = run_sync_loop(ctx, shutdown).await {
                        tracing::error!(
                            plugin = %plugin_id,
                            error = %e,
                            "openai_token_quota sync exited with error"
                        );
                    }
                },
            },
        ))
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::new(AccessLevel::Write, AccessLevel::Read)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_HTTP
    }

    #[inline]
    fn wants_response_body(
        &self,
        _req_state: &aurora_engine::RequestState,
        _req_headers: &HeaderView<'_>,
        resp: &L7Response<'_>,
        content_length: usize,
    ) -> bool {
        if content_length == 0 || !(200..300).contains(&resp.status) || resp.status == 204 {
            return false;
        }
        if let Some(ce) = resp.headers.get(&HDR_CONTENT_ENCODING) {
            let trimmed = ce.trim_ascii();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(b"identity") {
                return false;
            }
        }
        if let Some(ct) = resp.headers.get(&HDR_CONTENT_TYPE) {
            let mime = match ct.iter().position(|&b| b == b';') {
                Some(i) => ct[..i].trim_ascii(),
                None => ct.trim_ascii(),
            };
            return mime.eq_ignore_ascii_case(b"application/json")
                || mime.eq_ignore_ascii_case(b"text/event-stream")
                || mime.eq_ignore_ascii_case(b"text/plain");
        }
        true
    }

    #[inline]
    fn on_response(
        &self,
        _req_state: &aurora_engine::RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        if resp.body.is_empty() {
            return;
        }

        let Some(usage) = scan_token_usage(resp.body.as_ref()) else {
            resp.headers
                .set_static(b"x-ai-metering-status", b"no_usage_found");
            return;
        };

        let mut key_buf = [0u8; MAX_CONSUMER_KEY_LEN];
        let (consumer_hash, consumer_key) = self.extract_consumer(req_headers, &mut key_buf);

        let outcome = self
            .ledger
            .record(consumer_hash, consumer_key, usage, coarse_sec());
        self.counted_requests_total.fetch_add(1, Ordering::Relaxed);
        self.counted_tokens_total
            .fetch_add(usage.total_tokens, Ordering::Relaxed);

        if self.mode == QuotaMode::Distributed && outcome.needs_refill {
            self.refill_notify.notify_one();
        }

        resp.headers.set_u64(&HDR_PROMPT, usage.prompt_tokens);
        resp.headers
            .set_u64(&HDR_COMPLETION, usage.completion_tokens);
        resp.headers.set_u64(&HDR_TOTAL, usage.total_tokens);
        resp.headers
            .set_u64(&HDR_CACHED, usage.cached_prompt_tokens);

        let status: &'static [u8] = if outcome.exhausted {
            b"quota_exhausted"
        } else {
            b"success"
        };
        resp.headers.set_static(b"x-ai-metering-status", status);
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use aurora_engine::HttpVersion;
    use serde_json::json;

    use super::*;

    #[test]
    fn plugin_metering_and_stage_head_skip() {
        let cfg = PluginConfig {
            id: "openai_token_quota".into(),
            kind: "openai_token_quota".into(),
            config: json!({
                "mode": "local",
                "consumer_id_headers": ["x-tenant-id", "x-user-id"],
                "local_default_quota": 100
            }),
        };
        let plugin = OpenAiTokenQuotaPlugin::from_config(&cfg).unwrap();
        let req_state = aurora_engine::RequestState::default();

        let mut head_resp = L7Response::empty(200);
        head_resp
            .headers
            .insert("content-type", b"application/json; charset=utf-8");
        assert!(plugin.wants_response_body(&req_state, &HeaderView::empty(), &head_resp, 256));
        head_resp.headers.insert("content-encoding", b"gzip");
        assert!(!plugin.wants_response_body(&req_state, &HeaderView::empty(), &head_resp, 256));
        plugin.on_response(&req_state, &HeaderView::empty(), &mut head_resp);
        assert!(head_resp.headers.get("x-ai-metering-status").is_none());

        let mut h_split = HeaderView::empty();
        h_split.insert("x-tenant-id", b"a");
        h_split.insert("x-user-id", b"b");
        let mut h_dot = HeaderView::empty();
        h_dot.insert("x-tenant-id", b"a.b");

        let mut b1 = [0u8; MAX_CONSUMER_KEY_LEN];
        let mut b2 = [0u8; MAX_CONSUMER_KEY_LEN];
        let (hash1, key1) = plugin.extract_consumer(&h_split, &mut b1);
        let (hash2, key2) = plugin.extract_consumer(&h_dot, &mut b2);
        assert_ne!(hash1, hash2);
        assert_ne!(key1, key2);
        assert_eq!(key1, b"a\x1fb");

        let long_a = format!("{}-1", "x".repeat(80));
        let long_b = format!("{}-2", "x".repeat(80));
        let mut ha = HeaderView::empty();
        ha.insert("x-tenant-id", long_a.as_bytes());
        let mut hb = HeaderView::empty();
        hb.insert("x-tenant-id", long_b.as_bytes());
        let (lh1, lk1) = plugin.extract_consumer(&ha, &mut b1);
        let (lh2, lk2) = plugin.extract_consumer(&hb, &mut b2);
        assert_ne!(lh1, lh2);
        assert_ne!(lk1, lk2);

        let body = br#"{"usage":{"prompt_tokens":60,"completion_tokens":50,"total_tokens":110,"prompt_tokens_details":{"cached_tokens":4}}}"#;
        let mut resp = L7Response::new(
            200,
            HttpVersion::Http11,
            HeaderView::empty(),
            Cow::Borrowed(body.as_slice()),
        );
        plugin.on_response(&req_state, &h_split, &mut resp);
        assert_eq!(resp.headers.get("x-ai-total-tokens").unwrap(), b"110");
        assert_eq!(resp.headers.get("x-ai-cached-tokens").unwrap(), b"4");
        assert_eq!(
            resp.headers.get("x-ai-metering-status").unwrap(),
            b"quota_exhausted"
        );
        assert_eq!(
            plugin.ledger.read_consumer("a\x1fb"),
            Some((60, 50, 110, 4, -10))
        );
    }
}
