//! Data-Oriented Contiguous Host + Path Radix Router (`radix`).
//!
//! Zero heap pointer-chasing and zero `HashMap` lookups on the request hot path:
//! - All host strings are compacted lowercase in `host_bytes: Box<[u8]>`.
//! - `exact_hosts` is lexicographically sorted for cache-friendly binary search.
//! - `wildcard_hosts` is sorted by descending domain specificity (`a.b.c` > `*.b.c` > `*.c`).
//! - All path radix trees for every host are packed into one contiguous `FlatRadixArena`:
//!   `radix_nodes: Box<[FlatRadixNode]>` (16 bytes/node = 4 nodes per cacheline),
//!   `radix_edges: Box<[RadixEdge]>` (8 bytes/edge),
//!   `radix_bytes: Box<[u8]>`.

use std::cmp::Ordering;

pub const INVALID_NODE_ID: u32 = u32::MAX;
pub const INVALID_PLAN_ID: u32 = u32::MAX;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostEntry {
    pub host_off: u32,
    pub host_len: u16,
    /// 0 = exact, 1 = wildcard suffix (`*.example.com`)
    pub match_kind: u8,
    pub _pad: u8,
    pub radix_root: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadixEdge {
    pub first_byte: u8,
    pub _pad: [u8; 3],
    pub child_node: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlatRadixNode {
    pub prefix_off: u32,
    pub children_off: u32,
    pub plan_id: u32,
    pub prefix_len: u16,
    pub children_len: u16,
}

const _: () = assert!(std::mem::size_of::<FlatRadixNode>() == 16);
const _: () = assert!(std::mem::size_of::<RadixEdge>() == 8);

#[derive(Debug, Clone)]
pub struct FlatHostRouter {
    host_bytes: Box<[u8]>,
    exact_hosts: Box<[HostEntry]>,
    wildcard_hosts: Box<[HostEntry]>,
    default_radix_root: u32,
    radix_bytes: Box<[u8]>,
    radix_edges: Box<[RadixEdge]>,
    radix_nodes: Box<[FlatRadixNode]>,
}

impl Default for FlatHostRouter {
    fn default() -> Self {
        Self::compile(&[])
    }
}

type HostRouteGroup = (String, Vec<(Vec<u8>, u32)>);

impl FlatHostRouter {
    /// Compiles `(host_pattern, path_prefix, plan_id)` tuples into contiguous cache-aligned arenas.
    ///
    /// Duplicate `(host_pattern, path_prefix)` entries keep the last specified `plan_id`.
    pub fn compile(routes: &[(&str, &str, u32)]) -> Self {
        let mut exact_groups: Vec<HostRouteGroup> = Vec::new();
        let mut wild_groups: Vec<HostRouteGroup> = Vec::new();
        let mut default_routes: Vec<(Vec<u8>, u32)> = Vec::new();

        for &(raw_host, raw_path, plan_id) in routes {
            let norm_host = normalize_host_pattern(raw_host);
            let norm_path = normalize_path_prefix(raw_path);

            if norm_host == "*" || norm_host.is_empty() {
                insert_or_replace_route(&mut default_routes, norm_path, plan_id);
            } else if norm_host.starts_with("*.") {
                upsert_host_route(&mut wild_groups, &norm_host, norm_path, plan_id);
            } else {
                upsert_host_route(&mut exact_groups, &norm_host, norm_path, plan_id);
            }
        }

        exact_groups.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        wild_groups.sort_unstable_by(|a, b| {
            // Descending host pattern length puts more specific wildcards first (`*.api.a.com` before `*.a.com`).
            b.0.len()
                .cmp(&a.0.len())
                .then_with(|| a.0.as_bytes().cmp(b.0.as_bytes()))
        });

        let mut host_bytes = Vec::new();
        let mut radix_bytes = Vec::new();
        let mut radix_edges = Vec::new();
        let mut radix_nodes = Vec::new();

        let exact_hosts: Vec<HostEntry> = exact_groups
            .into_iter()
            .map(|(h, r)| {
                let root = build_radix_subtree(&r, &mut radix_bytes, &mut radix_edges, &mut radix_nodes);
                push_host_entry(&mut host_bytes, &h, 0, root)
            })
            .collect();

        let wildcard_hosts: Vec<HostEntry> = wild_groups
            .into_iter()
            .map(|(h, r)| {
                let root = build_radix_subtree(&r, &mut radix_bytes, &mut radix_edges, &mut radix_nodes);
                push_host_entry(&mut host_bytes, &h, 1, root)
            })
            .collect();

        let default_radix_root = if default_routes.is_empty() {
            INVALID_NODE_ID
        } else {
            build_radix_subtree(
                &default_routes,
                &mut radix_bytes,
                &mut radix_edges,
                &mut radix_nodes,
            )
        };

        Self {
            host_bytes: host_bytes.into_boxed_slice(),
            exact_hosts: exact_hosts.into_boxed_slice(),
            wildcard_hosts: wildcard_hosts.into_boxed_slice(),
            default_radix_root,
            radix_bytes: radix_bytes.into_boxed_slice(),
            radix_edges: radix_edges.into_boxed_slice(),
            radix_nodes: radix_nodes.into_boxed_slice(),
        }
    }

    /// Looks up the most specific `plan_id` for `(host, path)` with zero allocations.
    #[inline]
    pub fn lookup(&self, raw_host: &[u8], raw_path: &[u8]) -> Option<u32> {
        let mut host_buf = [0u8; 256];
        let host = normalize_request_host(raw_host, &mut host_buf);
        let path = trim_path_query(raw_path);

        if !host.is_empty() {
            if let Ok(idx) = self.exact_hosts.binary_search_by(|entry| {
                let s = entry.host_off as usize;
                let e = s + entry.host_len as usize;
                self.host_bytes[s..e].cmp(host)
            }) && let Some(plan) = self.lookup_radix(self.exact_hosts[idx].radix_root, path)
            {
                return Some(plan);
            }

            for entry in self.wildcard_hosts.iter() {
                let s = entry.host_off as usize;
                let e = s + entry.host_len as usize;
                if wildcard_host_matches(&self.host_bytes[s..e], host)
                    && let Some(plan) = self.lookup_radix(entry.radix_root, path)
                {
                    return Some(plan);
                }
            }
        }

        if self.default_radix_root != INVALID_NODE_ID {
            return self.lookup_radix(self.default_radix_root, path);
        }

        None
    }

    #[inline]
    fn lookup_radix(&self, root_id: u32, path: &[u8]) -> Option<u32> {
        if root_id == INVALID_NODE_ID || (root_id as usize) >= self.radix_nodes.len() {
            return None;
        }

        let mut node_idx = root_id as usize;
        let mut best_plan: Option<u32> = None;
        let mut remaining = if path.is_empty() { b"/" as &[u8] } else { path };

        loop {
            let node = &self.radix_nodes[node_idx];
            let p_start = node.prefix_off as usize;
            let p_end = p_start + node.prefix_len as usize;
            let prefix = &self.radix_bytes[p_start..p_end];

            if !remaining.starts_with(prefix) {
                break;
            }
            remaining = &remaining[prefix.len()..];

            if node.plan_id != INVALID_PLAN_ID {
                // Boundary check for segment prefixes (`/api` must match `/api` or `/api/v1`, not `/apiv2`),
                // except `/` which matches all paths and prefixes ending with `/`.
                let boundary_ok = prefix.is_empty()
                    || prefix == b"/"
                    || prefix.ends_with(b"/")
                    || remaining.is_empty()
                    || remaining[0] == b'/';
                if boundary_ok {
                    best_plan = Some(node.plan_id);
                }
            }

            if remaining.is_empty() || node.children_len == 0 {
                break;
            }

            let next_byte = remaining[0];
            let c_start = node.children_off as usize;
            let c_end = c_start + node.children_len as usize;
            let edges = &self.radix_edges[c_start..c_end];

            match find_edge(edges, next_byte) {
                Some(child) => node_idx = child as usize,
                None => break,
            }
        }

        best_plan
    }

    pub fn node_count(&self) -> usize {
        self.radix_nodes.len()
    }
}

#[inline]
fn find_edge(edges: &[RadixEdge], first_byte: u8) -> Option<u32> {
    if edges.len() <= 8 {
        for edge in edges {
            if edge.first_byte == first_byte {
                return Some(edge.child_node);
            }
        }
        None
    } else {
        edges
            .binary_search_by_key(&first_byte, |e| e.first_byte)
            .ok()
            .map(|i| edges[i].child_node)
    }
}

#[inline]
fn trim_path_query(path: &[u8]) -> &[u8] {
    match path.iter().position(|&b| b == b'?') {
        Some(q) => &path[..q],
        None => path,
    }
}

#[inline]
fn normalize_request_host<'a>(raw: &[u8], buf: &'a mut [u8; 256]) -> &'a [u8] {
    let trimmed = trim_ascii(raw);
    if trimmed.is_empty() {
        return &[];
    }

    // Strip port unless IPv6 bracketed without trailing port.
    let without_port = if let Some(b'[') = trimmed.first() {
        if let Some(close) = trimmed.iter().position(|&b| b == b']') {
            &trimmed[..=close]
        } else {
            trimmed
        }
    } else if let Some(colon) = trimmed.iter().position(|&b| b == b':') {
        &trimmed[..colon]
    } else {
        trimmed
    };

    let without_dot = match without_port.strip_suffix(b".") {
        Some(s) => s,
        None => without_port,
    };

    let n = without_dot.len();
    if n > buf.len() {
        return &[];
    }
    for i in 0..n {
        buf[i] = without_dot[i].to_ascii_lowercase();
    }
    &buf[..n]
}

