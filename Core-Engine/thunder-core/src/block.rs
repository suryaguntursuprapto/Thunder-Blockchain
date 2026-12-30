// ---------------------------------------------------------------------------
//  Thunder Blockchain — Block & Block Header
// ---------------------------------------------------------------------------
//  Defines the `Block` and `BlockHeader` structures.  Each block links to its
//  predecessor via `prev_hash` and contains a Merkle root of its txs.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use crate::crypto::{self, Address, Hash, PublicKey, Signature};
use crate::evidence::EquivocationProof;
use crate::merkle;
use crate::transaction::Transaction;

// ── Block Header ───────────────────────────────────────────────────────────

/// The header of a block — contains all metadata but not the transactions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockHeader {
    /// Block height (0 = genesis).
    pub height: u64,
    /// Unix timestamp (seconds).
    pub timestamp: u64,
    /// Hash of the previous block.
    pub prev_hash: Hash,
    /// Merkle root of the world-state after applying this block.
    pub state_root: Hash,
    /// Merkle root of the transactions in this block.
    pub tx_root: Hash,
    /// Address of the validator who proposed this block.
    pub validator: Address,
    /// Validator's public key.
    pub validator_pubkey: PublicKey,
    /// Nano-THDR per gas that every transaction of the block pays and that
    /// is burned (`fees::next_base_fee` of the previous block).
    pub base_fee: u64,
    /// Gas the block's transactions used, and their encoded size: how full
    /// the block was, which sets the next base fee.
    pub gas_used: u64,
    pub tx_bytes: u64,
    /// What the block paid its validator: half of the subsidy and the tips.
    pub reward: u64,
    /// Validator epoch and consensus round that finalised this block.
    pub epoch: u64,
    pub round: u64,
    /// `evidence::evidence_root` of the block's equivocation proofs.
    pub evidence_root: Hash,
}

impl BlockHeader {
    /// Compute the hash of this header.
    pub fn hash(&self) -> Hash {
        let mut buf = Vec::new();
        buf.extend_from_slice(&self.height.to_le_bytes());
        buf.extend_from_slice(&self.timestamp.to_le_bytes());
        buf.extend_from_slice(&self.prev_hash);
        buf.extend_from_slice(&self.state_root);
        buf.extend_from_slice(&self.tx_root);
        buf.extend_from_slice(&self.validator);
        buf.extend_from_slice(&self.validator_pubkey);
        buf.extend_from_slice(&self.base_fee.to_le_bytes());
        buf.extend_from_slice(&self.gas_used.to_le_bytes());
        buf.extend_from_slice(&self.tx_bytes.to_le_bytes());
        buf.extend_from_slice(&self.reward.to_le_bytes());
        buf.extend_from_slice(&self.epoch.to_le_bytes());
        buf.extend_from_slice(&self.round.to_le_bytes());
        buf.extend_from_slice(&self.evidence_root);
        crypto::hash_sha3_256(&buf)
    }
}

// ── Block ──────────────────────────────────────────────────────────────────

/// Default genesis timestamp (2025-01-01T00:00:00Z).
pub const GENESIS_TIMESTAMP: u64 = 1_735_689_600;

/// One validator's confirmation that it derived this exact block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockSignature {
    pub validator: Address,
    pub signature: Signature,
}

/// A complete block: header + ordered list of transactions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Block {
    pub header: BlockHeader,
    pub transactions: Vec<Transaction>,
    /// Proofs of equivocation punished by this block, applied before its
    /// transactions.
    pub evidence: Vec<EquivocationProof>,
    /// Signatures over the block hash, outside the hash itself: every
    /// validator derives the same block and then signs it. The block is proven
    /// final once they hold more than ⅔ of the epoch's stake.
    pub certificate: Vec<BlockSignature>,
}

impl Block {
    /// Create the genesis block. `config_hash` commits to the genesis file, so
    /// networks with different rules can never share a chain.
    pub fn genesis(
        config_hash: Hash,
        timestamp: u64,
        state_root: Hash,
        transactions: Vec<Transaction>,
    ) -> Self {
        Self {
            header: BlockHeader {
                height: 0,
                timestamp,
                prev_hash: config_hash,
                state_root,
                tx_root: tx_root(&transactions),
                validator: [0u8; 32],
                validator_pubkey: Vec::new(),
                base_fee: crate::fees::MIN_BASE_FEE,
                gas_used: 0,
                tx_bytes: 0,
                reward: 50 * 1_000_000_000, // Genesis standard 50 THDR subsidy tracking 9-Decimals natively
                epoch: 0,
                round: 0,
                evidence_root: [0u8; 32],
            },
            transactions,
            evidence: Vec::new(),
            certificate: Vec::new(),
        }
    }

    /// Add this key's signature to the certificate (at most once).
    pub fn sign(&mut self, key_pair: &crypto::KeyPair) {
        let validator = key_pair.address();
        if self.certificate.iter().all(|s| s.validator != validator) {
            let signature = key_pair.sign(&signing_message(&self.hash()));
            self.certificate.push(BlockSignature {
                validator,
                signature,
            });
        }
    }

    /// Whether `signature` is `public_key`'s confirmation of this block.
    pub fn verify_signature(&self, public_key: &PublicKey, signature: &Signature) -> bool {
        verify_block_signature(&self.hash(), public_key, signature)
    }

    /// The block hash (same as header hash).
    pub fn hash(&self) -> Hash {
        self.header.hash()
    }
}

/// Whether `signature` is `public_key`'s confirmation of the block `hash`.
pub fn verify_block_signature(hash: &Hash, public_key: &PublicKey, signature: &Signature) -> bool {
    crypto::verify_signature(public_key, &signing_message(hash), signature)
}

/// Domain-separated, so a block signature cannot double as a signature on a
/// transaction or event.
fn signing_message(hash: &Hash) -> Vec<u8> {
    [b"thunder-block-v1".as_slice(), hash].concat()
}

/// Merkle root of the transaction hashes.
pub fn tx_root(transactions: &[Transaction]) -> Hash {
    let hashes: Vec<Hash> = transactions.iter().map(|tx| tx.hash()).collect();
    merkle::compute_merkle_root(&hashes)
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::KeyPair;

    #[test]
    fn test_genesis_depends_on_config_and_state() {
        let make = |config, root| Block::genesis([config; 32], 1, [root; 32], vec![]).hash();
        assert_eq!(make(1, 1), make(1, 1));
        assert_ne!(make(1, 1), make(2, 1));
        assert_ne!(make(1, 1), make(1, 2));
    }

    #[test]
    fn test_block_signatures() {
        let validator = KeyPair::generate();
        let mut block = Block::genesis([0; 32], 1, [0; 32], vec![]);
        block.sign(&validator);
        block.sign(&validator);
        assert_eq!(block.certificate.len(), 1);

        let signature = block.certificate[0].signature.clone();
        assert!(block.verify_signature(&validator.public_key(), &signature));
        assert!(!block.verify_signature(&KeyPair::generate().public_key(), &signature));
        block.header.reward += 1;
        assert!(!block.verify_signature(&validator.public_key(), &signature));
    }
}
