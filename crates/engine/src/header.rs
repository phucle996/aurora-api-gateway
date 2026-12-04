use std::borrow::Cow;
use std::mem::MaybeUninit;

pub const X_REQUEST_ID_NAME: &[u8] = b"x-request-id";

const TAG_HASH_MASK: u64 = (1u64 << 63) - 1;

pub const HEADER_OP_SET: u8 = 0;
pub const HEADER_OP_ADD: u8 = 1;
pub const HEADER_OP_REMOVE: u8 = 2;
const HEADER_OP_SKIP: u8 = 255;

pub const HEADER_FLAG_BYPASS: u8 = 1 << 7;

const MAX_INLINE_HEADER_OPS: usize = 32;
const HEADER_ARENA_INLINE_CAP: usize = 1024;
const BASE_TAG_CAP: usize = 32;

#[inline(always)]
const fn header_tag(name: &[u8]) -> u8 {
    let len = name.len();
    if len == 0 {
        return 0;
    }
    let first = name[0] | 0x20;
    let last = name[len - 1] | 0x20;
    (len as u8) ^ first ^ last.rotate_left(3)
}

#[inline(always)]
fn match_tags_simd(tags: &[u8; BASE_TAG_CAP], count: usize, needle: u8) -> u32 {
    if count == 0 {
        return 0;
    }
    let valid_mask = if count >= BASE_TAG_CAP {
        u32::MAX
    } else {
        (1u32 << count) - 1
    };

    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if count > 16 {
        use core::arch::x86_64::*;
        // SAFETY: `avx2` is enabled at compile time and `tags` has exactly 32 contiguous bytes.
        let m = unsafe {
            let v = _mm256_loadu_si256(tags.as_ptr().cast::<__m256i>());
            let t = _mm256_set1_epi8(needle as i8);
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, t)) as u32
        };
        return m & valid_mask;
    }

    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        // SAFETY: SSE2 is baseline on x86_64 and `tags` has 32 contiguous bytes.
        unsafe {
            let t = _mm_set1_epi8(needle as i8);
            let lo = _mm_loadu_si128(tags.as_ptr().cast::<__m128i>());
            let mut m = _mm_movemask_epi8(_mm_cmpeq_epi8(lo, t)) as u32;
            if count > 16 {
                let hi = _mm_loadu_si128(tags.as_ptr().add(16).cast::<__m128i>());
                m |= (_mm_movemask_epi8(_mm_cmpeq_epi8(hi, t)) as u32) << 16;
            }
            m & valid_mask
        }
    }

    #[cfg(not(target_arch = "x86_64"))]
    {
        let mut m = 0u32;
        let limit = count.min(BASE_TAG_CAP);
        let mut i = 0;
        while i < limit {
            if tags[i] == needle {
                m |= 1u32 << i;
            }
            i += 1;
        }
        m & valid_mask
    }
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderKey {
    pub hash64: u64,
    pub name: Cow<'static, [u8]>,
}

impl HeaderKey {
    #[inline(always)]
    pub const fn from_static(lower_ascii: &'static str) -> Self {
        Self {
            hash64: header_key(lower_ascii.as_bytes()),
            name: Cow::Borrowed(lower_ascii.as_bytes()),
        }
    }

    #[inline]
    pub fn from_bytes(name: &[u8]) -> Self {
        let lower: Vec<u8> = name.iter().map(u8::to_ascii_lowercase).collect();
        let hash64 = header_key(&lower);
        Self {
            hash64,
            name: Cow::Owned(lower),
        }
    }

