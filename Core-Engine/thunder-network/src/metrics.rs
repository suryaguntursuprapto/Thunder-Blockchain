//! Where a node's time goes, stage by stage: how often each ran and how
//! long, read through the `thunder_getMetrics` RPC. Each record is two
//! atomic adds, so they stay on.
//!
//! Times are wall time spent inside a stage, summed over the threads doing
//! it: a stage on all cores can add up to more than the time that passed.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::Instant;

pub struct Stage {
    pub name: &'static str,
    /// What one count is.
    pub unit: &'static str,
    count: AtomicU64,
    micros: AtomicU64,
}

impl Stage {
    const fn new(name: &'static str, unit: &'static str) -> Self {
        Stage {
            name,
            unit,
            count: AtomicU64::new(0),
            micros: AtomicU64::new(0),
        }
    }

    /// `count` more, taking the time since `since`.
    pub fn record(&self, count: u64, since: Instant) {
        self.count.fetch_add(count, Relaxed);
        self.micros
            .fetch_add(since.elapsed().as_micros() as u64, Relaxed);
    }

    /// `count` more, untimed.
    pub fn add(&self, count: u64) {
        self.count.fetch_add(count, Relaxed);
    }

    pub fn count(&self) -> u64 {
        self.count.load(Relaxed)
    }

    pub fn micros(&self) -> u64 {
        self.micros.load(Relaxed)
    }
}

// Network.
/// Peers that switch some upgrade on at another height than we do, still
/// ahead of us. They are dropped when the first such height comes.
pub static PEERS_UPGRADE_MISMATCH: AtomicU64 = AtomicU64::new(0);

pub static P2P_BYTES_IN: Stage = Stage::new("p2p_in", "bytes");
pub static P2P_BYTES_OUT: Stage = Stage::new("p2p_out", "bytes");
/// Waiting for the node's lock while handling a peer's message.
pub static NODE_LOCK_WAIT: Stage = Stage::new("node_lock_wait", "locks");

// Transactions.
pub static RPC_TX_CHECK: Stage = Stage::new("rpc_tx_check", "txs");
pub static RPC_TX_ADMIT: Stage = Stage::new("rpc_tx_admit", "txs");
pub static GOSSIP_TX_CHECK: Stage = Stage::new("gossip_tx_check", "txs");
pub static GOSSIP_TX_ADMIT: Stage = Stage::new("gossip_tx_admit", "txs");
/// Gossiped ones dropped unchecked: already pending, or a used nonce.
pub static GOSSIP_TX_SKIPPED: Stage = Stage::new("gossip_tx_skipped", "txs");

// Consensus.
pub static OWN_EVENT: Stage = Stage::new("own_event", "events");
pub static PEER_EVENT_ADD: Stage = Stage::new("peer_event_add", "events");
pub static EVENTS_FETCHED: Stage = Stage::new("events_fetched", "requests");
pub static CONSENSUS_ORDER: Stage = Stage::new("consensus_order", "rounds");
/// Transactions in decided events; more than run when several events
/// carry the same one.
pub static ORDERED_TXS: Stage = Stage::new("ordered_txs", "txs");

// Execution and storage.
/// Transactions that ran, not counting system ones.
pub static BLOCK_EXECUTE: Stage = Stage::new("block_execute", "txs");
pub static BLOCK_STORE: Stage = Stage::new("block_store", "blocks");
pub static MEMPOOL_REVALIDATE: Stage = Stage::new("mempool_revalidate", "blocks");

pub static ALL: [&Stage; 16] = [
    &P2P_BYTES_IN,
    &P2P_BYTES_OUT,
    &NODE_LOCK_WAIT,
    &RPC_TX_CHECK,
    &RPC_TX_ADMIT,
    &GOSSIP_TX_CHECK,
    &GOSSIP_TX_ADMIT,
    &GOSSIP_TX_SKIPPED,
    &OWN_EVENT,
    &PEER_EVENT_ADD,
    &EVENTS_FETCHED,
    &CONSENSUS_ORDER,
    &ORDERED_TXS,
    &BLOCK_EXECUTE,
    &BLOCK_STORE,
    &MEMPOOL_REVALIDATE,
];

static STARTED: OnceLock<Instant> = OnceLock::new();

/// Start the clock `uptime_micros` counts from.
pub fn start() {
    STARTED.get_or_init(Instant::now);
}

pub fn uptime_micros() -> u64 {
    STARTED.get_or_init(Instant::now).elapsed().as_micros() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_stage_counts_and_times() {
        let stage = Stage::new("test", "things");
        let since = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(2));
        stage.record(3, since);
        stage.add(2);
        assert_eq!(stage.count(), 5);
        assert!(stage.micros() >= 2_000);
    }

    #[test]
    fn test_every_stage_is_listed_once() {
        let mut names: Vec<&str> = ALL.iter().map(|s| s.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
    }
}
