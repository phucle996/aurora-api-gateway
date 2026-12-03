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

#[derive(Clone, Copy)]
struct RouteMeta {
    off: u32,
    len: u32,
    hash: u32,
}

#[derive(Clone, Default)]
pub struct RouteCatalog {
    bytes: Box<[u8]>,
    meta: Box<[RouteMeta]>,
}

impl RouteCatalog {
    pub fn build<'a>(items: impl IntoIterator<Item = &'a str>) -> Arc<Self> {
        let mut bytes = Vec::new();
        let mut meta = Vec::new();
        for item in items {
            let raw = item.as_bytes();
            let off = u32::try_from(bytes.len()).expect("route catalog exceeds u32 offset");
            let len = u32::try_from(raw.len()).expect("route name exceeds u32 length");
            bytes.extend_from_slice(raw);
            meta.push(RouteMeta {
                off,
                len,
                hash: fnv1a_32(raw),
            });
        }
        Arc::new(Self {
            bytes: bytes.into_boxed_slice(),
            meta: meta.into_boxed_slice(),
        })
    }

    #[inline]
    pub fn route_bytes(&self, route_id: u16) -> &[u8] {
        let Some(m) = self.meta.get(route_id as usize) else {
            return b"unmatched";
        };
        let start = m.off as usize;
        &self.bytes[start..start + m.len as usize]
    }

    #[inline]
    pub fn route_hash(&self, route_id: u16) -> u32 {
        self.meta
            .get(route_id as usize)
            .map(|m| m.hash)
            .unwrap_or(UNMATCHED_ROUTE_HASH)
    }
}

static GLOBAL_ROUTES: RwLock<Option<Arc<RouteCatalog>>> = RwLock::new(None);

pub fn set_global_route_catalog(cat: Arc<RouteCatalog>) {
    *GLOBAL_ROUTES.write().unwrap_or_else(|e| e.into_inner()) = Some(cat);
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
        .as_deref()
        .map(|c| c.route_bytes(route_id))
        .unwrap_or(b"unmatched");
    f(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_catalog() {
        let cat = RouteCatalog::build(["/health", "/api/v1"]);
        assert_eq!(cat.route_bytes(0), b"/health");
        assert_eq!(cat.route_bytes(1), b"/api/v1");
        assert_eq!(cat.route_bytes(9), b"unmatched");
        assert_eq!(cat.route_hash(9), UNMATCHED_ROUTE_HASH);
        assert_ne!(cat.route_hash(0), cat.route_hash(1));
    }
}
