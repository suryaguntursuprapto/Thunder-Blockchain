// ---------------------------------------------------------------------------
//  Thunder Blockchain — Asynchronous Byzantine Fault Tolerance (aBFT)
// ---------------------------------------------------------------------------
//  Hashgraph consensus with stake-weighted virtual voting (Baird, 2016):
//    1. rounds — every event gets a round from its past; the first event of a
//       validator in a round is a *witness*
//    2. fame   — later witnesses vote on whether each witness was widely seen
//    3. order  — an event is final in the first round whose famous witnesses
//       all have it in their past
//  Nodes never send votes: each computes them from the graph. All results
//  depend only on the graph, never on arrival order or the local clock, so
//  nodes with the same events agree as long as cheating validators hold less
//  than ⅓ of the stake.
//
//  The validator set is fixed for an epoch. A new epoch starts with an empty
//  graph, which also bounds memory.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use thunder_core::crypto::{self, Address, Hash, KeyPair};
use thunder_core::transaction::Transaction;

use crate::dag::{Dag, DagError};
use crate::pos::ValidatorSet;
use crate::types::{Event, RoundOutput, MAX_EVENT_TXS, MAX_EVIDENCE_PER_EVENT};
use thunder_core::evidence::{EquivocationProof, EventHeader};

/// Rounds in an epoch unless the genesis says otherwise. Changes to the
/// validator set apply from the next one.
pub const EPOCH_ROUNDS: u64 = 200;

/// Most events a validator may add within one round. Honest validators slow
/// down long before this (about 7 hours of a stalled round); it stops a
/// cheater from filling everyone's memory. Being a property of the event's
/// past, all nodes apply it identically.
pub const MAX_EVENTS_PER_ROUND: u64 = 1_000;

/// Transaction and proof bytes the whole committee may add in one round: the
/// most one block can take. Each member gets an equal share, but never less
/// than room for the largest transaction.
pub const MAX_ROUND_BYTES: usize = thunder_core::limits::MAX_BLOCK_BYTES;

/// The smallest share of a round: the largest transaction must still fit.
/// Committees of more than `MAX_ROUND_BYTES / MIN_MEMBER_BYTES` (32)
/// members get this.
pub const MIN_MEMBER_BYTES: usize = thunder_core::limits::MAX_TX_BYTES;

/// Every n-th voting round uses a pseudo-random coin, so an adversary that
/// controls message timing cannot keep a vote tied forever.
const COIN_FREQUENCY: u64 = 10;

/// Our next event without its signature (see `AbftConsensus::draft_event`).
pub struct EventDraft {
    pub epoch: u64,
    pub self_parent: Hash,
    pub other_parent: Hash,
    pub payload: Vec<Transaction>,
    pub evidence: Vec<EquivocationProof>,
    pub timestamp: u64,
}

impl EventDraft {
    /// Hash and sign it: the slow part, which needs nothing of the node.
    pub fn sign(self, key_pair: &KeyPair, network_id: &Hash) -> (Event, EventHeader) {
        Event::new_signed_with_header(
            key_pair,
            network_id,
            self.epoch,
            self.self_parent,
            self.other_parent,
            self.payload,
            self.evidence,
            self.timestamp,
        )
    }
}

/// The aBFT consensus engine for one epoch.
pub struct AbftConsensus {
    pub dag: Dag,
    pub epoch: u64,
    network_id: Hash,
    /// Committee of this epoch: who may create events, and their stake.
    committee: ValidatorSet,
    /// Committee of the epoch before, to check proofs of forks made there.
    previous_committee: Option<ValidatorSet>,
    /// Decided events whose transactions may be dropped from memory.
    decided: Vec<Hash>,
    /// Ids of proofs already found valid, so repeats cost no signature checks.
    verified_evidence: HashSet<Hash>,
    witnesses: BTreeMap<u64, Vec<Hash>>,
    /// Events that are not final yet, in insertion order.
    unordered: Vec<Hash>,
    /// For each transaction in `unordered` events, how many carry it.
    undecided: HashMap<Hash, u32>,
    /// The transaction hashes of each `unordered` event, hashed once.
    unordered_txs: HashMap<Hash, Vec<Hash>>,
    last_decided_round: u64,
    epoch_rounds: u64,
}

impl AbftConsensus {
    pub fn new(network_id: Hash, epoch: u64, committee: ValidatorSet) -> Self {
        Self {
            dag: Dag::new(),
            epoch,
            network_id,
            committee,
            previous_committee: None,
            verified_evidence: HashSet::new(),
            decided: Vec::new(),
            witnesses: BTreeMap::new(),
            unordered: Vec::new(),
            undecided: HashMap::new(),
            unordered_txs: HashMap::new(),
            last_decided_round: 0,
            epoch_rounds: EPOCH_ROUNDS,
        }
    }

    /// Use the network's epoch length instead of `EPOCH_ROUNDS`.
    pub fn with_epoch_rounds(mut self, rounds: u64) -> Self {
        self.epoch_rounds = rounds.max(1);
        self
    }

    pub fn epoch_rounds(&self) -> u64 {
        self.epoch_rounds
    }

    pub fn committee(&self) -> &ValidatorSet {
        &self.committee
    }

    /// Set the committee of the previous epoch, so forks made at its end can
    /// still be proven.
    pub fn set_previous_committee(&mut self, committee: Option<ValidatorSet>) {
        self.previous_committee = committee;
    }

