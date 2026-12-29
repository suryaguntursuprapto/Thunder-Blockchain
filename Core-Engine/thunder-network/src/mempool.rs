// ---------------------------------------------------------------------------
//  Thunder Blockchain — Mempool
// ---------------------------------------------------------------------------
//  Pending transactions in arrival order, indexed by hash and by sender, so
//  admitting one costs the same whether the pool holds ten or ten thousand.
// ---------------------------------------------------------------------------

use std::collections::HashMap;

use thunder_core::crypto::{Address, Hash};
use thunder_core::transaction::Transaction;

#[derive(Default)]
pub struct Mempool {
    /// In arrival order, each with its hash (computed once).
    entries: Vec<(Hash, Transaction)>,
    /// Hash → position in `entries`.
    positions: HashMap<Hash, usize>,
    /// Sender → how many of its transactions are pending.
    per_sender: HashMap<Address, usize>,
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
        self.entries.iter().map(|(_, tx)| tx)
    }

    /// Pending transactions with their hashes, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = (&Hash, &Transaction)> {
        self.entries.iter().map(|(hash, tx)| (hash, tx))
    }

    pub fn contains(&self, hash: &Hash) -> bool {
        self.positions.contains_key(hash)
    }

    pub fn get(&self, hash: &Hash) -> Option<&Transaction> {
        self.positions.get(hash).map(|&i| &self.entries[i].1)
    }

    /// How many transactions of `sender` are pending.
    pub fn pending_from(&self, sender: &Address) -> usize {
        self.per_sender.get(sender).copied().unwrap_or(0)
    }

    /// Add `tx`, whose hash is `hash`. The caller checks it is not pending.
    pub fn push(&mut self, hash: Hash, tx: Transaction) {
        debug_assert!(!self.contains(&hash));
        *self.per_sender.entry(tx.from).or_insert(0) += 1;
        self.positions.insert(hash, self.entries.len());
        self.entries.push((hash, tx));
    }

    /// Keep the transactions `keep` accepts, in order.
    pub fn retain(&mut self, mut keep: impl FnMut(&Transaction) -> bool) {
        self.entries.retain(|(_, tx)| keep(tx));
        self.positions.clear();
        self.per_sender.clear();
        for (i, (hash, tx)) in self.entries.iter().enumerate() {
            self.positions.insert(*hash, i);
            *self.per_sender.entry(tx.from).or_insert(0) += 1;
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
