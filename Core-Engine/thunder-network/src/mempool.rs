// ---------------------------------------------------------------------------
//  Thunder Blockchain — Mempool
// ---------------------------------------------------------------------------
//  Pending transactions in arrival order, indexed by hash, by sender and by
//  sender and nonce, so admitting one costs the same whether the pool holds
//  ten or ten thousand. Each sender's pending cost is kept, so its
//  transactions together never promise more than its balance.
// ---------------------------------------------------------------------------

use std::collections::HashMap;
use std::time::Instant;

use thunder_core::crypto::{Address, Hash};
use thunder_core::transaction::Transaction;

struct Entry {
    hash: Hash,
    tx: Transaction,
    /// When it was admitted (or replaced): old ones expire.
    added: Instant,
}

/// What a sender's pending transactions hold.
#[derive(Default, Clone, Copy)]
struct Pending {
    count: usize,
    /// Value plus the most fee of each, in nano-THDR.
    cost: u128,
}

/// The most a transaction can take from its sender: its value and its fee
/// at the full gas limit.
pub fn cost_of(tx: &Transaction) -> u128 {
    tx.value as u128 + tx.max_fee() as u128
}

#[derive(Default)]
pub struct Mempool {
    /// In arrival order.
    entries: Vec<Entry>,
    /// Hash → position in `entries`.
    positions: HashMap<Hash, usize>,
    /// (sender, nonce) → position in `entries`.
    by_nonce: HashMap<(Address, u64), usize>,
    per_sender: HashMap<Address, Pending>,
}

