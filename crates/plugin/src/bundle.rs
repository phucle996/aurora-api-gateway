//! Wire Bundle Snapshot & Compiled Dataplane Space (`aurora_plugin::bundle`).
//!
//! Compiles `CompiledBundleSnapshot` / binary SHM bundles into contiguous DOD memory
//! for the 3-phase NGINX C↔FFI pipeline:
//!
//! ```text
//!   Binary SHM Bundle Wire Layout (`pack_compiled_bundle_shm` -> `compile_bundle_from_shm`)
//!   ┌─────────────────────────────────────────────────────────────────────────┐
//!   │ #[repr(C)] BundleShmWireHeader (24 bytes)                               │
//!   │   magic(4)="AURB" | version(4) | generation(8) | etp_len(4) | body(4)   │
//!   ├─────────────────────────────────────────────────────────────────────────┤
//!   │ [etp_len bytes]   #[repr(C)] ShmEtpImageHeader + slots + DER/bincode    │
//!   │ [body_len bytes]  bincode(CompiledBundlePayload: plugins + routes)      │
//!   └─────────────────────────────────────────────────────────────────────────┘
//!         │
//!         ▼  (Dataplane FFI reload — zero JSON / zero PEM / zero hex decode)
//!   CompiledGatewaySpace
//!   ├── plans[plan_id]: #[repr(C, align(64))] CompiledRoutePlan (64 bytes = 1 L1d cache line)
//!   │     ├── 0..12 : max_compress_body_bytes(4) | upstream_off(2) | egress_flags(2)
//!   │     │           upstream_len(1) | ingress_len(1) | egress_len(1) | _pad(1)
//!   │     └── 12..64: plugin_ids: [u16; 26]  [0..ingress_len | ingress_len..+egress_len]
//!   ├── ingress: Box<[IngressPlugin]>     (indexed by dense u16)
//!   ├── egress:  Box<[Arc<dyn EgressPlugin>]> (indexed by dense u16)
//!   ├── upstreams: Box<[Box<str>]>        (contiguous table indexed by upstream_off..+len)
//!   ├── router: FlatHostRouter
//!   └── etp_registry: Arc<EtpRegistry>
//! ```

use std::sync::Arc;

use aurora_engine::catalog::RouteCatalog;
use aurora_engine::{Action, FlatHostRouter, HeaderView, L7Request, L7Response, RequestState};
use aurora_etp::{EtpEntryConfig, EtpRegistry};
use serde::{Deserialize, Serialize};

use crate::config::PluginConfig;
use crate::egress::{EgressPlugin, owns_kind as egress_owns_kind};
use crate::error::PluginError;
use crate::factory::{LoadedPlugin, instantiate_plugin};
use crate::ingress::{IngressPlugin, run_ingress_ids, target_init};

pub const BUNDLE_SCHEMA_VERSION: u32 = 5;
pub const BUNDLE_SHM_WIRE_MAGIC: u32 = 0x4155_5242; // "AURB"
pub const DEFAULT_MAX_COMPRESS_BODY_BYTES: u32 = 2 * 1024 * 1024; // 2 MiB
pub const MAX_INLINE_PLUGINS_PER_ROUTE: usize = 26;

pub const INGRESS_FLAG_BODY: u8 = 1 << 0;
pub const INGRESS_FLAG_BODY_SHA256: u8 = 1 << 1;
pub const INGRESS_FLAG_REQUIRE_CONTENT_LENGTH: u8 = 1 << 2;
pub const INGRESS_FLAG_BODY_LIMIT: u8 = 1 << 3;
pub const INGRESS_FLAG_BODY_FULL: u8 = 1 << 4;

pub const EGRESS_FLAG_HEAD: u16 = 1 << 0;
pub const EGRESS_FLAG_BODY: u16 = 1 << 1;

/// Fixed 24-byte `#[repr(C)]` SHM wire header framing the precompiled ETP SHM image
/// and `bincode` plugin/route payload so Dataplane reload avoids JSON/PEM/hex parsing.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BundleShmWireHeader {
    magic: u32,
    version: u32,
    generation: u64,
    etp_shm_len: u32,
    payload_len: u32,
}

