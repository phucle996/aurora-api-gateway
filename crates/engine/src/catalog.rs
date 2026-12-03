use std::sync::{Arc, RwLock};

const fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash
}

pub const UNMATCHED_ROUTE_HASH: u32 = fnv1a_32(b"unmatched");

#[derive(Clone, Default)]
pub struct RouteCatalog {
    routes: Box<[Box<str>]>,
    route_hashes: Box<[u32]>,
}

impl RouteCatalog {
    pub fn build<'a>(items: impl IntoIterator<Item = &'a str>) -> Arc<Self> {
        let routes = items
            .into_iter()
            .map(|s| s.to_string().into_boxed_str())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let route_hashes = routes
            .iter()
            .map(|s| fnv1a_32(s.as_bytes()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Arc::new(Self {
            routes,
            route_hashes,
        })
    }

    #[inline]
    pub fn route_bytes(&self, route_id: u16) -> &[u8] {
        self.routes
            .get(route_id as usize)
            .map(|s| s.as_bytes())
            .unwrap_or(b"unmatched")
    }

    #[inline]
    pub fn route_hash(&self, route_id: u16) -> u32 {
        self.route_hashes
            .get(route_id as usize)
            .copied()
            .unwrap_or(UNMATCHED_ROUTE_HASH)
    }
}

#[derive(Clone, Default)]
pub struct UpstreamCatalog {
    upstreams: Box<[Box<str>]>,
}

impl UpstreamCatalog {
    pub fn build<'a>(items: impl IntoIterator<Item = &'a str>) -> Arc<Self> {
        let upstreams = items
            .into_iter()
            .map(|s| s.to_string().into_boxed_str())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Arc::new(Self { upstreams })
    }
}

static GLOBAL_ROUTES: RwLock<Option<Arc<RouteCatalog>>> = RwLock::new(None);
static GLOBAL_UPSTREAMS: RwLock<Option<Arc<UpstreamCatalog>>> = RwLock::new(None);

pub fn set_global_route_catalog(cat: Arc<RouteCatalog>) {
    *GLOBAL_ROUTES.write().unwrap_or_else(|e| e.into_inner()) = Some(cat);
}

pub fn set_global_upstream_catalog(cat: Arc<UpstreamCatalog>) {
    *GLOBAL_UPSTREAMS.write().unwrap_or_else(|e| e.into_inner()) = Some(cat);
}

#[inline]
pub fn with_route_catalog<F, R>(f: F) -> R
where
    F: FnOnce(Option<&RouteCatalog>) -> R,
{
    let guard = GLOBAL_ROUTES.read().unwrap_or_else(|e| e.into_inner());
    f(guard.as_deref())
}

#[inline]
pub fn with_route_bytes<F, R>(route_id: u16, f: F) -> R
where
    F: FnOnce(&[u8]) -> R,
{
    let guard = GLOBAL_ROUTES.read().unwrap_or_else(|e| e.into_inner());
    let bytes = guard
        .as_ref()
        .and_then(|c| c.routes.get(route_id as usize))
        .map(|s| s.as_bytes())
        .unwrap_or(b"unmatched");
    f(bytes)
}

#[inline]
pub fn with_upstream_bytes<F, R>(upstream_id: u16, f: F) -> R
where
    F: FnOnce(&[u8]) -> R,
{
    let guard = GLOBAL_UPSTREAMS.read().unwrap_or_else(|e| e.into_inner());
    let bytes = guard
        .as_ref()
        .and_then(|c| c.upstreams.get(upstream_id as usize))
        .map(|s| s.as_bytes())
        .unwrap_or(b"unassigned");
    f(bytes)
}
