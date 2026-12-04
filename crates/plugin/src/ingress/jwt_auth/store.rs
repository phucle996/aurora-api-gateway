use std::sync::Arc;

use arc_swap::ArcSwap;
use ring::digest::{Context as DigestContext, SHA256};
use ring::hmac;

use super::crypto::{ALG_INVALID, JwtAlgorithm, JwtVerifyError, VerifierKey};
use crate::error::PluginError;

pub const MAX_JWKS_SLOTS: usize = 32;
pub const DIR_FLAG_WILDCARD_SINGLE: u8 = 1 << 0;
pub const DIR_FLAG_EXTERNAL_MODE: u8 = 1 << 1;

const DEFAULT_TAG_SHIFT: u8 = 56;

#[inline]
pub fn hash_kid_salted(raw_kid: &[u8], boot_salt: &[u8; 32]) -> u64 {
    let mut ctx = DigestContext::new(&SHA256);
    ctx.update(boot_salt);
    ctx.update(b"kid:");
    ctx.update(raw_kid);
    let digest = ctx.finish();
    let bytes: [u8; 8] = digest.as_ref()[..8].try_into().unwrap();
    u64::from_le_bytes(bytes).max(2)
}

#[inline(always)]
const fn tag_from_kid_u64(kid_u64: u64, shift: u8) -> u8 {
    let t = ((kid_u64 >> shift) & 0xFF) as u8;
    if t == 0 { 1 } else { t }
}

fn compute_key_tag(kid_u64: u64, alg_u4: u8, raw_bytes: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut h = FNV_OFFSET ^ kid_u64;
    h = h.wrapping_mul(FNV_PRIME) ^ (alg_u4 as u64);
    h = h.wrapping_mul(FNV_PRIME);
    for &b in raw_bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h.max(2)
}

#[repr(C, align(64))]
#[derive(Clone, Copy)]
pub struct DirectoryLine {
    pub tags: [u8; MAX_JWKS_SLOTS],
    pub algs_packed: [u64; 2],
    pub table_version_tag: u64,
    pub valid_mask: u32,
    pub primary_slot: u8,
    pub flags: u8,
    pub tag_shift: u8,
    pub _pad: u8,
}

const _: () = assert!(std::mem::size_of::<DirectoryLine>() == 64);
const _: () = assert!(std::mem::align_of::<DirectoryLine>() == 64);