#[inline]
fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = s.split_first() {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = s.split_last() {
        if last.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

#[inline]
fn wildcard_host_matches(pattern: &[u8], req_host: &[u8]) -> bool {
    // `pattern` starts with `*.`, e.g. `*.example.com`
    let suffix = &pattern[1..]; // `.example.com`
    req_host.len() > suffix.len() && req_host.ends_with(suffix)
}

fn normalize_host_pattern(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(stripped) = s.strip_suffix('.') {
        s = stripped.to_string();
    }
    if s.is_empty() {
        "*".to_string()
    } else {
        s
    }
}

fn normalize_path_prefix(raw: &str) -> Vec<u8> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return b"/".to_vec();
    }
    let bytes = trimmed.as_bytes();
    if bytes[0] == b'/' {
        bytes.to_vec()
    } else {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        out.push(b'/');
        out.extend_from_slice(bytes);
        out
    }
}

fn upsert_host_route(
    groups: &mut Vec<HostRouteGroup>,
    host: &str,
    path: Vec<u8>,
    plan_id: u32,
) {
    if let Some((_, routes)) = groups.iter_mut().find(|(h, _)| h == host) {
        insert_or_replace_route(routes, path, plan_id);
    } else {
        groups.push((host.to_string(), vec![(path, plan_id)]));
    }
}

