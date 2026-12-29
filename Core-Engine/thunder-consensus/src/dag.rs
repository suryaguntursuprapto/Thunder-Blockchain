// ---------------------------------------------------------------------------
//  Thunder Blockchain — DAG (Directed Acyclic Graph)
// ---------------------------------------------------------------------------
//  Stores the events of one epoch together with what each event has seen of
//  every validator. Forks (a validator signing two events with the same
//  self-parent) are stored, because honest events may build on either branch,
//  but whoever has both branches in its past no longer "sees" that validator.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, HashMap, HashSet};

use thunder_core::crypto::{Address, Hash};
use thunder_core::evidence::EventHeader;

use crate::types::Event;

const ZERO: Hash = [0u8; 32];

/// What an event's past contains of one validator.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Seen {
    /// A single chain ending at this event.
    Latest(Hash),
    /// Two events of which neither builds on the other: the validator cheated.
    Forked,
}

/// An event plus the values every node derives identically from its past.
#[derive(Debug, Clone)]
pub struct DagEntry {
    /// The event. Once its round is decided the node may drop its
    /// transactions and proofs from memory (`released`); `header` still
    /// proves what was signed.
    pub event: Event,
    pub header: EventHeader,
    pub released: bool,
    /// `Event::data_bytes`, and the size of the whole encoded event.
    pub data_bytes: usize,
    pub encoded_bytes: usize,
    /// Position in the creator's own chain (0 = first).
    pub seq: u64,
    /// Longest path to a root. An ancestor's is always smaller.
    pub generation: u64,
    pub round: u64,
    pub is_witness: bool,
    /// How many earlier events of the creator are in the same round.
    pub index_in_round: u64,
    /// `Event::data_bytes` of this event and the creator's earlier ones in
    /// the same round.
    pub bytes_in_round: usize,
    seen: BTreeMap<Address, Seen>,
}

/// The events of one epoch.
#[derive(Default)]
pub struct Dag {
    entries: HashMap<Hash, DagEntry>,
    /// Every event in insertion order, which is a topological order.
    order: Vec<Hash>,
    /// Highest event of each creator (first-seen branch wins a tie).
    latest: BTreeMap<Address, Hash>,
    /// Creators caught signing two events with the same self-parent.
    forkers: BTreeMap<Address, (Hash, Hash)>,
    /// self-parent → first child, per creator; used to detect forks.
    first_child: HashMap<(Address, Hash), Hash>,
}

impl Dag {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert an event whose hash and signature were already verified. Its
    /// round is set afterwards with `set_round`.
    pub fn insert(&mut self, event: Event) -> Result<(), DagError> {
        let header = event.header();
        self.insert_with_header(event, header)
    }