const _: () = assert!(std::mem::size_of::<BundleShmWireHeader>() == 24);

impl BundleShmWireHeader {
    #[inline(always)]
    const fn to_le(self) -> Self {
        Self {
            magic: self.magic.to_le(),
            version: self.version.to_le(),
            generation: self.generation.to_le(),
            etp_shm_len: self.etp_shm_len.to_le(),
            payload_len: self.payload_len.to_le(),
        }
    }

    #[inline(always)]
    const fn decode_le(self) -> Self {
        Self {
            magic: u32::from_le(self.magic),
            version: u32::from_le(self.version),
            generation: u64::from_le(self.generation),
            etp_shm_len: u32::from_le(self.etp_shm_len),
            payload_len: u32::from_le(self.payload_len),
        }
    }
}

/// Binary-serializable (`bincode`) plugin and route segment paired with a `#[repr(C)]`
/// SHM ETP image inside `pack_compiled_bundle_shm`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledBundlePayload {
    #[serde(default)]
    pub ingress_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub egress_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub background_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub routes: Vec<RoutePlanConfig>,
}

/// Packs precompiled `#[repr(C)]` ETP SHM bytes and plugin/route configs into a single
/// zero-JSON binary SHM payload ready for `BundleShmWriter::publish`.
pub fn pack_compiled_bundle_shm(
    etp_shm_bytes: &[u8],
    snap: &CompiledBundleSnapshot,
) -> Result<Vec<u8>, PluginError> {
    if snap.version != BUNDLE_SCHEMA_VERSION {
        return Err(PluginError::Config(format!(
            "Unsupported bundle version {} (expected {BUNDLE_SCHEMA_VERSION})",
            snap.version
        )));
    }
    let payload = CompiledBundlePayload {
        ingress_plugins: snap.ingress_plugins.clone(),
        egress_plugins: snap.egress_plugins.clone(),
        background_plugins: snap.background_plugins.clone(),
        routes: snap.routes.clone(),
    };
    let encoded_payload = bincode::serialize(&payload)
        .map_err(|e| PluginError::Config(format!("Failed to serialize bundle payload: {e}")))?;

    let etp_shm_len = u32::try_from(etp_shm_bytes.len())
        .map_err(|_| PluginError::Config("ETP SHM image exceeds u32::MAX".into()))?;
    let payload_len = u32::try_from(encoded_payload.len())
        .map_err(|_| PluginError::Config("Bundle payload exceeds u32::MAX".into()))?;

    let header = BundleShmWireHeader {
        magic: BUNDLE_SHM_WIRE_MAGIC,
        version: snap.version,
        generation: snap.generation,
        etp_shm_len,
        payload_len,
    }
    .to_le();

    let hdr_bytes = unsafe {
        std::slice::from_raw_parts(
            (&header as *const BundleShmWireHeader).cast::<u8>(),
            std::mem::size_of::<BundleShmWireHeader>(),
        )
    };
    let mut out =
        Vec::with_capacity(hdr_bytes.len() + etp_shm_bytes.len() + encoded_payload.len());
    out.extend_from_slice(hdr_bytes);
    out.extend_from_slice(etp_shm_bytes);
    out.extend_from_slice(&encoded_payload);
    Ok(out)
}

