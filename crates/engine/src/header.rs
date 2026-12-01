//! Zero-Copy Borrowed HTTP Header View & Directive Buffer (`aurora_engine::header`).
//!
//! Eliminates per-request `Vec<HeaderEntry>` heap allocations and `HeaderName`/`HeaderValue`
//! parsing on the hot path by borrowing NGINX `AuroraHeader` slices read-only while recording
//! mutating plugins' outputs directly into a flat phase-local directive buffer:
//!
//! ```text
//!   NGINX headers (&[RawHeader]) ──────────────────────┐
//!                                                      ▼
//!   HeaderDirectiveBuf (inline 32 ops + 1 KiB arena) ──┼──► HeaderView<'a>
//!     └─ HeaderDirective { name, value, hash64,        │     ├─► get()     : reverse ops -> base
//!                          op: SET|ADD|REMOVE,         │     ├─► get_all() : boundary ops + base
//!                          flags: bit 7 BYPASS }       │     └─► set/add/remove/set_bypass()
//!                                                      ▼
//!   Phase Exit (FFI):
//!     ├─ Continue ──► iter_non_bypass_directives() ──► NGINX r->headers_in / headers_out
//!     └─ Reject   ──► iter_bypass_directives()     ──► NGINX r->headers_out (1-bit bypass)
//! ```

use std::mem::MaybeUninit;

use http::header::HeaderName;

pub const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
pub const X_REQUEST_ID_NAME: &[u8] = b"x-request-id";

const TAG_HASH_MASK: u64 = (1u64 << 63) - 1;

pub const HEADER_OP_SET: u8 = 0;
pub const HEADER_OP_ADD: u8 = 1;
pub const HEADER_OP_REMOVE: u8 = 2;
const HEADER_OP_SKIP: u8 = 255;

/// Bit 7 of `HeaderDirective::flags`: directive targets local short-circuit / reject responses
/// (`Action::Status`, `Action::Respond`) rather than the upstream request header list.
pub const HEADER_FLAG_BYPASS: u8 = 1 << 7;

pub const MAX_INLINE_HEADER_OPS: usize = 32;
pub const HEADER_ARENA_INLINE_CAP: usize = 1024;

#[inline(always)]
pub const fn header_key(name: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < name.len() {
        let b = name[i];
        let lower = if b >= b'A' && b <= b'Z' { b + 32 } else { b };
        hash ^= lower as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    let masked = hash & TAG_HASH_MASK;
    if masked == 0 { 1 } else { masked }
}

/// Pre-hashed HTTP header identifier compiled once during configuration load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderKey {
    pub hash64: u64,
    pub name: HeaderName,
}

impl HeaderKey {
    #[inline(always)]
    pub const fn from_static(lower_ascii: &'static str) -> Self {
        Self {
            hash64: header_key(lower_ascii.as_bytes()),
            name: HeaderName::from_static(lower_ascii),
        }
    }

    #[inline]
    pub fn from_name(name: HeaderName) -> Self {
        let hash64 = header_key(name.as_str().as_bytes());
        Self { hash64, name }
    }

    #[inline(always)]
    pub fn as_bytes(&self) -> &[u8] {
        self.name.as_str().as_bytes()
    }
}

/// Trait unifying static lowercase bytes, `&str`, `&HeaderName`, and pre-hashed `&HeaderKey`
/// for zero-allocation header lookup and directive emission.
pub trait HeaderLookupKey {
    fn key_bytes(&self) -> &[u8];
    fn is_pre_lowercased(&self) -> bool {
        false
    }
    fn prehashed(&self) -> Option<u64> {
        None
    }
}

impl HeaderLookupKey for HeaderKey {
    #[inline(always)]
    fn key_bytes(&self) -> &[u8] {
        self.name.as_str().as_bytes()
    }
    #[inline(always)]
    fn is_pre_lowercased(&self) -> bool {
        true
    }
    #[inline(always)]
    fn prehashed(&self) -> Option<u64> {
        Some(self.hash64)
    }
}

impl HeaderLookupKey for &HeaderKey {
    #[inline(always)]
    fn key_bytes(&self) -> &[u8] {
        self.name.as_str().as_bytes()
    }
    #[inline(always)]
    fn is_pre_lowercased(&self) -> bool {
        true
    }
    #[inline(always)]
    fn prehashed(&self) -> Option<u64> {
        Some(self.hash64)
    }
}

impl HeaderLookupKey for HeaderName {
    #[inline(always)]
    fn key_bytes(&self) -> &[u8] {
        self.as_str().as_bytes()
    }
    #[inline(always)]
    fn is_pre_lowercased(&self) -> bool {
        true
    }
}