fn insert_or_replace_route(routes: &mut Vec<(Vec<u8>, u32)>, path: Vec<u8>, plan_id: u32) {
    if let Some(existing) = routes.iter_mut().find(|(p, _)| *p == path) {
        existing.1 = plan_id;
    } else {
        routes.push((path, plan_id));
    }
}

fn push_host_entry(host_bytes: &mut Vec<u8>, host: &str, match_kind: u8, radix_root: u32) -> HostEntry {
    let off = u32::try_from(host_bytes.len()).expect("host table exceeds u32 offset");
    let host_len = u16::try_from(host.len()).expect("host pattern exceeds u16 length");
    host_bytes.extend_from_slice(host.as_bytes());
    HostEntry {
        host_off: off,
        host_len,
        match_kind,
        _pad: 0,
        radix_root,
    }
}

struct TempNode {
    prefix: Vec<u8>,
    plan_id: u32,
    children: Vec<TempNode>,
}

impl TempNode {
    fn new(prefix: Vec<u8>, plan_id: u32) -> Self {
        Self {
            prefix,
            plan_id,
            children: Vec::new(),
        }
    }

    fn insert(&mut self, mut key: &[u8], plan_id: u32) {
        if key.is_empty() {
            self.plan_id = plan_id;
            return;
        }
        let first = key[0];
        if let Some(child_idx) = self.children.iter().position(|c| c.prefix[0] == first) {
            let child = &mut self.children[child_idx];
            let lcp = longest_common_prefix(&child.prefix, key);
            if lcp == child.prefix.len() {
                key = &key[lcp..];
                child.insert(key, plan_id);
                return;
            }
            // Split child node
            let remaining_child_prefix = child.prefix[lcp..].to_vec();
            let old_plan = child.plan_id;
            let old_children = std::mem::take(&mut child.children);

            child.prefix.truncate(lcp);
            child.plan_id = INVALID_PLAN_ID;
            child.children.push(TempNode {
                prefix: remaining_child_prefix,
                plan_id: old_plan,
                children: old_children,
            });

            let suffix = &key[lcp..];
            if suffix.is_empty() {
                child.plan_id = plan_id;
            } else {
                child.children.push(TempNode::new(suffix.to_vec(), plan_id));
            }
        } else {
            self.children.push(TempNode::new(key.to_vec(), plan_id));
        }
    }
}