/// Synchronously compiles `snap.etps` (without async DNS lookup) and packs the full
/// binary SHM bundle (`pack_compiled_bundle_shm`) for tests and synchronous producers.
pub fn pack_snapshot_to_shm(snap: &CompiledBundleSnapshot) -> Result<Vec<u8>, PluginError> {
    let etp_shm = aurora_etp::shm::compile_etps_to_shm(&snap.etps)
        .map_err(|e| PluginError::Config(format!("ETP SHM compile failed: {e}")))?;
    pack_compiled_bundle_shm(&etp_shm, snap)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutePlanConfig {
    pub name: String,
    pub host: String,
    pub path_prefix: String,
    #[serde(default)]
    pub ingress_ids: Vec<u16>,
    #[serde(default)]
    pub egress_ids: Vec<u16>,
    #[serde(default)]
    pub upstreams: Vec<String>,
    #[serde(default = "default_max_compress_bytes")]
    pub max_compress_body_bytes: u32,
}

fn default_max_compress_bytes() -> u32 {
    DEFAULT_MAX_COMPRESS_BODY_BYTES
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledBundleSnapshot {
    pub version: u32,
    pub generation: u64,
    #[serde(default)]
    pub etps: Vec<EtpEntryConfig>,
    #[serde(default)]
    pub ingress_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub egress_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub background_plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub routes: Vec<RoutePlanConfig>,
}

/// Fixed 64-byte (single L1d cache-line) per-route execution plan holding metadata
/// and back-to-back inline dense `u16` plugin IDs for Ingress and Egress phases.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug)]
pub struct CompiledRoutePlan {
    pub max_compress_body_bytes: u32,
    pub upstream_off: u16,
    pub egress_flags: u16,
    pub upstream_len: u8,
    pub ingress_len: u8,
    pub egress_len: u8,
    pub ingress_flags: u8,
    pub plugin_ids: [u16; MAX_INLINE_PLUGINS_PER_ROUTE],
}

const _: () = assert!(std::mem::size_of::<CompiledRoutePlan>() == 64);
const _: () = assert!(std::mem::align_of::<CompiledRoutePlan>() == 64);

impl CompiledRoutePlan {
    #[inline(always)]
    pub fn ingress_slice(&self) -> &[u16] {
        &self.plugin_ids[..self.ingress_len as usize]
    }

    #[inline(always)]
    pub fn egress_slice(&self) -> &[u16] {
        let s = self.ingress_len as usize;
        let e = s + self.egress_len as usize;
        &self.plugin_ids[s..e]
    }
}

pub struct CompiledGatewaySpace {
    pub generation: u64,
    pub etp_registry: Arc<EtpRegistry>,
    pub ingress: Box<[IngressPlugin]>,
    pub egress: Box<[Arc<dyn EgressPlugin>]>,
    pub egress_flags_by_id: Box<[u16]>,
    pub upstreams: Box<[Box<str>]>,
    pub plans: Box<[CompiledRoutePlan]>,
    pub route_max_payload_hash: Box<[u64]>,
    pub route_max_body_bytes: Box<[u64]>,
    pub router: FlatHostRouter,
    pub route_catalog: Arc<RouteCatalog>,
    pub background: Vec<LoadedPlugin>,
}

pub enum SpaceIngressStep<'a> {
    Finished(Action, Option<&'a str>),
    Suspended {
        next_idx: usize,
        targets: u32,
        job: crate::ingress::AsyncIngressJob,
        upstream: Option<&'a str>,
    },
}

impl CompiledGatewaySpace {
    #[inline]
    pub fn lookup_plan(&self, host: &[u8], path: &[u8]) -> Option<u32> {
        self.router.lookup(host, path)
    }

    #[inline]
    pub fn run_ingress(&self, plan_id: u32, req: &mut L7Request<'_>) -> (Action, Option<&str>) {
        let Some(plan) = self.plans.get(plan_id as usize) else {
            return (Action::Continue, None);
        };
        let ids = plan.ingress_slice();

        let mut targets = target_init(aurora_engine::UNASSIGNED_UPSTREAM_ID);
        let action = run_ingress_ids(&self.ingress, ids, req, &mut targets);
        let us = plan.upstream_off as usize;
        let ue = us + plan.upstream_len as usize;
        let upstream = crate::ingress::target_primary(targets)
            .and_then(|idx| self.upstreams[us..ue].get(idx as usize).map(|b| b.as_ref()));
        (action, upstream)
    }

    #[inline]
    pub fn run_ingress_from(
        &self,
        plan_id: u32,
        start_idx: usize,
        mut targets: u32,
        req: &mut L7Request<'_>,
    ) -> SpaceIngressStep<'_> {
        let Some(plan) = self.plans.get(plan_id as usize) else {
            return SpaceIngressStep::Finished(Action::Continue, None);
        };
        let ids = plan.ingress_slice();
        let us = plan.upstream_off as usize;
        let ue = us + plan.upstream_len as usize;

        for (offset, &pid) in ids.get(start_idx..).unwrap_or(&[]).iter().enumerate() {
            let Some(plugin) = self.ingress.get(pid as usize) else {
                continue;
            };
            match plugin.evaluate_step(req, &mut targets) {
                crate::ingress::IngressEval::Done(Action::Continue) => continue,
                crate::ingress::IngressEval::Done(other) => {
                    crate::ingress::target_cancel_all(&mut targets);
                    return SpaceIngressStep::Finished(other, None);
                }
                crate::ingress::IngressEval::Suspend(job) => {
                    let upstream = crate::ingress::target_primary(targets)
                        .and_then(|idx| self.upstreams[us..ue].get(idx as usize).map(|b| b.as_ref()));
                    return SpaceIngressStep::Suspended {
                        next_idx: start_idx + offset + 1,
                        targets,
                        job,
                        upstream,
                    };
                }
            }
        }

        let upstream = crate::ingress::target_primary(targets)
            .and_then(|idx| self.upstreams[us..ue].get(idx as usize).map(|b| b.as_ref()));
        SpaceIngressStep::Finished(Action::Continue, upstream)
    }

    /// Executes Phase 2 `egress_slice()` straight through on `L7Response`.
    #[inline]
    pub fn run_egress(
        &self,
        plan_id: u32,
        req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        let Some(plan) = self.plans.get(plan_id as usize) else {
            return;
        };
        for &pid in plan.egress_slice() {
            if let Some(plugin) = self.egress.get(pid as usize) {
                plugin.on_response(req_state, req_headers, resp);
            }
        }
    }

    #[inline]
    pub fn run_egress_head_only(
        &self,
        plan_id: u32,
        req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        let Some(plan) = self.plans.get(plan_id as usize) else {
            return;
        };
        for &pid in plan.egress_slice() {
            let idx = pid as usize;
            if (self.egress_flags_by_id.get(idx).copied().unwrap_or(0) & EGRESS_FLAG_BODY) != 0 {
                continue;
            }
            if let Some(plugin) = self.egress.get(idx) {
                plugin.on_response(req_state, req_headers, resp);
            }
        }
    }

    #[inline]
    pub fn wants_egress_body(
        &self,
        plan_id: u32,
        req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &L7Response<'_>,
        content_length: usize,
    ) -> bool {
        let Some(plan) = self.plans.get(plan_id as usize) else {
            return false;
        };
        for &pid in plan.egress_slice() {
            let idx = pid as usize;
            if (self.egress_flags_by_id.get(idx).copied().unwrap_or(0) & EGRESS_FLAG_BODY) == 0 {
                continue;
            }
            if let Some(plugin) = self.egress.get(idx)
                && plugin.wants_response_body(req_state, req_headers, resp, content_length)
            {
                return true;
            }
        }
        false
    }

    /// Executes only body-capable Phase 2 egress plugins (`EGRESS_FLAG_BODY`) during
    /// `STAGE_BODY`, avoiding duplicate execution of header-only plugins (e.g. append rules).
    #[inline]
    pub fn run_egress_body(
        &self,
        plan_id: u32,
        req_state: &RequestState,
        req_headers: &HeaderView<'_>,
        resp: &mut L7Response<'_>,
    ) {
        let Some(plan) = self.plans.get(plan_id as usize) else {
            return;
        };
        for &pid in plan.egress_slice() {
            let idx = pid as usize;
            if (self.egress_flags_by_id.get(idx).copied().unwrap_or(0) & EGRESS_FLAG_BODY) == 0 {
                continue;
            }
            if let Some(plugin) = self.egress.get(idx) {
                plugin.on_response(req_state, req_headers, resp);
            }
        }
    }
}

pub fn compile_bundle(
    snap: &CompiledBundleSnapshot,
    previous_etps: Option<&EtpRegistry>,
) -> Result<CompiledGatewaySpace, PluginError> {
    if snap.version != BUNDLE_SCHEMA_VERSION {
        return Err(PluginError::Config(format!(
            "Unsupported bundle version {} (expected {BUNDLE_SCHEMA_VERSION})",
            snap.version
        )));
    }

    // Reconcile full EtpRegistry (reusing unchanged ETP pools via fingerprint).
    let etp_registry = if let Some(prev) = previous_etps {
        Arc::new(
            aurora_etp::registry::reconcile_sync(prev, &snap.etps)
                .map_err(|e| PluginError::Config(format!("ETP reconcile failed: {e}")))?,
        )
    } else {
        Arc::new(
            aurora_etp::registry::build_registry(&snap.etps)
                .map_err(|e| PluginError::Config(format!("ETP build failed: {e}")))?,
        )
    };

    compile_space_from_parts(
        snap.generation,
        etp_registry,
        &snap.ingress_plugins,
        &snap.egress_plugins,
        &snap.background_plugins,
        &snap.routes,
    )
}

/// Decodes a binary SHM bundle produced by [`pack_compiled_bundle_shm`] directly in the
/// Dataplane without JSON, PEM, or hex parsing, reconciling `EtpRegistry` in-place.
pub fn compile_bundle_from_shm(
    bytes: &[u8],
    previous_etps: Option<&EtpRegistry>,
) -> Result<CompiledGatewaySpace, PluginError> {
    let hdr_len = std::mem::size_of::<BundleShmWireHeader>();
    if bytes.len() < hdr_len {
        return Err(PluginError::Config(format!(
            "SHM bundle truncated: {} bytes (expected at least {hdr_len})",
            bytes.len()
        )));
    }
    let header =
        unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<BundleShmWireHeader>()) }.decode_le();
    if header.magic != BUNDLE_SHM_WIRE_MAGIC {
        return Err(PluginError::Config(format!(
            "Invalid SHM bundle magic 0x{:08x} (expected 0x{BUNDLE_SHM_WIRE_MAGIC:08x})",
            header.magic
        )));
    }
    if header.version != BUNDLE_SCHEMA_VERSION {
        return Err(PluginError::Config(format!(
            "Unsupported SHM bundle version {} (expected {BUNDLE_SCHEMA_VERSION})",
            header.version
        )));
    }

    let etp_len = header.etp_shm_len as usize;
    let payload_len = header.payload_len as usize;
    let total_expected = hdr_len
        .checked_add(etp_len)
        .and_then(|n| n.checked_add(payload_len))
        .ok_or_else(|| PluginError::Config("SHM bundle header length overflow".into()))?;
    if bytes.len() != total_expected {
        return Err(PluginError::Config(format!(
            "SHM bundle size mismatch: got {} bytes, header expects {total_expected}",
            bytes.len()
        )));
    }

    let etp_slice = &bytes[hdr_len..hdr_len + etp_len];
    let payload_slice = &bytes[hdr_len + etp_len..];

    let etp_registry = if let Some(prev) = previous_etps {
        Arc::new(
            aurora_etp::shm::reconcile_sync_from_shm(prev, etp_slice)
                .map_err(|e| PluginError::Config(format!("SHM ETP reconcile failed: {e}")))?,
        )
    } else {
        Arc::new(
            aurora_etp::shm::build_registry_from_shm(etp_slice)
                .map_err(|e| PluginError::Config(format!("SHM ETP build failed: {e}")))?,
        )
    };

    let payload: CompiledBundlePayload = bincode::deserialize(payload_slice)
        .map_err(|e| PluginError::Config(format!("Failed to decode SHM bundle payload: {e}")))?;

    compile_space_from_parts(
        header.generation,
        etp_registry,
        &payload.ingress_plugins,
        &payload.egress_plugins,
        &payload.background_plugins,
        &payload.routes,
    )
}