    /// `insert`, with the event's header already computed.
    pub fn insert_with_header(
        &mut self,
        event: Event,
        header: EventHeader,
    ) -> Result<(), DagError> {
        if self.entries.contains_key(&event.hash) {
            return Err(DagError::DuplicateEvent);
        }
        let self_parent = match event.self_parent {
            ZERO => None,
            hash => Some(self.entries.get(&hash).ok_or(DagError::MissingSelfParent)?),
        };
        let other_parent = match event.other_parent {
            ZERO => None,
            hash => Some(
                self.entries
                    .get(&hash)
                    .ok_or(DagError::MissingOtherParent)?,
            ),
        };
        if self_parent.is_some_and(|p| p.event.creator != event.creator) {
            return Err(DagError::InvalidParent("self-parent has another creator"));
        }
        if other_parent.is_some_and(|p| p.event.creator == event.creator) {
            return Err(DagError::InvalidParent("other-parent has the same creator"));
        }

        // Merge what both parents have seen, then add this event itself.
        let mut seen = self_parent.map(|p| p.seen.clone()).unwrap_or_default();
        for (creator, theirs) in other_parent.map(|p| &p.seen).into_iter().flatten() {
            let merged = match seen.get(creator) {
                None => *theirs,
                Some(ours) => self.merge_seen(*ours, *theirs),
            };
            seen.insert(*creator, merged);
        }
        let own = match (seen.get(&event.creator), self_parent) {
            (None, None) => Seen::Latest(event.hash),
            (Some(Seen::Latest(h)), Some(p)) if *h == p.event.hash => Seen::Latest(event.hash),
            // It knows an event of its own that it does not build on.
            _ => Seen::Forked,
        };
        seen.insert(event.creator, own);

        let entry = DagEntry {
            seq: self_parent.map_or(0, |p| p.seq + 1),
            generation: self_parent
                .into_iter()
                .chain(other_parent)
                .map(|p| p.generation + 1)
                .max()
                .unwrap_or(0),
            round: 0,
            is_witness: false,
            index_in_round: 0,
            bytes_in_round: 0,
            seen,
            header,
            released: false,
            data_bytes: event.data_bytes(),
            encoded_bytes: bincode::serialized_size(&event).unwrap_or(u64::MAX) as usize,
            event,
        };
        let (hash, creator) = (entry.event.hash, entry.event.creator);

        match self.first_child.entry((creator, entry.event.self_parent)) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(hash);
            }
            std::collections::hash_map::Entry::Occupied(slot) => {
                self.forkers.entry(creator).or_insert((*slot.get(), hash));
            }
        }
        let is_latest = self
            .latest
            .get(&creator)
            .is_none_or(|h| self.entries[h].seq < entry.seq);
        if is_latest {
            self.latest.insert(creator, hash);
        }
        self.order.push(hash);
        self.entries.insert(hash, entry);
        Ok(())
    }

    pub(crate) fn set_round(&mut self, hash: &Hash, round: u64, is_witness: bool) {
        let Some(entry) = self.entries.get(hash) else {
            return;
        };
        let own_bytes = entry.data_bytes;
        let (index_in_round, bytes_in_round) = self
            .entries
            .get(&entry.event.self_parent)
            .filter(|parent| parent.round == round)
            .map_or((0, own_bytes), |parent| {
                (
                    parent.index_in_round + 1,
                    parent.bytes_in_round.saturating_add(own_bytes),
                )
            });
        if let Some(entry) = self.entries.get_mut(hash) {
            entry.index_in_round = index_in_round;
            entry.bytes_in_round = bytes_in_round;
            entry.round = round;
            entry.is_witness = is_witness;
        }
    }

    // ── Queries ────────────────────────────────────────────────────────

    pub fn get(&self, hash: &Hash) -> Option<&DagEntry> {
        self.entries.get(hash)
    }

    /// The highest known event created by this address.
    pub fn latest_event(&self, creator: &Address) -> Option<&DagEntry> {
        self.latest.get(creator).and_then(|h| self.entries.get(h))
    }

    /// The highest known event of every creator.
    pub fn latest_events(&self) -> impl Iterator<Item = &DagEntry> {
        self.latest.values().map(|h| &self.entries[h])
    }

    /// Every event, parents before children.
    pub fn events(&self) -> impl Iterator<Item = &DagEntry> {
        self.order.iter().map(|h| &self.entries[h])
    }

    /// Events that are neither in `known` nor in the past of an event in it,
    /// parents first, up to `max_bytes` (at least one if any is missing).
    /// Drop an event's transactions and proofs from memory.
    pub(crate) fn release(&mut self, hash: &Hash) {
        if let Some(entry) = self.entries.get_mut(hash) {
            entry.event.payload = Vec::new();
            entry.event.evidence = Vec::new();
            entry.released = true;
        }
    }

    /// Hashes of the events not in the past of `known`, in insertion order,
    /// until their encoded size reaches `max_bytes` (at least one).
    pub fn events_after(&self, known: &[Hash], max_bytes: usize) -> Vec<Hash> {
        let mut has = HashSet::new();
        let mut stack: Vec<Hash> = known.to_vec();
        while let Some(hash) = stack.pop() {
            if let Some(entry) = self.entries.get(&hash) {
                if has.insert(hash) {
                    stack.push(entry.event.self_parent);
                    stack.push(entry.event.other_parent);
                }
            }
        }
        let mut bytes = 0;
        self.events()
            .filter(|e| !has.contains(&e.event.hash))
            .take_while(|e| {
                let fits = bytes == 0 || bytes < max_bytes;
                bytes = bytes.saturating_add(e.encoded_bytes);
                fits
            })
            .map(|e| e.event.hash)
            .collect()
    }

    /// Validators proven to have equivocated, with two conflicting events.
    pub fn forkers(&self) -> &BTreeMap<Address, (Hash, Hash)> {
        &self.forkers
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether `x` is `y` or in the past of `y`.
    pub fn is_ancestor(&self, x: &Hash, y: &Hash) -> bool {
        let (Some(ex), Some(ey)) = (self.entries.get(x), self.entries.get(y)) else {
            return false;
        };
        match ey.seen.get(&ex.event.creator) {
            None => false,
            Some(Seen::Latest(h)) => self.is_self_ancestor(x, h),
            Some(Seen::Forked) => self.search_ancestor(ex, y),
        }
    }

    /// Whether `y` *sees* `x`: it is in `y`'s past, and that past holds no
    /// proof of `x`'s creator having forked.
    pub fn sees(&self, y: &Hash, x: &Hash) -> bool {
        let (Some(ex), Some(ey)) = (self.entries.get(x), self.entries.get(y)) else {
            return false;
        };
        matches!(ey.seen.get(&ex.event.creator), Some(Seen::Latest(h)) if self.is_self_ancestor(x, h))
    }

    /// The validators through which `y` sees `x`. If they hold more than ⅔ of
    /// the stake, `y` *strongly sees* `x`.
    pub fn seen_through(&self, y: &Hash, x: &Hash) -> Vec<Address> {
        let Some(ey) = self.entries.get(y) else {
            return Vec::new();
        };
        ey.seen
            .iter()
            .filter(|(_, seen)| matches!(seen, Seen::Latest(z) if self.sees(z, x)))
            .map(|(creator, _)| *creator)
            .collect()
    }

    // ── Helpers ────────────────────────────────────────────────────────

    /// Whether `x` is `y` or an earlier event on `y`'s own chain.
    fn is_self_ancestor(&self, x: &Hash, y: &Hash) -> bool {
        let Some(target) = self.entries.get(x).map(|e| e.seq) else {
            return false;
        };
        let mut current = *y;
        while let Some(entry) = self.entries.get(&current) {
            if entry.seq <= target {
                return current == *x;
            }
            current = entry.event.self_parent;
        }
        false
    }

    fn merge_seen(&self, a: Seen, b: Seen) -> Seen {
        match (a, b) {
            (Seen::Latest(x), Seen::Latest(y)) if self.is_self_ancestor(&x, &y) => Seen::Latest(y),
            (Seen::Latest(x), Seen::Latest(y)) if self.is_self_ancestor(&y, &x) => Seen::Latest(x),
            _ => Seen::Forked,
        }
    }

    fn search_ancestor(&self, x: &DagEntry, y: &Hash) -> bool {
        let mut visited = HashSet::new();
        let mut stack = vec![*y];
        while let Some(current) = stack.pop() {
            if current == x.event.hash {
                return true;
            }
            let Some(entry) = self.entries.get(&current) else {
                continue;
            };
            if entry.generation > x.generation && visited.insert(current) {
                stack.push(entry.event.self_parent);
                stack.push(entry.event.other_parent);
            }
        }
        false
    }
}