fn longest_common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

fn build_radix_subtree(
    routes: &[(Vec<u8>, u32)],
    radix_bytes: &mut Vec<u8>,
    radix_edges: &mut Vec<RadixEdge>,
    radix_nodes: &mut Vec<FlatRadixNode>,
) -> u32 {
    let mut root = TempNode::new(Vec::new(), INVALID_PLAN_ID);
    for (path, plan_id) in routes {
        root.insert(path, *plan_id);
    }
    flatten_temp_node(&root, radix_bytes, radix_edges, radix_nodes)
}

fn flatten_temp_node(
    node: &TempNode,
    radix_bytes: &mut Vec<u8>,
    radix_edges: &mut Vec<RadixEdge>,
    radix_nodes: &mut Vec<FlatRadixNode>,
) -> u32 {
    let my_idx = radix_nodes.len() as u32;
    let prefix_off = radix_bytes.len() as u32;
    radix_bytes.extend_from_slice(&node.prefix);

    radix_nodes.push(FlatRadixNode {
        prefix_off,
        children_off: 0,
        plan_id: node.plan_id,
        prefix_len: u16::try_from(node.prefix.len()).expect("radix prefix exceeds u16 length"),
        children_len: u16::try_from(node.children.len()).expect("radix children exceed u16 length"),
    });

    if !node.children.is_empty() {
        let mut sorted_children: Vec<&TempNode> = node.children.iter().collect();
        sorted_children.sort_unstable_by(|a, b| match (a.prefix.first(), b.prefix.first()) {
            (Some(x), Some(y)) => x.cmp(y),
            _ => Ordering::Equal,
        });

        let mut child_ids = Vec::with_capacity(sorted_children.len());
        for child in &sorted_children {
            let cid = flatten_temp_node(child, radix_bytes, radix_edges, radix_nodes);
            child_ids.push((child.prefix[0], cid));
        }

        let children_off = radix_edges.len() as u32;
        for (first_byte, child_node) in child_ids {
            radix_edges.push(RadixEdge {
                first_byte,
                _pad: [0; 3],
                child_node,
            });
        }
        radix_nodes[my_idx as usize].children_off = children_off;
    }

    my_idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_flat_host_router_exact_wildcard_and_prefix() {
        let router = FlatHostRouter::compile(&[
            ("*", "/", 0),
            ("*", "/api", 1),
            ("*", "/api/v2", 2),
            ("*.example.com", "/", 10),
            ("*.example.com", "/admin", 11),
            ("api.example.com", "/v1", 20),
        ]);

        assert_eq!(router.lookup(b"api.example.com:8443", b"/v1/users?id=1"), Some(20));
        // Falls back to `*` if exact host matches host but not `/unknown`? No: exact host only defines `/v1`,
        // so fallback checks wildcard then default!
        assert_eq!(router.lookup(b"api.example.com", b"/admin/panel"), Some(11));
        assert_eq!(router.lookup(b"api.example.com", b"/other"), Some(10));
        assert_eq!(router.lookup(b"other.org", b"/api/v2/items"), Some(2));
        // Boundary guard: `/apiv2` must NOT match `/api`, only `/`.
        assert_eq!(router.lookup(b"other.org", b"/apiv2"), Some(0));
    }

    #[test]
    fn proof_engine_bug_overlong_host_must_not_truncate_match() {
        let exact_256 = "a".repeat(256);
        let overlong_host = format!("{exact_256}.attacker.example");
        let router = FlatHostRouter::compile(&[(exact_256.as_str(), "/", 99)]);
        assert_eq!(
            router.lookup(overlong_host.as_bytes(), b"/"),
            None,
            "host > 256 bytes must not truncate to match a 256-byte exact host"
        );
    }
}
