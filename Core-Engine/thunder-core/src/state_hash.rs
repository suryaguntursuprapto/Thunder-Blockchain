// ---------------------------------------------------------------------------
//  Thunder Blockchain — Incremental State Hash
// ---------------------------------------------------------------------------
//  LtHash16 (Bellare & Micciancio 1997; Lewi et al. 2019): each entry is
//  expanded to 1024 16-bit numbers and the state hash is their sum. Changing
//  one entry costs two expansions regardless of the size of the state, the
//  order of changes does not matter, and finding two states with the same hash
//  requires solving a lattice problem, which is also hard for quantum computers.
//
//  It proves that two nodes hold the same state. It cannot produce a proof for
//  a single account; light clients would need a Merkle tree.
// ---------------------------------------------------------------------------

use sha3::digest::{ExtendableOutput, Update, XofReader};
use sha3::Shake256;

use crate::crypto::{self, Hash};

const LANES: usize = 1024;

/// One entry changed: its key, the value it had (if any), and the value it
/// has now (`None`: it was deleted).
pub type Change<'a> = (&'a [u8], Option<&'a [u8]>, Option<&'a [u8]>);
/// Below this many changes, expanding them on one thread is faster.
const PARALLEL_FROM: usize = 32;

/// Homomorphic hash of a set of key-value entries.
#[derive(Clone, PartialEq)]
pub struct StateHash([u16; LANES]);

impl Default for StateHash {
    fn default() -> Self {
        Self([0; LANES])
    }
}

impl StateHash {
    pub fn add(&mut self, key: &[u8], value: &[u8]) {
        for (lane, x) in self.0.iter_mut().zip(expand(key, value)) {
            *lane = lane.wrapping_add(x);
        }
    }

    /// Remove an entry that was added before with exactly this value.
    pub fn remove(&mut self, key: &[u8], value: &[u8]) {
        for (lane, x) in self.0.iter_mut().zip(expand(key, value)) {
            *lane = lane.wrapping_sub(x);
        }
    }

    /// Change entries: each `(key, previous, value)` removes the entry
    /// `previous` (if there was one) and adds `value` (if any). Many changes are
    /// expanded on all cores; the sum is the same however they were split.
    pub fn update(&mut self, changes: &[Change]) {
        let parts = crate::parallel::chunks(changes, PARALLEL_FROM, |part| {
            let mut delta = [0u16; LANES];
            for (key, previous, value) in part {
                if let Some(previous) = previous {
                    for (lane, x) in delta.iter_mut().zip(expand(key, previous)) {
                        *lane = lane.wrapping_sub(x);
                    }
                }
                if let Some(value) = value {
                    for (lane, x) in delta.iter_mut().zip(expand(key, value)) {
                        *lane = lane.wrapping_add(x);
                    }
                }
            }
            delta
        });
        for delta in parts {
            for (lane, x) in self.0.iter_mut().zip(delta) {
                *lane = lane.wrapping_add(x);
            }
        }
    }

    /// The 32-byte commitment that goes into block headers.
    pub fn root(&self) -> Hash {
        crypto::hash_sha3_256(&self.to_bytes())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.iter().flat_map(|lane| lane.to_le_bytes()).collect()
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != LANES * 2 {
            return None;
        }
        let mut lanes = [0; LANES];
        let (pairs, _) = bytes.as_chunks::<2>();
        for (lane, pair) in lanes.iter_mut().zip(pairs) {
            *lane = u16::from_le_bytes(*pair);
        }
        Some(Self(lanes))
    }
}

fn expand(key: &[u8], value: &[u8]) -> [u16; LANES] {
    let mut hasher = Shake256::default();
    hasher.update(b"thunder-state-v1");
    // The length keeps (key, value) pairs from running into each other.
    hasher.update(&(key.len() as u64).to_le_bytes());
    hasher.update(key);
    hasher.update(value);
    let mut bytes = [0u8; LANES * 2];
    hasher.finalize_xof().read(&mut bytes);
    std::array::from_fn(|i| u16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_order_does_not_matter_and_remove_undoes_add() {
        let mut a = StateHash::default();
        a.add(b"k1", b"v1");
        a.add(b"k2", b"v2");
        let mut b = StateHash::default();
        b.add(b"k2", b"v2");
        b.add(b"k3", b"v3");
        b.add(b"k1", b"v1");
        assert_ne!(a.root(), b.root());
        b.remove(b"k3", b"v3");
        assert_eq!(a.root(), b.root());
        assert!(StateHash::from_bytes(&a.to_bytes()).unwrap() == a);
    }

    #[test]
    fn test_update_matches_one_change_at_a_time() {
        let keys: Vec<Vec<u8>> = (0..500u32).map(|i| i.to_le_bytes().to_vec()).collect();
        let mut base = StateHash::default();
        for key in &keys {
            base.add(key, b"old");
        }
        // Every key changes; every third one is new.
        let changes: Vec<Change> = keys
            .iter()
            .enumerate()
            .map(|(i, key)| {
                let previous: Option<&[u8]> = (i % 3 != 0).then_some(b"old");
                (key.as_slice(), previous, Some(b"new".as_slice()))
            })
            .collect();
        let mut one_by_one = base.clone();
        for (key, previous, value) in &changes {
            if let Some(previous) = previous {
                one_by_one.remove(key, previous);
            }
            one_by_one.add(key, value.unwrap());
        }
        for count in [0, 1, 31, 32, 500] {
            let mut expected = base.clone();
            for (key, previous, value) in &changes[..count] {
                if let Some(previous) = previous {
                    expected.remove(key, previous);
                }
                expected.add(key, value.unwrap());
            }
            let mut all = base.clone();
            all.update(&changes[..count]);
            assert!(all == expected, "{count} changes");
        }
        let mut all = base;
        all.update(&changes);
        assert!(all == one_by_one);
    }

    #[test]
    fn test_a_deleted_entry_leaves_the_hash_it_never_was() {
        let mut base = StateHash::default();
        base.add(b"keep", b"1");
        let mut with = base.clone();
        with.update(&[(b"gone", None, Some(b"2"))]);
        with.update(&[(b"gone", Some(b"2"), None)]);
        assert!(with == base);
    }

    #[test]
    fn test_key_and_value_boundaries_are_distinct() {
        let mut a = StateHash::default();
        a.add(b"ab", b"c");
        let mut b = StateHash::default();
        b.add(b"a", b"bc");
        assert_ne!(a.root(), b.root());
    }
}