impl HeaderLookupKey for &HeaderName {
    #[inline(always)]
    fn key_bytes(&self) -> &[u8] {
        self.as_str().as_bytes()
    }
    #[inline(always)]
    fn is_pre_lowercased(&self) -> bool {
        true
    }
}

impl HeaderLookupKey for &str {
    #[inline(always)]
    fn key_bytes(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl HeaderLookupKey for &[u8] {
    #[inline(always)]
    fn key_bytes(&self) -> &[u8] {
        self
    }
}

/// Borrowed zero-copy descriptor for a raw HTTP header from NGINX or test harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawHeader<'a> {
    pub name: &'a [u8],
    pub lowcase_name: &'a [u8],
    pub value: &'a [u8],
}

impl<'a> RawHeader<'a> {
    #[inline(always)]
    pub const fn new(name: &'a [u8], value: &'a [u8]) -> Self {
        Self {
            name,
            lowcase_name: &[],
            value,
        }
    }

    #[inline(always)]
    pub const fn with_lowcase(
        name: &'a [u8],
        lowcase_name: &'a [u8],
        value: &'a [u8],
    ) -> Self {
        Self {
            name,
            lowcase_name,
            value,
        }
    }

    /// Compares header name against `target`. Uses NGINX's pre-lowercased key when
    /// available and `target_pre_lowercased` is true.
    #[inline(always)]
    pub fn matches(&self, target: &[u8], target_pre_lowercased: bool) -> bool {
        if self.name.len() != target.len() {
            return false;
        }
        if target_pre_lowercased && self.lowcase_name.len() == target.len() {
            self.lowcase_name == target
        } else {
            self.name.eq_ignore_ascii_case(target)
        }
    }

    #[inline(always)]
    pub fn canonical_name_or_raw(&self) -> &'a [u8] {
        if self.lowcase_name.len() == self.name.len() {
            self.lowcase_name
        } else {
            self.name
        }
    }
}

/// Compact byte reference inside [`HeaderDirective`], avoiding per-directive heap allocs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderBytes {
    Static(&'static [u8]),
    Arena { off: u32, len: u32 },
}

/// Single HTTP header mutation directive emitted during phase execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderDirective {
    pub name: HeaderBytes,
    pub value: HeaderBytes,
    pub hash64: u64,
    pub op: u8,
    pub flags: u8,
}

/// Resolved zero-copy directive yielded to FFI or inspection code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderDirectiveItem<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
    pub op: u8,
    pub flags: u8,
}

/// Phase-local directive ring/arena buffer.
///
/// Metadata fields precede the uninitialized inline arrays (`#[repr(C)]`) so zeroing
/// lengths cannot be merged across `ops`/`arena` into a full 2.5 KiB `memset`.
#[repr(C)]
pub struct HeaderOpBuf {
    overflow_ops: Vec<HeaderDirective>,
    overflow_arena: Vec<u8>,
    arena_len: u32,
    ops_len: u16,
    ops: [MaybeUninit<HeaderDirective>; MAX_INLINE_HEADER_OPS],
    arena: [MaybeUninit<u8>; HEADER_ARENA_INLINE_CAP],
}

impl Default for HeaderOpBuf {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl HeaderOpBuf {
    /// Initializes `HeaderOpBuf` metadata in place without touching the 2.5 KiB inline arrays.
    ///
    /// # Safety
    /// `dst` must be valid, non-null, and properly aligned for `HeaderOpBuf`.
    #[inline(always)]
    pub unsafe fn init_at(dst: *mut Self) {
        unsafe {
            std::ptr::addr_of_mut!((*dst).overflow_ops).write(Vec::new());
            std::ptr::addr_of_mut!((*dst).overflow_arena).write(Vec::new());
            std::ptr::addr_of_mut!((*dst).arena_len).write(0);
            std::ptr::addr_of_mut!((*dst).ops_len).write(0);
        }
    }

    #[inline(always)]
    pub fn new() -> Self {
        let mut slot = MaybeUninit::<Self>::uninit();
        unsafe {
            Self::init_at(slot.as_mut_ptr());
            slot.assume_init()
        }
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.ops_len == 0 && self.overflow_ops.is_empty()
    }

    #[inline(always)]
    pub fn total_slots(&self) -> usize {
        self.ops_len as usize + self.overflow_ops.len()
    }

    #[inline(always)]
    fn directive_at(&self, idx: usize) -> &HeaderDirective {
        let inline = self.ops_len as usize;
        if idx < inline {
            // SAFETY: slots `0..ops_len` were initialized by `push_directive`.
            unsafe { self.ops[idx].assume_init_ref() }
        } else {
            &self.overflow_ops[idx - inline]
        }
    }

