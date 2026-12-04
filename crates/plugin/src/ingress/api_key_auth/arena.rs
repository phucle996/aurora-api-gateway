use std::collections::BTreeSet;
use std::sync::Arc;

use aurora_engine::HeaderKey;
use ring::digest;

use super::validation::ApiKeyEntryConfig;

pub type InjectedHeaderPair = (HeaderKey, Box<[u8]>);
pub type SharedInjectedHeaders = Arc<[InjectedHeaderPair]>;

pub(crate) struct LocalKeyMatch<'a> {
    pub expires_at: u64,
    pub written_mask: u64,
    pub headers: &'a [(HeaderKey, Box<[u8]>)],
}

struct LocalKeySlot {
    sha256: [u8; 32],
    expires_at: u64,
    written_mask: u64,
    hdr_off: u32,
    hdr_len: u32,
    occupied: bool,
}

pub(crate) struct LocalKeyStore {
    slots: Box<[LocalKeySlot]>,
    mask: usize,
    headers: Box<[(HeaderKey, Box<[u8]>)]>,
    managed_headers: Box<[HeaderKey]>,
    all_managed_mask: u64,
}

impl LocalKeyStore {
    pub(crate) fn compile(entries: &[ApiKeyEntryConfig]) -> Self {
        let mut all_names = BTreeSet::<String>::new();
        for entry in entries {
            for name in entry.inject_headers.keys() {
                all_names.insert(name.trim().to_ascii_lowercase());
            }
        }
        let managed_headers: Box<[HeaderKey]> = all_names
            .iter()
            .map(|n| HeaderKey::from_bytes(n.as_bytes()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let all_managed_mask = if managed_headers.is_empty() {
            0
        } else if managed_headers.len() >= 64 {
            u64::MAX
        } else {
            (1u64 << managed_headers.len()) - 1
        };

        let table_len = (entries.len() * 2).max(16).next_power_of_two();
        let mask = table_len - 1;
        let mut slots = Vec::with_capacity(table_len);
        for _ in 0..table_len {
            slots.push(LocalKeySlot {
                sha256: [0u8; 32],
                expires_at: 0,
                written_mask: 0,
                hdr_off: 0,
                hdr_len: 0,
                occupied: false,
            });
        }

        let mut headers = Vec::new();
        for entry in entries {
            let hash = sha256_bytes(entry.key.as_bytes());
            let mut idx = (u64::from_le_bytes(hash[..8].try_into().unwrap()) as usize) & mask;
            while slots[idx].occupied {
                idx = (idx + 1) & mask;
            }

            let hdr_off = headers.len() as u32;
            let mut written_mask = 0u64;
            let mut sorted: Vec<(&String, &String)> = entry.inject_headers.iter().collect();
            sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
            for (k, v) in sorted {
                let lower = k.trim().to_ascii_lowercase();
                if let Some(pos) = managed_headers
                    .iter()
                    .position(|hk| hk.as_bytes() == lower.as_bytes())
                    && pos < 64
                {
                    written_mask |= 1u64 << pos;
                }
                headers.push((
                    HeaderKey::from_bytes(lower.as_bytes()),
                    v.as_bytes().to_vec().into_boxed_slice(),
                ));
            }
            let hdr_len = (headers.len() as u32) - hdr_off;

            slots[idx] = LocalKeySlot {
                sha256: hash,
                expires_at: entry.expires_at,
                written_mask,
                hdr_off,
                hdr_len,
                occupied: true,
            };
        }

        Self {
            slots: slots.into_boxed_slice(),
            mask,
            headers: headers.into_boxed_slice(),
            managed_headers,
            all_managed_mask,
        }
    }

    #[inline(always)]
    pub(crate) fn managed_headers(&self) -> &[HeaderKey] {
        &self.managed_headers
    }

    #[inline(always)]
    pub(crate) fn all_managed_mask(&self) -> u64 {
        self.all_managed_mask
    }

    #[inline]
    pub(crate) fn lookup(&self, key_bytes: &[u8]) -> Option<LocalKeyMatch<'_>> {
        let hash = sha256_bytes(key_bytes);
        let mut idx = (u64::from_le_bytes(hash[..8].try_into().unwrap()) as usize) & self.mask;
        loop {
            // SAFETY: `self.mask == self.slots.len() - 1` where `slots.len()` is a power of two >= 16.
            let slot = unsafe { self.slots.get_unchecked(idx) };
            if !slot.occupied {
                return None;
            }
            if ct_eq_32(&slot.sha256, &hash) {
                let start = slot.hdr_off as usize;
                let end = start + slot.hdr_len as usize;
                return Some(LocalKeyMatch {
                    expires_at: slot.expires_at,
                    written_mask: slot.written_mask,
                    headers: &self.headers[start..end],
                });
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

#[inline(always)]
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u64;
    for i in 0..4 {
        let off = i * 8;
        let wa = u64::from_ne_bytes(a[off..off + 8].try_into().unwrap());
        let wb = u64::from_ne_bytes(b[off..off + 8].try_into().unwrap());
        diff |= core::hint::black_box(wa ^ wb);
    }
    core::hint::black_box(diff) == 0
}

#[inline(always)]
pub(crate) fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let d = digest::digest(&digest::SHA256, input);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

#[inline(always)]
pub(crate) fn sha256_hex64(input: &[u8]) -> [u8; 64] {
    let raw = sha256_bytes(input);
    let mut out = [0u8; 64];
    crate::wire_baked::format_hex64(&raw, &mut out);
    out
}
