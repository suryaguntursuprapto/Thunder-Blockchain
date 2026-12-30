// ---------------------------------------------------------------------------
//  Thunder Blockchain — Transaction store
// ---------------------------------------------------------------------------
//  Every transaction is written once, under its encoding hash. Events and
//  blocks keep only those hashes: a transaction reaches the disk when the
//  event carrying it arrives, and its block refers to it, instead of a second
//  copy of up to 8 MB per block.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use thunder_consensus::types::Event;
use thunder_core::block::{Block, BlockHeader};
use thunder_core::crypto::{Address, Hash, Signature};
use thunder_core::evidence::EquivocationProof;
use thunder_core::parallel;
use thunder_core::storage::Storage;
use thunder_core::transaction::Transaction;

pub type Writes = Vec<(Vec<u8>, Option<Vec<u8>>)>;

/// Below this many transactions, one thread hashes or reads them faster.
const PARALLEL_FROM: usize = 32;

pub fn tx_data_key(hash: &Hash) -> Vec<u8> {
    [b"txdata:".as_slice(), hash].concat()
}

fn encode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    bincode::serialize(value).expect("serialize stored data")
}

/// A stored transaction, by encoding hash.
pub fn load_tx(storage: &Storage, hash: &Hash) -> Option<Transaction> {
    bincode::deserialize(&storage.get(&tx_data_key(hash))?).ok()
}

fn load_txs(storage: &Storage, hashes: &[Hash]) -> Option<Vec<Transaction>> {
    parallel::map(hashes, PARALLEL_FROM, |hash| load_tx(storage, hash))
        .into_iter()
        .collect()
}

/// Writes for the transactions among `txs` (with encoding hashes `hashes`)
/// that may be missing (`check[i]`) and are not stored yet, plus every one
/// not to be checked.
fn missing(storage: &Storage, txs: &[Transaction], hashes: &[Hash], check: &[bool]) -> Writes {
    let indexes: Vec<usize> = (0..txs.len()).collect();
    let write = parallel::map(&indexes, PARALLEL_FROM, |i| {
        !check[*i] || !storage.contains(&tx_data_key(&hashes[*i]))
    });
    indexes
        .into_iter()
        .zip(write)
        .filter(|(_, write)| *write)
        .map(|(i, _)| (tx_data_key(&hashes[i]), Some(encode(&txs[i]))))
        .collect()
}

// ── Blocks ─────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct BlockRecordRef<'a> {
    header: &'a BlockHeader,
    transactions: &'a [Hash],
    evidence: &'a [EquivocationProof],
}

/// A block as stored: `BlockRecordRef` read back.
#[derive(Deserialize)]
pub struct BlockRecord {
    pub header: BlockHeader,
    /// Encoding hashes of the transactions, in block order.
    pub transactions: Vec<Hash>,
    pub evidence: Vec<EquivocationProof>,
}

/// Writes that store `block` (without its certificate) under `key`, and the
/// encoding hashes of its transactions. `stored[i]` is the hash of the i-th
/// transaction if it was stored with its event; rewards, and the
/// transactions of an imported block, have `None` (as has any past the end).
pub fn block_writes(
    storage: &Storage,
    key: Vec<u8>,
    block: &Block,
    stored: &[Option<Hash>],
) -> (Writes, Vec<Hash>) {
    let known = |i: usize| stored.get(i).copied().flatten();
    let indexes: Vec<usize> = (0..block.transactions.len()).collect();
    let hashes = parallel::map(&indexes, PARALLEL_FROM, |i| {
        known(*i).unwrap_or_else(|| block.transactions[*i].encoding_hash())
    });
    // Those stored with their events are skipped, the rest checked.
    let check: Vec<bool> = indexes.iter().map(|i| known(*i).is_none()).collect();
    // Most are stored with their events; rewards and imported blocks not.
    let mut writes = missing(storage, &block.transactions, &hashes, &check);
    let record = BlockRecordRef {
        header: &block.header,
        transactions: &hashes,
        evidence: &block.evidence,
    };
    writes.push((key, Some(encode(&record))));
    (writes, hashes)
}

pub fn load_block_record(storage: &Storage, key: &[u8]) -> Option<BlockRecord> {
    bincode::deserialize(&storage.get(key)?).ok()
}

/// A stored block without its certificate.
pub fn load_block(storage: &Storage, key: &[u8]) -> Option<Block> {
    let record = load_block_record(storage, key)?;
    Some(Block {
        header: record.header,
        transactions: load_txs(storage, &record.transactions)?,
        evidence: record.evidence,
        certificate: Vec::new(),
    })
}

// ── Events ─────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct EventRecordRef<'a> {
    hash: &'a Hash,
    creator: &'a Address,
    epoch: u64,
    self_parent: &'a Hash,
    other_parent: &'a Hash,
    payload: &'a [Hash],
    evidence: &'a [EquivocationProof],
    timestamp: u64,
    signature: &'a Signature,
}

#[derive(Deserialize)]
struct EventRecord {
    hash: Hash,
    creator: Address,
    epoch: u64,
    self_parent: Hash,
    other_parent: Hash,
    payload: Vec<Hash>,
    evidence: Vec<EquivocationProof>,
    timestamp: u64,
    signature: Signature,
}

/// Writes that store `event` under `key`; `payload` holds the encoding
/// hashes of its transactions (its header's). Unless `fresh` (our own event:
/// its transactions are in no event yet), ones stored already are not
/// written again, as other validators may carry the same transaction.
pub fn event_writes(
    storage: &Storage,
    key: Vec<u8>,
    event: &Event,
    payload: &[Hash],
    fresh: bool,
) -> Writes {
    let check = vec![!fresh; payload.len()];
    let mut writes = missing(storage, &event.payload, payload, &check);
    let record = EventRecordRef {
        hash: &event.hash,
        creator: &event.creator,
        epoch: event.epoch,
        self_parent: &event.self_parent,
        other_parent: &event.other_parent,
        payload,
        evidence: &event.evidence,
        timestamp: event.timestamp,
        signature: &event.signature,
    };
    writes.push((key, Some(encode(&record))));
    writes
}

/// A stored event, read back from its record's bytes.
pub fn read_event(storage: &Storage, bytes: &[u8]) -> Option<Event> {
    let record: EventRecord = bincode::deserialize(bytes).ok()?;
    Some(Event {
        hash: record.hash,
        creator: record.creator,
        epoch: record.epoch,
        self_parent: record.self_parent,
        other_parent: record.other_parent,
        payload: load_txs(storage, &record.payload)?,
        evidence: record.evidence,
        timestamp: record.timestamp,
        signature: record.signature,
    })
}

/// The encoding hashes of a stored event's transactions, without reading
/// them.
pub fn event_payload(bytes: &[u8]) -> Option<Vec<Hash>> {
    bincode::deserialize::<EventRecord>(bytes)
        .ok()
        .map(|record| record.payload)
}