    #[inline(always)]
    fn directive_at_mut(&mut self, idx: usize) -> &mut HeaderDirective {
        let inline = self.ops_len as usize;
        if idx < inline {
            // SAFETY: slots `0..ops_len` were initialized by `push_directive`.
            unsafe { self.ops[idx].assume_init_mut() }
        } else {
            &mut self.overflow_ops[idx - inline]
        }
    }

    #[inline(always)]
    fn resolve_bytes(&self, hb: HeaderBytes) -> &[u8] {
        match hb {
            HeaderBytes::Static(s) => s,
            HeaderBytes::Arena { off, len } => {
                let start = off as usize;
                let end = start + len as usize;
                if end <= HEADER_ARENA_INLINE_CAP {
                    // SAFETY: `arena[..arena_len]` is contiguous and initialized monotonically.
                    unsafe {
                        std::slice::from_raw_parts(
                            self.arena.as_ptr().cast::<u8>().add(start),
                            len as usize,
                        )
                    }
                } else {
                    let ov_start = start - HEADER_ARENA_INLINE_CAP;
                    &self.overflow_arena[ov_start..ov_start + len as usize]
                }
            }
        }
    }

    #[inline]
    fn alloc_arena_bytes(&mut self, src: &[u8]) -> HeaderBytes {
        if src.is_empty() {
            return HeaderBytes::Static(&[]);
        }
        let len = src.len();
        let cur = self.arena_len as usize;
        if cur + len <= HEADER_ARENA_INLINE_CAP {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr(),
                    self.arena.as_mut_ptr().cast::<u8>().add(cur),
                    len,
                );
            }
            self.arena_len = (cur + len) as u32;
            HeaderBytes::Arena {
                off: cur as u32,
                len: len as u32,
            }
        } else {
            self.alloc_overflow_arena(src)
        }
    }

    #[cold]
    #[inline(never)]
    fn alloc_overflow_arena(&mut self, src: &[u8]) -> HeaderBytes {
        let ov_off = self.overflow_arena.len();
        self.overflow_arena.extend_from_slice(src);
        HeaderBytes::Arena {
            off: (HEADER_ARENA_INLINE_CAP + ov_off) as u32,
            len: src.len() as u32,
        }
    }

    #[inline]
    fn alloc_u64_decimal(&mut self, val: u64) -> HeaderBytes {
        let cur = self.arena_len as usize;
        if cur + 24 <= HEADER_ARENA_INLINE_CAP {
            let mut tmp = [0u8; 24];
            let len = crate::lut::decimal::fast_write_u64_slice(&mut tmp, val);
            unsafe {
                std::ptr::copy_nonoverlapping(
                    tmp.as_ptr(),
                    self.arena.as_mut_ptr().cast::<u8>().add(cur),
                    len,
                );
            }
            self.arena_len = (cur + len) as u32;
            HeaderBytes::Arena {
                off: cur as u32,
                len: len as u32,
            }
        } else {
            let mut tmp = [0u8; 24];
            let len = crate::lut::decimal::fast_write_u64_slice(&mut tmp, val);
            self.alloc_overflow_arena(&tmp[..len])
        }
    }

    #[inline(always)]
    fn alloc_lower_name(&mut self, name: &[u8], is_lower: bool) -> HeaderBytes {
        if is_lower {
            return self.alloc_arena_bytes(name);
        }
        let cur = self.arena_len as usize;
        let len = name.len();
        if cur + len <= HEADER_ARENA_INLINE_CAP {
            let dst = unsafe {
                std::slice::from_raw_parts_mut(self.arena.as_mut_ptr().cast::<u8>().add(cur), len)
            };
            for (d, &s) in dst.iter_mut().zip(name.iter()) {
                *d = s.to_ascii_lowercase();
            }
            self.arena_len = (cur + len) as u32;
            HeaderBytes::Arena {
                off: cur as u32,
                len: len as u32,
            }
        } else {
            let start = self.overflow_arena.len();
            self.overflow_arena
                .extend(name.iter().map(|b| b.to_ascii_lowercase()));
            HeaderBytes::Arena {
                off: (HEADER_ARENA_INLINE_CAP + start) as u32,
                len: len as u32,
            }
        }
    }

    fn suppress_prior(&mut self, hash64: u64, lower_name: &[u8], flags: u8) {
        let total = self.total_slots();
        for i in 0..total {
            let d = *self.directive_at(i);
            if d.op != HEADER_OP_SKIP && d.flags == flags && d.hash64 == hash64 {
                let d_name = self.resolve_bytes(d.name);
                if d_name.eq_ignore_ascii_case(lower_name) {
                    self.directive_at_mut(i).op = HEADER_OP_SKIP;
                }
            }
        }
    }

    #[inline]
    fn push_directive(&mut self, dir: HeaderDirective) {
        if (self.ops_len as usize) < MAX_INLINE_HEADER_OPS {
            self.ops[self.ops_len as usize].write(dir);
            self.ops_len += 1;
        } else {
            self.push_overflow_directive(dir);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_overflow_directive(&mut self, dir: HeaderDirective) {
        self.overflow_ops.push(dir);
    }
}

impl Clone for HeaderOpBuf {
    fn clone(&self) -> Self {
        let mut copy = Self::new();
        let total = self.total_slots();
        for i in 0..total {
            let d = *self.directive_at(i);
            if d.op == HEADER_OP_SKIP {
                continue;
            }
            let name = match d.name {
                HeaderBytes::Static(s) => HeaderBytes::Static(s),
                _ => copy.alloc_arena_bytes(self.resolve_bytes(d.name)),
            };
            let value = match d.value {
                HeaderBytes::Static(s) => HeaderBytes::Static(s),
                _ => copy.alloc_arena_bytes(self.resolve_bytes(d.value)),
            };
            copy.push_directive(HeaderDirective {
                name,
                value,
                hash64: d.hash64,
                op: d.op,
                flags: d.flags,
            });
        }
        copy
    }
}

impl PartialEq for HeaderOpBuf {
    fn eq(&self, other: &Self) -> bool {
        let a: Vec<_> = (0..self.total_slots())
            .filter_map(|i| {
                let d = self.directive_at(i);
                (d.op != HEADER_OP_SKIP).then(|| (
                    self.resolve_bytes(d.name),
                    self.resolve_bytes(d.value),
                    d.op,
                    d.flags,
                ))
            })
            .collect();
        let b: Vec<_> = (0..other.total_slots())
            .filter_map(|i| {
                let d = other.directive_at(i);
                (d.op != HEADER_OP_SKIP).then(|| (
                    other.resolve_bytes(d.name),
                    other.resolve_bytes(d.value),
                    d.op,
                    d.flags,
                ))
            })
            .collect();
        a == b
    }
}

impl Eq for HeaderOpBuf {}

impl std::fmt::Debug for HeaderOpBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut list = f.debug_list();
        for i in 0..self.total_slots() {
            let d = self.directive_at(i);
            if d.op != HEADER_OP_SKIP {
                list.entry(&HeaderDirectiveItem {
                    name: self.resolve_bytes(d.name),
                    value: self.resolve_bytes(d.value),
                    op: d.op,
                    flags: d.flags,
                });
            }
        }
        list.finish()
    }
}