fn compile_space_from_parts(
    generation: u64,
    etp_registry: Arc<EtpRegistry>,
    ingress_plugins: &[PluginConfig],
    egress_plugins: &[PluginConfig],
    background_plugins: &[PluginConfig],
    routes: &[RoutePlanConfig],
) -> Result<CompiledGatewaySpace, PluginError> {
    // Gather all unique upstream IDs across routes for validation in canary/mirror plugins.
    let mut all_upstreams: Vec<&str> = Vec::new();
    for route in routes {
        for u in &route.upstreams {
            if !all_upstreams.contains(&u.as_str()) {
                all_upstreams.push(u.as_str());
            }
        }
    }

    let mut ingress = Vec::with_capacity(ingress_plugins.len());
    for cfg in ingress_plugins {
        let loaded = crate::ingress::instantiate(cfg, &all_upstreams)?;
        if let Some(etp_id) = loaded.etp_id() {
            let inst = etp_registry.entries.get(etp_id).ok_or_else(|| {
                PluginError::Config(format!("Plugin '{}' missing ETP '{}'", cfg.id, etp_id))
            })?;
            loaded.attach_etp(inst)?;
        }
        ingress.push(loaded);
    }

    let mut egress = Vec::with_capacity(egress_plugins.len());
    let mut egress_kind_flags = Vec::with_capacity(egress_plugins.len());
    for cfg in egress_plugins {
        if !egress_owns_kind(&cfg.kind) {
            return Err(PluginError::Config(format!(
                "Plugin '{}' kind '{}' is not an egress plugin",
                cfg.id, cfg.kind
            )));
        }
        let ep = crate::egress::instantiate(cfg)?;
        if let Some(etp_id) = ep.etp_id() {
            let inst = etp_registry.entries.get(etp_id).ok_or_else(|| {
                PluginError::Config(format!("Plugin '{}' missing ETP '{}'", cfg.id, etp_id))
            })?;
            ep.attach_etp(inst)?;
        }
        let is_body = matches!(
            cfg.kind.as_str(),
            "response_compression" | "http_cache_store" | "openai_token_quota"
        );
        egress_kind_flags.push(if is_body {
            EGRESS_FLAG_HEAD | EGRESS_FLAG_BODY
        } else {
            EGRESS_FLAG_HEAD
        });
        egress.push(ep);
    }

    let mut background = Vec::with_capacity(background_plugins.len());
    for cfg in background_plugins {
        let loaded = instantiate_plugin(cfg, &all_upstreams)?;
        if let LoadedPlugin::Background(ref bg) = loaded {
            for etp_id in bg.etp_ids() {
                let inst = etp_registry.entries.get(etp_id).ok_or_else(|| {
                    PluginError::Config(format!("Background '{}' missing ETP '{}'", cfg.id, etp_id))
                })?;
                bg.attach_etp(inst)?;
            }
        }
        background.push(loaded);
    }
    for plug in &ingress {
        if plug.task_weight() > 0 {
            let loaded = match plug {
                IngressPlugin::Guard(p) => LoadedPlugin::PreRoute(Arc::clone(p)),
                IngressPlugin::Request(p) => LoadedPlugin::PreUpstream(Arc::clone(p)),
            };
            background.push(loaded);
        }
    }
    for ep in &egress {
        if ep.task_weight() > 0 {
            background.push(LoadedPlugin::PostResponse(Arc::clone(ep)));
        }
    }

    let mut upstreams_table: Vec<Box<str>> = Vec::new();
    let mut plans = Vec::with_capacity(routes.len());
    let mut route_max_payload_hash = Vec::with_capacity(routes.len());
    let mut route_max_body_bytes = Vec::with_capacity(routes.len());
    let mut router_entries = Vec::with_capacity(routes.len());

    for (plan_idx, route) in routes.iter().enumerate() {
        if route.name.trim().is_empty() {
            return Err(PluginError::Config(format!(
                "Route '{}{}' has empty route name",
                route.host, route.path_prefix
            )));
        }
        let total_plugins = route.ingress_ids.len() + route.egress_ids.len();
        if total_plugins > MAX_INLINE_PLUGINS_PER_ROUTE {
            return Err(PluginError::Config(format!(
                "Route '{}{}' attaches {} plugins (max {} inline per cache line)",
                route.host, route.path_prefix, total_plugins, MAX_INLINE_PLUGINS_PER_ROUTE
            )));
        }
        if route.upstreams.len() > u8::MAX as usize {
            return Err(PluginError::Config(format!(
                "Route '{}{}' exceeds {} upstreams",
                route.host,
                route.path_prefix,
                u8::MAX
            )));
        }

        let mut plugin_ids = [0u16; MAX_INLINE_PLUGINS_PER_ROUTE];
        let mut cursor = 0usize;
        let mut ingress_flags = 0u8;
        let mut max_payload_hash = 0u64;
        let mut max_body = 0u64;

        for &pid in &route.ingress_ids {
            let Some(plug) = ingress.get(pid as usize) else {
                return Err(PluginError::Config(format!(
                    "Route '{}{}' references unknown ingress plugin id {pid}",
                    route.host, route.path_prefix
                )));
            };
            if plug.needs_body_prefix() {
                ingress_flags |= INGRESS_FLAG_BODY;
            }
            if plug.needs_full_body() {
                ingress_flags |= INGRESS_FLAG_BODY_FULL;
            }
            let hash_limit = plug.body_hash_limit();
            if hash_limit > 0 {
                ingress_flags |= INGRESS_FLAG_BODY_SHA256;
                max_payload_hash = max_payload_hash.max(hash_limit);
            }
            let body_limit = plug.max_body_bytes();
            if body_limit > 0 {
                ingress_flags |= INGRESS_FLAG_BODY_LIMIT;
                max_body = if max_body == 0 {
                    body_limit
                } else {
                    max_body.min(body_limit)
                };
            }
            if plug.require_content_length() {
                ingress_flags |= INGRESS_FLAG_REQUIRE_CONTENT_LENGTH;
            }
            plugin_ids[cursor] = pid;
            cursor += 1;
        }

        let mut egress_flags = 0u16;
        for &pid in &route.egress_ids {
            let Some(&flags) = egress_kind_flags.get(pid as usize) else {
                return Err(PluginError::Config(format!(
                    "Route '{}{}' references unknown egress plugin id {pid}",
                    route.host, route.path_prefix
                )));
            };
            egress_flags |= flags;
            plugin_ids[cursor] = pid;
            cursor += 1;
        }

        let Ok(upstream_off) = u16::try_from(upstreams_table.len()) else {
            return Err(PluginError::Config(
                "Total route upstreams table exceeds u16::MAX".to_string(),
            ));
        };
        for u in &route.upstreams {
            upstreams_table.push(u.clone().into_boxed_str());
        }

        let max_compress = if route.max_compress_body_bytes == 0 {
            DEFAULT_MAX_COMPRESS_BODY_BYTES
        } else {
            route.max_compress_body_bytes
        };

        plans.push(CompiledRoutePlan {
            max_compress_body_bytes: max_compress,
            upstream_off,
            egress_flags,
            upstream_len: route.upstreams.len() as u8,
            ingress_len: route.ingress_ids.len() as u8,
            egress_len: route.egress_ids.len() as u8,
            ingress_flags,
            plugin_ids,
        });
        route_max_payload_hash.push(max_payload_hash);
        route_max_body_bytes.push(max_body);
        router_entries.push((route.host.as_str(), route.path_prefix.as_str(), plan_idx as u32));
    }

    let router = FlatHostRouter::compile(&router_entries);
    let route_catalog = RouteCatalog::build(routes.iter().map(|r| r.name.as_str()));

    Ok(CompiledGatewaySpace {
        generation,
        etp_registry,
        ingress: ingress.into_boxed_slice(),
        egress: egress.into_boxed_slice(),
        egress_flags_by_id: egress_kind_flags.into_boxed_slice(),
        upstreams: upstreams_table.into_boxed_slice(),
        plans: plans.into_boxed_slice(),
        route_max_payload_hash: route_max_payload_hash.into_boxed_slice(),
        route_max_body_bytes: route_max_body_bytes.into_boxed_slice(),
        router,
        route_catalog,
        background,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compiled_route_plan_is_64_byte_cache_line() {
        assert_eq!(std::mem::size_of::<CompiledRoutePlan>(), 64);
        assert_eq!(std::mem::align_of::<CompiledRoutePlan>(), 64);
    }

    #[test]
    fn test_compile_bundle_rejects_exceeding_inline_cache_line_limit() {
        let snap = CompiledBundleSnapshot {
            version: BUNDLE_SCHEMA_VERSION,
            generation: 1,
            etps: vec![],
            ingress_plugins: vec![PluginConfig {
                id: "hm".into(),
                kind: "header_mutation".into(),
                config: serde_json::json!({"set_headers": {"x-a": "1"}}),
            }],
            egress_plugins: vec![],
            background_plugins: vec![],
            routes: vec![RoutePlanConfig {
                name: "root-route".into(),
                host: "*".into(),
                path_prefix: "/".into(),
                ingress_ids: vec![0; MAX_INLINE_PLUGINS_PER_ROUTE + 1],
                egress_ids: vec![],
                upstreams: vec![],
                max_compress_body_bytes: DEFAULT_MAX_COMPRESS_BODY_BYTES,
            }],
        };

        let err = match compile_bundle(&snap, None) {
            Ok(_) => panic!("expected cache-line overflow error"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("inline per cache line"));
    }

    #[test]
    fn test_compile_bundle_rejects_empty_route_name() {
        for bad_name in ["", "   "] {
            let snap = CompiledBundleSnapshot {
                version: BUNDLE_SCHEMA_VERSION,
                generation: 1,
                etps: vec![],
                ingress_plugins: vec![],
                egress_plugins: vec![],
                background_plugins: vec![],
                routes: vec![RoutePlanConfig {
                    name: bad_name.into(),
                    host: "*".into(),
                    path_prefix: "/v1".into(),
                    ingress_ids: vec![],
                    egress_ids: vec![],
                    upstreams: vec![],
                    max_compress_body_bytes: DEFAULT_MAX_COMPRESS_BODY_BYTES,
                }],
            };
            let err = match compile_bundle(&snap, None) {
                Ok(_) => panic!("expected PluginError::Config for empty route name"),
                Err(e) => e,
            };
            assert!(matches!(err, PluginError::Config(_)));
            assert!(err.to_string().contains("empty route name"));
        }
    }

    #[test]
    fn test_compile_bundle_populates_route_catalog_with_route_names() {
        let snap = CompiledBundleSnapshot {
            version: BUNDLE_SCHEMA_VERSION,
            generation: 2,
            etps: vec![],
            ingress_plugins: vec![],
            egress_plugins: vec![],
            background_plugins: vec![],
            routes: vec![
                RoutePlanConfig {
                    name: "allow-route".into(),
                    host: "*".into(),
                    path_prefix: "/allow".into(),
                    ingress_ids: vec![],
                    egress_ids: vec![],
                    upstreams: vec![],
                    max_compress_body_bytes: DEFAULT_MAX_COMPRESS_BODY_BYTES,
                },
                RoutePlanConfig {
                    name: "block-route".into(),
                    host: "*".into(),
                    path_prefix: "/block".into(),
                    ingress_ids: vec![],
                    egress_ids: vec![],
                    upstreams: vec![],
                    max_compress_body_bytes: DEFAULT_MAX_COMPRESS_BODY_BYTES,
                },
            ],
        };
        let space = compile_bundle(&snap, None).expect("bundle compiles cleanly");
        aurora_engine::catalog::set_global_route_catalog(Arc::clone(&space.route_catalog));
        assert!(aurora_engine::catalog::with_route_bytes(0, |b| b == b"allow-route"));
        assert!(aurora_engine::catalog::with_route_bytes(1, |b| b == b"block-route"));
    }
}
