// ---------------------------------------------------------------------------
//  Thunder Blockchain — Equivocation Evidence
// ---------------------------------------------------------------------------
//  A consensus event's signed header, and the proof that a validator signed
//  two events with the same self-parent. Every node checks such a proof the
//  same way, so it can be carried in events and blocks and punished on chain.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use crate::crypto::{self, Address, Hash, PublicKey, Signature};

/// Most transactions one event may carry.
pub const MAX_EVENT_TXS: usize = 500;
/// Most equivocation proofs one event may carry.
pub const MAX_EVIDENCE_PER_EVENT: usize = 4;

/// What a validator signs for a consensus event: everything but the bodies of
/// its transactions and proofs, which are represented by their hashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventHeader {
    pub creator: Address,
    pub epoch: u64,
    pub self_parent: Hash,
    pub other_parent: Hash,
    pub timestamp: u64,
    /// SHA3-256 of each transaction's full encoding.
    pub payload: Vec<Hash>,
    /// `EquivocationProof::id` of each proof the event carries.
    pub evidence: Vec<Hash>,
    pub signature: Signature,
}

impl EventHeader {
    /// The bytes that are hashed and signed. `network_id` (the genesis block
    /// hash) keeps events of one network from being replayed on another.
    pub fn signable_bytes(&self, network_id: &Hash) -> Vec<u8> {
        let mut buf = b"thunder-event-v2".to_vec();
        buf.extend_from_slice(network_id);
        buf.extend_from_slice(&self.epoch.to_le_bytes());
        buf.extend_from_slice(&self.creator);
        buf.extend_from_slice(&self.self_parent);
        buf.extend_from_slice(&self.other_parent);
        buf.extend_from_slice(&self.timestamp.to_le_bytes());
        for list in [&self.payload, &self.evidence] {
            buf.extend_from_slice(&(list.len() as u64).to_le_bytes());
            for hash in list {
                buf.extend_from_slice(hash);
            }
        }
        buf
    }

    /// The event hash.
    pub fn hash(&self, network_id: &Hash) -> Hash {
        crypto::hash_sha3_256(&self.signable_bytes(network_id))
    }
}

/// Two events of one validator with the same self-parent: it signed two
/// different continuations of its own history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EquivocationProof {
    pub first: EventHeader,
    pub second: EventHeader,
}

impl EquivocationProof {
    /// Build a proof from two conflicting headers, in a fixed order so that
    /// the same fork always gives the same proof.
    pub fn new(a: EventHeader, b: EventHeader, network_id: &Hash) -> Self {
        if a.hash(network_id) <= b.hash(network_id) {
            Self {
                first: a,
                second: b,
            }
        } else {
            Self {
                first: b,
                second: a,
            }
        }
    }

    /// The validator that equivocated.
    pub fn offender(&self) -> Address {
        self.first.creator
    }

    /// The epoch the two events belong to.
    pub fn epoch(&self) -> u64 {
        self.first.epoch
    }

    /// Identifies the proof inside an event hash.
    pub fn id(&self) -> Hash {
        crypto::hash_sha3_256(&bincode::serialize(self).expect("serialize proof"))
    }

    /// Check the proof against the offender's public key. Nothing in a proof
    /// is trusted: it arrives from the network.
    pub fn verify(&self, network_id: &Hash, public_key: &PublicKey) -> Result<(), EvidenceError> {
        let (a, b) = (&self.first, &self.second);
        for header in [a, b] {
            if header.payload.len() > MAX_EVENT_TXS
                || header.evidence.len() > MAX_EVIDENCE_PER_EVENT
            {
                return Err(EvidenceError::Invalid("header is too large"));
            }
        }
        if a.creator != b.creator {
            return Err(EvidenceError::Invalid("events have different creators"));
        }
        if crypto::address_from_public_key(public_key) != a.creator {
            return Err(EvidenceError::Invalid("public key is not the creator's"));
        }
        if a.epoch != b.epoch {
            return Err(EvidenceError::Invalid("events are of different epochs"));
        }
        if a.self_parent != b.self_parent {
            return Err(EvidenceError::Invalid("events have different self-parents"));
        }
        let (hash_a, hash_b) = (a.hash(network_id), b.hash(network_id));
        if hash_a >= hash_b {
            // Equal: one event twice. Greater: not the canonical order, which
            // would let one fork be reported as several different proofs.
            return Err(EvidenceError::Invalid("not two distinct events in order"));
        }
        for (header, hash) in [(a, hash_a), (b, hash_b)] {
            if !crypto::verify_signature(public_key, &hash, &header.signature) {
                return Err(EvidenceError::Invalid("invalid event signature"));
            }
        }
        Ok(())
    }
}