    #[inline(always)]
    pub fn as_bytes(&self) -> &[u8] {
        self.name.as_ref()
    }
}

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
        self.name.as_ref()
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
        self.name.as_ref()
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderBytes {
    Static(&'static [u8]),
    Arena { off: u32, len: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeaderDirective {
    name: HeaderBytes,
    value: HeaderBytes,
    hash64: u64,
    op: u8,
    flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderDirectiveItem<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
    pub op: u8,
    pub flags: u8,
}

// QUIRK: `#[repr(C)]` keeps metadata ahead of uninitialized arrays so LLVM does not widen
// metadata zeroing into a 2.5 KiB `memset` over `ops` and `arena`.
#[repr(C)]
struct HeaderOpBuf {
    overflow_ops: Vec<HeaderDirective>,
    overflow_arena: Vec<u8>,
    arena_len: u32,
    ops_len: u16,
    ops: [MaybeUninit<HeaderDirective>; MAX_INLINE_HEADER_OPS],
    arena: [MaybeUninit<u8>; HEADER_ARENA_INLINE_CAP],
}

impl HeaderOpBuf {
    #[inline(always)]
    unsafe fn init_at(dst: *mut Self) {
        // SAFETY: Caller guarantees `dst` is valid, writable, and aligned for `HeaderOpBuf`.
        unsafe {
            std::ptr::addr_of_mut!((*dst).overflow_ops).write(Vec::new());
            std::ptr::addr_of_mut!((*dst).overflow_arena).write(Vec::new());
            std::ptr::addr_of_mut!((*dst).arena_len).write(0);
            std::ptr::addr_of_mut!((*dst).ops_len).write(0);
        }
    }

    #[inline(always)]
    fn new() -> Self {
        let mut slot = MaybeUninit::<Self>::uninit();
        // SAFETY: `slot` is valid aligned stack storage; `init_at` initializes all non-MaybeUninit fields.
        unsafe {
            Self::init_at(slot.as_mut_ptr());
            slot.assume_init()
        }
    }

    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.ops_len == 0 && self.overflow_ops.is_empty()
    }

    #[inline(always)]
    fn total_slots(&self) -> usize {
        self.ops_len as usize + self.overflow_ops.len()
    }

    #[inline(always)]
    fn directive_at(&self, idx: usize) -> &HeaderDirective {
        let inline = self.ops_len as usize;
        if idx < inline {
            // SAFETY: Slots `0..ops_len` are initialized monotonically by `push_directive`.
            unsafe { self.ops[idx].assume_init_ref() }
        } else {
            &self.overflow_ops[idx - inline]
        }
    }

    #[inline(always)]
    fn resolve_bytes(&self, hb: HeaderBytes) -> &[u8] {
        match hb {
            HeaderBytes::Static(s) => s,
            HeaderBytes::Arena { off, len } => {
                let start = off as usize;
                let n = len as usize;
                if start + n <= HEADER_ARENA_INLINE_CAP {
                    // SAFETY: Inline arena slots `0..arena_len` are initialized before returning `HeaderBytes::Arena`.
                    unsafe {
                        std::slice::from_raw_parts(self.arena.as_ptr().cast::<u8>().add(start), n)
                    }
                } else {
                    let ov_start = start - HEADER_ARENA_INLINE_CAP;
                    &self.overflow_arena[ov_start..ov_start + n]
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
        if len <= HEADER_ARENA_INLINE_CAP - cur {
            // SAFETY: `cur + len <= HEADER_ARENA_INLINE_CAP` and `src` cannot alias `self.arena`.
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
        let mut tmp = [0u8; 24];
        let len = crate::lut::decimal::fast_write_u64_slice(&mut tmp, val);
        self.alloc_arena_bytes(&tmp[..len])
    }

    #[inline(always)]
    fn alloc_lower_name(&mut self, name: &[u8], is_lower: bool) -> HeaderBytes {
        if is_lower {
            return self.alloc_arena_bytes(name);
        }
        let cur = self.arena_len as usize;
        let len = name.len();
        if len <= HEADER_ARENA_INLINE_CAP - cur {
            // SAFETY: `cur + len <= HEADER_ARENA_INLINE_CAP` within `self.arena`.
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
                .extend(name.iter().map(u8::to_ascii_lowercase));
            HeaderBytes::Arena {
                off: (HEADER_ARENA_INLINE_CAP + start) as u32,
                len: len as u32,
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn matches_directive_name(&self, name: HeaderBytes, lower_name: &[u8]) -> bool {
        self.resolve_bytes(name).eq_ignore_ascii_case(lower_name)
    }

    fn suppress_prior(&mut self, hash64: u64, lower_name: &[u8], flags: u8) {
        let inline = (self.ops_len as usize).min(MAX_INLINE_HEADER_OPS);
        for i in 0..inline {
            // SAFETY: `i < ops_len <= MAX_INLINE_HEADER_OPS`; slots `0..ops_len` are initialized.
            let d = unsafe { self.ops.get_unchecked(i).assume_init_ref() };
            if d.hash64 == hash64
                && d.flags == flags
                && d.op != HEADER_OP_SKIP
                && self.matches_directive_name(d.name, lower_name)
            {
                // SAFETY: Same initialized slot `i < ops_len`.
                unsafe { self.ops.get_unchecked_mut(i).assume_init_mut().op = HEADER_OP_SKIP };
            }
        }
        if !self.overflow_ops.is_empty() {
            self.suppress_prior_overflow(hash64, lower_name, flags);
        }
    }

    #[cold]
    #[inline(never)]
    fn suppress_prior_overflow(&mut self, hash64: u64, lower_name: &[u8], flags: u8) {
        for i in 0..self.overflow_ops.len() {
            let d = self.overflow_ops[i];
            if d.hash64 == hash64
                && d.flags == flags
                && d.op != HEADER_OP_SKIP
                && self.matches_directive_name(d.name, lower_name)
            {
                self.overflow_ops[i].op = HEADER_OP_SKIP;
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

    fn active_items(&self) -> impl Iterator<Item = (&[u8], &[u8], u8, u8)> {
        (0..self.total_slots()).filter_map(|i| {
            let d = self.directive_at(i);
            (d.op != HEADER_OP_SKIP).then(|| {
                (
                    self.resolve_bytes(d.name),
                    self.resolve_bytes(d.value),
                    d.op,
                    d.flags,
                )
            })
        })
    }
}

impl Clone for HeaderOpBuf {
    fn clone(&self) -> Self {
        let mut copy = Self::new();
        for i in 0..self.total_slots() {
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
        self.active_items().eq(other.active_items())
    }
}

impl Eq for HeaderOpBuf {}

impl std::fmt::Debug for HeaderOpBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut list = f.debug_list();
        for (name, value, op, flags) in self.active_items() {
            list.entry(&HeaderDirectiveItem {
                name,
                value,
                op,
                flags,
            });
        }
        list.finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderView<'a> {
    base: &'a [RawHeader<'a>],
    base_tags: [u8; BASE_TAG_CAP],
    ops: HeaderOpBuf,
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
    /// # Safety
    /// `dst` must point to valid writable storage aligned for `HeaderView<'a>`.
    #[inline(always)]
    pub unsafe fn init_at(dst: *mut Self, base: &'a [RawHeader<'a>]) {
        let mut tags = [0u8; BASE_TAG_CAP];
        let n = base.len().min(BASE_TAG_CAP);
        let mut i = 0;
        while i < n {
            let raw = &base[i];
            let name = if raw.lowcase_name.len() == raw.name.len() {
                raw.lowcase_name
            } else {
                raw.name
            };
            tags[i] = header_tag(name);
            i += 1;
        }
        // SAFETY: Caller guarantees `dst` is valid and aligned for `HeaderView<'a>`.
        unsafe {
            std::ptr::addr_of_mut!((*dst).base).write(base);
            std::ptr::addr_of_mut!((*dst).base_tags).write(tags);
            HeaderOpBuf::init_at(std::ptr::addr_of_mut!((*dst).ops));
        }
    }

    #[inline(always)]
    pub fn new(base: &'a [RawHeader<'a>]) -> Self {
        let mut slot = MaybeUninit::<Self>::uninit();
        // SAFETY: `slot` is valid stack storage aligned for `HeaderView<'a>`.
        unsafe {
            Self::init_at(slot.as_mut_ptr(), base);
            slot.assume_init()
        }
    }

    #[inline(always)]
    pub fn empty() -> Self {
        Self::new(&[])
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.base.is_empty() && self.ops.is_empty()
    }

    #[inline(always)]
    pub fn raw_base(&self) -> &'a [RawHeader<'a>] {
        self.base
    }

    #[inline]
    pub fn len(&self) -> usize {
        if self.ops.is_empty() {
            self.base.len()
        } else {
            self.iter().count()
        }
    }

    #[inline]
    pub fn iter(&self) -> HeaderIter<'_> {
        HeaderIter {
            view: self,
            base_idx: 0,
            ops_idx: 0,
            ops_total: self.ops.total_slots(),
        }
    }

    #[inline]
    pub fn get<K: HeaderLookupKey>(&self, key: K) -> Option<&[u8]> {
        self.get_in_lane(key, 0)
    }

    #[inline]
    pub fn bypass_get<K: HeaderLookupKey>(&self, key: K) -> Option<&[u8]> {
        self.get_in_lane(key, HEADER_FLAG_BYPASS)
    }

    #[inline]
    fn get_in_lane<K: HeaderLookupKey>(&self, key: K, lane_flag: u8) -> Option<&[u8]> {
        let kb = key.key_bytes();
        let is_lower = key.is_pre_lowercased();
        let mut earliest_add: Option<usize> = None;

        if !self.ops.is_empty() {
            let h = key.prehashed().unwrap_or_else(|| header_key(kb));
            for i in (0..self.ops.total_slots()).rev() {
                let d = self.ops.directive_at(i);
                if d.op == HEADER_OP_SKIP || d.flags != lane_flag || d.hash64 != h {
                    continue;
                }
                let dn = self.ops.resolve_bytes(d.name);
                if dn.len() != kb.len() || !dn.eq_ignore_ascii_case(kb) {
                    continue;
                }
                match d.op {
                    HEADER_OP_REMOVE => {
                        return earliest_add
                            .map(|idx| self.ops.resolve_bytes(self.ops.directive_at(idx).value));
                    }
                    HEADER_OP_SET => return Some(self.ops.resolve_bytes(d.value)),
                    _ => earliest_add = Some(i),
                }
            }
        }

        if lane_flag == 0 && !self.base.is_empty() {
            let n = self.base.len().min(BASE_TAG_CAP);
            let mut mask = match_tags_simd(&self.base_tags, n, header_tag(kb));
            while mask != 0 {
                let idx = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let raw = &self.base[idx];
                if raw.matches(kb, is_lower) {
                    return Some(raw.value);
                }
            }
            if self.base.len() > BASE_TAG_CAP {
                for raw in &self.base[BASE_TAG_CAP..] {
                    if raw.matches(kb, is_lower) {
                        return Some(raw.value);
                    }
                }
            }
        }

        earliest_add.map(|idx| self.ops.resolve_bytes(self.ops.directive_at(idx).value))
    }

    #[inline(always)]
    pub fn contains_key<K: HeaderLookupKey>(&self, key: K) -> bool {
        self.get(key).is_some()
    }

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
            if dn.len() != kb.len() || !dn.eq_ignore_ascii_case(kb) {
                continue;
            }
            if d.op == HEADER_OP_SET {
                include_base = false;
                ops_start = i;
                break;
            }
            if d.op == HEADER_OP_REMOVE {
                include_base = false;
                ops_start = i + 1;
                break;
            }
        }

        let base_mask = if include_base && !self.base.is_empty() {
            match_tags_simd(&self.base_tags, self.base.len().min(BASE_TAG_CAP), header_tag(kb))
        } else {
            0
        };
        let has_base_tail = include_base && self.base.len() > BASE_TAG_CAP;
        if base_mask == 0 && !has_base_tail && ops_start >= total {
            return HeaderValuesIter {
                view: self,
                target_lower: [0u8; 64],
                target_len: 0,
                overflow_lower: None,
                hash64: h,
                base_mask: 0,
                base_idx: self.base.len(),
                ops_idx: total,
                ops_total: total,
            };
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
                    .map(u8::to_ascii_lowercase)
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
            base_mask,
            base_idx: if has_base_tail {
                BASE_TAG_CAP
            } else {
                self.base.len()
            },
            ops_idx: ops_start,
            ops_total: total,
        }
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
    pub fn insert_bypass_static(&mut self, name_lower: &'static [u8], value: &'static [u8]) {
        self.push_static(name_lower, value, HEADER_OP_SET, HEADER_FLAG_BYPASS);
    }

    #[inline]
    pub fn insert<K: HeaderLookupKey>(&mut self, name: K, value: &[u8]) {
        let v = self.ops.alloc_arena_bytes(value);
        self.push_op(name, v, HEADER_OP_SET, 0);
    }

    #[inline]
    pub fn append<K: HeaderLookupKey>(&mut self, name: K, value: &[u8]) {
        let v = self.ops.alloc_arena_bytes(value);
        self.push_op(name, v, HEADER_OP_ADD, 0);
    }

    #[inline]
    pub fn remove<K: HeaderLookupKey>(&mut self, name: K) {
        self.push_op(name, HeaderBytes::Static(&[]), HEADER_OP_REMOVE, 0);
    }

    #[inline]
    pub fn insert_bypass<K: HeaderLookupKey>(&mut self, name: K, value: &[u8]) {
        let v = self.ops.alloc_arena_bytes(value);
        self.push_op(name, v, HEADER_OP_SET, HEADER_FLAG_BYPASS);
    }

    #[inline]
    pub fn insert_bypass_u64<K: HeaderLookupKey>(&mut self, name: K, val: u64) {
        let v = self.ops.alloc_u64_decimal(val);
        self.push_op(name, v, HEADER_OP_SET, HEADER_FLAG_BYPASS);
    }

    #[inline]
    pub fn set_u64<K: HeaderLookupKey>(&mut self, name: K, val: u64) {
        let v = self.ops.alloc_u64_decimal(val);
        self.push_op(name, v, HEADER_OP_SET, 0);
    }

    #[inline]
    pub fn append_u64<K: HeaderLookupKey>(&mut self, name: K, val: u64) {
        let v = self.ops.alloc_u64_decimal(val);
        self.push_op(name, v, HEADER_OP_ADD, 0);
    }

    #[inline]
    fn push_op<K: HeaderLookupKey>(&mut self, name: K, value: HeaderBytes, op: u8, flags: u8) {
        let kb = name.key_bytes();
        let h = name.prehashed().unwrap_or_else(|| header_key(kb));
        if op != HEADER_OP_ADD {
            self.ops.suppress_prior(h, kb, flags);
        }
        let n = self.ops.alloc_lower_name(kb, name.is_pre_lowercased());
        self.ops.push_directive(HeaderDirective {
            name: n,
            value,
            hash64: h,
            op,
            flags,
        });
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
                if (d.op == HEADER_OP_SET || d.op == HEADER_OP_REMOVE)
                    && raw.matches(self.view.ops.resolve_bytes(d.name), true)
                {
                    shadowed = true;
                    break;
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
    base_mask: u32,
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
        while self.base_mask != 0 {
            let idx = self.base_mask.trailing_zeros() as usize;
            self.base_mask &= self.base_mask - 1;
            let raw = &self.view.base[idx];
            if raw.matches(target, true) {
                return Some(raw.value);
            }
        }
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
    fn overlay_ops() {
        let raw = [
            RawHeader::with_lowcase(b"Authorization", b"authorization", b"Bearer tok"),
            RawHeader::with_lowcase(b"Vary", b"vary", b"Accept-Encoding"),
        ];
        let mut view = HeaderView::new(&raw);

        assert_eq!(view.get("Authorization"), Some(b"Bearer tok".as_slice()));
        assert_eq!(view.bypass_get("Authorization"), None);

        view.insert_bypass("retry-after", b"10");
        view.insert_bypass_u64("x-ratelimit-remaining", 0);
        assert_eq!(view.get("retry-after"), None);
        assert_eq!(view.bypass_get("retry-after"), Some(b"10".as_slice()));
        assert_eq!(
            view.bypass_get("x-ratelimit-remaining"),
            Some(b"0".as_slice())
        );

        view.insert("x-user-id", b"42");
        assert_eq!(view.get("x-user-id"), Some(b"42".as_slice()));
        view.remove("authorization");
        assert_eq!(view.get("authorization"), None);

        view.append("vary", b"Origin");
        let vary: Vec<_> = view.get_all("vary").collect();
        assert_eq!(
            vary,
            vec![b"Accept-Encoding".as_slice(), b"Origin".as_slice()]
        );

        assert_eq!(view.non_bypass_directives().count(), 3);
        assert_eq!(view.bypass_directives().count(), 2);
        assert!(!view.keys().any(|k| k.eq_ignore_ascii_case(b"authorization")));
    }

    #[test]
    fn arena_spill() {
        let mut view = HeaderView::empty();
        let big = vec![b'x'; 700];
        view.insert("x-big-1", &big);
        view.insert("x-big-2", &big);
        assert_eq!(view.get("x-big-1").unwrap().len(), 700);
        assert_eq!(view.get("x-big-2").unwrap().len(), 700);

        for i in 0..40u64 {
            let k = format!("x-k-{i}");
            view.set_u64(k.as_str(), i);
        }
        assert_eq!(view.get("x-k-39"), Some(b"39".as_slice()));
    }
}