impl DirectoryLine {
    const fn empty() -> Self {
        Self {
            tags: [0u8; MAX_JWKS_SLOTS],
            algs_packed: [u64::MAX; 2],
            table_version_tag: 2,
            valid_mask: 0,
            primary_slot: 0,
            flags: 0,
            tag_shift: DEFAULT_TAG_SHIFT,
            _pad: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct KeySpan {
    pub offset: u32,
    pub len: u16,
    pub expected_sig_len: u16,
}

#[repr(C, align(64))]
#[derive(Clone, Copy)]
pub struct AlignedU64x32(pub [u64; MAX_JWKS_SLOTS]);

#[repr(C, align(64))]
#[derive(Clone, Copy)]
pub struct AlignedSpans32(pub [KeySpan; MAX_JWKS_SLOTS]);

#[derive(Clone)]
pub struct KeyEntrySpec {
    pub raw_kid: Option<Box<str>>,
    pub alg: JwtAlgorithm,
    pub key: VerifierKey,
}

#[repr(C, align(64))]
#[derive(Clone)]
pub struct JwksKeyTable {
    pub dir: DirectoryLine,
    pub kid_ints: AlignedU64x32,
    pub key_tags: AlignedU64x32,
    pub key_spans: AlignedSpans32,
    pub key_bytes: Box<[u8]>,
    pub hmac_keys: Option<Box<[Option<hmac::Key>; MAX_JWKS_SLOTS]>>,
}

const _: () = assert!(std::mem::align_of::<JwksKeyTable>() == 64);
const _: () = assert!(std::mem::offset_of!(JwksKeyTable, dir) == 0);

impl JwksKeyTable {
    pub fn empty() -> Self {
        Self {
            dir: DirectoryLine::empty(),
            kid_ints: AlignedU64x32([0u64; MAX_JWKS_SLOTS]),
            key_tags: AlignedU64x32([0u64; MAX_JWKS_SLOTS]),
            key_spans: AlignedSpans32([KeySpan::default(); MAX_JWKS_SLOTS]),
            key_bytes: Box::new([]),
            hmac_keys: None,
        }
    }

    pub fn with_static_key(key: VerifierKey, alg: JwtAlgorithm, boot_salt: &[u8; 32]) -> Self {
        let entry = KeyEntrySpec {
            raw_kid: None,
            alg,
            key,
        };
        Self::build_from_entries(&[entry], 0, true, false, boot_salt).unwrap()
    }

    pub fn build_from_entries(
        entries: &[KeyEntrySpec],
        primary_slot: u8,
        wildcard_single: bool,
        external_mode: bool,
        boot_salt: &[u8; 32],
    ) -> Result<Self, PluginError> {
        if entries.is_empty() {
            let mut empty = Self::empty();
            if external_mode {
                empty.dir.flags |= DIR_FLAG_EXTERNAL_MODE;
            }
            return Ok(empty);
        }

        let count = entries.len().min(MAX_JWKS_SLOTS);
        let total_bytes: usize = entries[..count]
            .iter()
            .map(|e| e.key.raw_bytes().len())
            .sum();
        let mut arena = Vec::with_capacity(total_bytes);

        let mut dir = DirectoryLine::empty();
        dir.primary_slot = (primary_slot as usize).min(count - 1) as u8;
        if wildcard_single && count == 1 {
            dir.flags |= DIR_FLAG_WILDCARD_SINGLE;
        }
        if external_mode {
            dir.flags |= DIR_FLAG_EXTERNAL_MODE;
        }

        let mut kid_ints = [0u64; MAX_JWKS_SLOTS];
        let mut key_tags = [0u64; MAX_JWKS_SLOTS];
        let mut key_spans = [KeySpan::default(); MAX_JWKS_SLOTS];
        let mut hmac_arr: Option<[Option<hmac::Key>; MAX_JWKS_SLOTS]> = None;

        let mut ver_acc: u64 = 0xcbf2_9ce4_8422_2325;

        for (idx, entry) in entries[..count].iter().enumerate() {
            if !entry.key.is_compatible_with(entry.alg) {
                return Err(PluginError::Config(format!(
                    "Cryptographic key material at slot {idx} is incompatible with algorithm '{}'",
                    entry.alg.as_str()
                )));
            }

            let raw_bytes = entry.key.raw_bytes();
            let offset = u32::try_from(arena.len())
                .map_err(|_| PluginError::Config("Key Byte Arena exceeded 4 GiB offset".into()))?;
            let len = u16::try_from(raw_bytes.len()).map_err(|_| {
                PluginError::Config("Individual key material exceeded 64 KiB".into())
            })?;
            let sig_len = u16::try_from(entry.key.expected_sig_len()).unwrap_or(u16::MAX);
            arena.extend_from_slice(raw_bytes);

            let kid_u64 = match entry.raw_kid.as_deref() {
                Some(k) if !k.is_empty() => hash_kid_salted(k.as_bytes(), boot_salt),
                _ => hash_kid_salted(format!("__slot_{idx}").as_bytes(), boot_salt),
            };

            let alg_u4 = entry.alg.to_u4() & 0x0F;
            let word = idx >> 4;
            let shift_bits = ((idx & 0x0F) * 4) as u32;
            dir.algs_packed[word] = (dir.algs_packed[word] & !(0x0Fu64 << shift_bits))
                | ((alg_u4 as u64) << shift_bits);
            dir.tags[idx] = tag_from_kid_u64(kid_u64, dir.tag_shift);
            dir.valid_mask |= 1u32 << idx;

            let k_tag = compute_key_tag(kid_u64, alg_u4, raw_bytes);
            kid_ints[idx] = kid_u64;
            key_tags[idx] = k_tag;
            key_spans[idx] = KeySpan {
                offset,
                len,
                expected_sig_len: sig_len,
            };

            if let VerifierKey::Hmac { key, .. } = &entry.key {
                let arr = hmac_arr.get_or_insert_with(|| std::array::from_fn(|_| None));
                arr[idx] = Some(key.clone());
            }

            ver_acc = (ver_acc ^ k_tag).wrapping_mul(0x0100_0000_01b3);
        }

        ver_acc ^= (dir.valid_mask as u64) << 32;
        dir.table_version_tag = ver_acc.max(2);

        Ok(Self {
            dir,
            kid_ints: AlignedU64x32(kid_ints),
            key_tags: AlignedU64x32(key_tags),
            key_spans: AlignedSpans32(key_spans),
            key_bytes: arena.into_boxed_slice(),
            hmac_keys: hmac_arr.map(Box::new),
        })
    }

    #[inline(always)]
    pub const fn has_keys(&self) -> bool {
        self.dir.valid_mask != 0
    }

    #[inline(always)]
    pub const fn alg_u4(&self, slot_idx: usize) -> u8 {
        if slot_idx >= MAX_JWKS_SLOTS {
            return ALG_INVALID;
        }
        ((self.dir.algs_packed[slot_idx >> 4] >> ((slot_idx & 0x0F) * 4)) & 0x0F) as u8
    }

    #[inline(always)]
    pub fn resolve_slot_by_kid_u64(&self, kid_u64: u64) -> Result<usize, JwtVerifyError> {
        let valid = self.dir.valid_mask;
        if valid == 0 {
            return Err(JwtVerifyError::NoActiveKeys);
        }

        let needle = tag_from_kid_u64(kid_u64, self.dir.tag_shift);
        let mut candidate_mask = match_tag_mask32(&self.dir.tags, needle) & valid;
        while candidate_mask != 0 {
            let idx = candidate_mask.trailing_zeros() as usize;
            if self.kid_ints.0[idx] == kid_u64 {
                return Ok(idx);
            }
            candidate_mask &= candidate_mask - 1;
        }

        if (valid & (valid - 1)) == 0 && (self.dir.flags & DIR_FLAG_WILDCARD_SINGLE) != 0 {
            return Ok(self.dir.primary_slot as usize);
        }

        Err(JwtVerifyError::UnknownKid)
    }

    #[inline(always)]
    pub fn resolve_slot_without_kid(&self) -> Result<usize, JwtVerifyError> {
        let valid = self.dir.valid_mask;
        if valid == 0 {
            return Err(JwtVerifyError::NoActiveKeys);
        }
        if (self.dir.flags & DIR_FLAG_EXTERNAL_MODE) != 0 && (valid & (valid - 1)) != 0 {
            return Err(JwtVerifyError::UnknownKid);
        }
        let idx = (self.dir.primary_slot as usize) & (MAX_JWKS_SLOTS - 1);
        if (valid & (1u32 << idx)) != 0 {
            Ok(idx)
        } else {
            Ok(valid.trailing_zeros() as usize)
        }
    }

    #[inline(always)]
    pub fn has_key_tag(&self, cached_tag: u64) -> bool {
        let valid = self.dir.valid_mask;
        if valid == 0 {
            return false;
        }
        let p_idx = (self.dir.primary_slot as usize) & (MAX_JWKS_SLOTS - 1);
        if self.key_tags.0[p_idx] == cached_tag && (valid & (1u32 << p_idx)) != 0 {
            return true;
        }
        let mut standby_mask = valid & !(1u32 << p_idx);
        while standby_mask != 0 {
            let idx = standby_mask.trailing_zeros() as usize;
            if self.key_tags.0[idx] == cached_tag {
                return true;
            }
            standby_mask &= standby_mask - 1;
        }
        false
    }

    #[inline(always)]
    pub const fn is_table_version(&self, cached_tag: u64) -> bool {
        self.dir.valid_mask != 0 && cached_tag == self.dir.table_version_tag
    }

    #[inline(always)]
    pub fn is_cache_tag_valid(&self, cached_tag: u64) -> bool {
        self.is_table_version(cached_tag) || self.has_key_tag(cached_tag)
    }

    #[inline(always)]
    pub fn key_bytes_for(&self, slot_idx: usize) -> (&[u8], usize) {
        let span = self.key_spans.0[slot_idx];
        let start = span.offset as usize;
        let end = start + (span.len as usize);
        (&self.key_bytes[start..end], span.expected_sig_len as usize)
    }

    #[inline(always)]
    pub fn hmac_key_for(&self, slot_idx: usize) -> Option<&hmac::Key> {
        self.hmac_keys
            .as_deref()
            .and_then(|arr| arr[slot_idx].as_ref())
    }
}

#[inline(always)]
fn match_tag_mask32(tags: &[u8; MAX_JWKS_SLOTS], needle: u8) -> u32 {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    // SAFETY: `tags` is a 32-byte array, valid for unaligned 256-bit load.
    unsafe {
        use core::arch::x86_64::{
            __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_set1_epi8,
        };
        let vec = _mm256_loadu_si256(tags.as_ptr().cast::<__m256i>());
        let target = _mm256_set1_epi8(needle as i8);
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(vec, target)) as u32
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "sse2",
        not(target_feature = "avx2")
    ))]
    // SAFETY: `tags` is 32 bytes, valid for two 128-bit loads at offsets 0 and 16.
    unsafe {
        use core::arch::x86_64::{
            __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
        };
        let target = _mm_set1_epi8(needle as i8);
        let lo = _mm_movemask_epi8(_mm_cmpeq_epi8(
            _mm_loadu_si128(tags.as_ptr().cast::<__m128i>()),
            target,
        )) as u32;
        let hi = _mm_movemask_epi8(_mm_cmpeq_epi8(
            _mm_loadu_si128(tags.as_ptr().add(16).cast::<__m128i>()),
            target,
        )) as u32;
        lo | (hi << 16)
    }

    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    {
        let mut mask = 0u32;
        let spread = 0x0101_0101_0101_0101u64.wrapping_mul(needle as u64);
        for chunk in 0..4 {
            let word = u64::from_le_bytes(tags[chunk * 8..(chunk + 1) * 8].try_into().unwrap());
            let x = word ^ spread;
            let zero_bytes = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
            let lane_bits = (zero_bytes.wrapping_mul(0x0002_0408_1020_4081) >> 56) as u32;
            mask |= (lane_bits & 0xFF) << (chunk * 8);
        }
        mask
    }
}

