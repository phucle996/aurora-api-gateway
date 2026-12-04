use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use ring::rand::{SecureRandom, SystemRandom};
use rustc_hash::FxHashMap;

use crate::egress::response_compression::{
    CompressionAlgorithm, encode_brotli, encode_gzip, encode_zstd, is_identity_acceptable,
    negotiate_algorithm,
};

pub const NUM_SHARDS: usize = 64;
const SHARD_MASK: usize = NUM_SHARDS - 1;

#[derive(Clone)]
pub struct CacheLookupHit {
    pub status: u16,
    pub age_secs: u64,
    pub body: Arc<[u8]>,
    pub content_encoding: Option<CompressionAlgorithm>,
    pub content_type: Option<Arc<[u8]>>,
    pub etag: Option<Arc<[u8]>>,
    pub location: Option<Arc<[u8]>>,
    pub last_modified: Option<Arc<[u8]>>,
    pub cache_control: Option<Arc<[u8]>>,
}

pub struct CacheStoreInput<'a> {
    pub key_hash: u128,
    pub status: u16,
    pub ttl_secs: u64,
    pub origin_age: u64,
    pub now_secs: u64,
    pub body: &'a [u8],
    pub upstream_encoding: Option<CompressionAlgorithm>,
    pub content_type: Option<&'a [u8]>,
    pub etag: Option<&'a [u8]>,
    pub location: Option<&'a [u8]>,
    pub last_modified: Option<&'a [u8]>,
    pub cache_control: Option<&'a [u8]>,
}

struct CacheSlot {
    status: u16,
    stored_at: u64,
    expires_at: u64,
    origin_age: u64,
    last_access: u64,
    approx_bytes: usize,
    upstream_encoding: Option<CompressionAlgorithm>,
    raw: Option<Arc<[u8]>>,
    gzip: Option<Arc<[u8]>>,
    br: Option<Arc<[u8]>>,
    zstd: Option<Arc<[u8]>>,
    content_type: Option<Arc<[u8]>>,
    etag: Option<Arc<[u8]>>,
    location: Option<Arc<[u8]>>,
    last_modified: Option<Arc<[u8]>>,
    cache_control: Option<Arc<[u8]>>,
}

impl CacheSlot {
    fn select_body(
        &self,
        accept_encoding: Option<&str>,
        preferred: &[CompressionAlgorithm],
    ) -> Option<(Arc<[u8]>, Option<CompressionAlgorithm>)> {
        if let Some(ae) = accept_encoding
            && !ae.is_empty()
            && let Some(alg) = negotiate_algorithm(ae, preferred)
        {
            let variant = match alg {
                CompressionAlgorithm::Zstd => self.zstd.as_ref(),
                CompressionAlgorithm::Brotli => self.br.as_ref(),
                CompressionAlgorithm::Gzip => self.gzip.as_ref(),
                CompressionAlgorithm::Deflate => None,
            };
            if let Some(buf) = variant {
                return Some((Arc::clone(buf), Some(alg)));
            }
        }
        if let Some(ref raw) = self.raw {
            if accept_encoding.is_none_or(is_identity_acceptable) {
                return Some((Arc::clone(raw), None));
            }
            return None;
        }
        if let Some(enc) = self.upstream_encoding {
            let matches_ae = accept_encoding.is_some_and(|ae| negotiate_algorithm(ae, &[enc]).is_some());
            if matches_ae {
                let buf = match enc {
                    CompressionAlgorithm::Zstd => self.zstd.as_ref(),
                    CompressionAlgorithm::Brotli => self.br.as_ref(),
                    CompressionAlgorithm::Gzip => self.gzip.as_ref(),
                    CompressionAlgorithm::Deflate => None,
                };
                return buf.map(|b| (Arc::clone(b), Some(enc)));
            }
        }
        None
    }
}

#[repr(C, align(64))]
struct CacheShard {
    entries: RwLock<FxHashMap<u128, CacheSlot>>,
}

pub struct HttpCacheStorage {
    shards: [CacheShard; NUM_SHARDS],
    max_bytes: usize,
    used_bytes: AtomicUsize,
    access_tick: AtomicU64,
    key_k0: u64,
    key_k1: u64,
}