/// Zero-copy overlay header view pairing immutable NGINX input slices with mutable directives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderView<'a> {
    base: &'a [RawHeader<'a>],
    ops: HeaderOpBuf,
    pub ingress_time_nanos: u64,
}

impl<'a> Default for HeaderView<'a> {
    #[inline(always)]
    fn default() -> Self {
        Self::new(&[])
    }
}

impl<'a> From<&'a [RawHeader<'a>]> for HeaderView<'a> {
    #[inline(always)]
    fn from(base: &'a [RawHeader<'a>]) -> Self {
        Self::new(base)
    }
}

impl<'a> HeaderView<'a> {
    /// Initializes a `HeaderView` directly inside uninitialized caller storage to avoid 2.6 KiB moves.
    ///
    /// # Safety
    /// `dst` must point to valid writable storage aligned for `HeaderView<'a>`.
    #[inline(always)]
    pub unsafe fn init_at(dst: *mut Self, base: &'a [RawHeader<'a>], ingress_time_nanos: u64) {
        unsafe {
            std::ptr::addr_of_mut!((*dst).base).write(base);
            HeaderOpBuf::init_at(std::ptr::addr_of_mut!((*dst).ops));
            std::ptr::addr_of_mut!((*dst).ingress_time_nanos).write(ingress_time_nanos);
        }
    }

    #[inline(always)]
    pub fn new(base: &'a [RawHeader<'a>]) -> Self {
        let nanos = crate::clock::coarse_millis().saturating_mul(1_000_000);
        let mut slot = MaybeUninit::<Self>::uninit();
        unsafe {
            Self::init_at(slot.as_mut_ptr(), base, nanos);
            slot.assume_init()
        }
    }

    #[inline(always)]
    pub fn empty() -> Self {
        Self::new(&[])
    }

    #[inline(always)]
    pub fn with_capacity(_capacity: usize) -> Self {
        Self::empty()
    }

    #[inline(always)]
    pub fn reserve(&mut self, _additional: usize) {}

    #[inline(always)]
    pub fn base(&self) -> &'a [RawHeader<'a>] {
        self.base
    }

    #[inline(always)]
    pub fn ingress_time_sec(&self) -> u64 {
        self.ingress_time_nanos / 1_000_000_000
    }

    #[inline(always)]
    pub fn set_ingress_time_nanos(&mut self, nanos: u64) {
        self.ingress_time_nanos = nanos;
    }

    #[inline(always)]
    pub fn len_hint(&self) -> usize {
        self.base.len() + self.ops.total_slots()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.base.is_empty() && self.ops.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        if self.ops.is_empty() {
            self.base.len()
        } else {
            self.iter().count()
        }
    }

    /// Iterates effective non-bypass `(name, value)` pairs across borrowed input headers
    /// and phase directives.
    #[inline]
    pub fn iter(&self) -> HeaderIter<'_> {
        HeaderIter {
            view: self,
            base_idx: 0,
            ops_idx: 0,
            ops_total: self.ops.total_slots(),
        }
    }

    /// Resolves the first effective non-bypass value for `key` across `ops` and `base`.
    #[inline]
    pub fn get<K: HeaderLookupKey>(&self, key: K) -> Option<&[u8]> {
        self.get_in_lane(key, 0)
    }

    /// Resolves the first effective bypass-lane value (`HEADER_FLAG_BYPASS`) for `key`.
    #[inline]
    pub fn bypass_get<K: HeaderLookupKey>(&self, key: K) -> Option<&[u8]> {
        self.get_in_lane(key, HEADER_FLAG_BYPASS)
    }

    #[inline(always)]
    pub fn get_prehashed(&self, key: &HeaderKey) -> Option<&[u8]> {
        self.get(key)
    }

    #[inline]
    fn get_in_lane<K: HeaderLookupKey>(&self, key: K, lane_flag: u8) -> Option<&[u8]> {
        let kb = key.key_bytes();
        let is_lower = key.is_pre_lowercased();
        if !self.ops.is_empty() {
            let h = key.prehashed().unwrap_or_else(|| header_key(kb));
            let total = self.ops.total_slots();
            let mut set_or_remove_idx: Option<usize> = None;
            for i in (0..total).rev() {
                let d = self.ops.directive_at(i);
                if d.op == HEADER_OP_SKIP || d.flags != lane_flag || d.hash64 != h {
                    continue;
                }
                let dn = self.ops.resolve_bytes(d.name);
                if dn.len() == kb.len() && dn.eq_ignore_ascii_case(kb) {
                    if d.op == HEADER_OP_REMOVE {
                        if let Some(add_idx) = set_or_remove_idx {
                            return Some(self.ops.resolve_bytes(self.ops.directive_at(add_idx).value));
                        }
                        return None;
                    }
                    if d.op == HEADER_OP_SET {
                        return Some(self.ops.resolve_bytes(d.value));
                    }
                    // HEADER_OP_ADD: remember earliest Add seen so far; keep scanning backwards.
                    set_or_remove_idx = Some(i);
                }
            }
            if lane_flag == 0 {
                for raw in self.base {
                    if raw.matches(kb, is_lower) {
                        return Some(raw.value);
                    }
                }
            }
            return set_or_remove_idx
                .map(|idx| self.ops.resolve_bytes(self.ops.directive_at(idx).value));
        }

        if lane_flag != 0 {
            return None;
        }
        for raw in self.base {
            if raw.matches(kb, is_lower) {
                return Some(raw.value);
            }
        }
        None
    }

    #[inline(always)]
    pub fn contains_key<K: HeaderLookupKey>(&self, key: K) -> bool {
        self.get(key).is_some()
    }

    #[inline(always)]
    pub fn contains_prehashed(&self, key: &HeaderKey) -> bool {
        self.get_prehashed(key).is_some()
    }

    /// Iterates all effective non-bypass values for `key` (ordered base -> appends or set -> appends).
    #[inline]
    pub fn get_all<'k, K: HeaderLookupKey + 'k>(&self, key: K) -> HeaderValuesIter<'_> {
        let kb = key.key_bytes();
        let is_lower = key.is_pre_lowercased();
        let h = key.prehashed().unwrap_or_else(|| header_key(kb));

        let mut include_base = true;
        let mut ops_start = 0usize;
        let total = self.ops.total_slots();

        for i in (0..total).rev() {
            let d = self.ops.directive_at(i);
            if d.op == HEADER_OP_SKIP || d.flags != 0 || d.hash64 != h {
                continue;
            }
            let dn = self.ops.resolve_bytes(d.name);
            if dn.len() == kb.len() && dn.eq_ignore_ascii_case(kb) {
                if d.op == HEADER_OP_SET {
                    include_base = false;
                    ops_start = i;
                    break;
                } else if d.op == HEADER_OP_REMOVE {
                    include_base = false;
                    ops_start = i + 1;
                    break;
                }
            }
        }

        let mut target_lower = [0u8; 64];
        let (target_len, overflow_lower) = if kb.len() <= 64 {
            let len = kb.len();
            if is_lower {
                target_lower[..len].copy_from_slice(kb);
            } else {
                for (d, &s) in target_lower[..len].iter_mut().zip(kb.iter()) {
                    *d = s.to_ascii_lowercase();
                }
            }
            (len, None)
        } else {
            let full = if is_lower {
                kb.to_vec().into_boxed_slice()
            } else {
                kb.iter()
                    .map(|b| b.to_ascii_lowercase())
                    .collect::<Vec<u8>>()
                    .into_boxed_slice()
            };
            (0, Some(full))
        };

        HeaderValuesIter {
            view: self,
            target_lower,
            target_len,
            overflow_lower,
            hash64: h,
            base_idx: if include_base { 0 } else { self.base.len() },
            ops_idx: ops_start,
            ops_total: total,
        }
    }

    #[inline(always)]
    pub fn get_all_prehashed(&self, key: &HeaderKey) -> HeaderValuesIter<'_> {
        self.get_all(key)
    }

    #[inline]
    pub fn set_static(&mut self, name_lower: &'static [u8], value: &'static [u8]) {
        self.push_static(name_lower, value, HEADER_OP_SET, 0);
    }

    #[inline]
    pub fn add_static(&mut self, name_lower: &'static [u8], value: &'static [u8]) {
        self.push_static(name_lower, value, HEADER_OP_ADD, 0);
    }

    #[inline]
    pub fn remove_static(&mut self, name_lower: &'static [u8]) {
        self.push_static(name_lower, &[], HEADER_OP_REMOVE, 0);
    }

    #[inline]
    pub fn insert_bypass_static(&mut self, name_lower: &'static [u8], value: &'static [u8]) {
        self.push_static(name_lower, value, HEADER_OP_SET, HEADER_FLAG_BYPASS);
    }

    #[inline]
    pub fn insert<K: HeaderLookupKey>(&mut self, name: K, value: &[u8]) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        self.ops.suppress_prior(h, kb, 0);
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        let v = self.ops.alloc_arena_bytes(value);
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: v,
            hash64: h,
            op: HEADER_OP_SET,
            flags: 0,
        });
    }

    #[inline(always)]
    pub fn insert_prehashed(&mut self, key: &HeaderKey, value: &[u8]) {
        self.insert(key, value);
    }

    #[inline]
    pub fn append<K: HeaderLookupKey>(&mut self, name: K, value: &[u8]) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        let v = self.ops.alloc_arena_bytes(value);
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: v,
            hash64: h,
            op: HEADER_OP_ADD,
            flags: 0,
        });
    }

    #[inline]
    pub fn remove<K: HeaderLookupKey>(&mut self, name: K) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        self.ops.suppress_prior(h, kb, 0);
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: HeaderBytes::Static(&[]),
            hash64: h,
            op: HEADER_OP_REMOVE,
            flags: 0,
        });
    }

    #[inline]
    pub fn insert_bypass<K: HeaderLookupKey>(&mut self, name: K, value: &[u8]) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        self.ops.suppress_prior(h, kb, HEADER_FLAG_BYPASS);
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        let v = self.ops.alloc_arena_bytes(value);
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: v,
            hash64: h,
            op: HEADER_OP_SET,
            flags: HEADER_FLAG_BYPASS,
        });
    }

    #[inline]
    pub fn append_bypass<K: HeaderLookupKey>(&mut self, name: K, value: &[u8]) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        let v = self.ops.alloc_arena_bytes(value);
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: v,
            hash64: h,
            op: HEADER_OP_ADD,
            flags: HEADER_FLAG_BYPASS,
        });
    }

    #[inline]
    pub fn insert_bypass_u64<K: HeaderLookupKey>(&mut self, name: K, val: u64) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        self.ops.suppress_prior(h, kb, HEADER_FLAG_BYPASS);
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        let v = self.ops.alloc_u64_decimal(val);
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: v,
            hash64: h,
            op: HEADER_OP_SET,
            flags: HEADER_FLAG_BYPASS,
        });
    }

    #[inline]
    pub fn set_u64<K: HeaderLookupKey>(&mut self, name: K, val: u64) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        self.ops.suppress_prior(h, kb, 0);
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        let v = self.ops.alloc_u64_decimal(val);
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: v,
            hash64: h,
            op: HEADER_OP_SET,
            flags: 0,
        });
    }

    #[inline]
    pub fn append_u64<K: HeaderLookupKey>(&mut self, name: K, val: u64) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        let v = self.ops.alloc_u64_decimal(val);
        self.ops.push_directive(HeaderDirective {
            name: n,
            value: v,
            hash64: h,
            op: HEADER_OP_ADD,
            flags: 0,
        });
    }

    #[inline(always)]
    pub fn set_inline_ascii<K: HeaderLookupKey>(&mut self, name: K, bytes: &[u8]) {
        self.insert(name, bytes);
    }

    #[inline]
    fn push_static(
        &mut self,
        name_lower: &'static [u8],
        value: &'static [u8],
        op: u8,
        flags: u8,
    ) {
        let h = header_key(name_lower);
        if op != HEADER_OP_ADD {
            self.ops.suppress_prior(h, name_lower, flags);
        }
        self.ops.push_directive(HeaderDirective {
            name: HeaderBytes::Static(name_lower),
            value: HeaderBytes::Static(value),
            hash64: h,
            op,
            flags,
        });
    }

    /// Iterates non-bypass directives queued in this phase (`Action::Continue` / Egress).
    #[inline]
    pub fn non_bypass_directives(&self) -> HeaderDirectiveIter<'_> {
        HeaderDirectiveIter {
            buf: &self.ops,
            idx: 0,
            total: self.ops.total_slots(),
            flag_mask: HEADER_FLAG_BYPASS,
            flag_expected: 0,
        }
    }

    /// Iterates bypass directives (`HEADER_FLAG_BYPASS`, for short-circuit / reject responses).
    #[inline]
    pub fn bypass_directives(&self) -> HeaderDirectiveIter<'_> {
        HeaderDirectiveIter {
            buf: &self.ops,
            idx: 0,
            total: self.ops.total_slots(),
            flag_mask: HEADER_FLAG_BYPASS,
            flag_expected: HEADER_FLAG_BYPASS,
        }
    }

    /// Iterates effective non-bypass header names (respecting `SET` and `REMOVE` shadowing).
    #[inline]
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> + '_ {
        self.iter().map(|(name, _)| name)
    }
}

