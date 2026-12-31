// ---------------------------------------------------------------------------
//  Thunder Blockchain — Node
// ---------------------------------------------------------------------------
//  Ties together the mempool, consensus, state and storage.
//
//  Validators do not propose blocks to each other. Consensus gives every node
//  the same ordered transactions per round, and each node derives the block
//  from them with `build_block`. That function must therefore depend only on
//  its arguments and the current chain state: no clock, no local key, no
//  iteration over unordered maps.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use thunder_consensus::abft::{AbftConsensus, EventDraft, EventError};
use thunder_consensus::pos::ValidatorSet;
use thunder_consensus::types::{Event, MAX_EVENT_TXS, MAX_EVIDENCE_PER_EVENT};
use thunder_core::block::{tx_root, Block, BlockHeader, BlockSignature};
use thunder_core::crypto::{self, Address, Hash, KeyPair, PublicKey};
use thunder_core::evidence::{evidence_root, EquivocationProof, EventHeader};
use thunder_core::state::{
    BlockContext, SignatureCheck, WorldState, MAX_TX_GAS, MIN_GAS_PRICE,
    MIN_VALIDATORS_FOR_SHARE_CAP,
};
use thunder_core::transaction::{
    verify_signatures, Transaction, TransactionKind, VerifiedTransaction,
};
use thunder_core::upgrades::{Feature, FeatureSet, Schedule};

use crate::genesis::{ChainParams, Genesis};
use crate::mempool::{self, Mempool};
use crate::tx_store;

/// Our own event, in the graph but not on disk yet (see `Node::add_own_event`).
pub struct OwnEvent {
    key: Vec<u8>,
    payload: Vec<Hash>,
    event: Event,
}

impl OwnEvent {
    /// Store it, synced, and return it to be sent. Needs only the state, so
    /// the node can serve others meanwhile. Writes reach the disk in order,
    /// so the event never outlives its parents.
    pub fn store(self, state: &RwLock<WorldState>) -> Event {
        let state = state.read().unwrap();
        let writes =
            tx_store::event_writes(state.storage(), self.key, &self.event, &self.payload, true);
        state.storage().write_batch(&writes);
        self.event
    }
}

/// Maximum number of pending transactions held in the mempool.
pub const MAX_MEMPOOL_TXS: usize = 10_000;
/// Transactions one sender may have pending, unless the operator sets
/// another limit (`set_max_pending_per_sender`).
pub const MAX_PENDING_PER_SENDER: usize = 5;
/// The highest limit an operator may set: one sender cannot fill more than a
/// tenth of the mempool.
pub const MAX_PENDING_PER_SENDER_CEILING: usize = MAX_MEMPOOL_TXS / 10;
/// How much more a replacement (same sender and nonce) must offer per gas.
pub const REPLACE_PRICE_BUMP_PERCENT: u64 = 10;
/// How long a transaction may wait in the mempool.
pub const MEMPOOL_TTL: std::time::Duration = std::time::Duration::from_secs(3 * 60 * 60);

pub use thunder_core::limits::{BLOCK_GAS_LIMIT, MAX_BLOCK_BYTES, MAX_TX_DATA_BYTES};

/// Largest number of validators in an epoch's committee. Messages and
/// signature checks grow with it.
pub const MAX_COMMITTEE: usize = 100;

/// Each pending transaction falls to one validator, which puts it in an
/// event at once: the one its client sent it to, or for one from outside the
/// committee the one it falls to by hash (see `owner_of`). The others leave
/// it this long first: several events carrying the same transaction would
/// spend the round's room on copies. After that anyone may, so a validator
/// down or refusing it only delays it.
pub const OWNER_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// How far ahead of our chain block signatures are remembered.
const MAX_EARLY_SIGNATURE_BLOCKS: u64 = 64;

/// Named for the format: older data (of the 64-bit VM, `node_meta`, or with
/// whole transactions in blocks, `node_meta_vm2`) has no entry here, so it is
/// refused as incompatible instead of misread.
const META_KEY: &[u8] = b"node_meta_v3";
/// The upgrade schedule the node last ran with. Databases made before
/// upgrades existed have none: they ran without any.
const UPGRADES_KEY: &[u8] = b"upgrades_v1";

/// How a finalised transaction ran on this node. Every node computes the
/// same outcome, but it is only an index: blocks do not commit to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxOutcome {
    pub success: bool,
    pub gas_used: u64,
    /// Fee actually paid: gas_used × gas_price.
    pub fee: u64,
    pub error: Option<String>,
    /// Events the contract code emitted, in order.
    pub logs: Vec<thunder_core::state::Log>,
}

/// Unstaked coins waiting to be paid out. Until then they can be slashed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unbonding {
    pub address: Address,
    /// Nano-THDR held for it by GenesisPool and by StakingPool.
    pub genesis: u64,
    pub pool: u64,
    /// Nano-THDR it had delegated (held by StakingPool), and to whom: they
    /// are slashed with that validator.
    pub delegated: u64,
    pub delegated_to: Option<Address>,
    /// Paid out in the last block of this epoch.
    pub release_epoch: u64,
}

impl Unbonding {
    pub fn amount(&self) -> u64 {
        self.genesis
            .saturating_add(self.pool)
            .saturating_add(self.delegated)
    }
}

/// Configuration for a node.
pub struct NodeConfig {
    pub data_dir: String,
}

/// Chain data that is not part of the account state. Written atomically with
/// it, so a crash can never leave the two out of step.
#[derive(Serialize, Deserialize)]
struct NodeMeta {
    validator_set: ValidatorSet,
    unbonding: Vec<Unbonding>,
    epoch: u64,
    committee: ValidatorSet,
    previous_committee: Option<ValidatorSet>,
    executed_round: u64,
    tombstoned: BTreeSet<Address>,
    height: u64,
}

/// What is kept in memory of a block whose certificate may still grow.
struct RecentBlock {
    hash: Hash,
    epoch: u64,
    signers: BTreeSet<Address>,
}

/// Most transactions `transactions_of` returns.
pub const MAX_ADDRESS_HISTORY: usize = 100;

/// A Thunder Blockchain node.
pub struct Node {
    /// This node's key pair (validator identity).
    pub key_pair: KeyPair,
    pub chain_id: u64,
    /// Rules of the network, from its genesis.
    pub params: ChainParams,
    /// When each network upgrade switches on, from the genesis file.
    upgrades: Schedule,
    /// World state (accounts, contracts).
    pub state: Arc<RwLock<WorldState>>,
    /// Hash of the genesis block: the network id.
    genesis_hash: Hash,
    /// The newest block, with its certificate. Older blocks are on disk.
    latest: Block,
    /// Blocks of this epoch and the one before, whose certificates can still
    /// be completed.
    recent: BTreeMap<u64, RecentBlock>,
    /// Transaction mempool (pending transactions). Each sender's transactions
    /// have consecutive nonces starting at the account's nonce.
    pub mempool: Mempool,
    /// Transactions one sender may have pending here: a local policy, not
    /// consensus, so nodes may differ.
    max_pending_per_sender: usize,
    /// Accepted since the last call to `take_new_transactions`.
    new_transactions: Vec<(Hash, Transaction)>,
    /// Pending transactions another validator puts in an event first, with
    /// when we may (see `OWNER_WAIT`).
    left_to_owner: HashMap<Hash, Instant>,
    /// Consensus engine of the current epoch.
    pub consensus: AbftConsensus,
    /// All stakers as of the latest block. The next epoch's committee is taken
    /// from it; the current committee is `consensus.committee()`.
    pub validator_set: ValidatorSet,
    /// Unstaked coins not paid out yet, oldest first.
    pub unbonding: Vec<Unbonding>,
    /// Last round of the current epoch whose block is already in the chain.
    executed_round: u64,
    /// Number of events of this epoch in the database.
    stored_events: u64,
    /// Where each event of this epoch is in the database, so decided events
    /// need not stay in memory to be sent to peers.
    event_index: HashMap<Hash, u64>,
    /// Events were added since consensus last ran.
    has_new_events: bool,
    /// How the transactions of the block being built ran, by hash. Stored
    /// with the block in `append_block`; never part of consensus.
    built_outcomes: Vec<(Hash, TxOutcome)>,
    /// For each transaction of the block being built: its encoding hash if
    /// it is stored with its event already.
    built_hashes: Vec<Option<Hash>>,
    /// Our latest event while it is in the graph but not on disk yet: it
    /// must not be handed to anyone before then.
    unstored_own: Option<Hash>,
    /// Committee of the last epoch, whose block signatures may still arrive.
    previous_committee: Option<ValidatorSet>,
    /// Signatures for blocks we have not derived yet.
    early_signatures: BTreeMap<u64, Vec<BlockSignature>>,
    /// Validators punished for equivocation. They can never validate again.
    pub tombstoned: BTreeSet<Address>,
    /// Proven forks not punished yet, by offender.
    pending_evidence: BTreeMap<Address, EquivocationProof>,
    /// Offenders this node already reported in an event of this epoch.
    reported_evidence: BTreeSet<Address>,
}

impl Node {
    /// Open the node's database, creating it from `genesis` if it is empty.
    pub fn open(
        key_pair: KeyPair,
        config: NodeConfig,
        genesis: &Genesis,
    ) -> Result<Self, NodeError> {
        let mut state = WorldState::new(&format!("{}/state", config.data_dir));
        if state.storage().is_empty() {
            Self::initialise(&mut state, genesis)?;
        }

        let meta: NodeMeta = state
            .storage()
            .get(META_KEY)
            .and_then(|bytes| bincode::deserialize(&bytes).ok())
            .ok_or(NodeError::IncompatibleData)?;
        let first = load_block(state.storage(), 0).ok_or(NodeError::IncompatibleData)?;
        if first.header.prev_hash != genesis.config_hash() {
            return Err(NodeError::WrongGenesis);
        }
        let latest = load_block(state.storage(), meta.height).ok_or(NodeError::CorruptState)?;
        Self::check_upgrades(&state, &genesis.upgrades, meta.height)?;
        if latest.header.state_root != state.compute_state_root() {
            return Err(NodeError::CorruptState);
        }
        let mut recent = BTreeMap::new();
        for height in (1..=meta.height).rev() {
            let block = load_block(state.storage(), height).ok_or(NodeError::CorruptState)?;
            if block.header.epoch + 1 < meta.epoch {
                break;
            }
            recent.insert(height, RecentBlock::of(&block));
        }

        // Without the events of the running epoch, a restarted validator would
        // sign a second first event: that is equivocation.
        let mut consensus = AbftConsensus::new(first.hash(), meta.epoch, meta.committee)
            .with_epoch_rounds(genesis.params.epoch_rounds);
        consensus.set_previous_committee(meta.previous_committee.clone());
        let events = state.storage().scan_prefix(&event_prefix(meta.epoch));
        // Numbered by their keys: one may be missing (our own, signed but
        // not stored before a crash, and so never sent), and the next
        // number must not reuse a stored one.
        let mut stored_events = 0;
        let mut event_index = HashMap::new();
        for (key, bytes) in events {
            let seq = key
                .len()
                .checked_sub(8)
                .and_then(|at| key[at..].try_into().ok())
                .map(u64::from_be_bytes)
                .ok_or(NodeError::CorruptState)?;
            stored_events = stored_events.max(seq + 1);
            let event =
                tx_store::read_event(state.storage(), &bytes).ok_or(NodeError::CorruptState)?;
            event_index.insert(event.hash, seq);
            consensus
                .add_event(event)
                .map_err(|_| NodeError::CorruptState)?;
        }

        Ok(Self {
            key_pair,
            chain_id: genesis.chain_id,
            params: genesis.params,
            upgrades: genesis.upgrades.clone(),
            state: Arc::new(RwLock::new(state)),
            genesis_hash: first.hash(),
            latest,
            recent,
            mempool: Mempool::new(),
            max_pending_per_sender: MAX_PENDING_PER_SENDER,
            new_transactions: Vec::new(),
            left_to_owner: HashMap::new(),
            consensus,
            validator_set: meta.validator_set,
            unbonding: meta.unbonding,
            executed_round: meta.executed_round,
            stored_events,
            event_index,
            has_new_events: true,
            built_outcomes: Vec::new(),
            built_hashes: Vec::new(),
            unstored_own: None,
            previous_committee: meta.previous_committee,
            early_signatures: BTreeMap::new(),
            tombstoned: meta.tombstoned,
            pending_evidence: BTreeMap::new(),
            reported_evidence: BTreeSet::new(),
        }
        .with_checked_validator_records()?
        .with_collected_evidence())
    }

    fn with_collected_evidence(mut self) -> Self {
        self.collect_evidence();
        self
    }

    /// Remember proofs of forks in the graph that are not punished yet.
    fn collect_evidence(&mut self) {
        if self.consensus.dag.forkers().is_empty() {
            return;
        }
        let new: Vec<Address> = self
            .consensus
            .dag
            .forkers()
            .keys()
            .filter(|o| !self.tombstoned.contains(*o) && !self.pending_evidence.contains_key(*o))
            .copied()
            .collect();
        for offender in new {
            if let Some(proof) = self.consensus.equivocation_proof(&offender) {
                tracing::warn!(
                    "Validator {} signed two conflicting events",
                    crypto::address_to_hex(&offender)
                );
                self.pending_evidence.insert(offender, proof);
            }
        }
    }

    /// Proofs to put into our next event.
    fn unreported_evidence(&self) -> impl Iterator<Item = &EquivocationProof> {
        self.pending_evidence
            .values()
            .filter(|p| !self.reported_evidence.contains(&p.offender()))
            .filter(|p| self.consensus.verify_evidence(p))
    }

    fn initialise(state: &mut WorldState, genesis: &Genesis) -> Result<(), NodeError> {
        let built = genesis.build(state).map_err(NodeError::InvalidGenesis)?;
        let meta = NodeMeta {
            committee: built.validator_set.committee(MAX_COMMITTEE),
            validator_set: built.validator_set,
            unbonding: Vec::new(),
            epoch: 0,
            previous_committee: None,
            executed_round: 0,
            tombstoned: BTreeSet::new(),
            height: 0,
        };
        let (mut writes, _) = block_writes(&built.block, state, &[]);
        writes.push((META_KEY.to_vec(), Some(encode(&meta))));
        writes.push((UPGRADES_KEY.to_vec(), Some(encode(&genesis.upgrades))));
        state.commit_with(writes);
        Ok(())
    }

    /// Refuse a schedule that would change the rules of blocks this node
    /// already executed, then remember it. A new upgrade must be scheduled
    /// above the current height of every node.
    fn check_upgrades(
        state: &WorldState,
        upgrades: &Schedule,
        height: u64,
    ) -> Result<(), NodeError> {
        let ran: Schedule = match state.storage().get(UPGRADES_KEY) {
            Some(bytes) => bincode::deserialize(&bytes).map_err(|_| NodeError::CorruptState)?,
            None => Schedule::new(),
        };
        if let Some((name, from)) = ran.first_difference(upgrades) {
            if from <= height {
                return Err(NodeError::UpgradeInThePast { name, from, height });
            }
        }
        if ran != *upgrades {
            state
                .storage()
                .write_batch(&[(UPGRADES_KEY.to_vec(), Some(encode(upgrades)))]);
        }
        Ok(())
    }

    /// The validator records read from the node's metadata must be the ones
    /// the state committed to, once the chain keeps a commitment.
    fn with_checked_validator_records(self) -> Result<Self, NodeError> {
        let committed = self.state.read().unwrap().validator_commitment();
        match committed {
            Some(hash) if hash != self.validator_commitment() => Err(NodeError::CorruptState),
            _ => Ok(self),
        }
    }

    /// When each network upgrade switches on.
    pub fn upgrades(&self) -> &Schedule {
        &self.upgrades
    }

    /// The values block `height` executes with. The base fee depends on the
    /// block before (`build_block` sets it).
    fn block_context(&self, height: u64, timestamp: u64) -> BlockContext {
        BlockContext {
            chain_id: self.chain_id,
            height,
            timestamp,
            features: self.upgrades.features_at(height),
            base_fee: thunder_core::fees::MIN_BASE_FEE,
            share_cap_total: None,
            min_stake: self.params.min_stake,
        }
    }

    /// The base fee the next block will have: the lowest gas price a
    /// transaction may offer to be put into an event now.
    pub fn next_base_fee(&self) -> u64 {
        thunder_core::fees::next_base_fee(&self.latest_block().header)
    }

    /// Hash of the genesis block: identifies the network.
    pub fn network_id(&self) -> Hash {
        self.genesis_hash
    }

    /// The latest block in the chain.
    pub fn latest_block(&self) -> &Block {
        &self.latest
    }

    /// Current chain height.
    pub fn height(&self) -> u64 {
        self.latest_block().header.height
    }

    /// A block by height, with its certificate. Read from disk unless it is
    /// the latest.
    pub fn get_block(&self, height: u64) -> Option<Block> {
        if height == self.height() {
            return Some(self.latest.clone());
        }
        load_block(self.state.read().unwrap().storage(), height)
    }

    /// A finalised transaction and the header of its block, found by hash.
    pub fn find_transaction(&self, hash: &Hash) -> Option<(Transaction, BlockHeader)> {
        let state = self.state.read().unwrap();
        let (height, index): (u64, u32) =
            bincode::deserialize(&state.storage().get(&tx_key(hash))?).ok()?;
        let record = tx_store::load_block_record(state.storage(), &block_key(height))?;
        let tx = tx_store::load_tx(state.storage(), record.transactions.get(index as usize)?)?;
        Some((tx, record.header))
    }

    /// How a finalised transaction ran. `None` for block rewards and for
    /// transactions finalised before nodes kept outcomes.
    pub fn transaction_outcome(&self, hash: &Hash) -> Option<TxOutcome> {
        stored_outcome(self.state.read().unwrap().storage(), hash)
    }