    /// The committee whose members' forks of `epoch` can be proven here.
    pub fn committee_of(&self, epoch: u64) -> Option<&ValidatorSet> {
        if epoch == self.epoch {
            Some(&self.committee)
        } else if epoch + 1 == self.epoch {
            self.previous_committee.as_ref()
        } else {
            None
        }
    }

    /// Drop the transactions and proofs of every decided event from memory.
    /// They were returned by `process`; whoever needs the full events again
    /// (to send them to a peer) must have stored them.
    pub fn release_decided_payloads(&mut self) {
        for hash in std::mem::take(&mut self.decided) {
            self.dag.release(&hash);
        }
    }

    /// Proof of a fork by `offender` seen in this epoch's graph.
    pub fn equivocation_proof(&self, offender: &Address) -> Option<EquivocationProof> {
        let (a, b) = self.dag.forkers().get(offender)?;
        let (a, b) = (self.dag.get(a)?, self.dag.get(b)?);
        Some(EquivocationProof::new(
            a.header.clone(),
            b.header.clone(),
            &self.network_id,
        ))
    }

    /// Check a proof the way every node does before acting on it.
    pub fn verify_evidence(&self, proof: &EquivocationProof) -> bool {
        self.committee_of(proof.epoch())
            .and_then(|committee| committee.get(&proof.offender()))
            .is_some_and(|v| proof.verify(&self.network_id, &v.public_key).is_ok())
    }

    pub fn last_decided_round(&self) -> u64 {
        self.last_decided_round
    }

    pub fn is_epoch_finished(&self) -> bool {
        self.last_decided_round >= self.epoch_rounds
    }

    /// Bytes each committee member may add in one round, and so the most one
    /// event may carry.
    pub fn round_budget(&self) -> usize {
        (MAX_ROUND_BYTES / self.committee.count().max(1)).max(MIN_MEMBER_BYTES)
    }

    /// Bytes `creator`'s next event can carry for sure without breaking the
    /// round budget, assuming it stays in the round of its latest event.
    pub fn data_budget(&self, creator: &Address) -> usize {
        let used = self
            .dag
            .latest_event(creator)
            .map_or(0, |e| e.bytes_in_round);
        self.round_budget().saturating_sub(used)
    }

    /// Whether some transaction is in the graph but not final yet. Validators
    /// must keep creating events (even empty ones) while this holds.
    pub fn has_undecided_transactions(&self) -> bool {
        self.unordered
            .iter()
            .filter_map(|h| self.dag.get(h))
            .any(|e| !e.event.payload.is_empty() || !e.event.evidence.is_empty())
    }

    /// Whether a transaction is in the graph but not final yet.
    pub fn is_undecided(&self, tx: &Hash) -> bool {
        self.undecided.contains_key(tx)
    }

    // ── Adding events ──────────────────────────────────────────────────

    /// Create, sign and insert this validator's next event.
    pub fn create_event(
        &mut self,
        key_pair: &KeyPair,
        payload: Vec<Transaction>,
        timestamp: u64,
    ) -> Result<Event, EventError> {
        self.create_event_with_evidence(key_pair, payload, Vec::new(), timestamp)
    }

    /// Like `create_event`, also reporting equivocations.
    pub fn create_event_with_evidence(
        &mut self,
        key_pair: &KeyPair,
        payload: Vec<Transaction>,
        evidence: Vec<EquivocationProof>,
        timestamp: u64,
    ) -> Result<Event, EventError> {
        let draft = self.draft_event(&key_pair.address(), payload, evidence, timestamp);
        let (event, header) = draft.sign(key_pair, &self.network_id);
        self.add_own_event(event.clone(), header)?;
        Ok(event)
    }

    /// Our next event, all but its signature: the slow part (hashing the
    /// payload, signing) can then run without holding the node.
    pub fn draft_event(
        &self,
        me: &Address,
        payload: Vec<Transaction>,
        evidence: Vec<EquivocationProof>,
        timestamp: u64,
    ) -> EventDraft {
        let me = *me;
        let own = self.dag.latest_event(&me);
        let self_parent = own.map_or([0u8; 32], |e| e.event.hash);
        // Never step behind our own previous event.
        let timestamp = own.map_or(timestamp, |e| timestamp.max(e.event.timestamp));
        // Build on the most advanced event we have not built on yet.
        let other_parent = self
            .dag
            .latest_events()
            // Building on a known cheater would only carry its forks further.
            .filter(|e| !self.dag.forkers().contains_key(&e.event.creator))
            .filter(|e| e.event.creator != me && !self.dag.is_ancestor(&e.event.hash, &self_parent))
            .max_by_key(|e| (e.generation, e.event.hash))
            .map_or([0u8; 32], |e| e.event.hash);
        EventDraft {
            epoch: self.epoch,
            self_parent,
            other_parent,
            payload,
            evidence,
            timestamp,
        }
    }

    /// Add our own event, signed from a draft with `header`. Refused if our
    /// chain moved on since the draft was made: signing a second event on
    /// the same parent would be equivocation, so the draft must be dropped.
    pub fn add_own_event(&mut self, event: Event, header: EventHeader) -> Result<(), EventError> {
        let latest = self
            .dag
            .latest_event(&event.creator)
            .map_or([0u8; 32], |e| e.event.hash);
        if latest != event.self_parent {
            return Err(EventError::OutdatedDraft);
        }
        // Its hash and signature were just made from this header, so they
        // need no checking; every other rule still applies.
        self.check_event(&event)?;
        self.admit_event(event, header)
    }