impl HttpCacheStorage {
    pub fn new(max_bytes: usize) -> Self {
        let mut seed = [0u8; 16];
        if SystemRandom::new().fill(&mut seed).is_err() {
            let now = aurora_engine::clock::coarse_sec();
            let pid = std::process::id() as u64;
            seed[..8].copy_from_slice(&(now ^ pid.rotate_left(13)).to_le_bytes());
            seed[8..].copy_from_slice(&(now ^ 0x9E37_79B9_7F4A_7C15).to_le_bytes());
        }
        Self {
            shards: std::array::from_fn(|_| CacheShard {
                entries: RwLock::new(FxHashMap::default()),
            }),
            max_bytes: max_bytes.max(1024 * 1024),
            used_bytes: AtomicUsize::new(0),
            access_tick: AtomicU64::new(1),
            key_k0: u64::from_le_bytes(seed[..8].try_into().unwrap()),
            key_k1: u64::from_le_bytes(seed[8..].try_into().unwrap()),
        }
    }

    #[inline(always)]
    pub fn hash_keys(&self) -> (u64, u64) {
        (self.key_k0, self.key_k1)
    }

    #[inline(always)]
    fn shard_for(&self, key_hash: u128) -> &CacheShard {
        &self.shards[(key_hash as usize) & SHARD_MASK]
    }

    pub fn lookup(
        &self,
        key_hash: u128,
        now_secs: u64,
        accept_encoding: Option<&str>,
        preferred: &[CompressionAlgorithm],
    ) -> Option<CacheLookupHit> {
        let shard = self.shard_for(key_hash);
        let guard = shard.entries.read().unwrap_or_else(|e| e.into_inner());
        let slot = guard.get(&key_hash)?;
        if now_secs >= slot.expires_at {
            return None;
        }
        let (body, content_encoding) = slot.select_body(accept_encoding, preferred)?;
        let age_secs = slot
            .origin_age
            .saturating_add(now_secs.saturating_sub(slot.stored_at));
        Some(CacheLookupHit {
            status: slot.status,
            age_secs,
            body,
            content_encoding,
            content_type: slot.content_type.as_ref().map(Arc::clone),
            etag: slot.etag.as_ref().map(Arc::clone),
            location: slot.location.as_ref().map(Arc::clone),
            last_modified: slot.last_modified.as_ref().map(Arc::clone),
            cache_control: slot.cache_control.as_ref().map(Arc::clone),
        })
    }

    pub fn store(&self, input: CacheStoreInput<'_>) -> bool {
        if input.ttl_secs == 0 || input.body.len() > self.max_bytes / 4 {
            return false;
        }
        let body_arc: Arc<[u8]> = Arc::from(input.body);
        let meta_bytes = 256
            + input.content_type.map_or(0, <[u8]>::len)
            + input.etag.map_or(0, <[u8]>::len)
            + input.location.map_or(0, <[u8]>::len)
            + input.last_modified.map_or(0, <[u8]>::len)
            + input.cache_control.map_or(0, <[u8]>::len);
        let entry_bytes = body_arc.len().saturating_add(meta_bytes);
        let tick = self.access_tick.fetch_add(1, Ordering::Relaxed);

        let (raw, gzip, br, zstd) = match input.upstream_encoding {
            None => (Some(body_arc), None, None, None),
            Some(CompressionAlgorithm::Gzip) => (None, Some(body_arc), None, None),
            Some(CompressionAlgorithm::Brotli) => (None, None, Some(body_arc), None),
            Some(CompressionAlgorithm::Zstd) => (None, None, None, Some(body_arc)),
            Some(CompressionAlgorithm::Deflate) => return false,
        };

        let slot = CacheSlot {
            status: input.status,
            stored_at: input.now_secs,
            expires_at: input.now_secs.saturating_add(input.ttl_secs),
            origin_age: input.origin_age,
            last_access: tick,
            approx_bytes: entry_bytes,
            upstream_encoding: input.upstream_encoding,
            raw,
            gzip,
            br,
            zstd,
            content_type: input.content_type.map(Arc::from),
            etag: input.etag.map(Arc::from),
            location: input.location.map(Arc::from),
            last_modified: input.last_modified.map(Arc::from),
            cache_control: input.cache_control.map(Arc::from),
        };

        let shard = self.shard_for(input.key_hash);
        let mut guard = shard.entries.write().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = guard.insert(input.key_hash, slot) {
            self.used_bytes.fetch_sub(prev.approx_bytes, Ordering::Relaxed);
        }
        let new_used = self.used_bytes.fetch_add(entry_bytes, Ordering::Relaxed) + entry_bytes;
        if new_used > self.max_bytes {
            self.evict_shard(&mut guard, input.now_secs);
        }
        true
    }