    /// The newest finalised transactions sent from or to `address` (or that
    /// deployed it), at most `limit` and never more than MAX_ADDRESS_HISTORY.
    pub fn transactions_of(
        &self,
        address: &Address,
        limit: usize,
    ) -> Vec<(Transaction, BlockHeader)> {
        let state = self.state.read().unwrap();
        let storage = state.storage();
        let mut blocks: BTreeMap<u64, tx_store::BlockRecord> = BTreeMap::new();
        let mut found = Vec::new();
        for (key, _) in
            storage.scan_prefix_rev(&address_prefix(address), limit.min(MAX_ADDRESS_HISTORY))
        {
            let at = key.len() - 12;
            let height = u64::from_be_bytes(key[at..at + 8].try_into().unwrap());
            let index = u32::from_be_bytes(key[at + 8..].try_into().unwrap()) as usize;
            let block = match blocks.entry(height) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let Some(block) = tx_store::load_block_record(storage, &block_key(height))
                    else {
                        continue;
                    };
                    entry.insert(block)
                }
            };
            let tx = block
                .transactions
                .get(index)
                .and_then(|hash| tx_store::load_tx(storage, hash));
            if let Some(tx) = tx {
                found.push((tx, block.header.clone()));
            }
        }
        found
    }

    /// Whether this node's key is in the current epoch's committee.
    pub fn is_validator(&self) -> bool {
        self.consensus
            .committee()
            .get(&self.key_pair.address())
            .is_some()
    }

    /// Next nonce the given sender should use, counting its pending mempool txs.
    pub fn next_nonce(&self, address: &crypto::Address) -> u64 {
        let account_nonce = self.state.read().unwrap().get_account(address).nonce;
        let pending = self.mempool.pending_from(address) as u64;
        account_nonce.saturating_add(pending)
    }

    /// The key to check `tx`'s signature with if it carries none: the one
    /// the chain recorded for its sender.
    pub fn recorded_key(&self, tx: &Transaction) -> Option<PublicKey> {
        if tx.carries_public_key() {
            return None;
        }
        self.state.read().unwrap().public_key(&tx.from)
    }

    /// Add a transaction to the mempool.
    pub fn add_transaction(&mut self, tx: Transaction) -> Result<(), String> {
        self.admit(tx, false, true, None)
    }

    /// `add_transaction` for one whose signature was checked already, e.g.
    /// by the RPC or P2P layer before taking the node's lock.
    pub fn add_verified_transaction(&mut self, tx: VerifiedTransaction) -> Result<(), String> {
        self.admit(tx.into_inner(), true, true, None)
    }

    /// `add_verified_transaction` for one the peer `from` sent. Every peer
    /// sends on what it accepts, so each copy came over several links. A
    /// validator sends none on: its events carry the transaction to every
    /// node. Other nodes cannot, so they still pass it on.
    ///
    /// So one from a validator came from its own clients, and it puts it in
    /// an event itself (see `OWNER_WAIT`).
    pub fn add_gossiped_transaction(
        &mut self,
        tx: VerifiedTransaction,
        from: &Address,
    ) -> Result<(), String> {
        let relay = !self.is_validator();
        self.admit(tx.into_inner(), true, relay, Some(*from))
    }

    /// The checks of `admit` that cost no signature check: chain id, gas,
    /// price, data, nonce and balance. P2P and RPC run them first, so a
    /// transaction that would be refused anyway costs no signature check.
    /// Let each sender have up to `limit` transactions pending, for an
    /// exchange or a service that sends many at once. Between 1 and
    /// `MAX_PENDING_PER_SENDER_CEILING`.
    pub fn set_max_pending_per_sender(&mut self, limit: usize) -> Result<(), String> {
        if !(1..=MAX_PENDING_PER_SENDER_CEILING).contains(&limit) {
            return Err(format!(
                "the pending limit per sender must be between 1 and {MAX_PENDING_PER_SENDER_CEILING}"
            ));
        }
        self.max_pending_per_sender = limit;
        Ok(())
    }

    pub fn max_pending_per_sender(&self) -> usize {
        self.max_pending_per_sender
    }

    /// The nonce may be the next one, or that of a pending transaction it
    /// would replace.
    pub fn precheck(&self, tx: &Transaction) -> Result<(), String> {
        self.precheck_with(tx, false)
    }

    /// `precheck` for a batch from a peer, checked before any of it is
    /// admitted: a sender's later nonces in the batch follow ones not
    /// pending yet, so any nonce within the pending limit of the
    /// account's passes.
    pub fn precheck_batched(&self, tx: &Transaction) -> Result<(), String> {
        self.precheck_with(tx, true)
    }

    fn precheck_with(&self, tx: &Transaction, batched: bool) -> Result<(), String> {
        // SystemReward transactions are created by the block producer only and
        // must never enter through the mempool.
        if tx.kind.is_system() {
            return Err(format!("{:?} transactions cannot be submitted", tx.kind));
        }
        let next_features = self.upgrades.features_at(self.latest.header.height + 1);
        if tx.unstake_amount().is_some() && !next_features.contains(Feature::PartialUnstake) {
            return Err(
                "partial unstaking is not on yet on this network: it would unstake everything"
                    .to_string(),
            );
        }
        if self.removes_last_validator(tx, next_features) {
            return Err("the last validator cannot unstake: the chain would stop".to_string());
        }
        if tx.chain_id != self.chain_id {
            return Err(format!(
                "invalid chain id: expected {}, got {}",
                self.chain_id, tx.chain_id
            ));
        }
        if tx.gas_limit < tx.intrinsic_gas() {
            return Err(format!(
                "gas limit {} is below the intrinsic gas {}",
                tx.gas_limit,
                tx.intrinsic_gas()
            ));
        }
        if tx.gas_limit > MAX_TX_GAS {
            return Err(format!(
                "gas limit {} exceeds the maximum {}",
                tx.gas_limit, MAX_TX_GAS
            ));
        }
        let base_fee = self.next_base_fee();
        if tx.gas_price < MIN_GAS_PRICE.max(base_fee) {
            return Err(format!(
                "gas price {} is below the base fee {base_fee}",
                tx.gas_price
            ));
        }
        if tx.data.len() > MAX_TX_DATA_BYTES {
            return Err(format!(
                "transaction data too large: {} bytes (max {})",
                tx.data.len(),
                MAX_TX_DATA_BYTES
            ));
        }
        tx.check_data()?;

        let account = self.state.read().unwrap().get_account(&tx.from);
        let next = account
            .nonce
            .saturating_add(self.mempool.pending_from(&tx.from) as u64);
        let highest = if batched {
            account
                .nonce
                .saturating_add(self.max_pending_per_sender as u64)
        } else {
            next
        };
        if tx.nonce < account.nonce || tx.nonce > highest {
            return Err(format!("invalid nonce: expected {next}, got {}", tx.nonce));
        }
        if mempool::cost_of(tx) > account.balance as u128 {
            return Err(insufficient(tx, account.balance));
        }
        Ok(())
    }

    /// Every transaction in the mempool has a checked signature: blocks
    /// rely on that to skip checking it again.
    /// `from`: the peer that sent it, or none for our own clients.
    fn admit(
        &mut self,
        tx: Transaction,
        checked: bool,
        relay: bool,
        from: Option<Address>,
    ) -> Result<(), String> {
        self.precheck(&tx)?;
        if !checked && !tx.verify_signature_with(self.recorded_key(&tx).as_ref()) {
            return Err("invalid transaction signature".to_string());
        }

        let tx_hash = tx.hash();
        if self.mempool.contains(&tx_hash) {
            return Err("transaction already in mempool".to_string());
        }
        let balance = self.state.read().unwrap().get_account(&tx.from).balance as u128;
        let pending_cost = self.mempool.pending_cost(&tx.from);

        // The nonce of a pending one: a replacement, which must pay enough
        // more to be worth relaying again.
        let replaced = self
            .mempool
            .get_by_nonce(&tx.from, tx.nonce)
            .map(|(hash, old)| (*hash, old.gas_price, mempool::cost_of(old)));
        if let Some((old_hash, old_price, old_cost)) = replaced {
            let needed = old_price
                .saturating_add(old_price * REPLACE_PRICE_BUMP_PERCENT / 100)
                .max(old_price.saturating_add(1));
            if tx.gas_price < needed {
                return Err(format!(
                    "a transaction with nonce {} is pending: a replacement must offer a gas \
                     price of at least {needed}",
                    tx.nonce
                ));
            }
            if pending_cost - old_cost + mempool::cost_of(&tx) > balance {
                return Err(insufficient_with_pending(
                    &tx,
                    balance,
                    pending_cost - old_cost,
                ));
            }
            self.mempool.replace(&old_hash, tx_hash, tx.clone());
            self.left_to_owner.remove(&old_hash);
            self.track_new(tx_hash, &tx, relay, from);
            return Ok(());
        }

        // Together, a sender's pending transactions may not promise more
        // than its balance: the extra ones would be left out of blocks for
        // free.
        if pending_cost + mempool::cost_of(&tx) > balance {
            return Err(insufficient_with_pending(&tx, balance, pending_cost));
        }

        // --- Anti-Spam Mempool Rate Limiting ---
        let sender_tx_count = self.mempool.pending_from(&tx.from);
        if sender_tx_count >= self.max_pending_per_sender {
            return Err(format!(
                "Mempool rate limit exceeded for address {:?}: Max {} pending transactions allowed",
                tx.from, self.max_pending_per_sender
            ));
        }

        // A full mempool makes room only for a better offer.
        if self.mempool.len() >= MAX_MEMPOOL_TXS {
            match self.mempool.cheapest_last() {
                Some((hash, price)) if tx.gas_price > price => {
                    self.mempool.remove(&hash);
                    self.left_to_owner.remove(&hash);
                }
                Some((_, price)) => {
                    return Err(format!("mempool is full: offer a gas price above {price}"))
                }
                None => return Err("mempool is full, try again later".to_string()),
            }
        }

        self.track_new(tx_hash, &tx, relay, from);
        self.mempool.push(tx_hash, tx);
        Ok(())
    }

    /// Relay a newly admitted transaction, and note when a validator may
    /// put it in an event itself.
    fn track_new(&mut self, tx_hash: Hash, tx: &Transaction, relay: bool, from: Option<Address>) {
        if relay {
            self.new_transactions.push((tx_hash, tx.clone()));
        }
        if let Some(from) = from.filter(|_| self.is_validator()) {
            let first = if self.consensus.committee().get(&from).is_some() {
                Some(from)
            } else {
                self.owner_of(&tx_hash)
            };
            if first != Some(self.key_pair.address()) {
                self.left_to_owner
                    .insert(tx_hash, Instant::now() + OWNER_WAIT);
            }
        }
    }

    /// Drop pending transactions older than `MEMPOOL_TTL`, with the later
    /// ones of their senders. A transaction that cannot be included (e.g.
    /// priced below a base fee that rose) would otherwise block its sender
    /// for good.
    pub fn expire_mempool(&mut self) -> usize {
        let Some(cutoff) = Instant::now().checked_sub(MEMPOOL_TTL) else {
            return 0;
        };
        let dropped = self.mempool.expire(cutoff);
        for hash in &dropped {
            self.left_to_owner.remove(hash);
        }
        dropped.len()
    }

    /// The validator that puts a transaction in an event first: one of the
    /// committee, by its hash, the same on every node.
    pub fn owner_of(&self, hash: &Hash) -> Option<Address> {
        let mut members: Vec<Address> = self
            .consensus
            .committee()
            .active_validators()
            .iter()
            .map(|v| v.address)
            .collect();
        if members.is_empty() {
            return None;
        }
        members.sort_unstable();
        let at = u64::from_le_bytes(hash[..8].try_into().expect("8 bytes")) % members.len() as u64;
        Some(members[at as usize])
    }

    /// Transactions accepted since the last call, to be sent to peers, with
    /// their hashes.
    pub fn take_new_transactions(&mut self) -> Vec<(Hash, Transaction)> {
        std::mem::take(&mut self.new_transactions)
    }

    // ── Consensus ──────────────────────────────────────────────────────

    /// Whether this validator should create an event now: there are
    /// transactions that are not final yet, its own or somebody else's.
    pub fn needs_event(&self) -> bool {
        self.is_validator() && (self.has_work_to_order() || self.waits_for_an_epoch())
    }

    /// Transactions or proofs that are not in a block yet.
    pub fn has_work_to_order(&self) -> bool {
        !self.mempool.is_empty()
            || self.consensus.has_undecided_transactions()
            || self.unreported_evidence().next().is_some()
    }

    /// Something only a new epoch completes: a stake or unstake to apply, or
    /// coins unbonding. Validators keep the rounds going until it is done, so
    /// it does not wait for traffic.
    pub fn waits_for_an_epoch(&self) -> bool {
        let members = |set: &ValidatorSet| -> Vec<(Address, u64)> {
            set.active_validators()
                .into_iter()
                .take(MAX_COMMITTEE)
                .map(|v| (v.address, v.stake))
                .collect()
        };
        !self.unbonding.is_empty()
            || members(&self.validator_set) != members(self.consensus.committee())
    }

    /// Whether `address` is the only active validator left.
    fn is_last_validator(&self, address: &Address) -> bool {
        self.validator_set.get(address).is_some_and(|v| v.is_active)
            && self.validator_set.active_count() <= 1
    }

    /// Whether `tx` would take the last validator out: an Unstake of all of
    /// it. A partial one that leaves some of its own stake keeps it in.
    fn removes_last_validator(&self, tx: &Transaction, features: FeatureSet) -> bool {
        if tx.kind != TransactionKind::Unstake || !self.is_last_validator(&tx.from) {
            return false;
        }
        let partial = features
            .contains(Feature::PartialUnstake)
            .then(|| tx.unstake_amount())
            .flatten();
        match partial {
            Some(amount) => amount >= self.state.read().unwrap().own_stake(&tx.from),
            None => true,
        }
    }

    /// Create this validator's next event, carrying pending transactions that
    /// are not in the graph yet.
    pub fn create_event(&mut self) -> Result<Event, EventError> {
        let draft = self.draft_event();
        let (event, header) = draft.sign(&self.key_pair, &self.network_id());
        let event = self.add_own_event(event, header)?.store(&self.state);
        self.own_event_stored();
        Ok(event)
    }

    /// Our next event, all but the signature: chosen with the node held,
    /// hashed and signed without (see `add_own_event`).
    pub fn draft_event(&mut self) -> EventDraft {
        // What the round budget still allows; proofs first, if they fit.
        let budget = self.consensus.data_budget(&self.key_pair.address());
        // One by one, so a proof too big for this event leaves room for the
        // others; it goes in a later one, with a fresh budget.
        let mut evidence: Vec<EquivocationProof> = Vec::new();
        let mut used = 0usize;
        for proof in self.unreported_evidence() {
            let bytes = Event::evidence_bytes(std::slice::from_ref(proof));
            if evidence.len() < MAX_EVIDENCE_PER_EVENT && used.saturating_add(bytes) <= budget {
                used += bytes;
                evidence.push(proof.clone());
            }
        }
        let room = budget.saturating_sub(used);

        let (mut bytes, mut gas) = (0usize, 0u64);
        let now = Instant::now();
        // Best offers first. One below the next base fee waits: the block
        // would leave it out.
        let base_fee = self.next_base_fee();
        let payload: Vec<Transaction> = self
            .mempool
            .by_price()
            .into_iter()
            .filter(|(_, tx)| tx.gas_price >= base_fee)
            .filter(|(hash, _)| !self.consensus.is_undecided(hash))
            .filter(|(hash, _)| self.left_to_owner.get(*hash).is_none_or(|t| now >= *t))
            .map(|(_, tx)| tx)
            .take_while(|tx| {
                bytes += bincode::serialized_size(tx).unwrap_or(u64::MAX) as usize;
                gas = gas.saturating_add(tx.gas_limit);
                bytes <= room && gas <= BLOCK_GAS_LIMIT
            })
            .take(MAX_EVENT_TXS)
            .cloned()
            .collect();

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.consensus
            .draft_event(&self.key_pair.address(), payload, evidence, timestamp)
    }

    /// Add our own event, signed from `draft_event` with `header`. It is
    /// not stored yet: `OwnEvent::store` does that, and only then may it be
    /// sent. Refused (`OutdatedDraft`) if another of ours came first.
    pub fn add_own_event(
        &mut self,
        event: Event,
        header: EventHeader,
    ) -> Result<OwnEvent, EventError> {
        let payload = header.payload.clone();
        self.consensus.add_own_event(event.clone(), header)?;
        for proof in &event.evidence {
            self.reported_evidence.insert(proof.offender());
        }
        let key = self.next_event_key(&event);
        self.collect_evidence();
        self.unstored_own = Some(event.hash);
        Ok(OwnEvent {
            key,
            payload,
            event,
        })
    }

    /// `OwnEvent::store` is done: the event may be handed out now.
    pub fn own_event_stored(&mut self) {
        self.unstored_own = None;
    }

    /// Add an event received from another node.
    pub fn add_event(&mut self, event: Event) -> Result<(), EventError> {
        self.consensus.add_event(event.clone())?;
        self.store_event(&event);
        self.collect_evidence();
        Ok(())
    }

    /// Store an event of another validator. Ours must be on disk before it
    /// is sent anywhere (see `open`), and `OwnEvent::store` does that; these
    /// can be fetched again, so they need not wait. Writes reach the disk in
    /// order, so our event never outlives its parents.
    fn store_event(&mut self, event: &Event) {
        let key = self.next_event_key(event);
        // The header holds the encoding hashes; it is in the graph already.
        let payload = match self.consensus.dag.get(&event.hash) {
            Some(entry) => entry.header.payload.clone(),
            None => event.header().payload,
        };
        let state = self.state.read().unwrap();
        let writes = tx_store::event_writes(state.storage(), key, event, &payload, false);
        // Unlike our own (`OwnEvent::store`), it can be fetched again.
        state.storage().write_batch_unsynced(&writes);
    }

    /// Where the next event goes on disk.
    fn next_event_key(&mut self, event: &Event) -> Vec<u8> {
        self.has_new_events = true;
        let key = event_key(event.epoch, self.stored_events);
        self.event_index.insert(event.hash, self.stored_events);
        self.stored_events += 1;
        key
    }

    /// The full events of this epoch not in the past of `known`, oldest first,
    /// up to about `max_bytes`: what a peer that has `known` is missing.
    pub fn events_after(&self, known: &[Hash], max_bytes: usize) -> Vec<Event> {
        let hashes = self.consensus.dag.events_after(known, max_bytes);
        let state = self.state.read().unwrap();
        hashes
            .iter()
            // Nothing can build on it before it is sent, so leaving it out
            // leaves no gap.
            .filter(|hash| Some(**hash) != self.unstored_own)
            .filter_map(|hash| {
                let entry = self.consensus.dag.get(hash)?;
                if !entry.released {
                    return Some(entry.event.clone());
                }
                let seq = self.event_index.get(hash)?;
                let bytes = state
                    .storage()
                    .get(&event_key(self.consensus.epoch, *seq))?;
                tx_store::read_event(state.storage(), &bytes)
            })
            .collect()
    }

    /// Turn every newly decided round into a block. Returns the new blocks.
    pub fn process_consensus(&mut self) -> Vec<Block> {
        let mut blocks = Vec::new();
        if !std::mem::take(&mut self.has_new_events) {
            return blocks;
        }
        let since = Instant::now();
        let outputs = self.consensus.process();
        crate::metrics::CONSENSUS_ORDER.record(outputs.len() as u64, since);
        for output in outputs {
            // Already executed before a restart, or imported from a peer.
            if output.round <= self.executed_round {
                continue;
            }
            let since = Instant::now();
            let block = self.build_block(
                output.round,
                output.timestamp,
                &output.transactions,
                Some(&output.payload_hashes),
                &output.evidence,
            );
            let ran = block.as_ref().map_or(0, |b| {
                b.transactions
                    .iter()
                    .filter(|tx| !tx.kind.is_system())
                    .count()
            });
            crate::metrics::BLOCK_EXECUTE.record(ran as u64, since);
            crate::metrics::ORDERED_TXS.add(output.transactions.len() as u64);
            if let Some(mut block) = block {
                if self.is_validator() {
                    block.sign(&self.key_pair);
                }
                blocks.push(block.clone());
                let since = Instant::now();
                self.append_block(block);
                crate::metrics::BLOCK_STORE.record(1, since);
            } else {
                self.executed_round = output.round;
                let meta = (META_KEY.to_vec(), Some(self.encode_meta()));
                self.state.read().unwrap().storage().write_batch(&[meta]);
            }
        }
        // Decided events are on disk; their transactions are in blocks now.
        self.consensus.release_decided_payloads();
        let since = Instant::now();
        self.revalidate_mempool_after(&blocks);
        crate::metrics::MEMPOOL_REVALIDATE.record(blocks.len() as u64, since);
        blocks
    }

    /// Verify a block received from another node and append it.
    pub fn import_block(&mut self, block: &Block) -> Result<(), BlockError> {
        let header = &block.header;
        let previous = self.latest_block();
        if header.height != previous.header.height + 1 || header.prev_hash != previous.hash() {
            return Err(BlockError::DoesNotExtendChain);
        }
        if header.epoch != self.consensus.epoch
            || header.round <= self.executed_round
            || header.round > self.params.epoch_rounds
        {
            return Err(BlockError::WrongRound);
        }
        let certificate = Self::verified_certificate(self.consensus.committee(), block)
            .ok_or(BlockError::NotFinal)?;

        // Re-derive the block. Equal hashes mean equal transactions, rewards
        // and resulting state.
        let validators_before = self.validator_set.clone();
        let tombstoned_before = self.tombstoned.clone();
        let unbonding_before = self.unbonding.clone();
        let candidates: Vec<Transaction> = block
            .transactions
            .iter()
            .filter(|tx| !tx.kind.is_system())
            .cloned()
            .collect();
        // Not from our events: its transactions may not be stored yet.
        match self.build_block(
            header.round,
            header.timestamp,
            &candidates,
            None,
            &block.evidence,
        ) {
            Some(mut derived) if derived.hash() == block.hash() => {
                derived.certificate = certificate;
                self.revalidate_mempool_after(std::slice::from_ref(&derived));
                self.append_block(derived);
                Ok(())
            }
            _ => {
                self.built_outcomes.clear();
                self.state.write().unwrap().discard();
                self.validator_set = validators_before;
                self.tombstoned = tombstoned_before;
                self.unbonding = unbonding_before;
                Err(BlockError::InvalidExecution)
            }
        }
    }

    /// The committee that decided blocks of `epoch`, if still known.
    fn committee_of(&self, epoch: u64) -> Option<&ValidatorSet> {
        self.consensus.committee_of(epoch)
    }

    /// Add a validator's signature to a block's certificate. Returns whether
    /// it was new and valid.
    pub fn add_block_signature(&mut self, height: u64, signature: BlockSignature) -> bool {
        if height > self.height() {
            // We may simply be a moment behind. Checked once we have the block.
            let is_member = self
                .consensus
                .committee()
                .get(&signature.validator)
                .is_some();
            if is_member && height - self.height() <= MAX_EARLY_SIGNATURE_BLOCKS {
                let early = self.early_signatures.entry(height).or_default();
                if early.iter().all(|s| s.validator != signature.validator) {
                    early.push(signature);
                }
            }
            return false;
        }
        let Some(recent) = self.recent.get(&height) else {
            return false; // too old to matter, or the genesis block
        };
        let member = self
            .committee_of(recent.epoch)
            .and_then(|committee| committee.get(&signature.validator));
        let is_new = !recent.signers.contains(&signature.validator);
        let valid = member.is_some_and(|m| {
            is_new
                && thunder_core::block::verify_block_signature(
                    &recent.hash,
                    &m.public_key,
                    &signature.signature,
                )
        });
        if valid {
            let state = self.state.read().unwrap();
            let mut certificate: Vec<BlockSignature> = state
                .storage()
                .get(&certificate_key(height))
                .and_then(|bytes| bincode::deserialize(&bytes).ok())
                .unwrap_or_default();
            certificate.push(signature.clone());
            let write = (certificate_key(height), Some(encode(&certificate)));
            state.storage().write_batch(&[write]);
            drop(state);
            if let Some(recent) = self.recent.get_mut(&height) {
                recent.signers.insert(signature.validator);
            }
            if height == self.height() {
                self.latest.certificate.push(signature);
            }
        }
        valid
    }

    /// The oldest block whose certificate is incomplete but can still be
    /// completed. Peers that fell behind need complete certificates.
    pub fn first_uncertified_height(&self) -> Option<u64> {
        self.recent
            .iter()
            .rev()
            .map_while(|(height, b)| Some((height, b, self.committee_of(b.epoch)?)))
            .filter(|(_, block, committee)| {
                let stake = block
                    .signers
                    .iter()
                    .filter_map(|s| committee.get(s))
                    .map(|m| m.stake)
                    .sum();
                !committee.is_supermajority(stake) // signatures checked on arrival
            })
            .map(|(height, _, _)| *height)
            .last()
    }

    /// The valid signatures on a block, if they are more than ⅔ of the stake.
    fn verified_certificate(
        committee: &ValidatorSet,
        block: &Block,
    ) -> Option<Vec<BlockSignature>> {
        let mut signers = BTreeSet::new();
        let mut stake = 0u64;
        let mut valid = Vec::new();
        for signed in &block.certificate {
            let Some(member) = committee.get(&signed.validator) else {
                continue;
            };
            if signers.insert(signed.validator)
                && block.verify_signature(&member.public_key, &signed.signature)
            {
                stake += member.stake;
                valid.push(signed.clone());
            }
        }
        committee.is_supermajority(stake).then_some(valid)
    }

    /// Execute ordered transactions on top of the chain and derive the block.
    /// Invalid ones are left out. Leaves the state changes uncommitted.
    ///
    /// Returns `None` if there is nothing to put into a block. The last round
    /// of an epoch always gets one, so that every epoch change is certified.
    fn build_block(
        &mut self,
        round: u64,
        timestamp: u64,
        candidates: &[Transaction],
        event_hashes: Option<&[Hash]>,
        evidence: &[EquivocationProof],
    ) -> Option<Block> {
        let previous = &self.latest_block().header;
        let (height, prev_hash) = (previous.height + 1, previous.hash());
        let ctx = BlockContext {
            base_fee: thunder_core::fees::next_base_fee(previous),
            ..self.block_context(height, timestamp.max(previous.timestamp))
        };

        // Punishments come first: they do not depend on the transactions.
        let mut punished = Vec::new();
        for proof in evidence {
            let offender = proof.offender();
            if self.tombstoned.contains(&offender) || !self.consensus.verify_evidence(proof) {
                continue;
            }
            let percent = self.params.slash_percent;
            let cut = |amount: u64| (amount as u128 * percent.min(100) as u128 / 100) as u64;
            let mut state = self.state.write().unwrap();
            let mut burned = state.slash_stake(&offender, percent);
            // Its delegators chose it: they lose the same share.
            burned += state.slash_delegations(&offender, percent);
            // Unstaking does not escape the punishment.
            for entry in self.unbonding.iter_mut() {
                if entry.address == offender {
                    let (genesis_cut, pool_cut) = (cut(entry.genesis), cut(entry.pool));
                    entry.genesis -= state.burn_pool_funds("GenesisPool", genesis_cut);
                    entry.pool -= state.burn_pool_funds("StakingPool", pool_cut);
                    burned += genesis_cut + pool_cut;
                }
                if entry.delegated_to == Some(offender) {
                    let taken = state.burn_pool_funds("StakingPool", cut(entry.delegated));
                    entry.delegated -= taken;
                    burned += taken;
                }
            }
            drop(state);
            let _ = self.validator_set.unregister(&offender);
            self.tombstoned.insert(offender);
            tracing::warn!(
                "Validator {} slashed for equivocation: {} burned, removed from the validator set",
                crypto::address_to_hex(&offender),
                burned
            );
            punished.push(proof.clone());
        }

        self.built_outcomes.clear();
        self.built_hashes.clear();
        // Signatures first, on all cores. One identical to a mempool
        // transaction (same hash, and byte for byte the same signature and
        // key) was checked on admission. One without its key is checked with
        // the key recorded before this block; a key recorded by a transaction
        // of this very block is not known yet, so the state checks that one.
        // A transaction failing here is left out below, exactly as if the
        // state had found the bad signature.
        let known: Vec<bool> = candidates
            .iter()
            .map(|tx| {
                self.mempool
                    .get(&tx.hash())
                    .is_some_and(|pending| pending == tx)
            })
            .collect();
        let stored: Vec<Option<PublicKey>> = candidates
            .iter()
            .zip(&known)
            .map(|(tx, known)| if *known { None } else { self.recorded_key(tx) })
            .collect();
        let valid = verify_signatures(candidates, &known, &stored);
        let mut transactions = Vec::new();
        let (mut tips, mut gas_used, mut tx_bytes) = (0u64, 0u64, 0u64);
        // Each contract creator's share of the base fees of calls to it.
        let mut developer_shares: BTreeMap<Address, u64> = BTreeMap::new();
        let mut gas_left = BLOCK_GAS_LIMIT;
        let mut bytes_left = MAX_BLOCK_BYTES;
        for (i, tx) in candidates.iter().enumerate() {
            // What does not fit stays in the mempools and is proposed again.
            let size = bincode::serialized_size(tx).unwrap_or(u64::MAX) as usize;
            if tx.gas_limit > gas_left || size > bytes_left || tx.data.len() > MAX_TX_DATA_BYTES {
                continue;
            }
            // The last validator may not leave: every node leaves it out.
            if self.removes_last_validator(tx, ctx.features) {
                continue;
            }
            let signature = if valid[i] {
                SignatureCheck::AlreadyVerified
            } else {
                SignatureCheck::Verify
            };
            let tx_ctx = BlockContext {
                share_cap_total: self.share_cap_total(&ctx, tx),
                ..ctx
            };
            let result = self
                .state
                .write()
                .unwrap()
                .apply_transaction_checked(tx, &tx_ctx, signature);
            match result {
                Ok(receipt) => {
                    gas_left -= tx.gas_limit;
                    bytes_left -= size;
                    gas_used += receipt.gas_used;
                    tx_bytes += size as u64;
                    // Above the base fee is a tip; the base fee is burned.
                    tips = tips.saturating_add(
                        receipt.gas_used.saturating_mul(tx.gas_price - ctx.base_fee),
                    );
                    if receipt.success && tx.kind == TransactionKind::ContractCall {
                        let creator = self.state.read().unwrap().contract_creator(&tx.to);
                        if let Some(creator) = creator {
                            let share = receipt.gas_used as u128
                                * ctx.base_fee as u128
                                * self.params.developer_share_percent.min(100) as u128
                                / 100;
                            *developer_shares.entry(creator).or_default() += share as u64;
                        }
                    }
                    if receipt.success {
                        if let Some(unstaked) = receipt.unstaked {
                            let (delegated_to, delegated) = unstaked
                                .delegated
                                .map_or((None, 0), |(to, amount)| (Some(to), amount));
                            self.unbonding.push(Unbonding {
                                address: tx.from,
                                genesis: unstaked.genesis,
                                pool: unstaked.pool,
                                delegated,
                                delegated_to,
                                release_epoch: self.consensus.epoch + self.params.unbonding_epochs,
                            });
                            // Delegated coins stop voting with their validator.
                            if let Some(validator) = delegated_to {
                                let _ = self.validator_set.remove_stake(&validator, delegated);
                            }
                        }
                        // The validator set only follows *successful* staking
                        // txs, so an underfunded Stake can never add stake.
                        self.update_validator_set(tx, ctx.features, receipt.unstaked);
                    } else {
                        tracing::warn!(
                            "Tx 0x{} failed: {}",
                            crypto::hash_to_hex(&tx.hash()),
                            receipt.error.as_deref().unwrap_or("unknown error")
                        );
                    }
                    self.built_outcomes.push((
                        tx.hash(),
                        TxOutcome {
                            success: receipt.success,
                            gas_used: receipt.gas_used,
                            fee: receipt.fee,
                            error: receipt.error,
                            logs: receipt.logs,
                        },
                    ));
                    transactions.push(tx.clone());
                    self.built_hashes
                        .push(event_hashes.and_then(|hashes| hashes.get(i).copied()));
                }
                // E.g. two validators proposed the same transaction.
                Err(e) => tracing::debug!(
                    "Leaving out tx 0x{}: {}",
                    crypto::hash_to_hex(&tx.hash()),
                    e
                ),
            }
        }
        if transactions.is_empty() && punished.is_empty() && round != self.params.epoch_rounds {
            return None;
        }

        // The last block of an epoch pays out the stake whose unbonding ended.
        if round == self.params.epoch_rounds {
            let epoch = self.consensus.epoch;
            let (due, waiting): (Vec<Unbonding>, Vec<Unbonding>) =
                std::mem::take(&mut self.unbonding)
                    .into_iter()
                    .partition(|e| e.release_epoch <= epoch);
            self.unbonding = waiting;
            let mut paid: BTreeMap<Address, u64> = BTreeMap::new();
            let mut state = self.state.write().unwrap();
            for entry in &due {
                for (pool, amount) in [
                    ("GenesisPool", entry.genesis),
                    ("StakingPool", entry.pool.saturating_add(entry.delegated)),
                ] {
                    if amount > 0 && state.release_stake(pool, &entry.address, amount).is_ok() {
                        *paid.entry(entry.address).or_default() += amount;
                    }
                }
            }
            drop(state);
            for (address, amount) in paid {
                transactions.push(Transaction::new_stake_release(
                    self.chain_id,
                    height,
                    address,
                    amount,
                ));
            }
        }

        // The base fee is burned. Half of the tips plus the block subsidy
        // goes to a validator picked by stake from the previous block hash;
        // the other half is burned too.
        let income = tips.saturating_add(self.params.block_subsidy);
        let reward = income / 2;
        let committee = self.consensus.committee();
        let seed = [prev_hash.as_slice(), &round.to_le_bytes()].concat();
        let proposer = committee
            .select_proposer(&crypto::hash_sha3_256(&seed))
            .and_then(|address| committee.get(&address))
            .cloned()
            .expect("a round is only decided by a committee");
        // Everyone paid by this block, one record each.
        let mut payouts: BTreeMap<Address, u64> = BTreeMap::new();
        {
            let mut state = self.state.write().unwrap();
            let (own, delegators) = credit_reward(
                &mut state,
                &proposer.address,
                reward,
                self.params.delegation_commission_percent,
            );
            payouts.insert(proposer.address, own);
            if delegators > 0 {
                // The pool grew, and votes with its validator.
                let _ = self.validator_set.add_stake(&proposer.address, delegators);
                if let Some(pool) = state.system_contracts.get("StakingPool").copied() {
                    *payouts.entry(pool).or_default() += delegators;
                }
            }
            if let Some(treasury) = self.params.treasury {
                let share = income - reward;
                credit(&mut state, &treasury, share);
                *payouts.entry(treasury).or_default() += share;
            }
            for (creator, share) in developer_shares {
                credit(&mut state, &creator, share);
                *payouts.entry(creator).or_default() += share;
            }
        }
        // The height as nonce and one record per address give every reward
        // its own hash, so the transaction index can find each of them.
        for (address, amount) in payouts {
            if amount > 0 || address == proposer.address {
                transactions.push(Transaction::new_system_reward(
                    self.chain_id,
                    height,
                    address,
                    amount,
                ));
            }
        }

        if ctx.features.contains(Feature::ValidatorCommitment) {
            let commitment = self.validator_commitment();
            self.state
                .write()
                .unwrap()
                .set_validator_commitment(commitment);
        }

        Some(Block {
            header: BlockHeader {
                height,
                timestamp: ctx.timestamp,
                prev_hash,
                state_root: self.state.read().unwrap().compute_state_root(),
                tx_root: tx_root(&transactions),
                validator: proposer.address,
                validator_pubkey: proposer.public_key,
                base_fee: ctx.base_fee,
                gas_used,
                tx_bytes,
                reward,
                epoch: self.consensus.epoch,
                round,
                evidence_root: evidence_root(&punished),
            },
            transactions,
            evidence: punished,
            certificate: Vec::new(),
        })
    }

    /// Make a block and the state it produced permanent, and start the next
    /// epoch if this was the last round.
    fn append_block(&mut self, block: Block) {
        let stored = std::mem::take(&mut self.built_hashes);
        let (mut writes, hashes) = block_writes(&block, &self.state.read().unwrap(), &stored);
        for (hash, outcome) in std::mem::take(&mut self.built_outcomes) {
            writes.push((outcome_key(&hash), Some(encode(&outcome))));
        }
        self.executed_round = block.header.round;
        if block.header.round == self.params.epoch_rounds {
            let state = self.state.read().unwrap();
            writes.extend(finished_epoch_deletes(
                state.storage(),
                self.consensus.epoch,
                &block,
                &hashes,
            ));
            drop(state);
            self.previous_committee = Some(self.consensus.committee().clone());
            self.consensus = AbftConsensus::new(
                self.network_id(),
                self.consensus.epoch + 1,
                self.validator_set.committee(MAX_COMMITTEE),
            )
            .with_epoch_rounds(self.params.epoch_rounds);
            self.consensus
                .set_previous_committee(self.previous_committee.clone());
            self.reported_evidence.clear();
            let current = self.consensus.epoch;
            self.recent.retain(|_, b| b.epoch + 1 >= current);
            // Forks of two epochs ago can no longer be checked.
            let current = self.consensus.epoch;
            self.pending_evidence
                .retain(|_, p| p.epoch() + 1 >= current);
            self.executed_round = 0;
            self.stored_events = 0;
            self.event_index.clear();
        }
        let tombstoned = &self.tombstoned;
        self.pending_evidence
            .retain(|offender, _| !tombstoned.contains(offender));
        let height = block.header.height;
        self.recent.insert(height, RecentBlock::of(&block));
        self.latest = block;
        writes.push((META_KEY.to_vec(), Some(self.encode_meta())));
        self.state.write().unwrap().commit_with(writes);
        for signature in self.early_signatures.remove(&height).unwrap_or_default() {
            self.add_block_signature(height, signature);
        }
        self.early_signatures = self.early_signatures.split_off(&height);
    }

    fn encode_meta(&self) -> Vec<u8> {
        encode(&NodeMeta {
            validator_set: self.validator_set.clone(),
            unbonding: self.unbonding.clone(),
            epoch: self.consensus.epoch,
            committee: self.consensus.committee().clone(),
            previous_committee: self.previous_committee.clone(),
            executed_round: self.executed_round,
            tombstoned: self.tombstoned.clone(),
            height: self.latest.header.height,
        })
    }

    /// `revalidate_mempool` after `blocks`: only their senders can have lost
    /// coins or used nonces, unless a block changed the validator set (the
    /// last validator may not unstake), which checks everyone.
    fn revalidate_mempool_after(&mut self, blocks: &[Block]) {
        let staking =
            |tx: &Transaction| matches!(tx.kind, TransactionKind::Stake | TransactionKind::Unstake);
        if blocks
            .iter()
            .any(|b| !b.evidence.is_empty() || b.transactions.iter().any(staking))
        {
            return self.revalidate_mempool(None);
        }
        let mempool = &self.mempool;
        self.left_to_owner.retain(|hash, _| mempool.contains(hash));
        let senders: HashSet<Address> = blocks
            .iter()
            .flat_map(|b| &b.transactions)
            .filter(|tx| !tx.kind.is_system())
            .map(|tx| tx.from)
            .collect();
        if !senders.is_empty() {
            self.revalidate_mempool(Some(&senders));
        }
    }

    /// Drop transactions that were executed or can no longer be: for each
    /// sender (of `only`, or all) keep the affordable ones with consecutive
    /// nonces.
    fn revalidate_mempool(&mut self, only: Option<&HashSet<Address>>) {
        let active = self.validator_set.active_validators();
        let last_validator = (active.len() == 1).then(|| active[0].address);
        let partial_on = self
            .upgrades
            .features_at(self.latest.header.height + 1)
            .contains(Feature::PartialUnstake);
        let state = self.state.read().unwrap();
        let mut accounts: HashMap<Address, (u64, u64)> = HashMap::new();
        self.mempool.retain(|tx| {
            if only.is_some_and(|senders| !senders.contains(&tx.from)) {
                return true;
            }
            let (nonce, balance) = accounts.entry(tx.from).or_insert_with(|| {
                let account = state.get_account(&tx.from);
                (account.nonce, account.balance)
            });
            let keep = tx.nonce == *nonce
                && tx.value.saturating_add(tx.max_fee()) <= *balance
                && !(tx.kind == TransactionKind::Unstake
                    && last_validator == Some(tx.from)
                    && !tx
                        .unstake_amount()
                        .is_some_and(|a| partial_on && a < state.own_stake(&tx.from)));
            if keep {
                *nonce += 1;
            }
            keep
        });
    }

    /// Apply the validator-set effect of a successfully executed staking tx.
    /// The stake a delegation in `tx` is capped against, when the share cap
    /// is on and the network has enough validators for it.
    fn share_cap_total(&self, ctx: &BlockContext, tx: &Transaction) -> Option<u64> {
        let capped = if tx.delegates_to().is_some() {
            ctx.features.contains(Feature::ValidatorShareCap)
        } else {
            tx.kind == TransactionKind::Stake && ctx.features.contains(Feature::StakeShareCap)
        };
        (capped && self.validator_set.active_count() >= MIN_VALIDATORS_FOR_SHARE_CAP)
            .then(|| self.validator_set.total_stake())
    }

    /// Hash of what the node keeps about validators outside the state: the
    /// validator set, the unbonding queue and the slashed validators. Every
    /// node derives them the same way from the blocks, so they hash the same.
    pub fn validator_commitment(&self) -> Hash {
        let bytes = bincode::serialize(&(&self.validator_set, &self.unbonding, &self.tombstoned))
            .expect("validator records serialize");
        crypto::hash_sha3_256(&[b"thunder-validators-v1".as_slice(), &bytes].concat())
    }

    fn update_validator_set(
        &mut self,
        tx: &Transaction,
        features: FeatureSet,
        unstaked: Option<thunder_core::state::Unstaked>,
    ) {
        match tx.kind {
            TransactionKind::Stake => {
                if let Some(validator) = tx.delegates_to() {
                    // Delegated coins vote with their validator once it is
                    // registered; registering adds what was delegated before.
                    let _ = self.validator_set.add_stake(&validator, tx.value);
                    return;
                }
                if self.tombstoned.contains(&tx.from) {
                    // The coins stay in the pool and can be unstaked.
                    tracing::info!(
                        "Stake from {} not added: it was slashed for equivocation",
                        crypto::address_to_hex(&tx.from)
                    );
                    return;
                }
                let result = if self.validator_set.get(&tx.from).is_some() {
                    self.validator_set.add_stake(&tx.from, tx.value)
                } else {
                    let duration = <[u8; 4]>::try_from(tx.data.as_slice())
                        .map(u32::from_le_bytes)
                        .unwrap_or(0);
                    // The key this stake was signed with: carried, or recorded
                    // by an earlier transaction.
                    let key = self
                        .state
                        .read()
                        .unwrap()
                        .public_key(&tx.from)
                        .unwrap_or_else(|| tx.public_key.clone());
                    let delegated = {
                        let pool = self.state.read().unwrap().delegation_pool(&tx.from);
                        if pool.shares > 0 {
                            pool.amount
                        } else {
                            0
                        }
                    };
                    // Earlier stakes below the minimum are still in the pools:
                    // they count, so topping up registers the validator.
                    let stake = if features.contains(Feature::StakeAddsUp) {
                        self.state.read().unwrap().own_stake(&tx.from)
                    } else {
                        tx.value
                    };
                    self.validator_set
                        .register(tx.from, key, stake, duration)
                        .and_then(|()| self.validator_set.add_stake(&tx.from, delegated))
                };
                // Below the minimum stake the funds stay in the pool (and can
                // be unstaked) but the sender does not become a validator.
                if let Err(e) = result {
                    tracing::info!(
                        "Stake from {} not added to validator set: {}",
                        crypto::address_to_hex(&tx.from),
                        e
                    );
                }
            }
            TransactionKind::Unstake => match unstaked {
                // Part of the own stake: the validator stays, with less.
                Some(part) if !part.all => {
                    let own = part.genesis.saturating_add(part.pool);
                    if own > 0 {
                        let _ = self.validator_set.remove_stake(&tx.from, own);
                    }
                }
                // All of it, genesis stake included, is now unbonding: the
                // sender leaves the committee from the next epoch.
                _ => {
                    let _ = self.validator_set.unregister(&tx.from);
                }
            },
            _ => {}
        }
    }
}

fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    bincode::serialize(value).expect("serialize node data")
}

impl RecentBlock {
    fn of(block: &Block) -> Self {
        Self {
            hash: block.hash(),
            epoch: block.header.epoch,
            signers: block.certificate.iter().map(|s| s.validator).collect(),
        }
    }
}

// Big-endian, so that database order is numeric order.
fn block_key(height: u64) -> Vec<u8> {
    [b"block:".as_slice(), &height.to_be_bytes()].concat()
}

/// The certificate lives apart from the block, so adding a signature does not
/// rewrite the whole block.
fn certificate_key(height: u64) -> Vec<u8> {
    [b"cert:".as_slice(), &height.to_be_bytes()].concat()
}

fn tx_key(hash: &Hash) -> Vec<u8> {
    [b"tx:".as_slice(), hash].concat()
}

/// Outcomes are kept apart from the `tx:` index, so data written before they
/// existed still reads.
fn outcome_key(hash: &Hash) -> Vec<u8> {
    [b"outcome:".as_slice(), hash].concat()
}

fn address_prefix(address: &Address) -> Vec<u8> {
    [b"addr:".as_slice(), address].concat()
}

/// Database writes that store a block: its body, certificate and the indexes
/// that find its transactions by hash and by address. Also returns the
/// encoding hashes of its transactions.
fn block_writes(
    block: &Block,
    state: &WorldState,
    stored: &[Option<Hash>],
) -> (tx_store::Writes, Vec<Hash>) {
    let height = block.header.height;
    let (mut writes, hashes) =
        tx_store::block_writes(state.storage(), block_key(height), block, stored);
    writes.push((certificate_key(height), Some(encode(&block.certificate))));
    for (index, tx) in block.transactions.iter().enumerate() {
        let index = index as u32;
        writes.push((tx_key(&tx.hash()), Some(encode(&(height, index)))));
        let mut parties = BTreeSet::from([tx.from, tx.to]);
        if tx.kind == TransactionKind::ContractDeploy {
            parties.insert(state.derive_contract_address(&tx.from, tx.nonce));
        }
        parties.remove(&[0u8; 32]);
        for party in parties {
            let key = [
                address_prefix(&party).as_slice(),
                &height.to_be_bytes(),
                &index.to_be_bytes(),
            ]
            .concat();
            writes.push((key, Some(Vec::new())));
        }
    }
    (writes, hashes)
}