impl Mempool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Pending transactions, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Transaction> {
        self.entries.iter().map(|e| &e.tx)
    }

    /// Pending transactions with their hashes, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = (&Hash, &Transaction)> {
        self.entries.iter().map(|e| (&e.hash, &e.tx))
    }

    pub fn contains(&self, hash: &Hash) -> bool {
        self.positions.contains_key(hash)
    }

    pub fn get(&self, hash: &Hash) -> Option<&Transaction> {
        self.positions.get(hash).map(|&i| &self.entries[i].tx)
    }

    /// The pending transaction of `sender` with `nonce`, and its hash.
    pub fn get_by_nonce(&self, sender: &Address, nonce: u64) -> Option<(&Hash, &Transaction)> {
        self.by_nonce
            .get(&(*sender, nonce))
            .map(|&i| (&self.entries[i].hash, &self.entries[i].tx))
    }

    /// How many transactions of `sender` are pending.
    pub fn pending_from(&self, sender: &Address) -> usize {
        self.per_sender.get(sender).map_or(0, |p| p.count)
    }

    /// What the pending transactions of `sender` can take from it at most.
    pub fn pending_cost(&self, sender: &Address) -> u128 {
        self.per_sender.get(sender).map_or(0, |p| p.cost)
    }

    /// Add `tx`, whose hash is `hash`. The caller checks it is not pending.
    pub fn push(&mut self, hash: Hash, tx: Transaction) {
        debug_assert!(!self.contains(&hash));
        let pending = self.per_sender.entry(tx.from).or_default();
        pending.count += 1;
        pending.cost += cost_of(&tx);
        let at = self.entries.len();
        self.positions.insert(hash, at);
        self.by_nonce.insert((tx.from, tx.nonce), at);
        self.entries.push(Entry {
            hash,
            tx,
            added: Instant::now(),
        });
    }

    /// Put `tx` in the place of the pending transaction `old` (same sender
    /// and nonce). Returns false, changing nothing, if `old` is not pending
    /// or is not for the same sender and nonce.
    pub fn replace(&mut self, old: &Hash, hash: Hash, tx: Transaction) -> bool {
        let Some(&at) = self.positions.get(old) else {
            return false;
        };
        let previous = &self.entries[at].tx;
        if previous.from != tx.from || previous.nonce != tx.nonce || self.contains(&hash) {
            return false;
        }
        let pending = self.per_sender.get_mut(&tx.from).expect("a pending sender");
        pending.cost = pending.cost - cost_of(previous) + cost_of(&tx);
        self.positions.remove(old);
        self.positions.insert(hash, at);
        self.entries[at] = Entry {
            hash,
            tx,
            added: Instant::now(),
        };
        true
    }

    /// The cheapest transaction that can leave without stranding another:
    /// the last pending one of its sender. Among equal prices, the newest.
    pub fn cheapest_last(&self) -> Option<(Hash, u64)> {
        let mut last: HashMap<Address, usize> = HashMap::new();
        for (i, entry) in self.entries.iter().enumerate() {
            last.insert(entry.tx.from, i);
        }
        last.into_values()
            .min_by_key(|&i| (self.entries[i].tx.gas_price, std::cmp::Reverse(i)))
            .map(|i| (self.entries[i].hash, self.entries[i].tx.gas_price))
    }

    pub fn remove(&mut self, hash: &Hash) {
        if self.contains(hash) {
            self.retain_entries(|e| e.hash != *hash);
        }
    }

    /// Drop transactions admitted before `cutoff`, with the later ones of
    /// their senders, which could not run without them. Returns the hashes
    /// dropped.
    pub fn expire(&mut self, cutoff: Instant) -> Vec<Hash> {
        // The lowest expired nonce of each sender: it and all after it go.
        let mut from: HashMap<Address, u64> = HashMap::new();
        for entry in self.entries.iter().filter(|e| e.added < cutoff) {
            let nonce = from.entry(entry.tx.from).or_insert(u64::MAX);
            *nonce = (*nonce).min(entry.tx.nonce);
        }
        if from.is_empty() {
            return Vec::new();
        }
        let mut dropped = Vec::new();
        self.retain_entries(|e| {
            let keep = from.get(&e.tx.from).is_none_or(|&n| e.tx.nonce < n);
            if !keep {
                dropped.push(e.hash);
            }
            keep
        });
        dropped
    }

    /// Pending transactions, highest gas price first. A sender's
    /// transactions keep their nonce order: each ranks at the lowest price
    /// of its sender's transactions up to it, so a cheap one cannot be
    /// overtaken by a later one that needs it.
    pub fn by_price(&self) -> Vec<(&Hash, &Transaction)> {
        let mut floor: HashMap<Address, u64> = HashMap::new();
        let mut ranked: Vec<(u64, usize)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let price = floor.entry(e.tx.from).or_insert(u64::MAX);
                *price = (*price).min(e.tx.gas_price);
                (*price, i)
            })
            .collect();
        ranked.sort_by_key(|&(price, i)| (std::cmp::Reverse(price), i));
        ranked
            .into_iter()
            .map(|(_, i)| (&self.entries[i].hash, &self.entries[i].tx))
            .collect()
    }

    /// Keep the transactions `keep` accepts, in order.
    pub fn retain(&mut self, mut keep: impl FnMut(&Transaction) -> bool) {
        self.retain_entries(|e| keep(&e.tx));
    }

    fn retain_entries(&mut self, mut keep: impl FnMut(&Entry) -> bool) {
        self.entries.retain(|e| keep(e));
        self.positions.clear();
        self.by_nonce.clear();
        self.per_sender.clear();
        for (i, e) in self.entries.iter().enumerate() {
            self.positions.insert(e.hash, i);
            self.by_nonce.insert((e.tx.from, e.tx.nonce), i);
            let pending = self.per_sender.entry(e.tx.from).or_default();
            pending.count += 1;
            pending.cost += cost_of(&e.tx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(from: u8, nonce: u64) -> (Hash, Transaction) {
        let tx = Transaction::new_transfer(1, nonce, [from; 32], [9; 32], 1, 21_000, 1);
        (tx.hash(), tx)
    }

    fn priced(from: u8, nonce: u64, price: u64) -> (Hash, Transaction) {
        let tx = Transaction::new_transfer(1, nonce, [from; 32], [9; 32], 1, 21_000, price);
        (tx.hash(), tx)
    }

    #[test]
    fn test_higher_prices_go_first_in_nonce_order() {
        let mut pool = Mempool::new();
        for (from, nonce, price) in [(1, 0, 5), (2, 0, 9), (1, 1, 50), (3, 0, 7), (2, 1, 3)] {
            let (hash, tx) = priced(from, nonce, price);
            pool.push(hash, tx);
        }
        let order: Vec<_> = pool
            .by_price()
            .into_iter()
            .map(|(_, t)| (t.from[0], t.nonce))
            .collect();
        // 1/1 offers 50 but needs 1/0 (5) first, so both rank at 5.
        assert_eq!(order, vec![(2, 0), (3, 0), (1, 0), (1, 1), (2, 1)]);
    }

    #[test]
    fn test_the_cheapest_last_transaction_is_the_one_to_drop() {
        let mut pool = Mempool::new();
        for (from, nonce, price) in [(1, 0, 2), (1, 1, 8), (2, 0, 4), (3, 0, 4)] {
            let (hash, tx) = priced(from, nonce, price);
            pool.push(hash, tx);
        }
        // 1/0 is cheapest but 1/1 needs it; of 2/0 and 3/0 the newest goes.
        let (hash, price) = pool.cheapest_last().unwrap();
        assert_eq!((hash, price), (priced(3, 0, 4).0, 4));
        pool.remove(&hash);
        assert_eq!(pool.len(), 3);
        assert!(!pool.contains(&hash));
        assert_eq!(pool.pending_from(&[3; 32]), 0);
        assert!(Mempool::new().cheapest_last().is_none());
    }

    #[test]
    fn test_pending_costs_add_up_and_follow_changes() {
        let mut pool = Mempool::new();
        let (a, ta) = priced(1, 0, 2);
        let (b, tb) = priced(1, 1, 3);
        let cost = |t: &Transaction| t.value as u128 + t.max_fee() as u128;
        pool.push(a, ta.clone());
        pool.push(b, tb.clone());
        assert_eq!(pool.pending_cost(&[1; 32]), cost(&ta) + cost(&tb));

        // Replacing keeps the place and swaps the cost.
        let (c, tc) = priced(1, 1, 9);
        assert!(pool.replace(&b, c, tc.clone()));
        assert!(!pool.contains(&b) && pool.contains(&c));
        assert_eq!(pool.get_by_nonce(&[1; 32], 1).unwrap().0, &c);
        assert_eq!(pool.pending_cost(&[1; 32]), cost(&ta) + cost(&tc));
        assert_eq!(pool.iter().map(|t| t.nonce).collect::<Vec<_>>(), vec![0, 1]);
        // Not the same nonce: refused.
        let (d, td) = priced(1, 5, 9);
        assert!(!pool.replace(&a, d, td));

        pool.remove(&a);
        assert_eq!(pool.pending_cost(&[1; 32]), cost(&tc));
        assert!(pool.get_by_nonce(&[1; 32], 0).is_none());
    }

    #[test]
    fn test_expired_transactions_leave_with_the_ones_that_need_them() {
        let mut pool = Mempool::new();
        for (from, nonce) in [(1, 0), (1, 1), (2, 0)] {
            let (hash, tx) = tx(from, nonce);
            pool.push(hash, tx);
        }
        let cutoff = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(5));
        // Newer, but it needs 1/0, which expires.
        let (late, late_tx) = tx(1, 2);
        pool.push(late, late_tx);
        let (fresh, fresh_tx) = tx(3, 0);
        pool.push(fresh, fresh_tx);

        let dropped = pool.expire(cutoff);
        assert_eq!(dropped.len(), 4);
        assert!(dropped.contains(&late));
        assert_eq!(pool.len(), 1);
        assert!(pool.contains(&fresh));
        assert_eq!(pool.pending_from(&[1; 32]), 0);
        assert!(pool.expire(cutoff).is_empty());
    }

    #[test]
    fn test_indexes_follow_pushes_and_retains() {
        let mut pool = Mempool::new();
        for (from, nonce) in [(1, 0), (2, 0), (1, 1), (3, 0), (1, 2)] {
            let (hash, tx) = tx(from, nonce);
            pool.push(hash, tx);
        }
        assert_eq!(pool.len(), 5);
        assert_eq!(pool.pending_from(&[1; 32]), 3);
        assert_eq!(pool.pending_from(&[4; 32]), 0);
        let (hash, _) = tx(1, 1);
        assert!(pool.contains(&hash));
        assert_eq!(pool.get(&hash).unwrap().nonce, 1);

        pool.retain(|tx| !(tx.from == [1; 32] && tx.nonce == 0));
        assert_eq!(pool.len(), 4);
        assert_eq!(pool.pending_from(&[1; 32]), 2);
        assert!(!pool.contains(&tx(1, 0).0));
        // Positions moved; lookups still find the right transactions.
        for (from, nonce) in [(2, 0), (1, 1), (3, 0), (1, 2)] {
            let (hash, _) = tx(from, nonce);
            let found = pool.get(&hash).unwrap();
            assert_eq!((found.from, found.nonce), ([from; 32], nonce));
        }
        let order: Vec<_> = pool.iter().map(|t| (t.from[0], t.nonce)).collect();
        assert_eq!(order, vec![(2, 0), (1, 1), (3, 0), (1, 2)]);
    }
}