    pub fn attach_precompressed(
        &self,
        key_hash: u128,
        stored_at: u64,
        gzip: Option<Arc<[u8]>>,
        br: Option<Arc<[u8]>>,
        zstd: Option<Arc<[u8]>>,
    ) {
        let shard = self.shard_for(key_hash);
        let mut guard = shard.entries.write().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = guard.get_mut(&key_hash) else {
            return;
        };
        if slot.stored_at != stored_at {
            return;
        }
        let mut added = 0usize;
        if let Some(g) = gzip
            && slot.gzip.is_none()
        {
            added += g.len();
            slot.gzip = Some(g);
        }
        if let Some(b) = br
            && slot.br.is_none()
        {
            added += b.len();
            slot.br = Some(b);
        }
        if let Some(z) = zstd
            && slot.zstd.is_none()
        {
            added += z.len();
            slot.zstd = Some(z);
        }
        if added > 0 {
            slot.approx_bytes = slot.approx_bytes.saturating_add(added);
            self.used_bytes.fetch_add(added, Ordering::Relaxed);
        }
    }

    pub fn schedule_precompression(
        self: &Arc<Self>,
        key_hash: u128,
        stored_at: u64,
        raw: Arc<[u8]>,
    ) {
        if raw.len() < 256 {
            return;
        }
        let storage = Arc::clone(self);
        let _ = crate::try_dispatch_shadow(crate::Task {
            name: "http_cache_precompress",
            task_weight: 0,
            fut: async move {
                let g = encode_gzip(&raw, 4)
                    .ok()
                    .filter(|b| b.len() < raw.len())
                    .map(|b| Arc::<[u8]>::from(b.as_ref()));
                let b = encode_brotli(&raw, 4)
                    .ok()
                    .filter(|b| b.len() < raw.len())
                    .map(|b| Arc::<[u8]>::from(b.as_ref()));
                let z = encode_zstd(&raw, 3)
                    .ok()
                    .filter(|b| b.len() < raw.len())
                    .map(|b| Arc::<[u8]>::from(b.as_ref()));
                storage.attach_precompressed(key_hash, stored_at, g, b, z);
            },
        });
    }

    fn evict_shard(&self, map: &mut FxHashMap<u128, CacheSlot>, now_secs: u64) {
        let mut freed = 0usize;
        map.retain(|_, v| {
            if now_secs >= v.expires_at {
                freed = freed.saturating_add(v.approx_bytes);
                false
            } else {
                true
            }
        });
        if freed > 0 {
            self.used_bytes.fetch_sub(freed, Ordering::Relaxed);
        }
        if self.used_bytes.load(Ordering::Relaxed) <= self.max_bytes || map.is_empty() {
            return;
        }
        let victim = map
            .iter()
            .min_by_key(|(_, v)| v.last_access)
            .map(|(&k, _)| k);
        if let Some(vk) = victim
            && let Some(removed) = map.remove(&vk)
        {
            self.used_bytes
                .fetch_sub(removed.approx_bytes, Ordering::Relaxed);
        }
    }
}

pub struct HttpCacheRegistry {
    zones: RwLock<FxHashMap<String, Arc<HttpCacheStorage>>>,
}

impl HttpCacheRegistry {
    pub fn global() -> &'static Self {
        static REGISTRY: OnceLock<HttpCacheRegistry> = OnceLock::new();
        REGISTRY.get_or_init(|| Self {
            zones: RwLock::new(FxHashMap::default()),
        })
    }

    pub fn get_or_create(&self, zone: &str, max_bytes: usize) -> Arc<HttpCacheStorage> {
        {
            let guard = self.zones.read().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = guard.get(zone) {
                return Arc::clone(s);
            }
        }
        let mut guard = self.zones.write().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            guard
                .entry(zone.to_string())
                .or_insert_with(|| Arc::new(HttpCacheStorage::new(max_bytes))),
        )
    }
}