    /// Verify an event and add it to the graph. Events come from the network,
    /// so nothing in them is trusted.
    pub fn add_event(&mut self, event: Event) -> Result<(), EventError> {
        let public_key = self.check_event(&event)?;
        let header = event.header();
        if event.hash != header.hash(&self.network_id) {
            return Err(EventError::WrongHash);
        }
        if !crypto::verify_signature(&public_key, &event.hash, &event.signature) {
            return Err(EventError::InvalidSignature);
        }
        self.admit_event(event, header)
    }

    /// The checks that need neither the header nor the signature; returns
    /// the creator's public key.
    fn check_event(&self, event: &Event) -> Result<crypto::PublicKey, EventError> {
        if event.epoch != self.epoch {
            return Err(EventError::WrongEpoch {
                expected: self.epoch,
                got: event.epoch,
            });
        }
        // Gossip delivers most events several times: make that case cheap.
        if self.dag.get(&event.hash).is_some() {
            return Err(DagError::DuplicateEvent.into());
        }
        let public_key = self
            .committee
            .get(&event.creator)
            .ok_or(EventError::NotAValidator)?
            .public_key
            .clone();
        // Also an event that starts a new round, and so escapes the check of
        // the round's total, stays within one member's share.
        if event.payload.len() > MAX_EVENT_TXS
            || event.evidence.len() > MAX_EVIDENCE_PER_EVENT
            || event.data_bytes() > self.round_budget()
        {
            return Err(EventError::TooLarge);
        }
        Ok(public_key)
    }

    /// Add an event whose hash and signature match `header`.
    fn admit_event(&mut self, event: Event, header: EventHeader) -> Result<(), EventError> {
        // A false accusation is the creator's own fault: refuse the event.
        for proof in &event.evidence {
            let id = proof.id();
            if !self.verified_evidence.contains(&id) {
                if !self.verify_evidence(proof) {
                    return Err(EventError::InvalidEvidence);
                }
                self.verified_evidence.insert(id);
            }
        }

        // The limits apply while the event stays in its self-parent's round.
        // An other-parent from a later round lifts it into that round, so a
        // validator that ran into a limit carries on once the others move on.
        if let Some(parent) = self.dag.get(&event.self_parent) {
            let other_round = self.dag.get(&event.other_parent).map(|e| e.round);
            if other_round.is_none_or(|r| r <= parent.round) {
                if parent.index_in_round + 1 >= MAX_EVENTS_PER_ROUND {
                    return Err(EventError::TooManyEvents);
                }
                let total = parent.bytes_in_round.saturating_add(event.data_bytes());
                if total > self.round_budget() {
                    return Err(EventError::RoundBudgetExceeded);
                }
            }
        }

        let hash = event.hash;
        let txs: Vec<Hash> = thunder_core::parallel::map(&event.payload, 64, Transaction::hash);
        self.dag.insert_with_header(event, header)?;
        self.assign_round(&hash);
        self.unordered.push(hash);
        for tx in &txs {
            *self.undecided.entry(*tx).or_default() += 1;
        }
        if !txs.is_empty() {
            self.unordered_txs.insert(hash, txs);
        }
        Ok(())
    }

    // ── Step 1: rounds ─────────────────────────────────────────────────

    fn assign_round(&mut self, hash: &Hash) {
        let event = &self.dag.get(hash).expect("just inserted").event;
        let self_parent_round = self.dag.get(&event.self_parent).map(|p| p.round);
        let other_parent_round = self.dag.get(&event.other_parent).map(|p| p.round);
        let parent_round = self_parent_round.max(other_parent_round).unwrap_or(1);

        let strongly_seen = self
            .witnesses_of(parent_round)
            .iter()
            .filter(|w| self.strongly_sees(hash, w))
            .copied()
            .collect::<Vec<_>>();
        let round = if self
            .committee
            .is_supermajority(self.stake_of_creators(&strongly_seen))
        {
            parent_round + 1
        } else {
            parent_round
        };
        let is_witness = self_parent_round.is_none_or(|r| round > r);
        self.dag.set_round(hash, round, is_witness);
        if is_witness {
            self.witnesses.entry(round).or_default().push(*hash);
        }
    }

    fn witnesses_of(&self, round: u64) -> &[Hash] {
        self.witnesses.get(&round).map_or(&[], Vec::as_slice)
    }

    fn strongly_sees(&self, y: &Hash, x: &Hash) -> bool {
        let through: u64 = self
            .dag
            .seen_through(y, x)
            .iter()
            .map(|creator| self.stake(creator))
            .sum();
        self.committee.is_supermajority(through)
    }

    fn stake(&self, creator: &Address) -> u64 {
        self.committee.get(creator).map_or(0, |v| v.stake)
    }

    /// Total stake behind these events, counting each creator once.
    fn stake_of_creators(&self, events: &[Hash]) -> u64 {
        events
            .iter()
            .filter_map(|h| self.dag.get(h))
            .map(|e| e.event.creator)
            .collect::<BTreeSet<_>>()
            .iter()
            .map(|creator| self.stake(creator))
            .sum()
    }

    // ── Step 2: fame ───────────────────────────────────────────────────