// ── Errors ─────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum DagError {
    #[error("duplicate event hash")]
    DuplicateEvent,
    #[error("self-parent not found in DAG")]
    MissingSelfParent,
    #[error("other-parent not found in DAG")]
    MissingOtherParent,
    #[error("invalid parent: {0}")]
    InvalidParent(&'static str),
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use thunder_core::crypto::KeyPair;

    fn add(dag: &mut Dag, kp: &KeyPair, self_parent: Hash, other_parent: Hash, ts: u64) -> Hash {
        let ev = Event::new_signed(kp, &ZERO, 0, self_parent, other_parent, vec![], ts);
        let hash = ev.hash;
        dag.insert(ev).unwrap();
        hash
    }

    #[test]
    fn test_duplicate_and_missing_parents_are_rejected() {
        let mut dag = Dag::new();
        let kp = KeyPair::generate();
        let ev = Event::new_signed(&kp, &ZERO, 0, ZERO, ZERO, vec![], 1);
        dag.insert(ev.clone()).unwrap();
        assert_eq!(dag.insert(ev), Err(DagError::DuplicateEvent));
        let orphan = Event::new_signed(&kp, &ZERO, 0, [9; 32], ZERO, vec![], 1);
        assert_eq!(dag.insert(orphan), Err(DagError::MissingSelfParent));
    }

    #[test]
    fn test_parents_must_have_the_right_creator() {
        let mut dag = Dag::new();
        let (a, b) = (KeyPair::generate(), KeyPair::generate());
        let a1 = add(&mut dag, &a, ZERO, ZERO, 1);
        let stolen = Event::new_signed(&b, &ZERO, 0, a1, ZERO, vec![], 2);
        assert!(matches!(
            dag.insert(stolen),
            Err(DagError::InvalidParent(_))
        ));
        let own = Event::new_signed(&a, &ZERO, 0, a1, a1, vec![], 2);
        assert!(matches!(dag.insert(own), Err(DagError::InvalidParent(_))));
    }

    #[test]
    fn test_ancestry_follows_both_parents() {
        let mut dag = Dag::new();
        let (a, b) = (KeyPair::generate(), KeyPair::generate());
        let a1 = add(&mut dag, &a, ZERO, ZERO, 1);
        let b1 = add(&mut dag, &b, ZERO, a1, 2);
        let b2 = add(&mut dag, &b, b1, ZERO, 3);
        assert!(dag.is_ancestor(&a1, &b2));
        assert!(!dag.is_ancestor(&b2, &a1));
        assert!(dag.sees(&b2, &a1));
        assert_eq!(dag.seen_through(&b2, &a1).len(), 2);
    }

    #[test]
    fn test_a_visible_fork_blinds_the_viewer() {
        let mut dag = Dag::new();
        let (cheat, b, c) = (
            KeyPair::generate(),
            KeyPair::generate(),
            KeyPair::generate(),
        );
        let x = add(&mut dag, &cheat, ZERO, ZERO, 1);
        let y = add(&mut dag, &cheat, ZERO, ZERO, 2);
        let b1 = add(&mut dag, &b, ZERO, x, 3);
        let c1 = add(&mut dag, &c, ZERO, y, 3);
        assert!(dag.sees(&b1, &x) && dag.sees(&c1, &y));
        assert!(dag.forkers().contains_key(&cheat.address()));

        let b2 = add(&mut dag, &b, b1, c1, 4);
        assert!(!dag.sees(&b2, &x) && !dag.sees(&b2, &y));
        // Both stay in its past, so neither payload is lost.
        assert!(dag.is_ancestor(&x, &b2) && dag.is_ancestor(&y, &b2));
    }
}