/// Deletes for a finished epoch: its events, and the stored transactions
/// they carried that no block holds (refused, or left over and proposed
/// again later, when they are stored again). `last` is the epoch's final
/// block, not stored yet, with the encoding hashes `last_hashes`.
fn finished_epoch_deletes(
    storage: &thunder_core::storage::Storage,
    epoch: u64,
    last: &Block,
    last_hashes: &[Hash],
) -> tx_store::Writes {
    let events = storage.scan_prefix(&event_prefix(epoch));
    let mut carried = HashSet::new();
    for (_, bytes) in &events {
        carried.extend(tx_store::event_payload(bytes).unwrap_or_default());
    }
    // What the epoch's blocks hold.
    let mut kept: HashSet<Hash> = last_hashes.iter().copied().collect();
    let mut height = last.header.height;
    while height > 1 {
        height -= 1;
        match tx_store::load_block_record(storage, &block_key(height)) {
            Some(record) if record.header.epoch == epoch => kept.extend(record.transactions),
            _ => break,
        }
    }
    let mut deletes: tx_store::Writes = events.into_iter().map(|(key, _)| (key, None)).collect();
    for hash in carried.difference(&kept) {
        // A copy of a transaction an earlier epoch's block holds (a replay)
        // stays: that block refers to it.
        let earlier = tx_store::load_tx(storage, hash).is_some_and(|tx| {
            let at = storage
                .get(&tx_key(&tx.hash()))
                .and_then(|bytes| bincode::deserialize::<(u64, u32)>(&bytes).ok());
            at.and_then(|(height, index)| {
                let record = tx_store::load_block_record(storage, &block_key(height))?;
                record.transactions.get(index as usize).copied()
            }) == Some(*hash)
        });
        if !earlier {
            deletes.push((tx_store::tx_data_key(hash), None));
        }
    }
    deletes
}

/// A stored block without its certificate.
fn load_block_body(storage: &thunder_core::storage::Storage, height: u64) -> Option<Block> {
    tx_store::load_block(storage, &block_key(height))
}

/// A stored block with its certificate.
/// A finalised block, read from `storage` (see `WorldState::shared_storage`).
/// Not the latest: its certificate may still grow, see `Node::get_block`.
pub fn stored_block(storage: &thunder_core::storage::Storage, height: u64) -> Option<Block> {
    load_block(storage, height)
}

/// `Node::transaction_outcome`, read from `storage`.
pub fn stored_outcome(storage: &thunder_core::storage::Storage, hash: &Hash) -> Option<TxOutcome> {
    bincode::deserialize(&storage.get(&outcome_key(hash))?).ok()
}

fn load_block(storage: &thunder_core::storage::Storage, height: u64) -> Option<Block> {
    let mut block = load_block_body(storage, height)?;
    block.certificate = bincode::deserialize(&storage.get(&certificate_key(height))?).ok()?;
    Some(block)
}

fn event_prefix(epoch: u64) -> Vec<u8> {
    [b"event:".as_slice(), &epoch.to_be_bytes(), b":"].concat()
}

fn event_key(epoch: u64, seq: u64) -> Vec<u8> {
    [event_prefix(epoch).as_slice(), &seq.to_be_bytes()].concat()
}

/// Mint a block reward and record it in StakingPool's public counters.
/// Add `amount` to an account's balance.
fn credit(state: &mut WorldState, address: &Address, amount: u64) {
    if amount == 0 {
        return;
    }
    let mut account = state.get_account(address);
    account.balance = account.balance.saturating_add(amount);
    state.set_account(address, account);
}

/// Pay a proposer's `reward`: its delegators get the part their stake earned,
/// less the validator's `commission` percent, added to their pool; the
/// validator gets the rest. Returns (validator's part, delegators' part).
fn credit_reward(
    state: &mut WorldState,
    validator: &Address,
    reward: u64,
    commission: u64,
) -> (u64, u64) {
    let own = state.own_stake(validator) as u128;
    let pool = state.delegation_pool(validator);
    let delegated = if pool.shares > 0 {
        pool.amount as u128
    } else {
        0
    };
    let earned = (reward as u128 * delegated)
        .checked_div(own + delegated)
        .unwrap_or(0);
    let mut delegators = (earned * (100 - commission.min(100)) as u128 / 100) as u64;
    if !state.add_delegation_rewards(validator, delegators) {
        delegators = 0;
    }
    let own_part = reward - delegators;
    credit(state, validator, own_part);

    let Some(pool_address) = state.system_contracts.get("StakingPool").copied() else {
        return (own_part, delegators);
    };
    use thunder_core::state::{slot_key, stake_key, stored, stored_amount};
    // The pool's own records of what it paid, at the slots its code gives
    // them: a contract that orders its state differently keeps them right.
    let Ok(compiled) = state.contract(&pool_address) else {
        return (own_part, delegators);
    };
    let slot = |name: &str| compiled.state_slots.get(name).copied();
    let records = [
        slot("total_rewards_distributed").map(|s| (slot_key(s), reward)),
        slot("validator_rewards").map(|s| (stake_key(s, validator), own_part)),
    ];
    for (key, amount) in records.into_iter().flatten() {
        let current = stored_amount(state.slot(&pool_address, &key).as_ref()).unwrap_or(u64::MAX);
        state.set_slot(&pool_address, &key, stored(current.saturating_add(amount)));
    }
    (own_part, delegators)
}

fn thdr(nano: u128) -> f64 {
    nano as f64 / 1_000_000_000.0
}

fn insufficient(tx: &Transaction, balance: u64) -> String {
    format!(
        "Insufficient Balance. Required: {:.9} THDR (Amount: {:.9} + Gas: {:.9}), Available: {:.9} THDR",
        thdr(mempool::cost_of(tx)),
        thdr(tx.value as u128),
        thdr(tx.max_fee() as u128),
        thdr(balance as u128)
    )
}

fn insufficient_with_pending(tx: &Transaction, balance: u128, pending: u128) -> String {
    format!(
        "Insufficient Balance. Required: {:.9} THDR for this transaction and {:.9} THDR for \
         pending ones, Available: {:.9} THDR",
        thdr(mempool::cost_of(tx)),
        thdr(pending),
        thdr(balance)
    )
}