pub struct HeaderIter<'a> {
    view: &'a HeaderView<'a>,
    base_idx: usize,
    ops_idx: usize,
    ops_total: usize,
}

impl<'a> Iterator for HeaderIter<'a> {
    type Item = (&'a [u8], &'a [u8]);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while let Some(raw) = self.view.base.get(self.base_idx) {
            self.base_idx += 1;
            let mut shadowed = false;
            for i in 0..self.ops_total {
                let d = self.view.ops.directive_at(i);
                if d.op == HEADER_OP_SKIP || d.flags != 0 {
                    continue;
                }
                if d.op == HEADER_OP_SET || d.op == HEADER_OP_REMOVE {
                    let dn = self.view.ops.resolve_bytes(d.name);
                    if raw.matches(dn, true) {
                        shadowed = true;
                        break;
                    }
                }
            }
            if !shadowed {
                return Some((raw.canonical_name_or_raw(), raw.value));
            }
        }
        while self.ops_idx < self.ops_total {
            let d = self.view.ops.directive_at(self.ops_idx);
            self.ops_idx += 1;
            if d.op == HEADER_OP_SKIP || d.op == HEADER_OP_REMOVE || d.flags != 0 {
                continue;
            }
            return Some((
                self.view.ops.resolve_bytes(d.name),
                self.view.ops.resolve_bytes(d.value),
            ));
        }
        None
    }
}

