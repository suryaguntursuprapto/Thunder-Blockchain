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
    fn test_key_and_value_boundaries_are_distinct() {
        let mut a = StateHash::default();
        a.add(b"ab", b"c");
        let mut b = StateHash::default();
        b.add(b"a", b"bc");
        assert_ne!(a.root(), b.root());
    }
}