// ── Errors ─────────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("invalid genesis: {0}")]
    InvalidGenesis(String),
    #[error("the data directory was created by an incompatible version; use a new one")]
    IncompatibleData,
    #[error("the data directory belongs to a network with a different genesis")]
    WrongGenesis,
    #[error("the database is damaged: the stored state does not match the latest block")]
    CorruptState,
    #[error(
        "upgrade \"{name}\" would change the rules from block {from}, but this node is \
         already at block {height}. Schedule it above the height of every node"
    )]
    UpgradeInThePast {
        name: String,
        from: u64,
        height: u64,
    },
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum BlockError {
    #[error("block does not extend our chain")]
    DoesNotExtendChain,
    #[error("block is for another epoch or an executed round")]
    WrongRound,
    #[error("block is not signed by more than 2/3 of the stake")]
    NotFinal,
    #[error("executing the block gives a different result")]
    InvalidExecution,
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genesis::DEFAULT_CHAIN_ID;
    use thunder_core::state::Account;

    fn temp_dir() -> String {
        std::env::temp_dir()
            .join(format!("thunder_node_{}", rand::random::<u64>()))
            .to_str()
            .unwrap()
            .to_string()
    }

    fn open(dir: &str, kp: &KeyPair, genesis: &Genesis) -> Result<Node, NodeError> {
        let config = NodeConfig {
            data_dir: dir.to_string(),
        };
        Node::open(kp.clone(), config, genesis)
    }

    /// Low minimum stake, so tests can use small numbers.
    fn test_genesis(validators: &[&KeyPair]) -> Genesis {
        let keys = validators
            .iter()
            .map(|kp| hex::encode(kp.public_key()))
            .collect();
        let mut genesis = Genesis::new(DEFAULT_CHAIN_ID, keys);
        genesis.params.min_stake = 1_000;
        genesis
    }

    fn temp_node() -> Node {
        let kp = KeyPair::generate();
        open(&temp_dir(), &kp, &test_genesis(&[&kp])).unwrap()
    }

    /// Fund an account outside of any block (single-node tests only).
    fn fund(node: &mut Node, balance: u64) -> KeyPair {
        let kp = KeyPair::generate();
        let mut state = node.state.write().unwrap();
        state.set_account(&kp.address(), Account::with_balance(balance));
        drop(state);
        kp
    }

    fn balance(node: &Node, address: &Address) -> u64 {
        node.state.read().unwrap().get_balance(address)
    }

    fn pool(node: &Node) -> Address {
        node.state.read().unwrap().system_contracts["StakingPool"]
    }

    fn stake_of(node: &Node, kp: &KeyPair) -> Option<u64> {
        node.validator_set.get(&kp.address()).map(|v| v.stake)
    }

    /// Run consensus until every transaction is in a block.
    fn produce_blocks(node: &mut Node) -> Vec<Block> {
        let mut blocks = Vec::new();
        for _ in 0..20 {
            if !node.has_work_to_order() {
                break;
            }
            node.create_event().unwrap();
            blocks.extend(node.process_consensus());
        }
        assert!(!node.has_work_to_order());
        blocks
    }

    fn transfer(kp: &KeyPair, nonce: u64, to: Address, amount: u64) -> Transaction {
        let mut tx =
            Transaction::new_transfer(DEFAULT_CHAIN_ID, nonce, kp.address(), to, amount, 21_000, 1);
        tx.sign(kp);
        tx
    }

    fn stake_tx(node: &Node, kp: &KeyPair, nonce: u64, amount: u64) -> Transaction {
        let mut tx = Transaction::new_stake(
            DEFAULT_CHAIN_ID,
            nonce,
            kp.address(),
            pool(node),
            amount,
            0,
            200_000,
            1,
        );
        tx.sign(kp);
        tx
    }

    fn delegate_tx(
        node: &Node,
        kp: &KeyPair,
        nonce: u64,
        to: &Address,
        amount: u64,
    ) -> Transaction {
        let mut tx = Transaction::new_delegate(
            DEFAULT_CHAIN_ID,
            nonce,
            kp.address(),
            pool(node),
            *to,
            amount,
            200_000,
            1,
        );
        tx.sign(kp);
        tx
    }

    /// What is delegated to `validator`, and its weight in the validator set.
    fn delegated_to(node: &Node, validator: &Address) -> (u64, Option<u64>) {
        let pool = node.state.read().unwrap().delegation_pool(validator);
        (
            pool.amount,
            node.validator_set.get(validator).map(|v| v.stake),
        )
    }

    fn unstake_tx(node: &Node, kp: &KeyPair, nonce: u64) -> Transaction {
        let mut tx = Transaction::new_unstake(
            DEFAULT_CHAIN_ID,
            nonce,
            kp.address(),
            pool(node),
            200_000,
            1,
        );
        tx.sign(kp);
        tx
    }

    // ── Genesis ────────────────────────────────────────────────────────

    #[test]
    fn test_nodes_with_the_same_genesis_file_share_the_genesis_block() {
        let (a, b) = (KeyPair::generate(), KeyPair::generate());
        let genesis = test_genesis(&[&a, &b]);
        let node_a = open(&temp_dir(), &a, &genesis).unwrap();
        let node_b = open(&temp_dir(), &b, &genesis).unwrap();
        assert_eq!(node_a.network_id(), node_b.network_id());
        assert_eq!(node_a.validator_set.active_count(), 2);
        assert_eq!(
            balance(&node_a, &a.address()),
            genesis.validators[0].balance
        );

        let mut other = genesis.clone();
        other.params.min_stake += 1;
        let node_c = open(&temp_dir(), &a, &other).unwrap();
        assert_ne!(node_a.network_id(), node_c.network_id());
    }

    #[test]
    fn test_genesis_stake_is_held_in_genesis_pool() {
        let node = temp_node();
        let state = node.state.read().unwrap();
        let genesis_pool = state.system_contracts["GenesisPool"];
        assert_eq!(
            state.get_balance(&genesis_pool),
            node.validator_set.total_stake()
        );
    }

    #[test]
    fn test_invalid_genesis_is_rejected() {
        let kp = KeyPair::generate();
        for genesis in [
            test_genesis(&[]),
            test_genesis(&[&kp, &kp]),
            Genesis::new(1, vec!["00".into()]),
        ] {
            assert!(matches!(
                open(&temp_dir(), &kp, &genesis),
                Err(NodeError::InvalidGenesis(_))
            ));
        }
    }

    // ── Restart ────────────────────────────────────────────────────────

    #[test]
    fn test_own_events_are_signed_apart_and_sent_only_once_stored() {
        let keys: Vec<KeyPair> = (0..2).map(|_| KeyPair::generate()).collect();
        let genesis = test_genesis(&keys.iter().collect::<Vec<_>>());
        let (dir_a, dir_b) = (temp_dir(), temp_dir());
        let mut a = open(&dir_a, &keys[0], &genesis).unwrap();
        let mut b = open(&dir_b, &keys[1], &genesis).unwrap();
        let first = a.create_event().unwrap();
        b.add_event(first.clone()).unwrap();

        // A draft overtaken by another event of ours is refused.
        let stale = a.draft_event().sign(&keys[0], &a.network_id());
        a.create_event().unwrap();
        let events = a.consensus.dag.len();
        assert!(matches!(
            a.add_own_event(stale.0, stale.1),
            Err(EventError::OutdatedDraft)
        ));
        assert_eq!(a.consensus.dag.len(), events);

        // In the graph but not stored: not handed to peers yet.
        let (event, header) = a.draft_event().sign(&keys[0], &a.network_id());
        let own = a.add_own_event(event, header).unwrap();
        let hash = own.event.hash;
        let offered = |a: &Node| {
            a.events_after(&[], usize::MAX)
                .iter()
                .any(|e| e.hash == hash)
        };
        assert!(!offered(&a));

        // The machine dies before the write: a gap where it would have
        // gone, and an event of the other validator after it.
        drop(own);
        let theirs = b.create_event().unwrap();
        a.add_event(theirs.clone()).unwrap();
        let stored = a.stored_events;
        drop(a);
        let mut a = open(&dir_a, &keys[0], &genesis).unwrap();
        assert_eq!(a.stored_events, stored, "numbered after the gap");
        assert!(a.consensus.dag.get(&hash).is_none(), "lost, and never sent");
        assert!(a.consensus.dag.get(&theirs.hash).is_some());
        // Its next event builds on the last one it stored: no fork.
        let next = a.create_event().unwrap();
        assert!(a
            .events_after(&[], usize::MAX)
            .iter()
            .any(|e| e.hash == next.hash));
        for event in a.events_after(&[], usize::MAX) {
            if b.consensus.dag.get(&event.hash).is_none() {
                b.add_event(event).unwrap();
            }
        }
        assert!(b.consensus.dag.forkers().is_empty());
        drop(a);
        let a = open(&dir_a, &keys[0], &genesis).unwrap();
        assert_eq!(a.stored_events, stored + 1, "nothing overwritten");
    }

    #[test]
    fn test_a_transaction_goes_in_one_validators_event_first() {
        let (me, other) = (KeyPair::generate(), KeyPair::generate());
        let genesis = test_genesis(&[&me, &other]);
        let mut node = open(&temp_dir(), &me, &genesis).unwrap();
        let outsider = [7; 32];
        let checked = |tx: &Transaction| VerifiedTransaction::check(tx.clone(), None).unwrap();
        // One transaction from a new sender each, so nonces do not chain.
        let new_tx = |node: &mut Node| transfer(&fund(node, 1_000_000_000), 0, [9; 32], 1);

        let from_client = new_tx(&mut node);
        node.add_verified_transaction(checked(&from_client))
            .unwrap();
        let from_validator = new_tx(&mut node);
        node.add_gossiped_transaction(checked(&from_validator), &other.address())
            .unwrap();
        // From outside the committee: by hash, one falls to us, one not.
        let (mut ours, mut theirs) = (None, None);
        while ours.is_none() || theirs.is_none() {
            let tx = new_tx(&mut node);
            let slot = if node.owner_of(&tx.hash()) == Some(me.address()) {
                &mut ours
            } else {
                &mut theirs
            };
            if slot.is_none() {
                node.add_gossiped_transaction(checked(&tx), &outsider)
                    .unwrap();
                *slot = Some(tx);
            }
        }
        let (ours, theirs) = (ours.unwrap(), theirs.unwrap());

        let payload = |node: &mut Node| -> BTreeSet<Hash> {
            node.draft_event()
                .payload
                .iter()
                .map(Transaction::hash)
                .collect()
        };
        let now: BTreeSet<Hash> = [&from_client, &ours].iter().map(|tx| tx.hash()).collect();
        assert_eq!(payload(&mut node), now);

        // Once the others had their time, anyone's go in.
        for at in node.left_to_owner.values_mut() {
            *at = Instant::now();
        }
        let all: BTreeSet<Hash> = [&from_client, &from_validator, &ours, &theirs]
            .iter()
            .map(|tx| tx.hash())
            .collect();
        assert_eq!(payload(&mut node), all);
    }

    #[test]
    fn test_only_nodes_outside_the_committee_pass_gossip_on() {
        let validator = KeyPair::generate();
        let genesis = test_genesis(&[&validator]);
        let mut ours = open(&temp_dir(), &validator, &genesis).unwrap();
        let mut full = open(&temp_dir(), &KeyPair::generate(), &genesis).unwrap();
        for node in [&mut ours, &mut full] {
            let sender = fund(node, 1_000_000_000);
            let gossiped = transfer(&sender, 0, [9; 32], 1);
            let submitted = transfer(&sender, 1, [9; 32], 1);
            let checked = |tx: &Transaction| VerifiedTransaction::check(tx.clone(), None).unwrap();
            node.add_gossiped_transaction(checked(&gossiped), &[7; 32])
                .unwrap();
            node.add_verified_transaction(checked(&submitted)).unwrap();
            assert_eq!(node.mempool.len(), 2);
            let sent: Vec<Hash> = node
                .take_new_transactions()
                .iter()
                .map(|(hash, _)| *hash)
                .collect();
            if node.is_validator() {
                // Its events carry the gossiped one to every node.
                assert_eq!(sent, vec![submitted.hash()]);
            } else {
                assert_eq!(sent, vec![gossiped.hash(), submitted.hash()]);
            }
        }
        assert!(ours.is_validator() && !full.is_validator());
    }

    #[test]
    fn test_an_upgrade_is_scheduled_only_above_the_chain() {
        use thunder_core::upgrades::{Feature, Schedule};
        let dir = temp_dir();
        let kp = KeyPair::generate();
        let mut genesis = test_genesis(&[&kp]);
        genesis.upgrades = Schedule::new();
        let mut node = open(&dir, &kp, &genesis).unwrap();
        node.add_transaction(transfer(&kp, 0, [9; 32], 5)).unwrap();
        produce_blocks(&mut node);
        assert_eq!(node.height(), 1);
        drop(node);

        let with = |height: u64| {
            let mut g = genesis.clone();
            g.upgrades.insert(Feature::Noop, height);
            g
        };
        // Block 1 already ran without it.
        assert!(matches!(
            open(&dir, &kp, &with(1)),
            Err(NodeError::UpgradeInThePast {
                from: 1,
                height: 1,
                ..
            })
        ));
        // One still ahead can be moved.
        drop(open(&dir, &kp, &with(4)).unwrap());
        let mut node = open(&dir, &kp, &with(2)).unwrap();
        assert!(!node.block_context(1, 0).features.contains(Feature::Noop));
        assert!(node.block_context(2, 0).features.contains(Feature::Noop));
        node.add_transaction(transfer(&kp, 1, [9; 32], 5)).unwrap();
        produce_blocks(&mut node);
        assert_eq!(node.height(), 2);
        drop(node);

        // Block 2 ran with it: it can no longer be moved or taken out.
        for changed in [with(5), genesis.clone()] {
            assert!(matches!(
                open(&dir, &kp, &changed),
                Err(NodeError::UpgradeInThePast {
                    from: 2,
                    height: 2,
                    ..
                })
            ));
        }
        assert!(open(&dir, &kp, &with(2)).is_ok());
    }

    #[test]
    fn test_restart_continues_the_chain() {
        let dir = temp_dir();
        let kp = KeyPair::generate();
        let genesis = test_genesis(&[&kp]);
        let mut node = open(&dir, &kp, &genesis).unwrap();
        node.add_transaction(transfer(&kp, 0, [9; 32], 500))
            .unwrap();
        produce_blocks(&mut node);
        // One more transaction is in the graph but not final at shutdown.
        node.add_transaction(transfer(&kp, 1, [9; 32], 70)).unwrap();
        node.create_event().unwrap();
        let (tip, events) = (node.latest_block().hash(), node.consensus.dag.len());
        drop(node);

        let mut node = open(&dir, &kp, &genesis).unwrap();
        assert_eq!(node.height(), 1);
        assert_eq!(node.latest_block().hash(), tip);
        assert_eq!(node.consensus.dag.len(), events);
        assert_eq!(balance(&node, &[9; 32]), 500);

        let blocks = produce_blocks(&mut node);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].header.prev_hash, tip);
        assert_eq!(balance(&node, &[9; 32]), 570);
        // Its own history has no fork: the old events were loaded first.
        assert!(node.consensus.dag.forkers().is_empty());
        drop(node);

        let other = Genesis {
            chain_id: 7,
            ..genesis
        };
        assert!(matches!(
            open(&dir, &kp, &other),
            Err(NodeError::WrongGenesis)
        ));
    }

    #[test]
    fn test_data_of_older_versions_is_refused_and_kept() {
        let dir = temp_dir();
        let kp = KeyPair::generate();
        {
            let mut old = WorldState::new(&format!("{dir}/state"));
            old.set_account(&[1; 32], Account::with_balance(5));
            old.commit();
        }
        assert!(matches!(
            open(&dir, &kp, &test_genesis(&[&kp])),
            Err(NodeError::IncompatibleData)
        ));
        let old = WorldState::new(&format!("{dir}/state"));
        assert_eq!(old.get_balance(&[1; 32]), 5);
    }

    // ── Mempool ────────────────────────────────────────────────────────

    #[test]
    fn test_checked_signatures_are_not_trusted_for_forged_copies() {
        let mut node = temp_node();
        let sender = fund(&mut node, 1_000_000);
        let tx = transfer(&sender, 0, [9; 32], 1);
        node.add_transaction(tx.clone()).unwrap();

        // Another validator proposes a copy with a broken signature: same
        // hash, so it must not ride on the checked original.
        let mut forged = tx.clone();
        forged.signature[0] ^= 1;
        let block = node.build_block(1, 1_700_000_100, &[forged], None, &[]);
        assert!(block.is_none_or(|b| b.transactions.iter().all(|t| t.kind.is_system())));
        assert_eq!(
            node.next_nonce(&sender.address()),
            1,
            "nothing was executed"
        );

        // The original goes in.
        let block = node
            .build_block(2, 1_700_000_101, std::slice::from_ref(&tx), None, &[])
            .unwrap();
        assert!(block.transactions.iter().any(|t| t.hash() == tx.hash()));
    }

    #[test]
    fn test_verified_transactions_skip_the_check_but_not_the_rules() {
        let mut node = temp_node();
        let sender = fund(&mut node, 1_000_000);
        let tx = VerifiedTransaction::check(transfer(&sender, 0, [9; 32], 1), None).unwrap();
        node.add_verified_transaction(tx.clone()).unwrap();
        assert!(node.add_verified_transaction(tx).is_err(), "duplicate");
        let gap = VerifiedTransaction::check(transfer(&sender, 5, [9; 32], 1), None).unwrap();
        assert!(node.add_verified_transaction(gap).is_err(), "nonce gap");
        assert_eq!(node.mempool.len(), 1);
    }

    #[test]
    fn test_mempool_enforces_nonces_and_rejects_duplicates() {
        let mut node = temp_node();
        let sender = fund(&mut node, 1_000_000);
        // Wrong nonce (gap) rejected.
        assert!(node
            .add_transaction(transfer(&sender, 5, [9; 32], 1))
            .is_err());
        // Sequential nonces accepted.
        node.add_transaction(transfer(&sender, 0, [9; 32], 1))
            .unwrap();
        assert_eq!(node.next_nonce(&sender.address()), 1);
        node.add_transaction(transfer(&sender, 1, [9; 32], 1))
            .unwrap();
        // Exact duplicate rejected.
        assert!(node
            .add_transaction(transfer(&sender, 1, [9; 32], 1))
            .is_err());
        assert_eq!(node.mempool.len(), 2);
    }

    #[test]
    fn test_mempool_rejects_wrong_chain_low_gas_and_system_reward() {
        let mut node = temp_node();
        let sender = fund(&mut node, 1_000_000);
        for (chain, gas) in [
            (DEFAULT_CHAIN_ID + 1, 21_000),
            (DEFAULT_CHAIN_ID, 20_000),
            (DEFAULT_CHAIN_ID, MAX_TX_GAS + 1),
        ] {
            let mut tx =
                Transaction::new_transfer(chain, 0, sender.address(), [1u8; 32], 1, gas, 1);
            tx.sign(&sender);
            assert!(node.add_transaction(tx).is_err());
        }
        let reward = Transaction::new_system_reward(DEFAULT_CHAIN_ID, 0, [7u8; 32], 0);
        assert!(node.add_transaction(reward).is_err());
        assert!(node.mempool.is_empty());
    }

    #[test]
    fn test_unaffordable_followers_leave_the_mempool() {
        let mut node = temp_node();
        let sender = fund(&mut node, 121_000);
        node.add_transaction(transfer(&sender, 0, [9; 32], 50_000))
            .unwrap();
        // 71,000 each with gas: together they promise more than it has.
        let refused = node.add_transaction(transfer(&sender, 1, [9; 32], 50_000));
        assert!(refused.unwrap_err().contains("pending"));
        // Without cleanup the node would create events for them forever.
        produce_blocks(&mut node);
        assert!(node.mempool.is_empty());
        assert_eq!(balance(&node, &[9; 32]), 50_000);
    }

    // ── Staking ────────────────────────────────────────────────────────

    /// A node whose epochs are short, so tests can run several.
    fn short_epoch_node() -> Node {
        let kp = KeyPair::generate();
        let mut genesis = test_genesis(&[&kp]);
        genesis.params.epoch_rounds = 10;
        open(&temp_dir(), &kp, &genesis).unwrap()
    }

    /// Run consensus until `done`, which must happen within a few epochs.
    fn run_until(node: &mut Node, done: impl Fn(&Node) -> bool) -> Vec<Block> {
        let mut blocks = Vec::new();
        for _ in 0..2_000 {
            if done(node) {
                return blocks;
            }
            assert!(node.needs_event(), "the node stopped before it was done");
            node.create_event().unwrap();
            blocks.extend(node.process_consensus());
        }
        panic!("not done after 2,000 events");
    }

    #[test]
    fn test_transactions_are_stored_once_and_unused_ones_leave_with_their_epoch() {
        let mut node = short_epoch_node();
        let user = fund(&mut node, 10_000_000);
        let stored = |node: &Node, tx: &Transaction| {
            let state = node.state.read().unwrap();
            state
                .storage()
                .contains(&tx_store::tx_data_key(&tx.encoding_hash()))
        };
        let ok = transfer(&user, 0, [9; 32], 500);
        node.add_transaction(ok.clone()).unwrap();
        // Signed, but its nonce is wrong: it rides in an event, no block
        // takes it. (Put straight into the mempool, past its checks.)
        let stale = transfer(&user, 7, [9; 32], 1);
        node.mempool.push(stale.hash(), stale.clone());
        let blocks = run_until(&mut node, |n| n.find_transaction(&ok.hash()).is_some());
        assert!(stored(&node, &ok) && stored(&node, &stale));

        // The block holds hashes, not a second copy.
        let height = node.find_transaction(&ok.hash()).unwrap().1.height;
        let record = node
            .state
            .read()
            .unwrap()
            .storage()
            .get(&block_key(height))
            .unwrap();
        assert!(record.len() < bincode::serialized_size(&ok).unwrap() as usize);
        assert!(node.get_block(height).unwrap().transactions.contains(&ok));
        assert!(blocks.iter().any(|b| b.transactions.contains(&ok)));

        // Idle, the node makes no events: keep it going to the epoch's end.
        let to_epoch = |node: &mut Node, epoch| {
            for _ in 0..200 {
                if node.consensus.epoch == epoch {
                    return;
                }
                node.create_event().unwrap();
                node.process_consensus();
            }
            panic!("epoch {epoch} never came");
        };
        to_epoch(&mut node, 1);
        assert!(!stored(&node, &stale), "unused, gone with its epoch");
        let events = node
            .state
            .read()
            .unwrap()
            .storage()
            .scan_prefix(&event_prefix(0));
        assert!(events.is_empty());
        // A replay of `ok` in the next epoch's events: refused again, but an
        // earlier block refers to it, so it stays.
        node.mempool.push(ok.hash(), ok.clone());
        to_epoch(&mut node, 2);
        assert!(stored(&node, &ok));
        let (found, _) = node.find_transaction(&ok.hash()).unwrap();
        assert_eq!(found, ok);
        assert!(node.get_block(height).unwrap().transactions.contains(&ok));
    }

    #[test]
    fn test_delegators_vote_with_their_validator_and_share_its_rewards() {
        let mut node = short_epoch_node();
        let me = node.key_pair.clone();
        let own = genesis_stake(&node, &me);
        let user = fund(&mut node, 10 * own);
        node.add_transaction(delegate_tx(&node, &user, 0, &me.address(), own))
            .unwrap();
        produce_blocks(&mut node);
        let (pooled, weight) = delegated_to(&node, &me.address());
        assert!(
            pooled >= own,
            "the delegation, and its share of that block's reward"
        );
        assert_eq!(weight, Some(own + pooled), "delegated coins vote");

        // A block's reward: the delegators' half of it, less commission.
        let other = fund(&mut node, 1_000_000);
        let mut transfer =
            Transaction::new_transfer(DEFAULT_CHAIN_ID, 0, other.address(), [9; 32], 1, 21_000, 1);
        transfer.sign(&other);
        node.add_transaction(transfer).unwrap();
        let validator_before = balance(&node, &me.address());
        let block = produce_blocks(&mut node).pop().unwrap();
        let (pooled_after, _) = delegated_to(&node, &me.address());
        let reward = block.header.reward as u128;
        let earned = reward * pooled as u128 / (own + pooled) as u128;
        let commission = node.params.delegation_commission_percent as u128;
        let to_delegators = (earned * (100 - commission) / 100) as u64;
        assert!(to_delegators > 0);
        assert_eq!(pooled_after - pooled, to_delegators);
        assert_eq!(
            balance(&node, &me.address()) - validator_before,
            block.header.reward - to_delegators,
            "the validator keeps the rest"
        );
        let staking_pool = pool(&node);
        assert!(block
            .transactions
            .iter()
            .any(|tx| tx.kind == TransactionKind::SystemReward
                && (tx.to, tx.value) == (staking_pool, to_delegators)));

        // A delegator cannot also stake, nor delegate to a second validator.
        let refused = [
            stake_tx(&node, &user, 1, 5_000),
            delegate_tx(&node, &user, 2, &[4; 32], 5_000),
        ];
        for tx in refused {
            let hash = tx.hash();
            node.add_transaction(tx).unwrap();
            produce_blocks(&mut node);
            assert!(!node.transaction_outcome(&hash).unwrap().success);
        }

        // Unstaking takes what the shares are worth then, with its weight.
        let (worth_before, _) = delegated_to(&node, &me.address());
        let unstake = unstake_tx(&node, &user, 3);
        let unstake_hash = unstake.hash();
        node.add_transaction(unstake).unwrap();
        produce_blocks(&mut node);
        let entry = node.unbonding[0].clone();
        assert_eq!(entry.address, user.address());
        assert_eq!(entry.delegated_to, Some(me.address()));
        // It says what ended: the delegation to `me`, and its amount.
        let logs = node.transaction_outcome(&unstake_hash).unwrap().logs;
        assert_eq!(logs.len(), 1, "{logs:?}");
        assert_eq!(logs[0].address, staking_pool);
        assert_eq!(
            logs[0].topics,
            vec![thunder_core::state::undelegate_topic(), me.address()]
        );
        assert_eq!(
            logs[0].data,
            thunder_vm::word_bytes(thunder_vm::Word::from(entry.delegated))
        );
        assert!(entry.delegated + 1 >= worth_before && entry.delegated <= worth_before);
        let (left, weight) = delegated_to(&node, &me.address());
        assert!(left <= 1, "only rounding is left");
        assert_eq!(weight, Some(own + left));
        assert_eq!(
            node.state.read().unwrap().delegation_of(&user.address()),
            None
        );

        let waiting = balance(&node, &user.address());
        run_until(&mut node, |n| n.unbonding.is_empty());
        assert_eq!(balance(&node, &user.address()), waiting + entry.delegated);
    }

    #[test]
    fn test_the_treasury_and_contract_creators_are_paid() {
        let kp = KeyPair::generate();
        let mut genesis = test_genesis(&[&kp]);
        let treasury = [0x77; 32];
        genesis.params.treasury = Some(treasury);
        let mut node = open(&temp_dir(), &kp, &genesis).unwrap();
        let dev = fund(&mut node, 10_000_000_000);
        let user = fund(&mut node, 10_000_000_000);

        let code = thunder_lang::compile_source(
            "contract Counter { state n: u256; fn bump() { self.n = self.n + 1; } }",
        )
        .unwrap();
        let mut deploy = Transaction::new_deploy(
            DEFAULT_CHAIN_ID,
            0,
            dev.address(),
            bincode::serialize(&code).unwrap(),
            3_000_000,
            1,
        );
        deploy.sign(&dev);
        node.add_transaction(deploy).unwrap();
        produce_blocks(&mut node);
        let contract = node
            .state
            .read()
            .unwrap()
            .derive_contract_address(&dev.address(), 0);
        assert_eq!(
            node.state.read().unwrap().contract_creator(&contract),
            Some(dev.address())
        );

        let (dev_before, treasury_before) =
            (balance(&node, &dev.address()), balance(&node, &treasury));
        let mut call = Transaction::new_call(
            DEFAULT_CHAIN_ID,
            0,
            user.address(),
            contract,
            0,
            b"bump".to_vec(),
            200_000,
            1,
        );
        call.sign(&user);
        let hash = call.hash();
        node.add_transaction(call).unwrap();
        let blocks = produce_blocks(&mut node);
        let outcome = node.transaction_outcome(&hash).unwrap();
        assert!(outcome.success, "{:?}", outcome.error);

        let block = blocks
            .iter()
            .find(|b| b.transactions.iter().any(|tx| tx.hash() == hash))
            .unwrap();
        let share =
            outcome.gas_used * block.header.base_fee * node.params.developer_share_percent / 100;
        assert!(share > 0);
        assert_eq!(balance(&node, &dev.address()), dev_before + share);
        // It paid the base fee only (no tip): the treasury's half is the
        // subsidy's other half, in every block.
        let subsidy = node.params.block_subsidy;
        assert_eq!(
            balance(&node, &treasury),
            treasury_before + blocks.len() as u64 * (subsidy - subsidy / 2)
        );
        let paid: Vec<(Address, u64)> = block
            .transactions
            .iter()
            .filter(|tx| tx.kind == TransactionKind::SystemReward)
            .map(|tx| (tx.to, tx.value))
            .collect();
        assert!(paid.contains(&(dev.address(), share)), "{paid:?}");
        assert!(
            paid.contains(&(treasury, subsidy - subsidy / 2)),
            "{paid:?}"
        );
    }

    #[test]
    fn test_unstaked_coins_unbond_before_they_are_paid_out() {
        let mut node = short_epoch_node();
        let start = 10_000_000u64;
        let user = fund(&mut node, start);
        node.add_transaction(stake_tx(&node, &user, 0, 5_000))
            .unwrap();
        produce_blocks(&mut node);
        assert_eq!(stake_of(&node, &user), Some(5_000));

        node.add_transaction(unstake_tx(&node, &user, 1)).unwrap();
        produce_blocks(&mut node);
        let unstaked_in = node.consensus.epoch;
        assert_eq!(stake_of(&node, &user), None);
        let entry = node.unbonding[0].clone();
        assert_eq!((entry.address, entry.amount()), (user.address(), 5_000));
        assert_eq!(
            entry.release_epoch,
            unstaked_in + node.params.unbonding_epochs
        );
        // Not paid yet: the coins wait in the pool, still slashable.
        let while_unbonding = balance(&node, &user.address());
        assert!(while_unbonding < start - 5_000);
        assert!(node.waits_for_an_epoch(), "rounds go on without traffic");

        let blocks = run_until(&mut node, |n| n.unbonding.is_empty());
        assert_eq!(node.consensus.epoch, entry.release_epoch + 1);
        assert_eq!(balance(&node, &user.address()), while_unbonding + 5_000);
        let release = blocks
            .iter()
            .flat_map(|b| &b.transactions)
            .find(|tx| tx.kind == TransactionKind::StakeRelease)
            .expect("the payout is recorded");
        assert_eq!((release.to, release.value), (user.address(), 5_000));
        // Nothing is left to wait for, so an idle chain rests again.
        assert!(!node.needs_event());
    }

    #[test]
    fn test_a_new_stake_starts_voting_without_traffic() {
        let mut node = short_epoch_node();
        let user = fund(&mut node, 10_000_000);
        node.add_transaction(stake_tx(&node, &user, 0, 5_000))
            .unwrap();
        produce_blocks(&mut node);
        run_until(&mut node, |n| {
            n.consensus.committee().get(&user.address()).is_some()
        });
        assert!(!node.needs_event());
    }

    #[test]
    fn test_stakes_below_the_minimum_add_up() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        node.add_transaction(stake_tx(&node, &user, 0, 600))
            .unwrap();
        produce_blocks(&mut node);
        assert_eq!(
            stake_of(&node, &user),
            None,
            "600 is below the minimum of 1,000"
        );
        node.add_transaction(stake_tx(&node, &user, 1, 600))
            .unwrap();
        produce_blocks(&mut node);
        assert_eq!(stake_of(&node, &user), Some(1_200));
    }

    #[test]
    fn test_before_the_upgrade_only_the_last_stake_counted() {
        // A network that has not switched StakeAddsUp on keeps its old
        // rule, so its blocks replay the same.
        let kp = KeyPair::generate();
        let mut genesis = test_genesis(&[&kp]);
        genesis.upgrades = Schedule::new();
        let mut node = open(&temp_dir(), &kp, &genesis).unwrap();
        let user = fund(&mut node, 10_000_000);
        for nonce in 0..2 {
            node.add_transaction(stake_tx(&node, &user, nonce, 600))
                .unwrap();
            produce_blocks(&mut node);
        }
        assert_eq!(stake_of(&node, &user), None);
    }

    #[test]
    fn test_nonces_and_funds_are_checked_before_the_signature() {
        let mut node = temp_node();
        let user = fund(&mut node, 1_000_000);
        // Far ahead: refused without a signature check (it is unsigned).
        let mut far = transfer(&user, 0, [9; 32], 1);
        far.nonce = 3;
        assert!(node.precheck(&far).unwrap_err().contains("nonce"));
        // In a peer's batch, nonces a few ahead may follow earlier ones.
        assert!(node.precheck_batched(&far).is_ok());
        far.nonce = MAX_PENDING_PER_SENDER as u64 + 1;
        assert!(node.precheck_batched(&far).is_err());
        // More than the balance: refused, as are system transactions.
        let rich = transfer(&user, 0, [9; 32], 2_000_000);
        assert!(node.precheck(&rich).unwrap_err().contains("Insufficient"));
        let reward = Transaction::new_system_reward(DEFAULT_CHAIN_ID, 0, user.address(), 1);
        assert!(node.precheck(&reward).is_err());
        assert!(node.precheck(&transfer(&user, 0, [9; 32], 1)).is_ok());
    }

    #[test]
    fn test_the_operator_sets_the_pending_limit_per_sender() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        assert!(node.set_max_pending_per_sender(0).is_err());
        assert!(node
            .set_max_pending_per_sender(MAX_PENDING_PER_SENDER_CEILING + 1)
            .is_err());
        assert_eq!(node.max_pending_per_sender(), MAX_PENDING_PER_SENDER);
        node.set_max_pending_per_sender(8).unwrap();
        for nonce in 0..8 {
            node.add_transaction(transfer(&user, nonce, [9; 32], 1))
                .unwrap();
        }
        let ninth = node.add_transaction(transfer(&user, 8, [9; 32], 1));
        assert!(ninth.unwrap_err().contains("Max 8 pending"));
        // A peer's batch may reach as far ahead as the limit, no further.
        let mut far = transfer(&user, 0, [9; 32], 1);
        far.nonce = 8;
        assert!(node.precheck_batched(&far).is_ok());
        far.nonce = 9;
        assert!(node.precheck_batched(&far).is_err());
        // Lowered again, the waiting ones stay; new ones wait their turn.
        node.set_max_pending_per_sender(2).unwrap();
        assert_eq!(node.mempool.pending_from(&user.address()), 8);
    }

    #[test]
    fn test_a_pending_transaction_can_be_replaced_by_a_better_offer() {
        let mut node = temp_node();
        let user = fund(&mut node, 1_000_000);
        let priced = |nonce: u64, amount: u64, price: u64| {
            let mut tx = Transaction::new_transfer(
                DEFAULT_CHAIN_ID,
                nonce,
                user.address(),
                [9; 32],
                amount,
                21_000,
                price,
            );
            tx.sign(&user);
            tx
        };
        let first = priced(0, 1, 10);
        node.add_transaction(first.clone()).unwrap();
        node.add_transaction(priced(1, 1, 10)).unwrap();
        // Less than 10% more: refused.
        let err = node.add_transaction(priced(0, 2, 10)).unwrap_err();
        assert!(err.contains("at least 11"), "{err}");
        // A replacement must still fit the balance with the others.
        assert!(node.add_transaction(priced(0, 900_000, 11)).is_err());
        let better = priced(0, 2, 11);
        node.add_transaction(better.clone()).unwrap();
        assert_eq!(node.mempool.len(), 2);
        assert!(!node.mempool.contains(&first.hash()));
        assert!(node.mempool.contains(&better.hash()));
        // The replacement is the one that runs.
        produce_blocks(&mut node);
        assert_eq!(balance(&node, &[9; 32]), 3);
        assert!(node.mempool.is_empty());
    }

    #[test]
    fn test_reward_records_sit_where_the_pool_code_reads_them() {
        // The slots credit_reward finds by name are those it used to write
        // by number, so running chains keep the same state.
        let node = temp_node();
        let state = node.state.read().unwrap();
        let compiled = state
            .contract(&state.system_contracts["StakingPool"])
            .unwrap();
        assert_eq!(
            compiled.state_slots.get("total_rewards_distributed"),
            Some(&2)
        );
        assert_eq!(compiled.state_slots.get("validator_rewards"), Some(&3));
    }

    #[test]
    fn test_the_state_commits_to_the_validator_records() {
        let dir = temp_dir();
        let kp = KeyPair::generate();
        let genesis = test_genesis(&[&kp]);
        let mut node = open(&dir, &kp, &genesis).unwrap();
        let user = fund(&mut node, 10_000_000);
        node.add_transaction(stake_tx(&node, &user, 0, 5_000))
            .unwrap();
        produce_blocks(&mut node);
        let committed = node.state.read().unwrap().validator_commitment();
        assert_eq!(committed, Some(node.validator_commitment()));
        // The records live in the node's metadata, outside the state, so
        // the state root alone cannot catch a change to them: records that
        // do not match the commitment are refused at start.
        node.tombstoned.insert([5; 32]);
        let meta = node.encode_meta();
        node.state
            .write()
            .unwrap()
            .commit_with(vec![(META_KEY.to_vec(), Some(meta))]);
        drop(node);
        assert!(matches!(
            open(&dir, &kp, &genesis),
            Err(NodeError::CorruptState)
        ));
    }

    #[test]
    fn test_validators_that_derive_other_records_disagree_on_the_block() {
        // Two copies of one validator, given the same transaction: the same
        // block, unless one holds other validator records.
        let kp = KeyPair::generate();
        let genesis = test_genesis(&[&kp]);
        let user = KeyPair::generate();
        let block_of = |tombstone: bool| {
            let mut node = open(&temp_dir(), &kp, &genesis).unwrap();
            node.state
                .write()
                .unwrap()
                .set_account(&user.address(), Account::with_balance(1_000_000));
            if tombstone {
                node.tombstoned.insert([5; 32]);
            }
            let tx = transfer(&user, 0, [9; 32], 1);
            node.build_block(1, 1, &[tx], None, &[]).unwrap()
        };
        let (a, b, c) = (block_of(false), block_of(false), block_of(true));
        assert_eq!(a.header.state_root, b.header.state_root);
        assert_ne!(a.header.state_root, c.header.state_root);
    }

    #[test]
    fn test_underfunded_stakes_do_not_inflate_validator_stake() {
        let mut node = temp_node();
        // Enough for ONE stake of 1,000,000 plus gas: the mempool refuses
        // the others, which together promise more than the balance.
        let user = fund(&mut node, 1_300_000);
        node.add_transaction(stake_tx(&node, &user, 0, 1_000_000))
            .unwrap();
        for nonce in 1..5 {
            assert!(node
                .add_transaction(stake_tx(&node, &user, nonce, 1_000_000))
                .is_err());
        }
        produce_blocks(&mut node);
        assert_eq!(stake_of(&node, &user), Some(1_000_000));
    }

    fn priced_transfer(kp: &KeyPair, nonce: u64, price: u64) -> Transaction {
        let mut tx = Transaction::new_transfer(
            DEFAULT_CHAIN_ID,
            nonce,
            kp.address(),
            [9; 32],
            5,
            21_000,
            price,
        );
        tx.sign(kp);
        tx
    }

    #[test]
    fn test_the_base_fee_is_burned_and_tips_pay_the_validator() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        let base = node.next_base_fee();
        node.add_transaction(priced_transfer(&user, 0, base + 4))
            .unwrap();
        let blocks = produce_blocks(&mut node);
        let header = &blocks[0].header;
        assert_eq!(header.base_fee, base);
        assert_eq!(header.gas_used, 21_000);
        assert!(header.tx_bytes > 0);
        // Half of the tip and of the subsidy; the base fee is all burned.
        assert_eq!(header.reward, (21_000 * 4 + node.params.block_subsidy) / 2);
        assert_eq!(
            node.next_base_fee(),
            thunder_core::fees::next_base_fee(header)
        );
    }

    #[test]
    fn test_an_offer_below_the_base_fee_waits() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        node.latest.header.base_fee = 80; // as after busy blocks
        let base = node.next_base_fee();
        assert_eq!(base, 70, "an empty block lowers it by 1/8");
        let error = node
            .add_transaction(priced_transfer(&user, 0, base - 1))
            .unwrap_err();
        assert!(error.contains("below the base fee"), "{error}");
        node.add_transaction(priced_transfer(&user, 0, base))
            .unwrap();
        // One admitted at a lower base fee is kept, but not put in an event.
        node.latest.header.base_fee = 1_000;
        assert!(node.draft_event().payload.is_empty());
        assert_eq!(node.mempool.len(), 1);
    }

    #[test]
    fn test_a_full_mempool_takes_only_better_offers() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        for i in 0..MAX_MEMPOOL_TXS as u64 {
            let mut from = [0u8; 32];
            from[..8].copy_from_slice(&i.to_be_bytes());
            let tx = Transaction::new_transfer(DEFAULT_CHAIN_ID, 0, from, [9; 32], 1, 21_000, 3);
            node.mempool.push(tx.hash(), tx);
        }
        let error = node
            .add_transaction(priced_transfer(&user, 0, 3))
            .unwrap_err();
        assert!(error.contains("above 3"), "{error}");
        let better = priced_transfer(&user, 0, 4);
        node.add_transaction(better.clone()).unwrap();
        assert_eq!(node.mempool.len(), MAX_MEMPOOL_TXS);
        assert!(node.mempool.contains(&better.hash()));
    }

    #[test]
    fn test_transfers_carry_no_data() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        let mut tx =
            Transaction::new_transfer(DEFAULT_CHAIN_ID, 0, user.address(), [9; 32], 5, 21_000, 1);
        tx.data = vec![0; 100_000];
        tx.sign(&user);
        assert!(node
            .add_transaction(tx)
            .unwrap_err()
            .contains("at most 0 bytes"));
    }

    #[test]
    fn test_outcomes_of_transactions_are_kept() {
        let dir = temp_dir();
        let kp = KeyPair::generate();
        let genesis = test_genesis(&[&kp]);
        let mut node = open(&dir, &kp, &genesis).unwrap();
        // A stake that works, then a call to an account without code: it is
        // valid, so it goes into the block, but it fails when it runs.
        let user = fund(&mut node, 2_000_000);
        let mut call = Transaction::new_call(
            DEFAULT_CHAIN_ID,
            1,
            user.address(),
            [9; 32],
            0,
            vec![1],
            50_000,
            1,
        );
        call.sign(&user);
        let txs = vec![stake_tx(&node, &user, 0, 1_000_000), call];
        for tx in &txs {
            node.add_transaction(tx.clone()).unwrap();
        }
        let blocks = produce_blocks(&mut node);
        drop(node);

        let node = open(&dir, &kp, &genesis).unwrap();
        let ok = node.transaction_outcome(&txs[0].hash()).unwrap();
        assert!(ok.success && ok.error.is_none());
        assert!(ok.gas_used > 0 && ok.fee == ok.gas_used * txs[0].gas_price);
        let failed = node.transaction_outcome(&txs[1].hash()).unwrap();
        assert!(!failed.success && failed.error.is_some());
        // Rewards are not executed, so they have none.
        let reward = blocks[0].transactions.last().unwrap();
        assert_eq!(reward.kind, TransactionKind::SystemReward);
        assert_eq!(node.transaction_outcome(&reward.hash()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_the_last_validator_cannot_unstake() {
        let mut node = temp_node();
        let me = node.key_pair.clone();
        let genesis_pool = node.state.read().unwrap().system_contracts["GenesisPool"];

        // A later stake aimed at GenesisPool goes to StakingPool instead.
        let locked = stake_of(&node, &me).unwrap();
        let mut stake = stake_tx(&node, &me, 0, 5_000);
        stake.to = genesis_pool;
        stake.sign(&me);
        node.add_transaction(stake).unwrap();
        produce_blocks(&mut node);
        assert_eq!(stake_of(&node, &me), Some(locked + 5_000));
        assert_eq!(balance(&node, &genesis_pool), locked);

        // Without a validator the chain would stop for good.
        let error = node.add_transaction(unstake_tx(&node, &me, 1)).unwrap_err();
        assert!(error.contains("last validator"), "{error}");
    }

    #[test]
    fn test_genesis_stake_unbonds_like_any_other() {
        // Two genesis validators; the first holds almost all the stake, so
        // its node decides alone.
        let (me, other) = (KeyPair::generate(), KeyPair::generate());
        let mut genesis = test_genesis(&[&me, &other]);
        genesis.params.epoch_rounds = 10;
        genesis.validators[1].stake = 1_000;
        genesis.validators[1].balance = 1_000_000;
        let mut node = open(&temp_dir(), &me, &genesis).unwrap();

        node.add_transaction(unstake_tx(&node, &other, 0)).unwrap();
        produce_blocks(&mut node);
        assert_eq!(stake_of(&node, &other), None);
        assert_eq!(genesis_stake(&node, &other), 0);
        assert_eq!(node.unbonding[0].genesis, 1_000);
        let after_fee = balance(&node, &other.address());
        run_until(&mut node, |n| n.unbonding.is_empty());
        assert_eq!(balance(&node, &other.address()), after_fee + 1_000);
    }

    // ── Blocks ─────────────────────────────────────────────────────────

    /// Several validators exchanging events in memory.
    struct Network {
        keys: Vec<KeyPair>,
        nodes: Vec<Node>,
        genesis: Genesis,
    }

    impl Network {
        fn new(size: usize) -> Self {
            let keys: Vec<KeyPair> = (0..size).map(|_| KeyPair::generate()).collect();
            let genesis = test_genesis(&keys.iter().collect::<Vec<_>>());
            let nodes = keys
                .iter()
                .map(|kp| open(&temp_dir(), kp, &genesis).unwrap())
                .collect();
            Self {
                keys,
                nodes,
                genesis,
            }
        }

        /// Each node in turn pulls everything from its neighbour, then speaks.
        fn step(&mut self) {
            for to in 0..self.nodes.len() {
                let from = (to + 1) % self.nodes.len();
                if self.nodes[from].consensus.epoch == self.nodes[to].consensus.epoch {
                    let missing: Vec<Event> = self.nodes[from]
                        .events_after(&[], usize::MAX)
                        .into_iter()
                        .filter(|e| self.nodes[to].consensus.dag.get(&e.hash).is_none())
                        .collect();
                    for event in missing {
                        self.nodes[to].add_event(event).unwrap();
                    }
                }
                self.nodes[to].create_event().unwrap();
                self.nodes[to].process_consensus();
            }
        }
    }

    #[test]
    fn test_validators_agree_on_transactions_without_their_key() {
        let mut net = Network::new(3);
        let sender = net.keys[0].clone();
        let staker = KeyPair::generate();
        // Unknown to the chain yet: refused without the key.
        let early = transfer(&sender, 0, staker.address(), 1_000_000).without_public_key();
        assert!(net.nodes[1].add_transaction(early).is_err());

        // The first one carries it; later ones, sent elsewhere, need not.
        let first = transfer(&sender, 0, staker.address(), 1_000_000);
        net.nodes[1].add_transaction(first).unwrap();
        let mut steps = 0;
        while net.nodes.iter().any(|n| {
            n.recorded_key(&transfer(&sender, 1, [9; 32], 1).without_public_key())
                .is_none()
        }) {
            net.step();
            steps += 1;
            assert!(steps < 30, "the first transfer never ran");
        }
        for nonce in 1..3 {
            let tx = transfer(&sender, nonce, [9; 32], 100).without_public_key();
            net.nodes[2].add_transaction(tx).unwrap();
        }
        // A new validator whose stake leaves its key out: registered with
        // the key its first transaction recorded.
        let hello = transfer(&staker, 0, [9; 32], 1);
        net.nodes[0].add_transaction(hello).unwrap();
        while net.nodes.iter().any(|n| {
            n.state
                .read()
                .unwrap()
                .public_key(&staker.address())
                .is_none()
        }) {
            net.step();
            steps += 1;
            assert!(steps < 60, "the staker's first transfer never ran");
        }
        let stake = stake_tx(&net.nodes[0], &staker, 1, 5_000).without_public_key();
        net.nodes[0].add_transaction(stake).unwrap();
        while net
            .nodes
            .iter()
            .any(|n| n.validator_set.get(&staker.address()).is_none())
        {
            net.step();
            steps += 1;
            assert!(steps < 90, "the stake never ran");
        }

        for node in &net.nodes {
            let state = node.state.read().unwrap();
            assert_eq!(state.get_account(&sender.address()).nonce, 3);
            drop(state);
            let registered = node.validator_set.get(&staker.address()).unwrap();
            assert_eq!(registered.public_key, staker.public_key());
        }
        let height = net.nodes.iter().map(Node::height).min().unwrap();
        let mut keyless = 0;
        for h in 1..=height {
            let blocks: Vec<Block> = net.nodes.iter().map(|n| n.get_block(h).unwrap()).collect();
            assert!(
                blocks.iter().all(|b| b.hash() == blocks[0].hash()),
                "disagree at {h}"
            );
            keyless += blocks[0]
                .transactions
                .iter()
                .filter(|tx| !tx.kind.is_system() && !tx.carries_public_key())
                .count();
        }
        assert_eq!(keyless, 3, "kept without their keys in the blocks");
    }

    #[test]
    fn test_validators_derive_identical_blocks_and_a_newcomer_can_verify_them() {
        let mut net = Network::new(3);
        let sender = net.keys[0].clone();
        for nonce in 0..3 {
            // Submitted to one node only.
            let tx = transfer(&sender, nonce, [9; 32], 100);
            net.nodes[1].add_transaction(tx).unwrap();
        }
        let stake = stake_tx(&net.nodes[2], &net.keys[1], 0, 5_000);
        net.nodes[2].add_transaction(stake).unwrap();
        for _ in 0..12 {
            net.step();
        }

        let height = net.nodes.iter().map(Node::height).min().unwrap();
        assert!(height >= 1);
        for h in 1..=height {
            let hashes: BTreeSet<Hash> = net
                .nodes
                .iter()
                .map(|n| n.get_block(h).unwrap().hash())
                .collect();
            assert_eq!(hashes.len(), 1, "validators disagree at height {h}");
        }
        assert_eq!(balance(&net.nodes[0], &[9; 32]), 300);

        // A new node verifies the blocks without seeing any event.
        let mut late = open(&temp_dir(), &KeyPair::generate(), &net.genesis).unwrap();
        for h in 1..=height {
            let mut block = net.nodes[0].get_block(h).unwrap().clone();
            assert_eq!(late.import_block(&block), Err(BlockError::NotFinal));
            block.sign(&net.keys[1]);
            block.sign(&net.keys[2]);
            late.import_block(&block).unwrap();
        }
        assert_eq!(late.latest_block().hash(), {
            net.nodes[0].get_block(height).unwrap().hash()
        });
        assert_eq!(balance(&late, &[9; 32]), 300);
    }

    fn genesis_stake(node: &Node, kp: &KeyPair) -> u64 {
        node.state
            .read()
            .unwrap()
            .pool_stake("GenesisPool", &kp.address())
    }

    #[test]
    fn test_unstaking_does_not_escape_slashing() {
        let mut net = Network::new(4);
        let cheater = net.keys[3].clone();
        for _ in 0..6 {
            net.step();
        }
        let staked = genesis_stake(&net.nodes[0], &cheater);
        let genesis_pool = net.nodes[0].state.read().unwrap().system_contracts["GenesisPool"];
        let pool_before = balance(&net.nodes[0], &genesis_pool);

        // The cheater unstakes first, then forks while it still votes.
        let unstake = unstake_tx(&net.nodes[0], &cheater, 0);
        net.nodes[0].add_transaction(unstake).unwrap();
        let mut steps = 0;
        while net.nodes.iter().any(|n| n.unbonding.is_empty()) {
            net.step();
            steps += 1;
            assert!(steps < 40, "the unstake never ran");
        }
        assert!(net.nodes[0]
            .consensus
            .committee()
            .get(&cheater.address())
            .is_some());
        let original = net.nodes[0]
            .consensus
            .dag
            .latest_event(&cheater.address())
            .unwrap()
            .event
            .clone();
        let fork = Event::new_signed(
            &cheater,
            &net.nodes[0].network_id(),
            original.epoch,
            original.self_parent,
            original.other_parent,
            vec![],
            original.timestamp + 1,
        );
        net.nodes[0].add_event(fork).unwrap();
        while net
            .nodes
            .iter()
            .any(|n| !n.tombstoned.contains(&cheater.address()))
        {
            net.step();
            steps += 1;
            assert!(steps < 80, "the fork was never punished");
        }

        let cut = staked * net.nodes[0].params.slash_percent / 100;
        for node in &net.nodes {
            let entry = &node.unbonding[0];
            assert_eq!(entry.address, cheater.address());
            assert_eq!(entry.genesis, staked - cut, "the unbonding stake is cut");
            assert_eq!(balance(node, &genesis_pool), pool_before - cut, "burned");
        }
    }

    fn partial_unstake_tx(node: &Node, kp: &KeyPair, nonce: u64, amount: u64) -> Transaction {
        let mut tx = Transaction::new_partial_unstake(
            DEFAULT_CHAIN_ID,
            nonce,
            kp.address(),
            pool(node),
            amount,
            200_000,
            1,
        );
        tx.sign(kp);
        tx
    }

    /// Runs `tx` in the next blocks; whether it succeeded.
    fn run_tx(node: &mut Node, make: impl FnOnce(&Node) -> Transaction) -> bool {
        let tx = make(node);
        let hash = tx.hash();
        node.add_transaction(tx).unwrap();
        produce_blocks(node);
        node.transaction_outcome(&hash).unwrap().success
    }

    #[test]
    fn test_part_of_a_stake_can_be_unstaked() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        assert!(run_tx(&mut node, |n| stake_tx(n, &user, 0, 5_000)));
        assert_eq!(stake_of(&node, &user), Some(5_000));

        assert!(run_tx(&mut node, |n| partial_unstake_tx(
            n, &user, 1, 1_500
        )));
        assert_eq!(stake_of(&node, &user), Some(3_500), "it stays a validator");
        let state = node.state.read().unwrap();
        assert_eq!(state.pool_stake("StakingPool", &user.address()), 3_500);
        drop(state);
        let entry = node.unbonding.last().unwrap().clone();
        assert_eq!(
            (entry.address, entry.pool, entry.genesis, entry.delegated),
            (user.address(), 1_500, 0, 0)
        );

        // Not below the minimum (1,000), nor more than there is.
        assert!(!run_tx(&mut node, |n| partial_unstake_tx(
            n, &user, 2, 3_000
        )));
        assert!(!run_tx(&mut node, |n| partial_unstake_tx(
            n, &user, 3, 3_501
        )));
        assert!(!run_tx(&mut node, |n| partial_unstake_tx(n, &user, 4, 0)));
        assert_eq!(stake_of(&node, &user), Some(3_500));
        // All of what is left, named as an amount: it leaves.
        assert!(run_tx(&mut node, |n| partial_unstake_tx(
            n, &user, 5, 3_500
        )));
        assert_eq!(stake_of(&node, &user), None);
        assert_eq!(node.unbonding.last().unwrap().pool, 3_500);
        let waiting: u64 = node
            .unbonding
            .iter()
            .filter(|u| u.address == user.address())
            .map(|u| u.pool)
            .sum();
        assert_eq!(waiting, 5_000, "every coin staked is unbonding once");
    }

    #[test]
    fn test_part_of_a_delegation_can_be_undelegated() {
        let mut node = temp_node();
        let me = node.key_pair.address();
        let user = fund(&mut node, 10_000_000);
        assert!(run_tx(&mut node, |n| delegate_tx(n, &user, 0, &me, 3_000)));
        let worth = |node: &Node| {
            node.state
                .read()
                .unwrap()
                .delegated_amount(&user.address())
                .map(|(_, worth)| worth)
        };
        let before = worth(&node).unwrap();
        let weight_before = node.validator_set.get(&me).unwrap().stake;
        let unstake = partial_unstake_tx(&node, &user, 1, 1_000);
        let hash = unstake.hash();
        assert!(run_tx(&mut node, |_| unstake));
        let entry = node.unbonding.last().unwrap().clone();
        assert_eq!((entry.delegated, entry.delegated_to), (1_000, Some(me)));
        let after = worth(&node).unwrap();
        assert!(
            after <= before - 1_000 && after + 1 >= before - 1_000,
            "{before} → {after}"
        );
        assert_eq!(
            node.validator_set.get(&me).unwrap().stake,
            weight_before - 1_000
        );
        let logs = node.transaction_outcome(&hash).unwrap().logs;
        assert_eq!(
            logs[0].topics,
            vec![thunder_core::state::undelegate_topic(), me]
        );
        assert_eq!(
            logs[0].data,
            thunder_vm::word_bytes(thunder_vm::Word::from(1_000u64))
        );

        // More than it is worth: refused. The rest: the delegation ends.
        assert!(!run_tx(&mut node, |n| partial_unstake_tx(
            n,
            &user,
            2,
            after + 1
        )));
        assert!(run_tx(&mut node, |n| partial_unstake_tx(
            n,
            &user,
            3,
            worth(n).unwrap()
        )));
        assert_eq!(worth(&node), None);
    }

    #[test]
    fn test_the_last_validator_may_unstake_only_part() {
        let mut node = temp_node();
        let me = node.key_pair.clone();
        let own = genesis_stake(&node, &me);
        node.state
            .write()
            .unwrap()
            .set_account(&me.address(), Account::with_balance(1_000_000));
        let all = unstake_tx(&node, &me, 0);
        assert!(node
            .add_transaction(all)
            .unwrap_err()
            .contains("last validator"));
        let everything = partial_unstake_tx(&node, &me, 0, own);
        assert!(node
            .add_transaction(everything)
            .unwrap_err()
            .contains("last validator"));
        // From GenesisPool: there is no StakingPool stake.
        assert!(run_tx(&mut node, |n| partial_unstake_tx(
            n,
            &me,
            0,
            own - 1_000
        )));
        assert_eq!(stake_of(&node, &me), Some(1_000));
        assert_eq!(genesis_stake(&node, &me), 1_000);
        assert_eq!(node.unbonding.last().unwrap().genesis, own - 1_000);
    }

    #[test]
    fn test_before_the_upgrade_a_partial_unstake_is_refused() {
        // Old nodes would run it as an unstake of everything.
        let kp = KeyPair::generate();
        let mut genesis = test_genesis(&[&kp]);
        genesis.upgrades = Schedule::new();
        let mut node = open(&temp_dir(), &kp, &genesis).unwrap();
        let user = fund(&mut node, 10_000_000);
        assert!(run_tx(&mut node, |n| stake_tx(n, &user, 0, 5_000)));
        let partial = partial_unstake_tx(&node, &user, 1, 1_000);
        assert!(node
            .add_transaction(partial)
            .unwrap_err()
            .contains("not on yet"));
    }

    #[test]
    fn test_a_validator_may_not_stake_itself_above_a_third() {
        let mut net = Network::new(4);
        let validator = net.keys[0].clone();
        let own = net.nodes[0]
            .validator_set
            .get(&validator.address())
            .unwrap()
            .stake;
        for node in &mut net.nodes {
            node.state
                .write()
                .unwrap()
                .set_account(&validator.address(), Account::with_balance(2 * own));
        }
        let nonce_is = |net: &Network, n: u64| {
            net.nodes.iter().all(|node| {
                node.state
                    .read()
                    .unwrap()
                    .get_account(&validator.address())
                    .nonce
                    == n
            })
        };
        // own + s > 33% of (4·own + s) once s > ~0.48·own.
        let tx = stake_tx(&net.nodes[0], &validator, 0, own / 2);
        net.nodes[0].add_transaction(tx).unwrap();
        while !nonce_is(&net, 1) {
            net.step();
        }
        for node in &net.nodes {
            assert_eq!(
                node.validator_set.get(&validator.address()).unwrap().stake,
                own
            );
        }
        let tx = stake_tx(&net.nodes[0], &validator, 1, own / 5);
        net.nodes[0].add_transaction(tx).unwrap();
        while !nonce_is(&net, 2) {
            net.step();
        }
        for node in &net.nodes {
            assert_eq!(
                node.validator_set.get(&validator.address()).unwrap().stake,
                own + own / 5
            );
        }
    }

    #[test]
    fn test_a_delegation_may_not_lift_a_validator_above_a_third() {
        let mut net = Network::new(4);
        let validator = net.keys[0].address();
        let own = net.nodes[0].validator_set.get(&validator).unwrap().stake;
        let total = net.nodes[0].validator_set.total_stake();
        assert_eq!(total, 4 * own, "four equal validators");
        let delegator = KeyPair::generate();
        for node in &mut net.nodes {
            node.state
                .write()
                .unwrap()
                .set_account(&delegator.address(), Account::with_balance(2 * own));
        }
        // own + d > 33% of (4·own + d) once d > ~0.48·own.
        let too_much = own / 2;
        let tx = delegate_tx(&net.nodes[0], &delegator, 0, &validator, too_much);
        net.nodes[0].add_transaction(tx).unwrap();
        let ran = |net: &Network| {
            net.nodes.iter().all(|n| {
                n.state
                    .read()
                    .unwrap()
                    .get_account(&delegator.address())
                    .nonce
                    == 1
            })
        };
        while !ran(&net) {
            net.step();
        }
        for node in &net.nodes {
            assert!(node
                .state
                .read()
                .unwrap()
                .delegation_of(&delegator.address())
                .is_none());
            assert_eq!(node.validator_set.get(&validator).unwrap().stake, own);
        }
        // A smaller one fits.
        let fits = own / 5;
        let tx = delegate_tx(&net.nodes[0], &delegator, 1, &validator, fits);
        net.nodes[0].add_transaction(tx).unwrap();
        while net.nodes.iter().any(|n| {
            n.state
                .read()
                .unwrap()
                .delegation_of(&delegator.address())
                .is_none()
        }) {
            net.step();
        }
        for node in &net.nodes {
            // The delegation, and any reward its pool earned since: blocks
            // the validator proposed after it add to both.
            let (pooled, weight) = delegated_to(node, &validator);
            assert!(pooled >= fits && pooled < fits + own / 1_000, "{pooled}");
            assert_eq!(weight, Some(own + pooled));
        }
    }

    #[test]
    fn test_delegators_are_slashed_with_their_validator() {
        let mut net = Network::new(4);
        let cheater = net.keys[3].clone();
        for _ in 0..6 {
            net.step();
        }
        // One delegator stays, one leaves before the fork: both lose 10%.
        let (stays, leaves) = (KeyPair::generate(), KeyPair::generate());
        let amount = 1_000_000_000;
        for kp in [&stays, &leaves] {
            for node in &mut net.nodes {
                node.state
                    .write()
                    .unwrap()
                    .set_account(&kp.address(), Account::with_balance(10 * amount));
            }
        }
        for kp in [&stays, &leaves] {
            let tx = delegate_tx(&net.nodes[0], kp, 0, &cheater.address(), amount);
            net.nodes[0].add_transaction(tx).unwrap();
        }
        let leaving = unstake_tx(&net.nodes[0], &leaves, 1);
        let mut steps = 0;
        while net.nodes.iter().any(|n| {
            n.state
                .read()
                .unwrap()
                .delegation_of(&leaves.address())
                .is_none()
        }) {
            net.step();
            steps += 1;
            assert!(steps < 40, "the delegations never ran");
        }
        net.nodes[0].add_transaction(leaving).unwrap();
        while net.nodes.iter().any(|n| n.unbonding.is_empty()) {
            net.step();
            steps += 1;
            assert!(steps < 80, "the unstake never ran");
        }
        let pooled = delegated_to(&net.nodes[0], &cheater.address()).0;
        let leaving_with = net.nodes[0].unbonding[0].delegated;

        let original = net.nodes[0]
            .consensus
            .dag
            .latest_event(&cheater.address())
            .unwrap()
            .event
            .clone();
        let fork = Event::new_signed(
            &cheater,
            &net.nodes[0].network_id(),
            original.epoch,
            original.self_parent,
            original.other_parent,
            vec![],
            original.timestamp + 1,
        );
        net.nodes[0].add_event(fork).unwrap();
        while net
            .nodes
            .iter()
            .any(|n| !n.tombstoned.contains(&cheater.address()))
        {
            net.step();
            steps += 1;
            assert!(steps < 160, "the fork was never punished");
        }

        let percent = net.nodes[0].params.slash_percent;
        for node in &net.nodes {
            let pool = node
                .state
                .read()
                .unwrap()
                .delegation_pool(&cheater.address());
            assert!(pool.closed, "it takes no new delegations");
            assert!(
                pool.amount <= pooled - pooled * percent / 100,
                "the pool is cut"
            );
            let entry = node
                .unbonding
                .iter()
                .find(|e| e.address == leaves.address())
                .unwrap();
            assert_eq!(entry.delegated, leaving_with - leaving_with * percent / 100);
        }
    }

    #[test]
    fn test_equivocation_is_slashed_identically_on_every_node() {
        let mut net = Network::new(4);
        let cheater = net.keys[3].clone();
        // Events travel one neighbour per step: 4 steps reach node 0.
        for _ in 0..6 {
            net.step();
        }
        let locked = genesis_stake(&net.nodes[0], &cheater);
        assert!(locked > 0);
        let genesis_pool = net.nodes[0].state.read().unwrap().system_contracts["GenesisPool"];
        let pool_before = balance(&net.nodes[0], &genesis_pool);

        // The cheater signs a second version of an event node 0 already has.
        let original = net.nodes[0]
            .consensus
            .dag
            .latest_event(&cheater.address())
            .unwrap()
            .event
            .clone();
        let fork = Event::new_signed(
            &cheater,
            &net.nodes[0].network_id(),
            original.epoch,
            original.self_parent,
            original.other_parent,
            vec![],
            original.timestamp + 1,
        );
        net.nodes[0].add_event(fork).unwrap();

        let mut steps = 0;
        while net
            .nodes
            .iter()
            .any(|n| !n.tombstoned.contains(&cheater.address()))
        {
            net.step();
            steps += 1;
            assert!(steps < 40, "the fork was never punished");
        }
        for _ in 0..3 {
            net.step(); // let the last blocks reach everyone
        }

        let height = net.nodes.iter().map(Node::height).min().unwrap();
        let slashing: Vec<u64> = (1..=height)
            .filter(|h| !net.nodes[0].get_block(*h).unwrap().evidence.is_empty())
            .collect();
        assert_eq!(slashing.len(), 1, "punished exactly once");
        for h in 1..=height {
            let hashes: BTreeSet<Hash> = net
                .nodes
                .iter()
                .map(|n| n.get_block(h).unwrap().hash())
                .collect();
            assert_eq!(hashes.len(), 1, "validators disagree at height {h}");
        }
        let cut = locked * net.nodes[0].params.slash_percent / 100;
        for node in &net.nodes {
            assert!(node.validator_set.get(&cheater.address()).is_none());
            assert_eq!(genesis_stake(node, &cheater), locked - cut);
            assert_eq!(balance(node, &genesis_pool), pool_before - cut, "burned");
            assert!(node.pending_evidence.is_empty());
        }

        // A newcomer checks the proof itself when importing the blocks.
        let mut late = open(&temp_dir(), &KeyPair::generate(), &net.genesis).unwrap();
        for h in 1..=height {
            let mut block = net.nodes[0].get_block(h).unwrap().clone();
            for kp in &net.keys[..3] {
                block.sign(kp);
            }
            if h == slashing[0] {
                let mut without = block.clone();
                without.evidence.clear();
                assert_eq!(
                    late.import_block(&without),
                    Err(BlockError::InvalidExecution)
                );
                let mut swapped = block.clone();
                let proof = swapped.evidence[0].clone();
                swapped.evidence[0] = EquivocationProof {
                    first: proof.second,
                    second: proof.first,
                };
                assert_eq!(
                    late.import_block(&swapped),
                    Err(BlockError::InvalidExecution)
                );
                assert!(late.tombstoned.is_empty(), "failed import is rolled back");
            }
            late.import_block(&block).unwrap();
        }
        assert!(late.tombstoned.contains(&cheater.address()));
        assert_eq!(genesis_stake(&late, &cheater), locked - cut);

        // Neither a restart nor a new stake brings the cheater back.
        let dir = temp_dir();
        drop(late);
        let mut node = open(&dir, &cheater, &net.genesis).unwrap();
        for h in 1..=height {
            let mut block = net.nodes[0].get_block(h).unwrap().clone();
            for kp in &net.keys[..3] {
                block.sign(kp);
            }
            node.import_block(&block).unwrap();
        }
        drop(node);
        let node = open(&dir, &cheater, &net.genesis).unwrap();
        assert!(node.tombstoned.contains(&cheater.address()));
        let mut node = node;
        node.update_validator_set(
            &stake_tx(&node, &cheater, 0, 50_000),
            FeatureSet::NONE,
            None,
        );
        assert!(node.validator_set.get(&cheater.address()).is_none());
    }

    #[test]
    fn test_blocks_live_on_disk_and_transactions_are_indexed() {
        let dir = temp_dir();
        let me = KeyPair::generate();
        let genesis = test_genesis(&[&me]);
        let mut node = open(&dir, &me, &genesis).unwrap();
        let (alice, bob) = ([0xa1; 32], [0xb0; 32]);
        let mut sent = Vec::new();
        for nonce in 0..5 {
            let to = if nonce % 2 == 0 { alice } else { bob };
            let tx = transfer(&me, nonce, to, 10 + nonce);
            sent.push(tx.clone());
            node.add_transaction(tx).unwrap();
            produce_blocks(&mut node);
        }
        let height = node.height();
        assert!(height >= 5);

        let check = |node: &Node| {
            for tx in &sent {
                let (found, header) = node.find_transaction(&tx.hash()).expect("indexed");
                assert_eq!(&found, tx);
                assert_eq!(
                    node.get_block(header.height).unwrap().transactions[0],
                    found
                );
            }
            assert!(node.find_transaction(&[0x55; 32]).is_none());
            // Newest first, only the address's own transactions.
            let history = node.transactions_of(&alice, 10);
            let values: Vec<u64> = history.iter().map(|(tx, _)| tx.value).collect();
            assert_eq!(values, vec![14, 12, 10]);
            assert_eq!(node.transactions_of(&alice, 2).len(), 2);
            // Its transfers, plus its genesis stake and the block rewards it got.
            let own = node.transactions_of(&me.address(), 1_000);
            let kinds = |kind| own.iter().filter(|(tx, _)| tx.kind == kind).count();
            assert_eq!(kinds(TransactionKind::Transfer), 5);
            assert_eq!(kinds(TransactionKind::Stake), 1);
            assert_eq!(kinds(TransactionKind::SystemReward), height as usize);
            // Every reward has its own hash, and the index finds each one.
            for (tx, header) in own
                .iter()
                .filter(|(tx, _)| tx.kind == TransactionKind::SystemReward)
            {
                let (_, found) = node.find_transaction(&tx.hash()).unwrap();
                assert_eq!(found.height, header.height);
            }
            assert!(node.transactions_of(&[0x77; 32], 10).is_empty());
        };
        check(&node);

        // A signature arriving after a restart still completes the certificate.
        let other = KeyPair::generate();
        let block = node.get_block(height).unwrap();
        assert_eq!(block.certificate.len(), 1);
        drop(node);
        let mut node = open(&dir, &me, &genesis).unwrap();
        check(&node);
        assert_eq!(node.get_block(height).unwrap().hash(), block.hash());
        assert_eq!(node.get_block(height).unwrap().certificate.len(), 1);
        assert!(node.first_uncertified_height().is_none());
        let mut copy = block.clone();
        copy.sign(&other);
        let foreign = copy.certificate.pop().unwrap();
        assert!(!node.add_block_signature(height, foreign), "not a member");
        let own = node.get_block(height - 1).unwrap().certificate[0].clone();
        assert!(
            !node.add_block_signature(height - 1, own),
            "already counted"
        );
        assert!(node.get_block(height + 1).is_none());
    }

    #[test]
    fn test_only_two_epochs_of_blocks_stay_in_memory() {
        let mut node = temp_node();
        while node.consensus.epoch < 3 {
            node.create_event().unwrap();
            node.process_consensus();
        }
        let me = node.key_pair.clone();
        node.add_transaction(transfer(&me, 0, [9; 32], 5)).unwrap();
        produce_blocks(&mut node);
        assert!(node
            .recent
            .values()
            .all(|b| b.epoch + 1 >= node.consensus.epoch));
        assert!(node.recent.len() <= 2 * node.params.epoch_rounds as usize);
        // Older blocks are still served, from disk.
        assert_eq!(node.get_block(1).unwrap().header.epoch, 0);
        assert!(!node.recent.contains_key(&1));
    }

    #[test]
    fn test_large_backlog_respects_the_round_budget() {
        let mut net = Network::new(4);
        let senders = net.keys.clone();
        let per_sender = 5; // the mempool's limit per address
        for sender in &senders {
            for nonce in 0..per_sender {
                // 250 KB each: 5 MB in all, 2.5 times one member's round budget.
                let mut tx = Transaction::new_call(
                    DEFAULT_CHAIN_ID,
                    nonce,
                    sender.address(),
                    [9; 32],
                    0,
                    vec![b'x'; 250_000],
                    // The intrinsic gas of 250,000 bytes of call data.
                    4_100_000,
                    1,
                );
                tx.sign(sender);
                // All at one node: it alone must spread them over rounds.
                net.nodes[0].add_transaction(tx).unwrap();
            }
        }
        let executed = |node: &Node| {
            let state = node.state.read().unwrap();
            senders
                .iter()
                .all(|kp| state.get_account(&kp.address()).nonce == per_sender)
        };
        let mut steps = 0;
        // `step` unwraps every event: none may be refused by another node.
        while !net.nodes.iter().all(executed) {
            net.step();
            steps += 1;
            assert!(steps < 60, "backlog never cleared");
        }
        let rounds = net.nodes[0].consensus.last_decided_round();
        assert!(rounds >= 3, "had to span several rounds, took {rounds}");
        let budget = net.nodes[0].consensus.round_budget();
        let most = net.nodes[0]
            .consensus
            .dag
            .events()
            .map(|e| e.bytes_in_round)
            .max()
            .unwrap();
        assert!(most <= budget && most > budget / 2, "{most} of {budget}");
    }

    #[test]
    fn test_decided_events_leave_memory_but_still_sync() {
        let mut net = Network::new(3);
        let sender = net.keys[0].clone();
        for nonce in 0..3 {
            let mut tx = Transaction::new_call(
                DEFAULT_CHAIN_ID,
                nonce,
                sender.address(),
                [9; 32],
                0,
                vec![b'x'; 50_000],
                900_000,
                1,
            );
            tx.sign(&sender);
            net.nodes[0].add_transaction(tx).unwrap();
        }
        for _ in 0..12 {
            net.step();
        }
        let node = &net.nodes[0];
        assert_eq!(
            node.state
                .read()
                .unwrap()
                .get_account(&sender.address())
                .nonce,
            3
        );
        let released: Vec<Hash> = node
            .consensus
            .dag
            .events()
            .filter(|e| e.released)
            .map(|e| e.event.hash)
            .collect();
        assert!(!released.is_empty());
        let in_memory: usize = node
            .consensus
            .dag
            .events()
            .map(|e| e.event.data_bytes())
            .sum();
        assert!(
            in_memory < 50_000,
            "{in_memory} bytes of payload still held"
        );

        // A newcomer gets every event in full, from disk where needed, and
        // accepts them: their hashes still match what was signed.
        let check = |node: &Node| {
            let mut fresh = AbftConsensus::new(
                node.network_id(),
                node.consensus.epoch,
                node.consensus.committee().clone(),
            );
            let events = node.events_after(&[], usize::MAX);
            assert_eq!(events.len(), node.consensus.dag.len());
            let carried: usize = events.iter().map(|e| e.payload.len()).sum();
            assert!(carried >= 3, "the transactions travel with the events");
            for event in events {
                fresh.add_event(event).unwrap();
            }
        };
        check(node);

        // Headers stay, so a fork can still be proven after release.
        let entry = node_entry(&net.nodes[0], &released[0]);
        assert_eq!(
            entry.header.hash(&net.nodes[0].network_id()),
            entry.event.hash
        );
    }

    fn node_entry<'a>(node: &'a Node, hash: &Hash) -> &'a thunder_consensus::dag::DagEntry {
        node.consensus.dag.get(hash).unwrap()
    }

    #[test]
    fn test_released_events_are_served_after_a_restart() {
        let dir = temp_dir();
        let me = KeyPair::generate();
        let genesis = test_genesis(&[&me]);
        let mut node = open(&dir, &me, &genesis).unwrap();
        node.add_transaction(transfer(&me, 0, [9; 32], 5)).unwrap();
        produce_blocks(&mut node);
        let before = node.events_after(&[], usize::MAX);
        assert!(node.consensus.dag.events().any(|e| e.released));
        drop(node);
        let mut node = open(&dir, &me, &genesis).unwrap();
        node.process_consensus();
        let after = node.events_after(&[], usize::MAX);
        let hashes = |events: &[Event]| events.iter().map(|e| e.hash).collect::<Vec<_>>();
        assert_eq!(hashes(&before), hashes(&after));
        assert_eq!(
            before.iter().map(|e| e.payload.len()).sum::<usize>(),
            after.iter().map(|e| e.payload.len()).sum::<usize>()
        );
    }

    #[test]
    fn test_import_rejects_blocks_with_a_wrong_result() {
        let mut net = Network::new(1);
        let kp = net.keys[0].clone();
        let tx = transfer(&kp, 0, [9; 32], 100);
        net.nodes[0].add_transaction(tx).unwrap();
        produce_blocks(&mut net.nodes[0]);
        let good = net.nodes[0].get_block(1).unwrap().clone();

        let mut late = open(&temp_dir(), &KeyPair::generate(), &net.genesis).unwrap();
        let root = late.state.read().unwrap().compute_state_root();
        // Even a block signed by all stake must match our own execution.
        let resigned = |change: &dyn Fn(&mut Block)| {
            let mut block = good.clone();
            change(&mut block);
            block.certificate.clear();
            block.sign(&kp);
            block
        };
        for (block, error) in [
            (
                resigned(&|b| b.header.state_root = [1; 32]),
                BlockError::InvalidExecution,
            ),
            (
                resigned(&|b| b.header.reward += 1),
                BlockError::InvalidExecution,
            ),
            (
                resigned(&|b| b.transactions.clear()),
                BlockError::InvalidExecution,
            ),
            (
                resigned(&|b| b.header.height = 2),
                BlockError::DoesNotExtendChain,
            ),
            (resigned(&|b| b.header.epoch = 1), BlockError::WrongRound),
        ] {
            assert_eq!(late.import_block(&block), Err(error));
        }
        // One signature repeated, or none, is not a certificate.
        let mut unsigned = good.clone();
        unsigned.certificate.clear();
        assert_eq!(late.import_block(&unsigned), Err(BlockError::NotFinal));
        assert_eq!(late.state.read().unwrap().compute_state_root(), root);

        late.import_block(&good).unwrap();
        assert_eq!(
            late.import_block(&good),
            Err(BlockError::DoesNotExtendChain)
        );
    }

    #[test]
    fn test_new_stake_votes_only_from_the_next_epoch() {
        let mut node = temp_node();
        let user = fund(&mut node, 10_000_000);
        node.add_transaction(stake_tx(&node, &user, 0, 5_000))
            .unwrap();
        produce_blocks(&mut node);
        assert!(node.consensus.committee().get(&user.address()).is_none());

        while node.consensus.epoch == 0 {
            node.create_event().unwrap();
            node.process_consensus();
        }
        assert!(node.consensus.committee().get(&user.address()).is_some());
        assert!(node.consensus.dag.is_empty(), "old events are pruned");
        assert_eq!(node.latest_block().header.round, node.params.epoch_rounds);
        // The chain keeps going, transactions included.
        let me = node.key_pair.clone();
        node.add_transaction(transfer(&me, 0, [9; 32], 5)).unwrap();
        produce_blocks(&mut node);
        assert_eq!(balance(&node, &[9; 32]), 5);
    }

    #[test]
    fn test_the_genesis_decides_epoch_length_and_block_subsidy() {
        let kp = KeyPair::generate();
        let mut genesis = test_genesis(&[&kp]);
        genesis.params.epoch_rounds = 12;
        genesis.params.block_subsidy = 4_000;
        let mut node = open(&temp_dir(), &kp, &genesis).unwrap();
        let me = node.key_pair.address();
        let before = balance(&node, &me);
        while node.consensus.epoch == 0 {
            node.create_event().unwrap();
            node.process_consensus();
        }
        let last = node.latest_block().header.clone();
        assert_eq!(last.round, 12, "the epoch ends after the genesis' rounds");
        // The only validator gets half of each block's subsidy.
        assert_eq!(balance(&node, &me) - before, last.height * 2_000);
    }

    #[test]
    fn test_block_gas_limit_defers_transactions() {
        let mut node = temp_node();
        let users: Vec<KeyPair> = (0..5).map(|_| fund(&mut node, 100_000_000)).collect();
        for user in &users {
            let mut tx = Transaction::new_transfer(
                DEFAULT_CHAIN_ID,
                0,
                user.address(),
                [9; 32],
                1,
                MAX_TX_GAS,
                1,
            );
            tx.sign(user);
            node.add_transaction(tx).unwrap();
        }
        let blocks = produce_blocks(&mut node);
        assert!(blocks.len() >= 2);
        for block in &blocks {
            let gas: u64 = block.transactions.iter().map(|t| t.gas_limit).sum();
            assert!(gas <= BLOCK_GAS_LIMIT);
        }
        assert_eq!(balance(&node, &[9; 32]), 5);
    }
}
