// ---------------------------------------------------------------------------
//  Thunder Blockchain — Consensus Types
// ---------------------------------------------------------------------------
//  Shared type definitions for the PoS aBFT consensus engine.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use thunder_core::crypto::{self, Address, Hash, KeyPair, PublicKey, Signature};
use thunder_core::transaction::Transaction;

// ── Validator ──────────────────────────────────────────────────────────────

/// A registered validator in the Proof-of-Stake system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Validator {
    /// On-chain address.
    pub address: Address,
    /// Hybrid Ed25519 + ML-DSA-65 public key.
    pub public_key: PublicKey,
    /// Amount of coins staked directly by the Operator.
    pub stake: u64,
    /// Percentage commission cut taken from Total Yields (e.g. 5 = 5%).
    pub commission_rate: u8,
    /// Duration of the staking pool (in days, 0 = flexible).
    pub pool_duration: u32,
    /// Address mappings of Retail Delegators to their absolute staked THDR pools.
    pub delegators: std::collections::BTreeMap<Address, u64>,
    /// Whether this validator is currently active.
    pub is_active: bool,
}

impl Validator {
    pub fn new(
        address: Address,
        public_key: PublicKey,
        stake: u64,
        commission_rate: u8,
        pool_duration: u32,
    ) -> Self {
        Self {
            address,
            public_key,
            stake,
            commission_rate,
            pool_duration,
            delegators: std::collections::BTreeMap::new(),
            is_active: true,
        }
    }
}

// ── DAG Event ──────────────────────────────────────────────────────────────

/// Most transactions one event may carry.
pub const MAX_EVENT_TXS: usize = 500;
/// Largest total size of the transactions in one event.
pub const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// A signed node of the aBFT hashgraph.
///
/// It carries whole transactions, not hashes: a validator could otherwise get
/// a hash ordered whose transaction nobody else can obtain. Rounds, fame and
/// order are never part of an event; every node derives them itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// SHA3-256 of `signable_bytes`.
    pub hash: Hash,
    /// Validator that created this event.
    pub creator: Address,
    /// Validator epoch this event belongs to.
    pub epoch: u64,
    /// The creator's previous event in this epoch; zero for its first.
    pub self_parent: Hash,
    /// Latest event known from another validator; zero if none.
    pub other_parent: Hash,
    pub payload: Vec<Transaction>,
    /// Creator's clock in Unix seconds. Untrusted: only medians are used.
    pub timestamp: u64,
    /// Hybrid Ed25519 + ML-DSA-65 signature over the event hash.
    pub signature: Signature,
}

impl Event {
    /// Create and sign an event. `network_id` is the genesis block hash, which
    /// keeps events of one network from being replayed on another.
    pub fn new_signed(
        key_pair: &KeyPair,
        network_id: &Hash,
        epoch: u64,
        self_parent: Hash,
        other_parent: Hash,
        payload: Vec<Transaction>,
        timestamp: u64,
    ) -> Self {
        let mut event = Self {
            hash: [0u8; 32],
            creator: key_pair.address(),
            epoch,
            self_parent,
            other_parent,
            payload,
            timestamp,
            signature: Vec::new(),
        };
        event.hash = crypto::hash_sha3_256(&event.signable_bytes(network_id));
        event.signature = key_pair.sign(&event.hash);
        event
    }

    /// The bytes that are hashed and signed.
    pub fn signable_bytes(&self, network_id: &Hash) -> Vec<u8> {
        let mut buf = b"thunder-event-v1".to_vec();
        buf.extend_from_slice(network_id);
        buf.extend_from_slice(&self.epoch.to_le_bytes());
        buf.extend_from_slice(&self.creator);
        buf.extend_from_slice(&self.self_parent);
        buf.extend_from_slice(&self.other_parent);
        buf.extend_from_slice(&self.timestamp.to_le_bytes());
        buf.extend_from_slice(&(self.payload.len() as u64).to_le_bytes());
        for tx in &self.payload {
            // Hash the full encoding: `tx.hash()` leaves out the signature, so
            // two nodes could hold different bodies under one event hash.
            let bytes = bincode::serialize(tx).expect("serialize transaction");
            buf.extend_from_slice(&crypto::hash_sha3_256(&bytes));
        }
        buf
    }

    pub fn payload_bytes(&self) -> usize {
        self.payload
            .iter()
            .map(|tx| bincode::serialized_size(tx).unwrap_or(u64::MAX) as usize)
            .fold(0, usize::saturating_add)
    }
}

// ── Consensus Result ───────────────────────────────────────────────────────

/// Everything finalised by one decided round, identical on every node.
#[derive(Debug, Clone, PartialEq)]
pub struct RoundOutput {
    pub round: u64,
    /// Stake-weighted median clock of the round's famous witnesses.
    pub timestamp: u64,
    /// Transactions in final order. They are ordered but not yet validated.
    pub transactions: Vec<Transaction>,
}