    /// Whether witness `x` is famous, or `None` if that is still open.
    fn decide_fame(&self, x: &Hash) -> Option<bool> {
        let round = self.dag.get(x)?.round;
        let mut votes: HashMap<Hash, bool> = HashMap::new();

        for (&voting_round, voters) in self.witnesses.range(round + 1..) {
            let distance = voting_round - round;
            for y in voters {
                if distance == 1 {
                    votes.insert(*y, self.dag.sees(y, x));
                    continue;
                }
                let counted: Vec<Hash> = self
                    .witnesses_of(voting_round - 1)
                    .iter()
                    .filter(|w| self.strongly_sees(y, w))
                    .copied()
                    .collect();
                let (yes, no): (Vec<Hash>, Vec<Hash>) = counted.into_iter().partition(|w| votes[w]);
                let (yes, no) = (self.stake_of_creators(&yes), self.stake_of_creators(&no));
                let majority = yes >= no;
                let decisive = self.committee.is_supermajority(yes.max(no));

                let vote = if !distance.is_multiple_of(COIN_FREQUENCY) {
                    if decisive {
                        return Some(majority);
                    }
                    majority
                } else if decisive {
                    majority
                } else {
                    // Not the signature: it is outside the event hash, so two
                    // nodes could hold different valid ones.
                    crypto::hash_sha3_256(&[b"coin".as_slice(), y].concat())[0] & 1 == 1
                };
                votes.insert(*y, vote);
            }
        }
        None
    }

    /// The famous witnesses of a round once all of them are decided. A witness
    /// that arrives after that can no longer become famous.
    fn famous_witnesses(&self, round: u64) -> Option<Vec<Hash>> {
        let witnesses = self.witnesses_of(round);
        if witnesses.is_empty() {
            return None;
        }
        let mut by_creator: BTreeMap<Address, Vec<Hash>> = BTreeMap::new();
        for w in witnesses {
            if self.decide_fame(w)? {
                let creator = self.dag.get(w)?.event.creator;
                by_creator.entry(creator).or_default().push(*w);
            }
        }
        // A forker with two famous witnesses gets no say at all.
        Some(
            by_creator
                .into_values()
                .filter(|ws| ws.len() == 1)
                .map(|ws| ws[0])
                .collect(),
        )
    }

    // ── Step 3: order ──────────────────────────────────────────────────

    /// Finalise every round that can be decided now, oldest first.
    pub fn process(&mut self) -> Vec<RoundOutput> {
        let mut outputs = Vec::new();
        while !self.is_epoch_finished() {
            let round = self.last_decided_round + 1;
            let Some(famous) = self.famous_witnesses(round).filter(|f| !f.is_empty()) else {
                break;
            };
            outputs.push(self.finalise_round(round, &famous));
            self.last_decided_round = round;
        }
        outputs
    }

    fn finalise_round(&mut self, round: u64, famous: &[Hash]) -> RoundOutput {
        let (received, rest): (Vec<Hash>, Vec<Hash>) = std::mem::take(&mut self.unordered)
            .into_iter()
            .partition(|x| famous.iter().all(|w| self.dag.is_ancestor(x, w)));
        self.unordered = rest;
        for event in &received {
            for hash in self.unordered_txs.remove(event).unwrap_or_default() {
                if let Some(n) = self.undecided.get_mut(&hash) {
                    *n -= 1;
                    if *n == 0 {
                        self.undecided.remove(&hash);
                    }
                }
            }
        }
        self.decided.extend(received.iter().copied());

        // Ties are broken with a value nobody knows when creating the event.
        let mut sorted = famous.to_vec();
        sorted.sort();
        let seed = crypto::hash_sha3_256(&sorted.concat());

        let mut keyed: Vec<(u64, u64, Hash, Hash)> = received
            .iter()
            .map(|x| {
                let times = famous
                    .iter()
                    .map(|w| self.first_time_seen(x, w))
                    .collect::<Vec<_>>();
                let tie_break = crypto::hash_sha3_256(&[seed, *x].concat());
                // Generation keeps causes before effects, so a sender's
                // transactions stay in nonce order.
                let generation = self.dag.get(x).map_or(0, |e| e.generation);
                (self.weighted_median(times), generation, tie_break, *x)
            })
            .collect();
        keyed.sort();

        let entries: Vec<_> = keyed
            .iter()
            .filter_map(|(_, _, _, x)| self.dag.get(x))
            .collect();
        let ordered: Vec<&Event> = entries.iter().map(|e| &e.event).collect();
        let mut reported = BTreeSet::new();
        let evidence = ordered
            .iter()
            .flat_map(|e| e.evidence.iter())
            .filter(|p| reported.insert((p.epoch(), p.offender())))
            .cloned()
            .collect();

        RoundOutput {
            round,
            timestamp: self.weighted_median(
                famous
                    .iter()
                    .filter_map(|w| self.dag.get(w))
                    .map(|e| (e.event.timestamp, self.stake(&e.event.creator)))
                    .collect(),
            ),
            transactions: ordered
                .iter()
                .flat_map(|e| e.payload.iter().cloned())
                .collect(),
            payload_hashes: entries
                .iter()
                .flat_map(|e| e.header.payload.iter().copied())
                .collect(),
            evidence,
        }
    }

    /// When the creator of witness `w` first had `x` in its past, by its clock.
    fn first_time_seen(&self, x: &Hash, w: &Hash) -> (u64, u64) {
        let Some(mut earliest) = self.dag.get(w) else {
            return (0, 0);
        };
        while let Some(previous) = self.dag.get(&earliest.event.self_parent) {
            if !self.dag.is_ancestor(x, &previous.event.hash) {
                break;
            }
            earliest = previous;
        }
        (
            earliest.event.timestamp,
            self.stake(&earliest.event.creator),
        )
    }

