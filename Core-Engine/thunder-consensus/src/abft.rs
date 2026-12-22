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
use crate::types::{Event, RoundOutput, MAX_EVENT_BYTES, MAX_EVENT_TXS};

/// Rounds in an epoch. Changes to the validator set apply from the next one.
pub const EPOCH_ROUNDS: u64 = 200;

/// Most events a validator may add within one round. Honest validators slow
/// down long before this; it stops a cheater from filling everyone's memory.
/// Being a property of the event's past, all nodes apply it identically.
pub const MAX_EVENTS_PER_ROUND: u64 = 20_000;

/// Every n-th voting round uses a pseudo-random coin, so an adversary that
/// controls message timing cannot keep a vote tied forever.
const COIN_FREQUENCY: u64 = 10;

/// The aBFT consensus engine for one epoch.
pub struct AbftConsensus {
    pub dag: Dag,
    pub epoch: u64,
    network_id: Hash,
    /// Committee of this epoch: who may create events, and their stake.
    committee: ValidatorSet,
    witnesses: BTreeMap<u64, Vec<Hash>>,
    /// Events that are not final yet, in insertion order.
    unordered: Vec<Hash>,
    last_decided_round: u64,
}

impl AbftConsensus {
    pub fn new(network_id: Hash, epoch: u64, committee: ValidatorSet) -> Self {
        Self {
            dag: Dag::new(),
            epoch,
            network_id,
            committee,
            witnesses: BTreeMap::new(),
            unordered: Vec::new(),
            last_decided_round: 0,
        }
    }

    pub fn committee(&self) -> &ValidatorSet {
        &self.committee
    }

    pub fn last_decided_round(&self) -> u64 {
        self.last_decided_round
    }

    pub fn is_epoch_finished(&self) -> bool {
        self.last_decided_round >= EPOCH_ROUNDS
    }

    /// Whether some transaction is in the graph but not final yet. Validators
    /// must keep creating events (even empty ones) while this holds.
    pub fn has_undecided_transactions(&self) -> bool {
        self.unordered
            .iter()
            .filter_map(|h| self.dag.get(h))
            .any(|e| !e.event.payload.is_empty())
    }

    /// Hashes of all transactions in the graph that are not final yet.
    pub fn undecided_transactions(&self) -> HashSet<Hash> {
        self.unordered
            .iter()
            .filter_map(|h| self.dag.get(h))
            .flat_map(|e| e.event.payload.iter().map(|tx| tx.hash()))
            .collect()
    }

    // ── Adding events ──────────────────────────────────────────────────

    /// Create, sign and insert this validator's next event.
    pub fn create_event(
        &mut self,
        key_pair: &KeyPair,
        payload: Vec<Transaction>,
        timestamp: u64,
    ) -> Result<Event, EventError> {
        let me = key_pair.address();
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
        let event = Event::new_signed(
            key_pair,
            &self.network_id,
            self.epoch,
            self_parent,
            other_parent,
            payload,
            timestamp,
        );
        self.add_event(event.clone())?;
        Ok(event)
    }

    /// Verify an event and add it to the graph. Events come from the network,
    /// so nothing in them is trusted.
    pub fn add_event(&mut self, event: Event) -> Result<(), EventError> {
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
        let public_key = &self
            .committee
            .get(&event.creator)
            .ok_or(EventError::NotAValidator)?
            .public_key;
        if event.payload.len() > MAX_EVENT_TXS || event.payload_bytes() > MAX_EVENT_BYTES {
            return Err(EventError::TooLarge);
        }
        if event.hash != crypto::hash_sha3_256(&event.signable_bytes(&self.network_id)) {
            return Err(EventError::WrongHash);
        }
        if !crypto::verify_signature(public_key, &event.hash, &event.signature) {
            return Err(EventError::InvalidSignature);
        }

        let at_limit = |p: &crate::dag::DagEntry| p.index_in_round + 1 >= MAX_EVENTS_PER_ROUND;
        if self.dag.get(&event.self_parent).is_some_and(at_limit) {
            return Err(EventError::TooManyEvents);
        }

        let hash = event.hash;
        self.dag.insert(event)?;
        self.assign_round(&hash);
        self.unordered.push(hash);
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

        RoundOutput {
            round,
            timestamp: self.weighted_median(
                famous
                    .iter()
                    .filter_map(|w| self.dag.get(w))
                    .map(|e| (e.event.timestamp, self.stake(&e.event.creator)))
                    .collect(),
            ),
            transactions: keyed
                .iter()
                .filter_map(|(_, _, _, x)| self.dag.get(x))
                .flat_map(|e| e.event.payload.iter().cloned())
                .collect(),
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
    #[error("event hash does not match its content")]
    WrongHash,
    #[error("invalid event signature")]
    InvalidSignature,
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
        engine.create_event(&keys[0], vec![], 6).unwrap();
        engine.create_event(&keys[0], vec![], 7).unwrap();
        let out = engine.process();
        assert_eq!(out[0].transactions.len(), 1);
        assert_eq!(out[0].timestamp, 5);
        assert!(!engine.has_undecided_transactions());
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
}