/// Hash committing to a block's proofs; zero when there are none.
pub fn evidence_root(proofs: &[EquivocationProof]) -> Hash {
    if proofs.is_empty() {
        return [0u8; 32];
    }
    let ids: Vec<u8> = proofs.iter().flat_map(|p| p.id()).collect();
    crypto::hash_sha3_256(&[b"thunder-evidence-v1".as_slice(), &ids].concat())
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum EvidenceError {
    #[error("invalid equivocation proof: {0}")]
    Invalid(&'static str),
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::KeyPair;

    const NET: Hash = [7; 32];

    fn signed(kp: &KeyPair, epoch: u64, self_parent: Hash, timestamp: u64) -> EventHeader {
        let mut header = EventHeader {
            creator: kp.address(),
            epoch,
            self_parent,
            other_parent: [0; 32],
            timestamp,
            payload: vec![[timestamp as u8; 32]],
            evidence: vec![],
            signature: vec![],
        };
        header.signature = kp.sign(&header.hash(&NET));
        header
    }

    fn fork(kp: &KeyPair) -> EquivocationProof {
        EquivocationProof::new(signed(kp, 3, [1; 32], 10), signed(kp, 3, [1; 32], 11), &NET)
    }

    #[test]
    fn test_a_real_fork_is_accepted_in_either_order() {
        let kp = KeyPair::generate();
        let proof = fork(&kp);
        assert_eq!(proof.verify(&NET, &kp.public_key()), Ok(()));
        let swapped = EquivocationProof::new(proof.second.clone(), proof.first.clone(), &NET);
        assert_eq!(swapped, proof);
        assert_eq!(proof.offender(), kp.address());
        assert_eq!(proof.epoch(), 3);
    }

    #[test]
    fn test_proofs_that_prove_nothing_are_rejected() {
        let kp = KeyPair::generate();
        let other = KeyPair::generate();
        let pk = kp.public_key();
        let raw = |a, b| EquivocationProof {
            first: a,
            second: b,
        };

        let one = signed(&kp, 3, [1; 32], 10);
        assert!(raw(one.clone(), one.clone()).verify(&NET, &pk).is_err());

        let next = signed(&kp, 3, [2; 32], 11); // a normal successor
        assert!(EquivocationProof::new(one.clone(), next, &NET)
            .verify(&NET, &pk)
            .is_err());

        let later_epoch = signed(&kp, 4, [1; 32], 11);
        assert!(EquivocationProof::new(one.clone(), later_epoch, &NET)
            .verify(&NET, &pk)
            .is_err());

        let someone_else = signed(&other, 3, [1; 32], 11);
        assert!(EquivocationProof::new(one.clone(), someone_else, &NET)
            .verify(&NET, &pk)
            .is_err());

        // Valid fork, but checked against the wrong key or network.
        let proof = fork(&kp);
        assert!(proof.verify(&NET, &other.public_key()).is_err());
        assert!(proof.verify(&[8; 32], &pk).is_err());

        // Reversed order is refused, so a fork has exactly one proof.
        let reversed = raw(proof.second.clone(), proof.first.clone());
        assert!(reversed.verify(&NET, &pk).is_err());

        // A changed header no longer matches its signature.
        let mut forged = proof.clone();
        forged.second.timestamp += 100;
        let forged = EquivocationProof::new(forged.first, forged.second, &NET);
        assert!(forged.verify(&NET, &pk).is_err());

        let mut huge = signed(&kp, 3, [1; 32], 12);
        huge.payload = vec![[0; 32]; MAX_EVENT_TXS + 1];
        huge.signature = kp.sign(&huge.hash(&NET));
        assert!(EquivocationProof::new(one, huge, &NET)
            .verify(&NET, &pk)
            .is_err());
    }

    #[test]
    fn test_evidence_root() {
        let kp = KeyPair::generate();
        assert_eq!(evidence_root(&[]), [0; 32]);
        let proof = fork(&kp);
        assert_ne!(evidence_root(std::slice::from_ref(&proof)), [0; 32]);
        assert_ne!(
            evidence_root(std::slice::from_ref(&proof)),
            evidence_root(&[proof.clone(), proof])
        );
    }
}