pub struct JwksStore {
    inner: ArcSwap<JwksKeyTable>,
}

impl JwksStore {
    pub fn new(initial_table: JwksKeyTable) -> Self {
        Self {
            inner: ArcSwap::from_pointee(initial_table),
        }
    }

    #[inline(always)]
    pub fn load(&self) -> arc_swap::Guard<Arc<JwksKeyTable>> {
        self.inner.load()
    }

    pub fn update(&self, new_table: JwksKeyTable) -> bool {
        let cur = self.inner.load();
        if cur.dir.table_version_tag == new_table.dir.table_version_tag
            && cur.dir.valid_mask == new_table.dir.valid_mask
            && cur.dir.algs_packed == new_table.dir.algs_packed
            && cur.key_tags.0 == new_table.key_tags.0
            && cur.key_bytes == new_table.key_bytes
        {
            return false;
        }
        self.inner.store(Arc::new(new_table));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_rotation_and_32_slots() {
        let salt = [0x42u8; 32];
        let entries: Vec<KeyEntrySpec> = (0..MAX_JWKS_SLOTS)
            .map(|i| KeyEntrySpec {
                raw_kid: Some(format!("kid-{i}").into()),
                alg: JwtAlgorithm::HS256,
                key: VerifierKey::new(JwtAlgorithm::HS256, Some(&format!("sec-{i}")), None).unwrap(),
            })
            .collect();
        let t1 = JwksKeyTable::build_from_entries(&entries, 0, false, true, &salt).unwrap();
        let store = JwksStore::new(t1);

        let g = store.load();
        assert_eq!(
            g.resolve_slot_by_kid_u64(hash_kid_salted(b"kid-31", &salt)),
            Ok(31)
        );
        assert_eq!(g.resolve_slot_without_kid(), Err(JwtVerifyError::UnknownKid));
        let tag0 = g.key_tags.0[0];
        drop(g);

        assert!(!store.update(
            JwksKeyTable::build_from_entries(&entries, 0, false, true, &salt).unwrap()
        ));

        let rotated = vec![entries[31].clone()];
        assert!(store.update(
            JwksKeyTable::build_from_entries(&rotated, 0, false, true, &salt).unwrap()
        ));
        let g2 = store.load();
        assert!(!g2.has_key_tag(tag0));
        assert_eq!(g2.resolve_slot_without_kid(), Ok(0));
    }
}
