// ---------------------------------------------------------------------------
//  Thunder Blockchain — Consensus Types
// ---------------------------------------------------------------------------
//  Shared type definitions for the PoS aBFT consensus engine.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use thunder_core::crypto::{Address, Hash, KeyPair, PublicKey, Signature};
use thunder_core::evidence::{EquivocationProof, EventHeader};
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

pub use thunder_core::limits::{MAX_EVENT_TXS, MAX_EVIDENCE_PER_EVENT};
/// Largest data an event can carry: one member's round budget, which is all
/// of `MAX_ROUND_BYTES` in a committee of one.
pub const MAX_EVENT_BYTES: usize = crate::abft::MAX_ROUND_BYTES;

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
    /// Equivocations of other validators this event reports.
    pub evidence: Vec<EquivocationProof>,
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
        Self::new_signed_with_evidence(
            key_pair,
            network_id,
            epoch,
            self_parent,
            other_parent,
            payload,
            Vec::new(),
            timestamp,
        )
    }

    /// Like `new_signed`, also reporting equivocations of other validators.
    #[allow(clippy::too_many_arguments)]
    pub fn new_signed_with_evidence(
        key_pair: &KeyPair,
        network_id: &Hash,
        epoch: u64,
        self_parent: Hash,
        other_parent: Hash,
        payload: Vec<Transaction>,
        evidence: Vec<EquivocationProof>,
        timestamp: u64,
    ) -> Self {
        let event = Self {
            hash: [0u8; 32],
            creator: key_pair.address(),
            epoch,
            self_parent,
            other_parent,
            payload,
            evidence,
            timestamp,
            signature: Vec::new(),
        };
        Self::sign_new(event, key_pair, network_id).0
    }

    /// `new_signed_with_evidence`, also returning the header it computed, so
    /// the creator need not hash the payload again.
    #[allow(clippy::too_many_arguments)]
    pub fn new_signed_with_header(
        key_pair: &KeyPair,
        network_id: &Hash,
        epoch: u64,
        self_parent: Hash,
        other_parent: Hash,
        payload: Vec<Transaction>,
        evidence: Vec<EquivocationProof>,
        timestamp: u64,
    ) -> (Self, EventHeader) {
        let event = Self {
            hash: [0u8; 32],
            creator: key_pair.address(),
            epoch,
            self_parent,
            other_parent,
            payload,
            evidence,
            timestamp,
            signature: Vec::new(),
        };
        Self::sign_new(event, key_pair, network_id)
    }

    fn sign_new(mut event: Self, key_pair: &KeyPair, network_id: &Hash) -> (Self, EventHeader) {
        let mut header = event.header();
        event.hash = header.hash(network_id);
        event.signature = key_pair.sign(&event.hash);
        header.signature = event.signature.clone();
        (event, header)
    }

    /// The signed part of the event. Its hash is the event hash, so a header
    /// alone proves what the creator signed.
    pub fn header(&self) -> EventHeader {
        EventHeader {
            creator: self.creator,
            epoch: self.epoch,
            self_parent: self.self_parent,
            other_parent: self.other_parent,
            timestamp: self.timestamp,
            // The full encoding: `tx.hash()` leaves out the signature, so two
            // nodes could hold different bodies under one event hash.
            // Megabytes of transactions: hashed on all cores.
            payload: thunder_core::parallel::map(&self.payload, 64, Transaction::encoding_hash),
            evidence: self.evidence.iter().map(EquivocationProof::id).collect(),
            signature: self.signature.clone(),
        }
    }

    /// The bytes that are hashed and signed.
    pub fn signable_bytes(&self, network_id: &Hash) -> Vec<u8> {
        self.header().signable_bytes(network_id)
    }

    pub fn payload_bytes(&self) -> usize {
        self.payload
            .iter()
            .map(|tx| bincode::serialized_size(tx).unwrap_or(u64::MAX) as usize)
            .fold(0, usize::saturating_add)
    }

    /// What the event's transactions and proofs take up, for budgets. Like
    /// the payload, proofs count one by one, without the list around them:
    /// an event carrying neither is free, so a validator whose budget is
    /// spent can still create the events that end the round.
    pub fn data_bytes(&self) -> usize {
        self.payload_bytes()
            .saturating_add(Self::evidence_bytes(&self.evidence))
    }

    /// The budget `proofs` take up in an event.
    pub fn evidence_bytes(proofs: &[EquivocationProof]) -> usize {
        proofs
            .iter()
            .map(|p| bincode::serialized_size(p).unwrap_or(u64::MAX) as usize)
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
    /// `Transaction::encoding_hash` of each, from the headers the events
    /// were checked against.
    pub payload_hashes: Vec<Hash>,
    /// Equivocation proofs in final order, at most one per offender. Checked
    /// when their events arrived.
    pub evidence: Vec<EquivocationProof>,
}
