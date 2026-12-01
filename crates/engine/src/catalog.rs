//! Global Route & Upstream String Catalogs for Telemetry Exporters (`aurora_engine::catalog`).

use parking_lot::RwLock;
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct RouteCatalog {
    routes: Box<[Box<str>]>,
}

impl RouteCatalog {
    pub fn build<'a>(items: impl IntoIterator<Item = &'a str>) -> Arc<Self> {
        let routes = items
            .into_iter()
            .map(|s| s.to_string().into_boxed_str())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Arc::new(Self { routes })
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
    *GLOBAL_ROUTES.write() = Some(cat);
}

pub fn set_global_upstream_catalog(cat: Arc<UpstreamCatalog>) {
    *GLOBAL_UPSTREAMS.write() = Some(cat);
}

#[inline]
pub fn with_route_bytes<F, R>(route_id: u16, f: F) -> R
where
    F: FnOnce(&[u8]) -> R,
{
    let guard = GLOBAL_ROUTES.read();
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
    let guard = GLOBAL_UPSTREAMS.read();
    let bytes = guard
        .as_ref()
        .and_then(|c| c.upstreams.get(upstream_id as usize))
        .map(|s| s.as_bytes())
        .unwrap_or(b"unassigned");
    f(bytes)
}