    /// Median by stake, so clocks of a minority cannot move it out of the
    /// range reported by honest validators.
    fn weighted_median(&self, mut times: Vec<(u64, u64)>) -> u64 {
        times.sort();
        let total: u128 = times.iter().map(|(_, stake)| *stake as u128).sum();
        let mut sum = 0u128;
        for (time, stake) in &times {
            sum += *stake as u128;
            if sum * 2 >= total {
                return *time;
            }
        }
        0
    }
}

// ── Errors ─────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum EventError {
    #[error("event is for epoch {got}, expected {expected}")]
    WrongEpoch { expected: u64, got: u64 },
    #[error("event creator is not a validator in this epoch")]
    NotAValidator,
    #[error("event payload is too large")]
    TooLarge,
    #[error("validator created too many events in one round")]
    TooManyEvents,
    #[error("validator sent more data in one round than its share")]
    RoundBudgetExceeded,
    #[error("event hash does not match its content")]
    WrongHash,
    #[error("invalid event signature")]
    InvalidSignature,
    #[error("event reports an equivocation that cannot be proven")]
    InvalidEvidence,
    #[error("our chain moved on since this event was drafted")]
    OutdatedDraft,
    #[error(transparent)]
    Dag(#[from] DagError),
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::seq::SliceRandom;
    use rand::{Rng, SeedableRng};

    const NET: Hash = [7u8; 32];

    fn committee(stakes: &[u64]) -> (Vec<KeyPair>, ValidatorSet) {
        let mut set = ValidatorSet::new(1);
        let keys: Vec<KeyPair> = stakes.iter().map(|_| KeyPair::generate()).collect();
        for (kp, stake) in keys.iter().zip(stakes) {
            set.register(kp.address(), kp.public_key(), *stake, 0)
                .unwrap();
        }
        (keys, set)
    }

    fn tx(tag: u64) -> Transaction {
        Transaction::new_transfer(1, tag, [1; 32], [2; 32], tag, 21_000, 1)
    }

    /// Copy every event `to` is missing from `from`.
    fn sync(nodes: &mut [AbftConsensus], from: usize, to: usize) {
        let missing: Vec<Event> = nodes[from]
            .dag
            .events()
            .filter(|e| nodes[to].dag.get(&e.event.hash).is_none())
            .map(|e| e.event.clone())
            .collect();
        for event in missing {
            nodes[to]
                .add_event(event)
                .expect("honest events are accepted");
        }
    }

    fn assert_same_prefix(outputs: &[Vec<RoundOutput>]) {
        for a in outputs {
            for b in outputs {
                let shared = a.len().min(b.len());
                assert_eq!(a[..shared], b[..shared], "nodes disagree");
            }
        }
    }

    #[test]
    fn test_single_validator_finalises_quickly() {
        let (keys, set) = committee(&[10]);
        let mut engine = AbftConsensus::new(NET, 0, set);
        engine.create_event(&keys[0], vec![tx(1)], 5).unwrap();
        assert!(engine.process().is_empty());
        assert!(engine.has_undecided_transactions());
        assert!(engine.is_undecided(&tx(1).hash()));
        // Carried twice: undecided until both events are ordered.
        engine.create_event(&keys[0], vec![tx(1)], 6).unwrap();
        engine.create_event(&keys[0], vec![], 7).unwrap();
        let out = engine.process();
        assert_eq!(out[0].transactions.len(), 1);
        assert_eq!(out[0].timestamp, 5);
        assert!(engine.is_undecided(&tx(1).hash()));
        for ts in 8..12 {
            engine.create_event(&keys[0], vec![], ts).unwrap();
        }
        engine.process();
        assert!(!engine.has_undecided_transactions());
        assert!(!engine.is_undecided(&tx(1).hash()));
        assert!(engine.undecided.is_empty() && engine.unordered_txs.is_empty());
    }

    #[test]
    fn test_a_spent_budget_still_allows_empty_events() {
        // Two validators, one of them silent: the round cannot end, and the
        // other fills its share to 4 bytes short of the budget.
        let (keys, set) = committee(&[10, 10]);
        let mut engine = AbftConsensus::new(NET, 0, set);
        let me = keys[0].address();
        let base = bincode::serialized_size(&tx(0)).unwrap() as usize;
        let largest = base + thunder_core::limits::MAX_TX_DATA_BYTES;
        let mut left = engine.round_budget() - 4;
        let mut ts = 1;
        while left > 0 {
            let size = if left > 2 * largest {
                largest
            } else if left > largest {
                left / 2
            } else {
                left
            };
            let mut big = tx(ts);
            big.data = vec![0; size - base];
            engine.create_event(&keys[0], vec![big], ts).unwrap();
            left -= size;
            ts += 1;
        }
        assert_eq!(engine.data_budget(&me), 4);
        assert_eq!(
            engine.create_event(&keys[0], vec![tx(ts)], ts).err(),
            Some(EventError::RoundBudgetExceeded)
        );
        // Nothing to carry costs nothing: it can still help end the round.
        engine.create_event(&keys[0], vec![], ts).unwrap();
        engine.create_event(&keys[0], vec![], ts + 1).unwrap();
    }

    #[test]
    fn test_empty_committee_decides_nothing() {
        let mut engine = AbftConsensus::new(NET, 0, ValidatorSet::new(1));
        let kp = KeyPair::generate();
        assert_eq!(
            engine.create_event(&kp, vec![], 1).unwrap_err(),
            EventError::NotAValidator
        );
        assert!(engine.process().is_empty());
    }

    #[test]
    fn test_forged_events_are_rejected() {
        let (keys, set) = committee(&[10, 10]);
        let mut engine = AbftConsensus::new(NET, 3, set);
        let make = |kp: &KeyPair, net: &Hash, epoch| {
            Event::new_signed(kp, net, epoch, [0; 32], [0; 32], vec![tx(1)], 1)
        };

        let outsider = make(&KeyPair::generate(), &NET, 3);
        assert_eq!(engine.add_event(outsider), Err(EventError::NotAValidator));
        let other_net = make(&keys[0], &[8; 32], 3);
        assert_eq!(engine.add_event(other_net), Err(EventError::WrongHash));
        assert!(matches!(
            engine.add_event(make(&keys[0], &NET, 2)),
            Err(EventError::WrongEpoch { .. })
        ));

        // Signed by one validator in the name of another.
        let mut forged = make(&keys[0], &NET, 3);
        forged.creator = keys[1].address();
        forged.hash = crypto::hash_sha3_256(&forged.signable_bytes(&NET));
        forged.signature = keys[0].sign(&forged.hash);
        assert_eq!(engine.add_event(forged), Err(EventError::InvalidSignature));

        // A swapped transaction body under a valid signature.
        let mut swapped = make(&keys[0], &NET, 3);
        swapped.payload[0].signature = vec![1];
        assert_eq!(engine.add_event(swapped), Err(EventError::WrongHash));

        let mut huge = make(&keys[0], &NET, 3);
        huge.payload = vec![tx(1); MAX_EVENT_TXS + 1];
        assert_eq!(engine.add_event(huge), Err(EventError::TooLarge));
        assert!(engine.dag.is_empty());
    }

    #[test]
    fn test_validators_agree_under_random_gossip() {
        for seed in 0..6 {
            let mut rng = StdRng::seed_from_u64(seed);
            let (keys, set) = committee(&[40, 30, 20, 25]);
            let mut nodes: Vec<_> = (0..4)
                .map(|_| AbftConsensus::new(NET, 0, set.clone()))
                .collect();
            let mut outputs = vec![Vec::new(); 4];
            for step in 0..160u64 {
                let (from, to) = (rng.gen_range(0..4), rng.gen_range(0..4));
                sync(&mut nodes, from, to);
                // Clocks are off by up to 50 seconds.
                nodes[to]
                    .create_event(&keys[to], vec![tx(step)], 1000 + step + 10 * to as u64)
                    .unwrap();
                outputs[to].extend(nodes[to].process());
            }
            assert_same_prefix(&outputs);
            let longest = outputs.iter().map(Vec::len).max().unwrap();
            assert!(longest >= 5, "seed {seed}: only {longest} rounds");
        }
    }

    #[test]
    fn test_result_does_not_depend_on_arrival_order() {
        let mut rng = StdRng::seed_from_u64(9);
        let (keys, set) = committee(&[1, 1, 1, 1]);
        let mut nodes: Vec<_> = (0..4)
            .map(|_| AbftConsensus::new(NET, 0, set.clone()))
            .collect();
        for step in 0..100u64 {
            let (from, to) = (rng.gen_range(0..4), rng.gen_range(0..4));
            sync(&mut nodes, from, to);
            nodes[to]
                .create_event(&keys[to], vec![tx(step)], step)
                .unwrap();
        }
        for i in 1..4 {
            sync(&mut nodes, i, 0);
        }
        let expected = nodes[0].process();
        assert!(expected.len() >= 3);

        for _ in 0..3 {
            let mut late = AbftConsensus::new(NET, 0, set.clone());
            let mut waiting: Vec<Event> = nodes[0].dag.events().map(|e| e.event.clone()).collect();
            waiting.shuffle(&mut rng);
            let mut got = Vec::new();
            while !waiting.is_empty() {
                waiting.retain(|e| late.add_event(e.clone()).is_err());
                got.extend(late.process());
            }
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn test_one_offline_validator_of_four_does_not_stop_consensus() {
        let mut rng = StdRng::seed_from_u64(3);
        let (keys, set) = committee(&[1, 1, 1, 1]);
        let mut nodes: Vec<_> = (0..3)
            .map(|_| AbftConsensus::new(NET, 0, set.clone()))
            .collect();
        for step in 0..120u64 {
            let (from, to) = (rng.gen_range(0..3), rng.gen_range(0..3));
            sync(&mut nodes, from, to);
            nodes[to].create_event(&keys[to], vec![], step).unwrap();
        }
        assert!(nodes[0].process().len() >= 3);
    }

    #[test]
    fn test_a_third_of_the_stake_offline_halts_instead_of_splitting() {
        let (keys, set) = committee(&[2, 1]); // exactly ⅔ is not enough
        let mut engine = AbftConsensus::new(NET, 0, set);
        for step in 0..30 {
            engine.create_event(&keys[0], vec![], step).unwrap();
        }
        assert!(engine.process().is_empty());
    }

    /// One of four validators signs two conflicting histories and shows a
    /// different one to each half of the network.
    #[test]
    fn test_equivocation_cannot_split_honest_validators() {
        for seed in 0..6 {
            let mut rng = StdRng::seed_from_u64(100 + seed);
            let (keys, set) = committee(&[1, 1, 1, 1]);
            let cheat = 3;
            let mut nodes: Vec<_> = (0..3)
                .map(|_| AbftConsensus::new(NET, 0, set.clone()))
                .collect();
            let mut outputs = vec![Vec::new(); 3];
            let mut branches = [[0u8; 32]; 2];
            for step in 0..200u64 {
                if step % 5 == 0 {
                    let side = (step / 5 % 2) as usize;
                    let victim = &mut nodes[side];
                    let other_parent = victim
                        .dag
                        .latest_event(&keys[side].address())
                        .map_or([0; 32], |e| e.event.hash);
                    let event = Event::new_signed(
                        &keys[cheat],
                        &NET,
                        0,
                        branches[side],
                        other_parent,
                        vec![tx(9_000 + step)],
                        step,
                    );
                    if victim.add_event(event.clone()).is_ok() {
                        branches[side] = event.hash;
                    }
                }
                let (from, to) = (rng.gen_range(0..3), rng.gen_range(0..3));
                sync(&mut nodes, from, to);
                nodes[to]
                    .create_event(&keys[to], vec![tx(step)], step)
                    .unwrap();
                outputs[to].extend(nodes[to].process());
            }
            assert_same_prefix(&outputs);
            assert!(outputs.iter().map(Vec::len).max().unwrap() >= 3);
            assert!(nodes[0].dag.forkers().contains_key(&keys[cheat].address()));
        }
    }

    #[test]
    fn test_epoch_stops_at_its_last_round() {
        let (keys, set) = committee(&[1]);
        let mut engine = AbftConsensus::new(NET, 0, set);
        for step in 0..EPOCH_ROUNDS + 10 {
            engine.create_event(&keys[0], vec![], step).unwrap();
        }
        let out = engine.process();
        assert_eq!(out.last().unwrap().round, EPOCH_ROUNDS);
        assert!(engine.is_epoch_finished());
        assert!(engine.process().is_empty());
    }

    #[test]
    fn test_events_report_forks_and_false_reports_are_refused() {
        let (keys, set) = committee(&[1, 1, 1]);
        let (honest, cheater) = (&keys[0], &keys[1]);
        let mut engine = AbftConsensus::new(NET, 0, set.clone());
        for ts in [1, 2] {
            let fork = Event::new_signed(cheater, &NET, 0, [0; 32], [0; 32], vec![], ts);
            engine.add_event(fork).unwrap();
        }
        let proof = engine.equivocation_proof(&cheater.address()).unwrap();
        assert!(engine.verify_evidence(&proof));
        assert!(engine.equivocation_proof(&honest.address()).is_none());

        let report = |evidence: Vec<EquivocationProof>, ts| {
            Event::new_signed_with_evidence(honest, &NET, 0, [0; 32], [0; 32], vec![], evidence, ts)
        };
        let mut forged = proof.clone();
        forged.second.timestamp += 1;
        assert_eq!(
            engine.add_event(report(vec![forged], 5)),
            Err(EventError::InvalidEvidence)
        );
        // A fork by someone outside the committee cannot be checked here.
        let outsider = KeyPair::generate();
        let mut other = AbftConsensus::new(NET, 0, {
            let mut s = set.clone();
            s.register(outsider.address(), outsider.public_key(), 1, 0)
                .unwrap();
            s
        });
        for ts in [1, 2] {
            let fork = Event::new_signed(&outsider, &NET, 0, [0; 32], [0; 32], vec![], ts);
            other.add_event(fork).unwrap();
        }
        let outsider_proof = other.equivocation_proof(&outsider.address()).unwrap();
        assert_eq!(
            engine.add_event(report(vec![outsider_proof], 6)),
            Err(EventError::InvalidEvidence)
        );
        assert_eq!(
            engine.add_event(report(vec![proof.clone(); MAX_EVIDENCE_PER_EVENT + 1], 7)),
            Err(EventError::TooLarge)
        );
        // Changing the reported proofs changes the event hash.
        let mut swapped = report(vec![proof.clone()], 8);
        swapped.evidence.clear();
        assert_eq!(engine.add_event(swapped), Err(EventError::WrongHash));

        engine.add_event(report(vec![proof.clone()], 9)).unwrap();
        assert!(
            engine.has_undecided_transactions(),
            "evidence must be ordered"
        );
    }

    #[test]
    fn test_reported_fork_comes_out_once_in_round_order() {
        let (keys, set) = committee(&[1, 1, 1, 1]);
        let mut nodes: Vec<AbftConsensus> = (0..4)
            .map(|_| AbftConsensus::new(NET, 0, set.clone()))
            .collect();
        // Validator 3 signs two first events; each half of the network sees one.
        let fork_a = Event::new_signed(&keys[3], &NET, 0, [0; 32], [0; 32], vec![], 1);
        let fork_b = Event::new_signed(&keys[3], &NET, 0, [0; 32], [0; 32], vec![], 2);
        nodes[0].add_event(fork_a.clone()).unwrap();
        nodes[1].add_event(fork_a.clone()).unwrap();
        nodes[2].add_event(fork_b.clone()).unwrap();
        nodes[3].add_event(fork_a).unwrap();

        let mut outputs: Vec<Vec<RoundOutput>> = vec![Vec::new(); 4];
        for step in 0..40u64 {
            for to in 0..3 {
                let from = (to + 1) % 3;
                sync(&mut nodes, from, to);
                let offender = keys[3].address();
                let evidence: Vec<EquivocationProof> = nodes[to]
                    .equivocation_proof(&offender)
                    .into_iter()
                    .filter(|_| step % 5 == 0)
                    .collect();
                nodes[to]
                    .create_event_with_evidence(&keys[to], vec![], evidence, 10 + step)
                    .unwrap();
                outputs[to].extend(nodes[to].process());
            }
        }
        let reported: Vec<Vec<(u64, Address)>> = outputs[..3]
            .iter()
            .map(|outs| {
                outs.iter()
                    .flat_map(|o| o.evidence.iter().map(move |p| (o.round, p.offender())))
                    .collect()
            })
            .collect();
        assert!(!reported[0].is_empty(), "the fork was never ordered");
        assert!(reported.iter().all(|r| r == &reported[0]), "{reported:?}");
        // Reported many times, but each round names the offender at most once.
        for outs in &outputs[..3] {
            for o in outs {
                let names: BTreeSet<_> = o.evidence.iter().map(|p| p.offender()).collect();
                assert_eq!(names.len(), o.evidence.len());
            }
        }
    }

    /// A transaction of about `size` bytes.
    fn big_tx(tag: u64, size: usize) -> Transaction {
        Transaction::new_call(1, tag, [1; 32], [2; 32], 0, vec![0; size], 21_000, 1)
    }

    /// Validators 1..=3 talk among themselves until their rounds pass `round`.
    fn advance_others(engine: &mut AbftConsensus, keys: &[KeyPair], round: u64) {
        let mut ts = 1_000;
        while (1..4).any(|i| {
            engine
                .dag
                .latest_event(&keys[i].address())
                .is_none_or(|e| e.round <= round)
        }) {
            for kp in &keys[1..4] {
                ts += 1;
                engine.create_event(kp, vec![], ts).unwrap();
            }
        }
    }

    #[test]
    fn test_event_size_follows_the_committee() {
        // Alone, a validator may fill a whole block with one event.
        let (_, set) = committee(&[1]);
        assert_eq!(
            AbftConsensus::new(NET, 0, set).round_budget(),
            MAX_ROUND_BYTES
        );

        // In a large committee every share is small, so a round still
        // carries about one block, but the largest transaction always fits.
        let (keys, set) = committee(&[1; 40]);
        let mut engine = AbftConsensus::new(NET, 0, set);
        assert_eq!(engine.round_budget(), MIN_MEMBER_BYTES);
        let largest = thunder_core::limits::MAX_TX_DATA_BYTES;
        engine
            .create_event(&keys[0], vec![big_tx(1, largest)], 1)
            .unwrap();
        // A first event checks no round total; its own size still counts.
        let two = vec![
            big_tx(2, largest / 2 + 8_192),
            big_tx(3, largest / 2 + 8_192),
        ];
        let event = Event::new_signed(&keys[1], &NET, 0, [0; 32], [0; 32], two, 2);
        assert_eq!(engine.add_event(event), Err(EventError::TooLarge));
    }

    #[test]
    fn test_round_byte_budget_and_its_reset() {
        let (keys, set) = committee(&[1, 1, 1, 1]);
        let mut engine = AbftConsensus::new(NET, 0, set);
        assert_eq!(engine.round_budget(), 2 * 1024 * 1024);
        let me = &keys[0];
        let fat = |tag: u64| {
            (0..4u64)
                .map(|i| big_tx(tag * 10 + i, 240_000))
                .collect::<Vec<_>>()
        };

        // Alone, validator 0 never leaves round 1.
        engine.create_event(me, fat(1), 1).unwrap();
        engine.create_event(me, fat(2), 2).unwrap();
        assert!(engine.data_budget(&me.address()) < 240_000);
        let own = engine.dag.latest_event(&me.address()).unwrap().event.hash;
        let over = Event::new_signed(me, &NET, 0, own, [0; 32], fat(3), 3);
        assert_eq!(engine.add_event(over), Err(EventError::RoundBudgetExceeded));
        // Empty events are still fine.
        engine.create_event(me, vec![], 4).unwrap();

        // Once the others reach a later round, building on them starts a new
        // budget.
        let round = engine.dag.latest_event(&me.address()).unwrap().round;
        advance_others(&mut engine, &keys, round);
        let event = engine.create_event(me, fat(5), 5).unwrap();
        assert!(engine.dag.get(&event.hash).unwrap().round > round);
    }

    #[test]
    fn test_event_count_limit_and_its_reset() {
        let (keys, set) = committee(&[1, 1, 1, 1]);
        let mut engine = AbftConsensus::new(NET, 0, set);
        let me = &keys[0];
        for ts in 0..MAX_EVENTS_PER_ROUND {
            engine.create_event(me, vec![], ts).unwrap();
        }
        let latest = engine.dag.latest_event(&me.address()).unwrap();
        assert_eq!(latest.index_in_round + 1, MAX_EVENTS_PER_ROUND);
        let round = latest.round;
        let next = Event::new_signed(me, &NET, 0, latest.event.hash, [0; 32], vec![], 5_000);
        assert_eq!(engine.add_event(next), Err(EventError::TooManyEvents));

        advance_others(&mut engine, &keys, round);
        engine.create_event(me, vec![], 5_001).unwrap();
    }
}
