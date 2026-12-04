use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};

const EMPTY_SLOT: u16 = u16::MAX;

pub struct CredentialEntry {
    pub access_key_id: Box<[u8]>,
    pub key: hmac::Key,
    pub consumer_header: Option<Box<[u8]>>,
}

pub struct CredentialTable {
    entries: Box<[CredentialEntry]>,
    slots: Box<[u16]>,
    mask: usize,
    seed: u64,
}

#[inline(always)]
fn hash_key(seed: u64, bytes: &[u8]) -> usize {
    let mut h = seed ^ (bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let (chunks, tail) = bytes.as_chunks::<8>();
    for chunk in chunks {
        h ^= u64::from_le_bytes(*chunk);
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 31;
    }
    for &b in tail {
        h ^= b as u64;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h as usize
}

fn random_seed() -> u64 {
    let mut bytes = [0u8; 8];
    if SystemRandom::new().fill(&mut bytes).is_ok() {
        return u64::from_le_bytes(bytes);
    }
    let now = aurora_engine::clock::coarse_sec();
    let pid = std::process::id() as u64;
    let addr = (&bytes as *const [u8; 8]) as u64;
    now ^ pid.rotate_left(17) ^ addr.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

impl CredentialTable {
    pub fn build(entries: Vec<CredentialEntry>) -> Self {
        let n = entries.len();
        assert!(n <= EMPTY_SLOT as usize, "credential table capacity exceeded");

        if n <= 1 {
            return Self {
                entries: entries.into_boxed_slice(),
                slots: Box::new([]),
                mask: 0,
                seed: 0,
            };
        }

        let table_len = (n * 2).next_power_of_two().max(4);
        let mask = table_len - 1;
        let seed = random_seed();
        let mut slots = vec![EMPTY_SLOT; table_len];

        for (idx, entry) in entries.iter().enumerate() {
            let mut pos = hash_key(seed, &entry.access_key_id) & mask;
            while slots[pos] != EMPTY_SLOT {
                pos = (pos + 1) & mask;
            }
            slots[pos] = idx as u16;
        }

        Self {
            entries: entries.into_boxed_slice(),
            slots: slots.into_boxed_slice(),
            mask,
            seed,
        }
    }

    #[inline(always)]
    pub fn lookup(&self, access_key_id: &[u8]) -> Option<&CredentialEntry> {
        let len = self.entries.len();
        if len == 0 {
            return None;
        }
        if len == 1 {
            // SAFETY: `self.entries.len() == 1`, so index 0 is valid.
            let entry = unsafe { self.entries.get_unchecked(0) };
            return (entry.access_key_id.as_ref() == access_key_id).then_some(entry);
        }

        let mut pos = hash_key(self.seed, access_key_id) & self.mask;
        loop {
            // SAFETY: `self.slots.len() == self.mask + 1` (power of two >= 4), so `pos < self.slots.len()`.
            let slot = unsafe { *self.slots.get_unchecked(pos) };
            if slot == EMPTY_SLOT {
                return None;
            }
            // SAFETY: Every non-`EMPTY_SLOT` slot stores an index in `0..self.entries.len()`.
            let entry = unsafe { self.entries.get_unchecked(slot as usize) };
            if entry.access_key_id.as_ref() == access_key_id {
                return Some(entry);
            }
            pos = (pos + 1) & self.mask;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(kid: &str) -> CredentialEntry {
        CredentialEntry {
            access_key_id: kid.as_bytes().to_vec().into_boxed_slice(),
            key: hmac::Key::new(hmac::HMAC_SHA256, b"secret_key_for_unit_test_123"),
            consumer_header: Some(kid.as_bytes().to_vec().into_boxed_slice()),
        }
    }

    #[test]
    fn lookup_credentials() {
        let empty = CredentialTable::build(Vec::new());
        assert!(empty.lookup(b"any").is_none());

        let single = CredentialTable::build(vec![mk_entry("only_key")]);
        assert!(single.lookup(b"only_key").is_some());
        assert!(single.lookup(b"other_key").is_none());

        let entries: Vec<CredentialEntry> = (0..200)
            .map(|i| mk_entry(&format!("key_{i:04}_end")))
            .collect();
        let table = CredentialTable::build(entries);
        for i in 0..200 {
            let k = format!("key_{i:04}_end");
            let found = table.lookup(k.as_bytes()).unwrap();
            assert_eq!(found.consumer_header.as_deref(), Some(k.as_bytes()));
        }
        assert!(table.lookup(b"key_9999_end").is_none());
    }
}