pub struct HeaderDirectiveIter<'a> {
    buf: &'a HeaderOpBuf,
    idx: usize,
    total: usize,
    flag_mask: u8,
    flag_expected: u8,
}

impl<'a> Iterator for HeaderDirectiveIter<'a> {
    type Item = HeaderDirectiveItem<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.idx < self.total {
            let d = self.buf.directive_at(self.idx);
            self.idx += 1;
            if d.op == HEADER_OP_SKIP || (d.flags & self.flag_mask) != self.flag_expected {
                continue;
            }
            return Some(HeaderDirectiveItem {
                name: self.buf.resolve_bytes(d.name),
                value: self.buf.resolve_bytes(d.value),
                op: d.op,
                flags: d.flags,
            });
        }
        None
    }
}

pub struct HeaderValuesIter<'a> {
    view: &'a HeaderView<'a>,
    target_lower: [u8; 64],
    target_len: usize,
    overflow_lower: Option<Box<[u8]>>,
    hash64: u64,
    base_idx: usize,
    ops_idx: usize,
    ops_total: usize,
}

impl<'a> Iterator for HeaderValuesIter<'a> {
    type Item = &'a [u8];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let target = self
            .overflow_lower
            .as_deref()
            .unwrap_or(&self.target_lower[..self.target_len]);
        while let Some(raw) = self.view.base.get(self.base_idx) {
            self.base_idx += 1;
            if raw.matches(target, true) {
                return Some(raw.value);
            }
        }
        while self.ops_idx < self.ops_total {
            let d = self.view.ops.directive_at(self.ops_idx);
            self.ops_idx += 1;
            if d.op == HEADER_OP_SKIP
                || d.op == HEADER_OP_REMOVE
                || d.flags != 0
                || d.hash64 != self.hash64
            {
                continue;
            }
            let dn = self.view.ops.resolve_bytes(d.name);
            if dn.len() == target.len() && dn.eq_ignore_ascii_case(target) {
                return Some(self.view.ops.resolve_bytes(d.value));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_read_after_write_and_bypass_isolation() {
        let raw = [
            RawHeader::with_lowcase(b"Authorization", b"authorization", b"Bearer tok"),
            RawHeader::with_lowcase(b"Vary", b"vary", b"Accept-Encoding"),
        ];
        let mut view = HeaderView::new(&raw);

        assert_eq!(view.get("Authorization"), Some(b"Bearer tok".as_slice()));
        assert_eq!(view.bypass_get("Authorization"), None);

        // Bypass lane does not pollute normal request reads.
        view.insert_bypass("retry-after", b"10");
        view.insert_bypass_u64("x-ratelimit-remaining", 0);
        assert_eq!(view.get("retry-after"), None);
        assert_eq!(view.bypass_get("retry-after"), Some(b"10".as_slice()));
        assert_eq!(view.bypass_get("x-ratelimit-remaining"), Some(b"0".as_slice()));

        // Mutate request header -> visible immediately to subsequent reads, then remove hides it.
        view.insert("x-user-id", b"42");
        assert_eq!(view.get("x-user-id"), Some(b"42".as_slice()));
        view.remove("authorization");
        assert_eq!(view.get("authorization"), None);

        // Append on existing Vary yields both base + appended.
        view.append("vary", b"Origin");
        let vary_vals: Vec<_> = view.get_all("vary").collect();
        assert_eq!(
            vary_vals,
            vec![b"Accept-Encoding".as_slice(), b"Origin".as_slice()]
        );

        // Check directive separation.
        let non_bypass: Vec<_> = view.non_bypass_directives().collect();
        assert_eq!(non_bypass.len(), 3);
        let bypass: Vec<_> = view.bypass_directives().collect();
        assert_eq!(bypass.len(), 2);
    }

    #[test]
    fn arena_overflow_and_many_ops_spill_cleanly() {
        let mut view = HeaderView::empty();
        let big = vec![b'x'; 700];
        view.insert("x-big-1", &big);
        view.insert("x-big-2", &big);
        assert_eq!(view.get("x-big-1").unwrap().len(), 700);
        assert_eq!(view.get("x-big-2").unwrap().len(), 700);

        for i in 0..40 {
            let k = format!("x-k-{i}");
            view.set_u64(k.as_str(), i as u64);
        }
        assert_eq!(view.get("x-k-39"), Some(b"39".as_slice()));
    }

    #[test]
    fn proof_bug_1_get_all_64b_header_name_truncation() {
        let h64 = "x-".to_string() + &"a".repeat(62);
        let h65 = "x-".to_string() + &"a".repeat(62) + "b";
        assert_eq!(h64.len(), 64);
        assert_eq!(h65.len(), 65);

        let mut view = HeaderView::empty();
        view.insert(h64.as_str(), b"prefix-64");
        view.insert(h65.as_str(), b"full-65");

        assert_eq!(view.get(h65.as_str()), Some(b"full-65".as_slice()));
        let vals_65: Vec<_> = view.get_all(h65.as_str()).collect();
        assert_eq!(
            vals_65,
            vec![b"full-65".as_slice()],
            "get_all() must match the full >64B header name instead of truncating at 64B and colliding with prefix"
        );
    }

    #[test]
    fn proof_bug_2_keys_leaks_removed_and_duplicates_overwritten() {
        let raw = [
            RawHeader::with_lowcase(b"Authorization", b"authorization", b"Bearer s"),
            RawHeader::with_lowcase(b"X-Dup", b"x-dup", b"old"),
        ];
        let mut view = HeaderView::new(&raw);
        view.remove("authorization");
        view.insert("x-dup", b"new");

        let keys: Vec<_> = view.keys().collect();
        assert!(
            !keys.iter().any(|k| k.eq_ignore_ascii_case(b"authorization")),
            "keys() must not yield removed base headers: {keys:?}"
        );
        let dup_count = keys
            .iter()
            .filter(|k| k.eq_ignore_ascii_case(b"x-dup"))
            .count();
        assert_eq!(
            dup_count, 1,
            "keys() must yield overwritten header once, got {dup_count}: {keys:?}"
        );
    }
}
