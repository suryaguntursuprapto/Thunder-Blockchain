// ---------------------------------------------------------------------------
//  Thunder Blockchain — World State
// ---------------------------------------------------------------------------
//  Manages the global state of all accounts (balances, nonces, contract code
//  and storage) backed by LevelDB.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use crate::crypto::{self, Address, Hash, PublicKey, ADDRESS_LEN};
use crate::state_hash::StateHash;
use crate::storage::Storage;
use crate::transaction::{Transaction, TransactionKind};
use crate::upgrades::{Feature, FeatureSet};
use thunder_vm::{CompiledContract, ExecutionContext, ThunderVm};

/// Storage layout helper shared with native code that touches contract maps.
pub use thunder_vm::map_storage_key;
use thunder_vm::Word;

/// Storage key of `staker`'s entry in the map at state slot `slot`.
pub fn stake_key(slot: u64, staker: &Address) -> Vec<u8> {
    thunder_vm::storage_key(map_storage_key(
        Word::from(slot),
        thunder_vm::address_word(staker),
    ))
}

/// Storage key of the plain state variable at slot `slot`.
pub fn slot_key(slot: u64) -> Vec<u8> {
    thunder_vm::storage_key(Word::from(slot))
}

/// A coin amount as contract storage holds it: one 32-byte word.
pub fn stored(amount: u64) -> Vec<u8> {
    thunder_vm::word_bytes(Word::from(amount)).to_vec()
}

/// A stored word read as a coin amount: `None` if it exceeds 64 bits.
/// Nothing stored reads as 0.
pub fn stored_amount(bytes: Option<&Vec<u8>>) -> Option<u64> {
    u64::try_from(thunder_vm::storage_value(bytes.map(Vec::as_slice))).ok()
}

/// Lowest gas price a transaction may offer.
pub const MIN_GAS_PRICE: u64 = 1;

/// Execution gas of a delegation (two new state entries) and of ending one.
pub const DELEGATE_GAS: u64 = 2 * thunder_vm::vm::SSTORE_NEW_GAS;
pub const UNDELEGATE_GAS: u64 = 2 * thunder_vm::vm::SSTORE_UPDATE_GAS;

// Native records, kept as slots of a contract under keys no contract code
// can reach: its own keys are 32 bytes, these are longer.
/// Slot of every contract holding the address that deployed it.
const CREATOR_KEY: &[u8] = b"thunder:creator";
/// StakingPool slot holding the node's validator commitment
/// (`Feature::ValidatorCommitment`).
const VALIDATORS_KEY: &[u8] = b"thunder:validators";
/// StakingPool slot of a validator's delegation pool, then its address.
const DELEGATION_POOL_KEY: &[u8] = b"thunder:delegation-pool:";
/// StakingPool slot of a delegator's delegation, then its address.
const DELEGATION_KEY: &[u8] = b"thunder:delegation:";

/// Coins delegated to one validator, shared among its delegators.
///
/// Delegators own shares, not amounts: rewards added to the pool and slashes
/// taken from it change what every share is worth, without touching each
/// delegator's record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DelegationPool {
    /// Nano-THDR held for the pool by StakingPool.
    pub amount: u64,
    pub shares: u128,
    /// Set when the validator is slashed: it takes no new delegations.
    pub closed: bool,
}

impl DelegationPool {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = self.amount.to_le_bytes().to_vec();
        bytes.extend_from_slice(&self.shares.to_le_bytes());
        bytes.push(self.closed as u8);
        bytes
    }

    fn decode(bytes: &[u8]) -> Self {
        if bytes.len() != 25 {
            return Self::default();
        }
        Self {
            amount: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            shares: u128::from_le_bytes(bytes[8..24].try_into().unwrap()),
            closed: bytes[24] != 0,
        }
    }

    /// What `shares` of this pool are worth now.
    pub fn value_of(&self, shares: u128) -> u64 {
        if self.shares == 0 {
            return 0;
        }
        (shares.saturating_mul(self.amount as u128) / self.shares) as u64
    }
}

/// One account's delegation: to whom, and its shares of that pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delegation {
    pub validator: Address,
    pub shares: u128,
}

fn prefixed(prefix: &[u8], address: &Address) -> Vec<u8> {
    [prefix, address.as_slice()].concat()
}

/// Highest gas limit of a single transaction. Execution holds the node's state
/// lock, so an unlimited budget would let one transaction stall the node.
pub const MAX_TX_GAS: u64 = 30_000_000;

// ── Block context & receipts ───────────────────────────────────────────────

/// Whether `apply_transaction_checked` checks the signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureCheck {
    Verify,
    /// The caller already checked it (e.g. on all cores, before the block).
    AlreadyVerified,
}

/// Block-level values every node must agree on while executing a block.
/// Execution must never read the local clock: nodes would disagree.
#[derive(Debug, Clone, Copy)]
pub struct BlockContext {
    pub chain_id: u64,
    pub height: u64,
    pub timestamp: u64,
    /// The network upgrades on for this block (`Schedule::features_at`).
    pub features: FeatureSet,
    /// The lowest gas price a transaction of this block may offer.
    pub base_fee: u64,
    /// All stake voting now, when `Feature::ValidatorShareCap` limits
    /// delegations (there are at least `MIN_VALIDATORS_FOR_SHARE_CAP`
    /// validators); None when nothing limits them.
    pub share_cap_total: Option<u64>,
    /// What a validator's own stake may not fall below after a partial
    /// unstake (`Feature::PartialUnstake`); 0 when the network has none.
    pub min_stake: u64,
}

/// What an Unstake set unbonding: from each pool, and from the delegation
/// (with its validator). The coins stay in StakingPool or GenesisPool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unstaked {
    pub genesis: u64,
    pub pool: u64,
    pub delegated: Option<(Address, u64)>,
    /// Whether all of the own stake and delegation left (a full unstake).
    pub all: bool,
}

/// Most of all stake one validator may reach through delegations, once the
/// network has `MIN_VALIDATORS_FOR_SHARE_CAP` validators. A third keeps any
/// one validator from halting the chain alone.
pub const MAX_VALIDATOR_SHARE_PERCENT: u64 = 33;
/// Below this many validators any one holds a large share anyway, and a cap
/// would only stop delegation.
pub const MIN_VALIDATORS_FOR_SHARE_CAP: usize = 4;

/// Result of executing a valid (block-includable) transaction.
///
/// A failed execution still consumes the sender's nonce and the gas it used,
/// but every other state change it made is rolled back.
#[derive(Debug, Clone)]
pub struct Receipt {
    pub success: bool,
    pub gas_used: u64,
    /// Fee actually paid: gas_used × gas_price.
    pub fee: u64,
    pub error: Option<String>,
    /// Events the contract code emitted, in order. None when it failed.
    pub logs: Vec<Log>,
    /// For a successful Unstake: what it set unbonding.
    pub unstaked: Option<Unstaked>,
}

/// An event emitted by contract code (`emit Name(args)`): the contract,
/// its topics in order, and one data word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    pub address: Address,
    pub topics: Vec<[u8; 32]>,
    pub data: [u8; 32],
}

/// Topic 0 of the log StakingPool records when a delegation ends: topic 1
/// is the validator, the data the amount set unbonding. Native code writes
/// it, not the contract, so explorers can tell an undelegation from an
/// unstake. Logs are kept per node and are not part of any root.
pub fn undelegate_topic() -> [u8; 32] {
    thunder_vm::word_bytes(Word::from(thunder_vm::abi::event_id("Undelegate")))
}

/// How much of a stake record to take.
enum Cut {
    Percent(u64),
    Amount(u64),
}

/// Why execution failed, and how much execution gas it burned.
struct ExecFailure {
    gas_used: u64,
    reason: String,
}

impl ExecFailure {
    fn new(gas_used: u64, reason: impl Into<String>) -> Self {
        Self {
            gas_used,
            reason: reason.into(),
        }
    }
}

// ── Account ────────────────────────────────────────────────────────────────

/// The code hash of an account without code.
pub const NO_CODE: Hash = [0u8; 32];

/// The on-chain state of a single account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    /// Coin balance.
    pub balance: u64,
    /// Next expected nonce (anti-replay).
    pub nonce: u64,
    /// Hash of the contract bytecode (zero for plain accounts). The code is
    /// kept apart (`WorldState::code`), and so is each storage slot
    /// (`WorldState::slot`): reading an account costs the same however big
    /// its contract is.
    pub code_hash: Hash,
}

impl Account {
    /// New empty externally-owned account (no code).
    pub fn new() -> Self {
        Self {
            balance: 0,
            nonce: 0,
            code_hash: NO_CODE,
        }
    }

    /// New account with an initial balance (used in genesis).
    pub fn with_balance(balance: u64) -> Self {
        Self {
            balance,
            ..Self::new()
        }
    }

    /// Returns true if this account holds contract code.
    pub fn is_contract(&self) -> bool {
        self.code_hash != NO_CODE
    }
}

impl Default for Account {
    fn default() -> Self {
        Self::new()
    }
}

// ── World State ────────────────────────────────────────────────────────────

/// For each slot a transaction wrote, its entry before the first write:
/// `None` when it had no pending entry.
type SlotJournal = HashMap<Vec<u8>, Option<Option<Vec<u8>>>>;

/// The entire world state: a collection of all accounts.
pub struct WorldState {
    storage: Arc<Storage>,
    /// In-memory cache of modified accounts (flushed on commit).
    cache: HashMap<Address, Account>,
    /// Dynamically tracked system contracts (e.g. StakingPool)
    pub system_contracts: BTreeMap<String, Address>,
    /// While executing a transaction: the previous cache entry of every
    /// account it modified, so a failed execution can be rolled back.
    journal: Option<HashMap<Address, Option<Account>>>,
    /// Public keys first recorded since the last commit.
    new_keys: HashMap<Address, PublicKey>,
    /// Recorded keys read from storage since the last commit: a block's
    /// transactions are checked before and while it executes.
    read_keys: Mutex<HashMap<Address, Option<PublicKey>>>,
    /// Storage slots written since the last commit, by database key
    /// (`slot_key`); `None` means cleared.
    slots: HashMap<Vec<u8>, Option<Vec<u8>>>,
    /// Contract code stored since the last commit, by hash.
    codes: HashMap<Hash, Vec<u8>>,
    /// While executing a transaction: the previous entry of every slot it
    /// wrote and the code it stored, for the rollback.
    slot_journal: Option<SlotJournal>,
    /// Events emitted by the transaction executing now.
    tx_logs: Vec<Log>,
    /// What the Unstake executing now set unbonding.
    tx_unstaked: Option<Unstaked>,
    code_journal: Option<Vec<Hash>>,
    /// Decoded contracts by code hash, so a call does not decode its code.
    contracts: Mutex<HashMap<Hash, Arc<CompiledContract>>>,
    /// Running hash of everything committed so far.
    committed_hash: StateHash,
    /// The writes and hash `compute_state_root` last saw, so committing the
    /// same changes right after (a block's usual path) skips hashing again.
    last_root: Mutex<Option<(PendingWrites, StateHash)>>,
}

/// Uncommitted changes: key, then the value stored now and the new value
/// (`None`: delete it).
type PendingWrites = BTreeMap<Vec<u8>, (Option<Vec<u8>>, Option<Vec<u8>>)>;
/// Most decoded contracts kept in memory.
const MAX_CACHED_CONTRACTS: usize = 256;

const SYSTEM_CONTRACTS_KEY: &[u8] = b"system_contracts";
/// Below this many changed entries, reading them on one thread is faster.
const PARALLEL_READS_FROM: usize = 64;
const STATE_HASH_KEY: &[u8] = b"state_hash";

impl WorldState {
    /// Open or create the world state backed by LevelDB at the given path.
    pub fn new(db_path: &str) -> Self {
        let storage = Arc::new(Storage::new(db_path));
        let system_contracts = match storage.get(SYSTEM_CONTRACTS_KEY) {
            Some(bytes) => bincode::deserialize(&bytes).unwrap_or_default(),
            None => BTreeMap::new(),
        };
        let committed_hash = storage
            .get(STATE_HASH_KEY)
            .and_then(|bytes| StateHash::from_bytes(&bytes))
            .unwrap_or_default();
        Self {
            storage,
            cache: HashMap::new(),
            system_contracts,
            journal: None,
            slots: HashMap::new(),
            codes: HashMap::new(),
            slot_journal: None,
            tx_logs: Vec::new(),
            tx_unstaked: None,
            code_journal: None,
            contracts: Mutex::new(HashMap::new()),
            new_keys: HashMap::new(),
            read_keys: Mutex::new(HashMap::new()),
            committed_hash,
            last_root: Mutex::new(None),
        }
    }

    /// Get an account.  Returns a default (empty) account if not found.
    pub fn get_account(&self, address: &Address) -> Account {
        // Check cache first.
        if let Some(account) = self.cache.get(address) {
            return account.clone();
        }
        // Then check persistent storage.
        let key = Self::account_key(address);
        match self.storage.get(&key) {
            Some(bytes) => bincode::deserialize(&bytes).unwrap_or_default(),
            None => Account::new(),
        }
    }

    /// Set an account in the cache (not yet persisted).
    pub fn set_account(&mut self, address: &Address, account: Account) {
        if let Some(journal) = self.journal.as_mut() {
            if !journal.contains_key(address) {
                journal.insert(*address, self.cache.get(address).cloned());
            }
        }
        self.cache.insert(*address, account);
    }

    /// The value of storage slot `key` (32 bytes) of `contract`; `None` if
    /// it holds 0.
    pub fn slot(&self, contract: &Address, key: &[u8]) -> Option<Vec<u8>> {
        let db_key = slot_key_of(contract, key);
        match self.slots.get(&db_key) {
            Some(value) => value.clone(),
            None => self.storage.get(&db_key),
        }
    }

    /// Set storage slot `key` of `contract`. A value of 0 clears the slot,
    /// so the state does not keep it.
    pub fn set_slot(&mut self, contract: &Address, key: &[u8], value: Vec<u8>) {
        let db_key = slot_key_of(contract, key);
        if let Some(journal) = self.slot_journal.as_mut() {
            if !journal.contains_key(&db_key) {
                journal.insert(db_key.clone(), self.slots.get(&db_key).cloned());
            }
        }
        let cleared = value.iter().all(|&b| b == 0);
        self.slots.insert(db_key, (!cleared).then_some(value));
    }

    /// The bytecode of `address`; empty for an account without code.
    pub fn code(&self, address: &Address) -> Vec<u8> {
        let hash = self.get_account(address).code_hash;
        if hash == NO_CODE {
            return Vec::new();
        }
        self.code_by_hash(&hash).unwrap_or_default()
    }

    fn code_by_hash(&self, hash: &Hash) -> Option<Vec<u8>> {
        match self.codes.get(hash) {
            Some(code) => Some(code.clone()),
            None => self.storage.get(&code_key(hash)),
        }
    }

    /// Give `address` the code `code`.
    pub fn set_code(&mut self, address: &Address, code: Vec<u8>) {
        let hash = crypto::hash_sha3_256(&code);
        if !self.codes.contains_key(&hash) {
            if let Some(journal) = self.code_journal.as_mut() {
                journal.push(hash);
            }
            self.codes.insert(hash, code);
        }
        let mut account = self.get_account(address);
        account.code_hash = hash;
        self.set_account(address, account);
    }

    /// The decoded contract at `address`, from the cache when it was used
    /// before.
    pub fn contract(&self, address: &Address) -> Result<Arc<CompiledContract>, String> {
        let hash = self.get_account(address).code_hash;
        if hash == NO_CODE {
            return Err("target is not a contract".into());
        }
        if let Some(contract) = self.contracts.lock().unwrap().get(&hash) {
            return Ok(contract.clone());
        }
        let code = self.code_by_hash(&hash).ok_or("contract code is missing")?;
        let contract: Arc<CompiledContract> = Arc::new(
            bincode::deserialize(&code).map_err(|_| "invalid contract bytecode".to_string())?,
        );
        let mut cache = self.contracts.lock().unwrap();
        if cache.len() >= MAX_CACHED_CONTRACTS {
            cache.clear();
        }
        cache.insert(hash, contract.clone());
        Ok(contract)
    }

    /// The public key the chain recorded for `address`: the one its first
    /// executed transaction carried. Never changes once recorded.
    pub fn public_key(&self, address: &Address) -> Option<PublicKey> {
        if let Some(key) = self.new_keys.get(address) {
            return Some(key.clone());
        }
        // Storage changes only on commit, which empties this.
        let mut read = self.read_keys.lock().unwrap();
        read.entry(*address)
            .or_insert_with(|| self.storage.get(&Self::public_key_key(address)))
            .clone()
    }

    /// Get the balance of an account.
    pub fn get_balance(&self, address: &Address) -> u64 {
        self.get_account(address).balance
    }

    /// Validate and execute a transaction.
    ///
    /// * `Err(_)`: the transaction is invalid (bad signature, chain id, nonce,
    ///   gas or balance). Nothing changed and it must not go into a block.
    /// * `Ok(receipt)`: the transaction is valid and belongs in the block. The
    ///   nonce and used gas are always charged; if `receipt.success` is false
    ///   all its other effects were rolled back.
    pub fn apply_transaction(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
    ) -> Result<Receipt, StateError> {
        self.apply_transaction_checked(tx, block, SignatureCheck::Verify)
    }

    /// `apply_transaction`, but with `SignatureCheck::AlreadyVerified` the
    /// signature is not checked again. Only pass that for a transaction whose
    /// `verify_signature()` returned true.
    pub fn apply_transaction_checked(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        signature: SignatureCheck,
    ) -> Result<Receipt, StateError> {
        // ── 1. Validation (no state changes) ───────────────────────────
        if tx.kind.is_system() {
            // Rewards and stake releases are made by the chain itself, never
            // as a user transaction.
            return Err(StateError::InvalidTransaction(format!(
                "{:?} cannot be applied as a transaction",
                tx.kind
            )));
        }
        if tx.chain_id != block.chain_id {
            return Err(StateError::InvalidChainId {
                expected: block.chain_id,
                got: tx.chain_id,
            });
        }
        // A transaction without its key is checked with the recorded one.
        // Keys are never replaced, so whoever checked it before (on another
        // thread, or on admission) got the same answer.
        let recorded = (!tx.carries_public_key())
            .then(|| self.public_key(&tx.from))
            .flatten();
        if !tx.carries_public_key() && recorded.is_none() {
            return Err(StateError::InvalidSignature);
        }
        if signature == SignatureCheck::Verify && !tx.verify_signature_with(recorded.as_ref()) {
            return Err(StateError::InvalidSignature);
        }
        let intrinsic = tx.intrinsic_gas();
        if tx.gas_limit < intrinsic {
            return Err(StateError::IntrinsicGasTooLow {
                required: intrinsic,
                provided: tx.gas_limit,
            });
        }
        if tx.gas_limit > MAX_TX_GAS {
            return Err(StateError::InvalidTransaction(format!(
                "gas limit {} exceeds the maximum {}",
                tx.gas_limit, MAX_TX_GAS
            )));
        }
        if tx.gas_price < MIN_GAS_PRICE.max(block.base_fee) {
            return Err(StateError::InvalidTransaction(format!(
                "gas price {} is below the block's base fee {}",
                tx.gas_price, block.base_fee
            )));
        }
        tx.check_data().map_err(StateError::InvalidTransaction)?;

        let mut sender = self.get_account(&tx.from);
        // Strict nonce: blocks replays and contract-address reuse.
        if tx.nonce != sender.nonce {
            return Err(StateError::InvalidNonce {
                expected: sender.nonce,
                got: tx.nonce,
            });
        }
        let max_fee = tx
            .gas_limit
            .checked_mul(tx.gas_price)
            .ok_or_else(|| StateError::InvalidTransaction("fee overflows u64".to_string()))?;
        let total_cost = tx.value.checked_add(max_fee).ok_or_else(|| {
            StateError::InvalidTransaction("value + fee overflows u64".to_string())
        })?;
        if sender.balance < total_cost {
            return Err(StateError::InsufficientBalance {
                required: total_cost,
                available: sender.balance,
            });
        }

        // ── 2. Buy gas and consume the nonce (kept even on failure) ────
        sender.balance -= max_fee;
        sender.nonce += 1;
        self.set_account(&tx.from, sender);
        // The first executed transaction records the sender's key, so later
        // ones can leave it out.
        if tx.carries_public_key() && self.public_key(&tx.from).is_none() {
            self.new_keys.insert(tx.from, tx.public_key.clone());
        }

        // ── 3. Execute with rollback on failure ────────────────────────
        let exec_gas_limit = tx.gas_limit - intrinsic;
        let system_contracts_before = self.system_contracts.clone();
        self.journal = Some(HashMap::new());
        self.slot_journal = Some(HashMap::new());
        self.code_journal = Some(Vec::new());
        self.tx_logs.clear();
        self.tx_unstaked = None;
        // A bug that panics during execution becomes a failed transaction (and
        // is rolled back) instead of poisoning the state lock.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.execute(tx, block, exec_gas_limit)
        }))
        .unwrap_or_else(|_| Err(ExecFailure::new(exec_gas_limit, "internal execution error")));
        let journal = self.journal.take().unwrap_or_default();
        let slot_journal = self.slot_journal.take().unwrap_or_default();
        let code_journal = self.code_journal.take().unwrap_or_default();
        let mut logs = std::mem::take(&mut self.tx_logs);
        let mut unstaked = self.tx_unstaked.take();

        let (success, exec_gas, error) = match outcome {
            Ok(gas) => (true, gas, None),
            Err(failure) => {
                for (key, previous) in slot_journal {
                    match previous {
                        Some(value) => self.slots.insert(key, value),
                        None => self.slots.remove(&key),
                    };
                }
                for hash in code_journal {
                    self.codes.remove(&hash);
                }
                for (address, previous) in journal {
                    match previous {
                        Some(account) => {
                            self.cache.insert(address, account);
                        }
                        None => {
                            self.cache.remove(&address);
                        }
                    }
                }
                self.system_contracts = system_contracts_before;
                logs.clear();
                unstaked = None;
                (false, failure.gas_used, Some(failure.reason))
            }
        };

        // ── 4. Refund unused gas ───────────────────────────────────────
        let gas_used = intrinsic + exec_gas.min(exec_gas_limit);
        let fee = gas_used * tx.gas_price; // <= max_fee, cannot overflow
        let refund = max_fee - fee;
        if refund > 0 {
            let mut sender = self.get_account(&tx.from);
            sender.balance = sender.balance.saturating_add(refund);
            self.set_account(&tx.from, sender);
        }

        Ok(Receipt {
            success,
            gas_used,
            fee,
            error,
            logs,
            unstaked,
        })
    }

    /// Kind-specific execution. Returns the execution gas used (on top of the
    /// intrinsic gas). Any state written here is rolled back on `Err`.
    fn execute(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        gas_limit: u64,
    ) -> Result<u64, ExecFailure> {
        match tx.kind {
            TransactionKind::SystemReward | TransactionKind::StakeRelease => Err(ExecFailure::new(
                0,
                "system transactions are not executable",
            )),
            TransactionKind::Transfer => {
                // Do NOT register `tx.to`: it is unproven, attacker-chosen bytes.
                // Registering it would let anyone squat another account's id
                // by sending to a forged address with the same first 8 bytes.
                self.move_value(&tx.from, &tx.to, tx.value)?;
                Ok(0)
            }
            TransactionKind::ContractDeploy => self.execute_deploy(tx, block, gas_limit),
            TransactionKind::ContractCall => self.execute_call(tx, block, gas_limit),
            TransactionKind::Stake => self.execute_stake(tx, block, gas_limit),
            TransactionKind::Unstake => self.execute_unstake(tx, block, gas_limit),
        }
    }

    fn execute_deploy(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        gas_limit: u64,
    ) -> Result<u64, ExecFailure> {
        let compiled: CompiledContract = bincode::deserialize(&tx.data)
            .map_err(|_| ExecFailure::new(0, "invalid contract bytecode"))?;
        if compiled.function_params.get("init").is_some_and(|&n| n > 0) {
            return Err(ExecFailure::new(0, "init must take no arguments"));
        }

        let contract_addr = self.derive_contract_address(&tx.from, tx.nonce);
        let existing = self.get_account(&contract_addr);
        if existing.is_contract() || existing.balance > 0 || existing.nonce > 0 {
            return Err(ExecFailure::new(0, "contract address already in use"));
        }

        self.set_code(&contract_addr, tx.data.clone());
        // Its creator receives a share of the fees of calls to it.
        self.set_slot(&contract_addr, CREATOR_KEY, tx.from.to_vec());
        self.move_value(&tx.from, &contract_addr, tx.value)?;

        match compiled.function_table.get("init") {
            Some(&start_pc) => {
                let compiled = Arc::new(compiled);
                self.run_contract(
                    &compiled,
                    start_pc,
                    &[],
                    tx,
                    contract_addr,
                    block,
                    gas_limit,
                )
            }
            None => Ok(0),
        }
    }

    fn execute_call(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        gas_limit: u64,
    ) -> Result<u64, ExecFailure> {
        if self.system_contracts.values().any(|a| *a == tx.to) {
            return Err(ExecFailure::new(
                0,
                "system contracts cannot be called directly; use Stake/Unstake",
            ));
        }
        let compiled = self.contract(&tx.to).map_err(|e| ExecFailure::new(0, e))?;
        let (function_name, args) =
            thunder_vm::abi::decode_call(&tx.data).map_err(|e| ExecFailure::new(0, e))?;
        if !is_externally_callable(function_name) {
            return Err(ExecFailure::new(
                0,
                format!("function '{}' is not externally callable", function_name),
            ));
        }
        let start_pc = *compiled.function_table.get(function_name).ok_or_else(|| {
            ExecFailure::new(0, format!("function '{}' not found", function_name))
        })?;
        let params = compiled
            .function_params
            .get(function_name)
            .copied()
            .unwrap_or(0);
        if args.len() != params {
            return Err(ExecFailure::new(
                0,
                format!(
                    "function '{function_name}' takes {params} arguments, not {}",
                    args.len()
                ),
            ));
        }

        // Value arrives before the code runs, so the contract can spend it.
        self.move_value(&tx.from, &tx.to, tx.value)?;
        self.run_contract(&compiled, start_pc, &args, tx, tx.to, block, gas_limit)
    }

    fn execute_stake(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        gas_limit: u64,
    ) -> Result<u64, ExecFailure> {
        if tx.value == 0 {
            return Err(ExecFailure::new(0, "stake amount must be greater than 0"));
        }
        if tx.data.len() == ADDRESS_LEN {
            return self.execute_delegate(tx, block, gas_limit);
        }
        if self.delegation_of(&tx.from).is_some() {
            return Err(ExecFailure::new(
                0,
                "an account that delegates cannot stake as a validator: unstake first",
            ));
        }
        // The genesis stake goes into GenesisPool, which has no withdraw
        // function: it is locked by the contract itself. Only the genesis
        // block may target it; every later stake goes to StakingPool.
        let genesis_pool = self.system_contracts.get("GenesisPool").copied();
        let pool_name = if block.height == 0 && genesis_pool == Some(tx.to) {
            "GenesisPool"
        } else {
            "StakingPool"
        };
        if let (Some(total), true) = (
            block.share_cap_total,
            block.features.contains(Feature::StakeShareCap),
        ) {
            let weight = self.own_stake(&tx.from) as u128
                + self.delegation_pool(&tx.from).amount as u128
                + tx.value as u128;
            let limit = (total as u128 + tx.value as u128) * MAX_VALIDATOR_SHARE_PERCENT as u128;
            if weight * 100 > limit {
                return Err(ExecFailure::new(
                    0,
                    format!(
                        "this stake would lift the validator above {MAX_VALIDATOR_SHARE_PERCENT}% \
                         of all stake"
                    ),
                ));
            }
        }
        let (pool_addr, compiled) = self.system_pool(pool_name)?;
        let start_pc = *compiled
            .function_table
            .get("deposit")
            .ok_or_else(|| ExecFailure::new(0, format!("'deposit' not found in {}", pool_name)))?;

        self.move_value(&tx.from, &pool_addr, tx.value)?;
        self.run_contract(&compiled, start_pc, &[], tx, pool_addr, block, gas_limit)
    }

    /// Withdraw all of the sender's stake, from both pools, into unbonding.
    /// The coins stay in the pools, where they can still be slashed, until the
    /// node releases them with `release_stake`.
    fn execute_unstake(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        gas_limit: u64,
    ) -> Result<u64, ExecFailure> {
        let genesis = self.pool_stake("GenesisPool", &tx.from);
        let staked = self.pool_stake("StakingPool", &tx.from);
        let delegating = self.delegation_of(&tx.from).is_some();
        if staked == 0 && genesis == 0 && !delegating {
            return Err(ExecFailure::new(0, "no staked balance"));
        }
        if let Some(amount) = tx
            .unstake_amount()
            .filter(|_| block.features.contains(Feature::PartialUnstake))
        {
            return self.execute_partial_unstake(tx, block, gas_limit, amount, genesis, staked);
        }
        let mut unstaked = Unstaked {
            genesis,
            pool: staked,
            delegated: None,
            all: true,
        };
        let mut gas_used = 0;
        if staked > 0 {
            let (pool_addr, compiled) = self.system_pool("StakingPool")?;
            let start_pc = *compiled
                .function_table
                .get("withdraw_all")
                .ok_or_else(|| ExecFailure::new(0, "'withdraw_all' not found in StakingPool"))?;
            // Unstake carries no value: the VM must not see the tx value.
            let mut call = tx.clone();
            call.value = 0;
            gas_used =
                self.run_contract(&compiled, start_pc, &[], &call, pool_addr, block, gas_limit)?;
        }
        if genesis > 0 {
            // GenesisPool has no withdraw function: its record is cleared here.
            self.reduce_stake_record("GenesisPool", &tx.from, 100, false);
        }
        if delegating {
            if gas_limit.saturating_sub(gas_used) < UNDELEGATE_GAS {
                return Err(ExecFailure::new(
                    gas_limit,
                    "out of gas ending the delegation",
                ));
            }
            unstaked.delegated = self.undelegate(&tx.from, None);
            gas_used += UNDELEGATE_GAS;
        }
        self.tx_unstaked = Some(unstaked);
        Ok(gas_used)
    }

    /// `amount` of the sender's delegation, or else of its own stake (from
    /// StakingPool first, then GenesisPool), starts unbonding. Own stake
    /// left must reach the minimum: below it the validator could not vote.
    fn execute_partial_unstake(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        gas_limit: u64,
        amount: u64,
        genesis: u64,
        staked: u64,
    ) -> Result<u64, ExecFailure> {
        if gas_limit < UNDELEGATE_GAS {
            return Err(ExecFailure::new(
                gas_limit,
                format!("out of gas: a partial unstake needs {UNDELEGATE_GAS} execution gas"),
            ));
        }
        let fail = |reason: String| Err(ExecFailure::new(UNDELEGATE_GAS, reason));
        if amount == 0 {
            return fail("the amount to unstake must be greater than 0".into());
        }
        let mut unstaked = Unstaked::default();
        if let Some((_, worth)) = self.delegated_amount(&tx.from) {
            if amount > worth {
                return fail(format!(
                    "the delegation is worth {worth}, less than {amount}"
                ));
            }
            unstaked.delegated = self.undelegate(&tx.from, Some(amount));
            unstaked.all = amount == worth;
        } else {
            let own = genesis.saturating_add(staked);
            if amount > own {
                return fail(format!("the own stake is {own}, less than {amount}"));
            }
            let left = own - amount;
            if left > 0 && left < block.min_stake {
                return fail(format!(
                    "{left} would be left, below the minimum stake {}: unstake all instead",
                    block.min_stake
                ));
            }
            unstaked.pool = amount.min(staked);
            unstaked.genesis = amount - unstaked.pool;
            self.reduce_stake_by("StakingPool", &tx.from, unstaked.pool, false);
            self.reduce_stake_by("GenesisPool", &tx.from, unstaked.genesis, false);
            unstaked.all = left == 0;
        }
        self.tx_unstaked = Some(unstaked);
        Ok(UNDELEGATE_GAS)
    }

    /// Run contract code at `contract_addr` with `args`, then store the slots
    /// it wrote and apply the coin transfers it requested. Any failure rolls
    /// everything back.
    #[allow(clippy::too_many_arguments)]
    fn run_contract(
        &mut self,
        compiled: &CompiledContract,
        start_pc: usize,
        args: &[Word],
        tx: &Transaction,
        contract_addr: Address,
        block: &BlockContext,
        gas_limit: u64,
    ) -> Result<u64, ExecFailure> {
        let ctx = ExecutionContext {
            caller: tx.from,
            contract_address: contract_addr,
            value: tx.value,
            timestamp: block.timestamp,
            block_height: block.height,
        };
        let outcome = {
            let host = StateHost(self);
            let mut vm = ThunderVm::new(
                compiled.instructions.as_slice(),
                ctx,
                gas_limit,
                tx.gas_price,
                BTreeMap::new(),
            )
            .with_host(&host);
            vm.set_contract_balance(self.get_balance(&contract_addr));
            vm.set_pc(start_pc);
            vm.set_args(args);
            vm.execute()
        };
        let result = match outcome {
            Ok(result) if !result.reverted => result,
            Ok(result) => {
                return Err(ExecFailure::new(
                    result.gas_used,
                    format!(
                        "contract reverted: {}",
                        result
                            .revert_reason
                            .unwrap_or_else(|| "no reason".to_string())
                    ),
                ))
            }
            // VM errors (out of gas, limits, bad ops) consume all execution gas.
            Err(e) => return Err(ExecFailure::new(gas_limit, format!("VM error: {}", e))),
        };
        let gas_used = result.gas_used;

        for (key, value) in result.storage {
            self.set_slot(&contract_addr, &key, value);
        }
        for transfer in &result.transfers {
            self.move_value(&contract_addr, &transfer.to, transfer.amount)
                .map_err(|f| ExecFailure::new(gas_used, f.reason))?;
        }
        self.tx_logs.extend(result.logs.into_iter().map(|log| Log {
            address: contract_addr,
            topics: log.topics.into_iter().map(thunder_vm::word_bytes).collect(),
            data: thunder_vm::word_bytes(log.data),
        }));
        Ok(gas_used)
    }

    /// A registered system pool contract: its address and code.
    fn system_pool(&self, name: &str) -> Result<(Address, Arc<CompiledContract>), ExecFailure> {
        let pool_addr = *self
            .system_contracts
            .get(name)
            .ok_or_else(|| ExecFailure::new(0, format!("{} contract not registered", name)))?;
        let compiled = self
            .contract(&pool_addr)
            .map_err(|e| ExecFailure::new(0, format!("{name}: {e}")))?;
        Ok((pool_addr, compiled))
    }

    /// What `staker` has deposited in the system pool `pool_name`.
    pub fn pool_stake(&self, pool_name: &str, staker: &Address) -> u64 {
        let Ok((pool_addr, compiled)) = self.system_pool(pool_name) else {
            return 0;
        };
        let Some(&slot) = compiled.state_slots.get("stakes") else {
            return 0;
        };
        // Stakes are coins, so they fit in 64 bits; anything else reads as 0.
        stored_amount(self.slot(&pool_addr, &stake_key(slot, staker)).as_ref()).unwrap_or(0)
    }

    /// Burn `percent`% of what `staker` has deposited in the staking pools,
    /// as punishment. Returns the amount burned. Pool balances and the pools'
    /// own records shrink together, so a later unstake pays out the rest.
    pub fn slash_stake(&mut self, staker: &Address, percent: u64) -> u64 {
        ["GenesisPool", "StakingPool"]
            .into_iter()
            .map(|name| self.reduce_stake_record(name, staker, percent, true))
            .sum()
    }

    /// Lower `staker`'s record in pool `name` (and the pool's total) by
    /// `percent`%. With `burn` the coins leave the pool too; without, they stay
    /// to be released later. Returns the amount taken off the record.
    fn reduce_stake_record(
        &mut self,
        name: &str,
        staker: &Address,
        percent: u64,
        burn: bool,
    ) -> u64 {
        self.reduce_stake(name, staker, Cut::Percent(percent), burn)
    }

    /// `reduce_stake_record` by an amount, at most the record.
    fn reduce_stake_by(&mut self, name: &str, staker: &Address, amount: u64, burn: bool) -> u64 {
        if amount == 0 {
            return 0;
        }
        self.reduce_stake(name, staker, Cut::Amount(amount), burn)
    }

    fn reduce_stake(&mut self, name: &str, staker: &Address, amount: Cut, burn: bool) -> u64 {
        let Ok((pool_addr, compiled)) = self.system_pool(name) else {
            return 0;
        };
        let (Some(&stakes), Some(&total)) = (
            compiled.state_slots.get("stakes"),
            compiled.state_slots.get("total_staked"),
        ) else {
            return 0;
        };
        let stake_key = stake_key(stakes, staker);
        let total_key = slot_key(total);
        let read = |state: &Self, key: &Vec<u8>| {
            stored_amount(state.slot(&pool_addr, key).as_ref()).unwrap_or(0)
        };
        let stake = read(self, &stake_key);
        let cut = match amount {
            Cut::Percent(percent) => (stake as u128 * percent.min(100) as u128 / 100) as u64,
            Cut::Amount(amount) => amount.min(stake),
        };
        let mut pool = self.get_account(&pool_addr);
        if cut == 0 || (burn && pool.balance < cut) {
            return 0;
        }
        let remaining_total = read(self, &total_key).saturating_sub(cut);
        self.set_slot(&pool_addr, &stake_key, stored(stake - cut));
        self.set_slot(&pool_addr, &total_key, stored(remaining_total));
        if burn {
            pool.balance -= cut;
            self.set_account(&pool_addr, pool);
        }
        cut
    }

    /// Pay `amount` of unbonded stake held by pool `name` to `to`.
    pub fn release_stake(&mut self, name: &str, to: &Address, amount: u64) -> Result<(), String> {
        let (pool_addr, _) = self.system_pool(name).map_err(|f| f.reason)?;
        self.move_value(&pool_addr, to, amount)
            .map_err(|f| f.reason)
    }

    /// Burn up to `amount` of the coins pool `name` holds for unbonding stake
    /// (a slashed validator's). Returns what was burned.
    pub fn burn_pool_funds(&mut self, name: &str, amount: u64) -> u64 {
        let Ok((pool_addr, _)) = self.system_pool(name) else {
            return 0;
        };
        let mut pool = self.get_account(&pool_addr);
        let burned = amount.min(pool.balance);
        pool.balance -= burned;
        self.set_account(&pool_addr, pool);
        burned
    }

    // ── Contract creators and delegation ─────────────────────────────────

    /// The account that deployed `contract`, if it was deployed by a
    /// transaction.
    pub fn contract_creator(&self, contract: &Address) -> Option<Address> {
        let bytes = self.slot(contract, CREATOR_KEY)?;
        <[u8; 32]>::try_from(bytes.as_slice()).ok()
    }

    fn staking_pool_address(&self) -> Result<Address, ExecFailure> {
        self.system_contracts
            .get("StakingPool")
            .copied()
            .ok_or_else(|| ExecFailure::new(0, "StakingPool contract not registered"))
    }

    /// What `address` has staked itself, in both pools.
    pub fn own_stake(&self, address: &Address) -> u64 {
        self.pool_stake("GenesisPool", address)
            .saturating_add(self.pool_stake("StakingPool", address))
    }

    /// Keep `hash`, the hash of the validator records the node holds outside
    /// the state, in the state: the state root then covers them.
    pub fn set_validator_commitment(&mut self, hash: Hash) {
        if let Ok(staking_pool) = self.staking_pool_address() {
            self.set_slot(&staking_pool, VALIDATORS_KEY, hash.to_vec());
        }
    }

    /// The validator commitment of the last block that kept one.
    pub fn validator_commitment(&self) -> Option<Hash> {
        let staking_pool = self.staking_pool_address().ok()?;
        let bytes = self.slot(&staking_pool, VALIDATORS_KEY)?;
        bytes.as_slice().try_into().ok()
    }

    /// The coins delegated to `validator`.
    pub fn delegation_pool(&self, validator: &Address) -> DelegationPool {
        let Ok(staking_pool) = self.staking_pool_address() else {
            return DelegationPool::default();
        };
        self.slot(&staking_pool, &prefixed(DELEGATION_POOL_KEY, validator))
            .map(|bytes| DelegationPool::decode(&bytes))
            .unwrap_or_default()
    }

    fn set_delegation_pool(
        &mut self,
        staking_pool: &Address,
        validator: &Address,
        pool: DelegationPool,
    ) {
        // All zero (empty and open) clears the entry.
        self.set_slot(
            staking_pool,
            &prefixed(DELEGATION_POOL_KEY, validator),
            pool.encode(),
        );
    }

    /// `delegator`'s delegation, if it has one.
    pub fn delegation_of(&self, delegator: &Address) -> Option<Delegation> {
        let staking_pool = self.staking_pool_address().ok()?;
        let bytes = self.slot(&staking_pool, &prefixed(DELEGATION_KEY, delegator))?;
        if bytes.len() != ADDRESS_LEN + 16 {
            return None;
        }
        Some(Delegation {
            validator: bytes[..ADDRESS_LEN].try_into().unwrap(),
            shares: u128::from_le_bytes(bytes[ADDRESS_LEN..].try_into().unwrap()),
        })
    }

    /// The validator `delegator` delegates to and what its shares are worth.
    pub fn delegated_amount(&self, delegator: &Address) -> Option<(Address, u64)> {
        let delegation = self.delegation_of(delegator)?;
        let pool = self.delegation_pool(&delegation.validator);
        Some((delegation.validator, pool.value_of(delegation.shares)))
    }

    fn set_delegation(
        &mut self,
        staking_pool: &Address,
        delegator: &Address,
        delegation: Option<Delegation>,
    ) {
        let value = delegation.map_or_else(Vec::new, |d| {
            [d.validator.as_slice(), &d.shares.to_le_bytes()].concat()
        });
        self.set_slot(staking_pool, &prefixed(DELEGATION_KEY, delegator), value);
    }

    /// A Stake whose data is a validator's address: the coins go to
    /// StakingPool, as shares of that validator's delegation pool.
    fn execute_delegate(
        &mut self,
        tx: &Transaction,
        block: &BlockContext,
        gas_limit: u64,
    ) -> Result<u64, ExecFailure> {
        if gas_limit < DELEGATE_GAS {
            return Err(ExecFailure::new(
                gas_limit,
                format!("out of gas: a delegation needs {DELEGATE_GAS} execution gas"),
            ));
        }
        let fail = |reason: String| Err(ExecFailure::new(DELEGATE_GAS, reason));
        let validator: Address = tx
            .data
            .as_slice()
            .try_into()
            .expect("checked by the caller");
        let name = crypto::address_to_hex(&validator);
        if validator == tx.from {
            return fail("an account cannot delegate to itself".into());
        }
        if self.own_stake(&tx.from) > 0 {
            return fail(
                "an account with a stake of its own cannot delegate: unstake first".into(),
            );
        }
        if self.own_stake(&validator) == 0 {
            return fail(format!("{name} has no stake: it is not a validator"));
        }
        let previous = self.delegation_of(&tx.from);
        if let Some(previous) = previous.filter(|d| d.validator != validator) {
            return fail(format!(
                "already delegating to {}: unstake first",
                crypto::address_to_hex(&previous.validator)
            ));
        }
        let staking_pool = self.staking_pool_address()?;
        let mut pool = self.delegation_pool(&validator);
        if pool.closed {
            return fail(format!("{name} was slashed and takes no delegations"));
        }
        if pool.shares > 0 && pool.amount == 0 {
            return fail(format!("the delegations to {name} were slashed to nothing"));
        }
        if let Some(total) = block.share_cap_total {
            let weight =
                self.own_stake(&validator) as u128 + pool.amount as u128 + tx.value as u128;
            let limit = (total as u128 + tx.value as u128) * MAX_VALIDATOR_SHARE_PERCENT as u128;
            if weight * 100 > limit {
                return fail(format!(
                    "{name} would hold more than {MAX_VALIDATOR_SHARE_PERCENT}% of all stake: \
                     delegate to another validator"
                ));
            }
        }
        let new_shares = if pool.shares == 0 {
            tx.value as u128
        } else {
            tx.value as u128 * pool.shares / pool.amount as u128
        };
        if new_shares == 0 {
            return fail("the amount is too small to buy a share of this pool".into());
        }
        self.move_value(&tx.from, &staking_pool, tx.value)
            .map_err(|f| ExecFailure::new(DELEGATE_GAS, f.reason))?;
        pool.amount = pool.amount.saturating_add(tx.value);
        pool.shares += new_shares;
        self.set_delegation_pool(&staking_pool, &validator, pool);
        let shares = previous.map_or(0, |d| d.shares) + new_shares;
        self.set_delegation(
            &staking_pool,
            &tx.from,
            Some(Delegation { validator, shares }),
        );
        Ok(DELEGATE_GAS)
    }

    /// End `delegator`'s delegation. What its shares were worth stays in
    /// StakingPool, unbonding, until the node releases it. Returns the
    /// validator and that amount.
    /// `part`: how much to take, at most what the delegation is worth;
    /// None for all of it. The shares burned are rounded up, so the
    /// delegators who stay never lose by it.
    fn undelegate(&mut self, delegator: &Address, part: Option<u64>) -> Option<(Address, u64)> {
        let mut delegation = self.delegation_of(delegator)?;
        let staking_pool = self.staking_pool_address().ok()?;
        let mut pool = self.delegation_pool(&delegation.validator);
        let worth = pool.value_of(delegation.shares);
        let (amount, burned) = match part {
            Some(amount) if amount < worth => {
                // amount < worth ≤ shares × pool / total, so this is at most
                // the delegation's shares.
                let burned = (amount as u128 * pool.shares).div_ceil(pool.amount as u128);
                (amount, burned.min(delegation.shares))
            }
            _ => (worth, delegation.shares),
        };
        pool.amount -= amount;
        pool.shares -= burned;
        self.set_delegation_pool(&staking_pool, &delegation.validator, pool);
        delegation.shares -= burned;
        let validator = delegation.validator;
        let left = (delegation.shares > 0).then_some(delegation);
        self.set_delegation(&staking_pool, delegator, left);
        self.tx_logs.push(Log {
            address: staking_pool,
            topics: vec![undelegate_topic(), validator],
            data: thunder_vm::word_bytes(Word::from(amount)),
        });
        Some((validator, amount))
    }

    /// New coins for the delegators of `validator`, added to its pool: every
    /// share is worth more. Returns false (and adds nothing) without
    /// delegators.
    pub fn add_delegation_rewards(&mut self, validator: &Address, amount: u64) -> bool {
        let Ok(staking_pool) = self.staking_pool_address() else {
            return false;
        };
        let mut pool = self.delegation_pool(validator);
        if pool.shares == 0 || amount == 0 {
            return false;
        }
        pool.amount = pool.amount.saturating_add(amount);
        self.set_delegation_pool(&staking_pool, validator, pool);
        let mut account = self.get_account(&staking_pool);
        account.balance = account.balance.saturating_add(amount);
        self.set_account(&staking_pool, account);
        true
    }

    /// Burn `percent`% of what is delegated to `validator`, and close its
    /// pool to new delegations. Returns the amount burned.
    pub fn slash_delegations(&mut self, validator: &Address, percent: u64) -> u64 {
        let Ok(staking_pool) = self.staking_pool_address() else {
            return 0;
        };
        let mut pool = self.delegation_pool(validator);
        let cut = (pool.amount as u128 * percent.min(100) as u128 / 100) as u64;
        let burned = self.burn_pool_funds("StakingPool", cut);
        pool.amount -= burned;
        pool.closed = true;
        self.set_delegation_pool(&staking_pool, validator, pool);
        burned
    }

    /// Move `amount` from one account to another, failing on insufficient funds.
    fn move_value(&mut self, from: &Address, to: &Address, amount: u64) -> Result<(), ExecFailure> {
        if amount == 0 {
            return Ok(());
        }
        let mut source = self.get_account(from);
        source.balance = source
            .balance
            .checked_sub(amount)
            .ok_or_else(|| ExecFailure::new(0, "insufficient balance for value transfer"))?;
        self.set_account(from, source);

        let mut target = self.get_account(to);
        target.balance = target
            .balance
            .checked_add(amount)
            .ok_or_else(|| ExecFailure::new(0, "recipient balance overflow"))?;
        self.set_account(to, target);
        Ok(())
    }

    /// Run a genesis transaction. The genesis block is defined by the genesis
    /// file, not signed by anyone, so signature, nonce and fees do not apply.
    pub fn apply_genesis(&mut self, tx: &Transaction, block: &BlockContext) -> Result<(), String> {
        self.execute(tx, block, MAX_TX_GAS)
            .map(|_| ())
            .map_err(|failure| failure.reason)
    }

    /// Uncommitted changes as raw key-value writes; unchanged values left out.
    fn pending_writes(&self) -> PendingWrites {
        let accounts = self.cache.iter().map(|(address, account)| {
            let value = bincode::serialize(account).expect("serialize account");
            (Self::account_key(address), Some(value))
        });
        let system_contracts = (
            SYSTEM_CONTRACTS_KEY.to_vec(),
            Some(bincode::serialize(&self.system_contracts).expect("serialize system contracts")),
        );
        let keys = self
            .new_keys
            .iter()
            .map(|(address, key)| (Self::public_key_key(address), Some(key.clone())));
        let slots = self
            .slots
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()));
        let codes = self
            .codes
            .iter()
            .map(|(hash, code)| (code_key(hash), Some(code.clone())));
        let entries: Vec<(Vec<u8>, Option<Vec<u8>>)> = accounts
            .chain(keys)
            .chain(slots)
            .chain(codes)
            .chain([system_contracts])
            .collect();
        // The stored values, read on all cores: a block changes many accounts.
        let previous = crate::parallel::map(&entries, PARALLEL_READS_FROM, |(key, _)| {
            self.storage.get(key)
        });
        entries
            .into_iter()
            .zip(previous)
            .filter(|((_, value), previous)| previous != value)
            .map(|((key, value), previous)| (key, (previous, value)))
            .collect()
    }

    fn hash_with(&self, writes: &PendingWrites) -> StateHash {
        let mut hash = self.committed_hash.clone();
        let changes: Vec<crate::state_hash::Change> = writes
            .iter()
            .map(|(key, (previous, value))| (key.as_slice(), previous.as_deref(), value.as_deref()))
            .collect();
        hash.update(&changes);
        hash
    }

    /// The hash after `writes`, reusing the last `compute_state_root` when it
    /// saw exactly these writes.
    fn hash_after(&self, writes: &PendingWrites) -> StateHash {
        let last = self.last_root.lock().unwrap().take();
        match last {
            Some((seen, hash)) if &seen == writes => hash,
            _ => self.hash_with(writes),
        }
    }

    /// Hash of the *entire* state including uncommitted changes. Any
    /// difference in any account changes it.
    pub fn compute_state_root(&self) -> Hash {
        let writes = self.pending_writes();
        let hash = self.hash_after(&writes);
        let root = hash.root();
        *self.last_root.lock().unwrap() = Some((writes, hash));
        root
    }

    /// Persist all changes together with `extra` entries (such as the block
    /// that caused them) in one atomic write.
    pub fn commit_with(&mut self, extra: Vec<(Vec<u8>, Option<Vec<u8>>)>) {
        let writes = self.pending_writes();
        self.committed_hash = self.hash_after(&writes);
        let mut batch: Vec<_> = writes.into_iter().map(|(k, (_, v))| (k, v)).collect();
        batch.push((
            STATE_HASH_KEY.to_vec(),
            Some(self.committed_hash.to_bytes()),
        ));
        batch.extend(extra);
        self.storage.write_batch(&batch);
        self.cache.clear();
        self.slots.clear();
        self.codes.clear();
        self.new_keys.clear();
        self.read_keys.lock().unwrap().clear();
    }

    /// Commit the in-memory cache to persistent storage.
    pub fn commit(&mut self) {
        self.commit_with(Vec::new());
    }

    /// Throw away every uncommitted change.
    pub fn discard(&mut self) {
        self.cache.clear();
        self.slots.clear();
        self.codes.clear();
        self.new_keys.clear();
        self.system_contracts = self
            .storage
            .get(SYSTEM_CONTRACTS_KEY)
            .and_then(|bytes| bincode::deserialize(&bytes).ok())
            .unwrap_or_default();
    }

    /// The database, for node data that must stay in step with the state.
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// The database, to read finalised data without holding the state's
    /// lock. RocksDB takes reads while it writes.
    pub fn shared_storage(&self) -> Arc<Storage> {
        self.storage.clone()
    }

    // ── Internal helpers ───────────────────────────────────────────────

    fn public_key_key(address: &Address) -> Vec<u8> {
        [b"pubkey:".as_slice(), address].concat()
    }

    fn account_key(address: &Address) -> Vec<u8> {
        let mut key = b"account:".to_vec();
        key.extend_from_slice(address);
        key
    }

    pub fn derive_contract_address(&self, creator: &Address, nonce: u64) -> Address {
        let mut data = Vec::new();
        data.extend_from_slice(creator);
        data.extend_from_slice(&nonce.to_le_bytes());
        crypto::hash_sha3_256(&data)
    }
}

// ── Execution helpers ──────────────────────────────────────────────────────

/// Database key of storage slot `key` of `contract`.
pub fn slot_key_of(contract: &Address, key: &[u8]) -> Vec<u8> {
    [b"storage:".as_slice(), contract, key].concat()
}

fn code_key(hash: &Hash) -> Vec<u8> {
    [b"code:".as_slice(), hash].concat()
}

/// The state as a contract reads it while it runs.
struct StateHost<'s>(&'s WorldState);

impl thunder_vm::Host for StateHost<'_> {
    fn storage(&self, contract: &Address, key: &[u8; thunder_vm::vm::WORD_BYTES]) -> Word {
        thunder_vm::storage_value(self.0.slot(contract, key).as_deref())
    }
    fn balance(&self, account: &Address) -> u64 {
        self.0.get_balance(account)
    }
}

/// Finalised state, read straight from the database: for read-only calls
/// that must not hold the node's locks.
pub struct CommittedHost(pub Arc<Storage>);

impl CommittedHost {
    pub fn account(&self, address: &Address) -> Account {
        self.0
            .get(&WorldState::account_key(address))
            .and_then(|bytes| bincode::deserialize(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn code(&self, address: &Address) -> Vec<u8> {
        let hash = self.account(address).code_hash;
        if hash == NO_CODE {
            return Vec::new();
        }
        self.0.get(&code_key(&hash)).unwrap_or_default()
    }
}

impl thunder_vm::Host for CommittedHost {
    fn storage(&self, contract: &Address, key: &[u8; thunder_vm::vm::WORD_BYTES]) -> Word {
        thunder_vm::storage_value(self.0.get(&slot_key_of(contract, key)).as_deref())
    }
    fn balance(&self, account: &Address) -> u64 {
        self.account(account).balance
    }
}

/// Whether a contract function may be invoked by a ContractCall transaction.
/// `init` runs only once, at deploy time; names starting with `_` are internal.
pub fn is_externally_callable(function_name: &str) -> bool {
    function_name != "init" && !function_name.starts_with('_') && !function_name.is_empty()
}

// ── Errors ─────────────────────────────────────────────────────────────────

/// Errors that can occur during state transitions.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("invalid transaction signature")]
    InvalidSignature,

    #[error("invalid nonce: expected {expected}, got {got}")]
    InvalidNonce { expected: u64, got: u64 },

    #[error("insufficient balance: required {required}, available {available}")]
    InsufficientBalance { required: u64, available: u64 },

    #[error("contract execution error: {0}")]
    ExecutionError(String),

    #[error("invalid chain id: expected {expected}, got {got}")]
    InvalidChainId { expected: u64, got: u64 },

    #[error("gas limit {provided} is below the intrinsic gas {required}")]
    IntrinsicGasTooLow { required: u64, provided: u64 },

    #[error("invalid transaction: {0}")]
    InvalidTransaction(String),
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::KeyPair;
    use thunder_vm::{Instruction, OpCode};

    const BLOCK: BlockContext = BlockContext {
        chain_id: 1,
        height: 1,
        timestamp: 1_700_000_000,
        features: FeatureSet::NONE,
        base_fee: 1,
        share_cap_total: None,
        min_stake: 0,
    };

    /// Install a contract with `init`, `ok` (stores 42 at slot 0) and `fail`
    /// (stores then reverts) entry points.
    fn install_test_contract(state: &mut WorldState, addr: Address) {
        let instructions = vec![
            // 0: init / ok -> storage[0] = 42; halt
            Instruction::with_operand(OpCode::Push, 0),
            Instruction::with_operand(OpCode::Push, 42),
            Instruction::new(OpCode::SStore),
            Instruction::new(OpCode::Halt),
            // 4: fail -> storage[1] = 7; revert
            Instruction::with_operand(OpCode::Push, 1),
            Instruction::with_operand(OpCode::Push, 7),
            Instruction::new(OpCode::SStore),
            Instruction::new(OpCode::Revert),
        ];
        let mut function_table = std::collections::BTreeMap::new();
        function_table.insert("init".to_string(), 0);
        function_table.insert("ok".to_string(), 0);
        function_table.insert("_internal".to_string(), 0);
        function_table.insert("fail".to_string(), 4);
        let compiled = CompiledContract {
            name: "Test".to_string(),
            instructions,
            function_table,
            state_slots: Default::default(),
            function_params: Default::default(),
        };
        state.set_code(&addr, bincode::serialize(&compiled).unwrap());
    }

    /// Random and damaged contracts, deployed and called through the normal
    /// transaction path, never panic, give the same result on two separate
    /// states (consensus depends on it) and never create or destroy coins.
    #[test]
    fn fuzz_deploy_and_call_random_contracts() {
        const START: u64 = 1_000_000_000_000;
        let sender = KeyPair::from_secret_bytes(&[7; 32]);
        thunder_vm::fuzzing::run("contracts", 200, |rng| {
            let program = rng.program(40);
            let mut function_table = std::collections::BTreeMap::new();
            for name in ["init", "f"] {
                if !rng.chance(4) {
                    let entry = rng.below(program.len() + 2);
                    function_table.insert(name.to_string(), entry);
                }
            }
            let contract = thunder_vm::CompiledContract {
                name: "Fuzz".to_string(),
                instructions: program,
                function_table,
                state_slots: Default::default(),
                function_params: Default::default(),
            };
            let mut code = crate::codec::encode(&contract);
            if rng.chance(3) {
                rng.mutate(&mut code);
            }
            let mut deploy =
                Transaction::new_deploy(1, 0, sender.address(), code.clone(), 2_000_000, 1);
            deploy.sign(&sender);
            let contract_address = {
                let mut data = sender.address().to_vec();
                data.extend_from_slice(&0u64.to_le_bytes());
                crypto::hash_sha3_256(&data)
            };
            let mut call = Transaction::new_call(
                1,
                1,
                sender.address(),
                contract_address,
                rng.below(1_000_000) as u64,
                b"f".to_vec(),
                2_000_000,
                1,
            );
            call.sign(&sender);

            let mut outcomes = Vec::new();
            for _ in 0..2 {
                let dir =
                    std::env::temp_dir().join(format!("thunder_fuzz_{}", rand::random::<u64>()));
                let mut state = WorldState::new(dir.to_str().unwrap());
                state.set_account(&sender.address(), Account::with_balance(START));
                let mut fees = 0;
                let mut receipts = Vec::new();
                for tx in [&deploy, &call] {
                    let receipt = state.apply_transaction(tx, &BLOCK);
                    if let Ok(r) = &receipt {
                        fees += r.fee;
                        assert!(r.gas_used <= tx.gas_limit);
                    }
                    receipts.push(format!("{receipt:?}"));
                }
                // Contracts can pay any address: count every account touched
                // (nothing is committed, so they are all in the cache).
                let held: u64 = state.cache.values().map(|a| a.balance).sum();
                assert_eq!(held + fees, START, "coins created or destroyed");
                outcomes.push((receipts, state.compute_state_root()));
                drop(state);
                let _ = std::fs::remove_dir_all(&dir);
            }
            assert_eq!(outcomes[0], outcomes[1], "not deterministic");
        });
    }

    fn funded(state: &mut WorldState, balance: u64) -> KeyPair {
        let kp = KeyPair::generate();
        state.set_account(&kp.address(), Account::with_balance(balance));
        kp
    }

    #[test]
    fn test_transfer_charges_only_used_gas() {
        let mut state = temp_state();
        let sender = funded(&mut state, 1_000_000);
        let to = [9u8; 32];
        // Offer 100k gas; a transfer only uses 21k, the rest is refunded.
        let mut tx = Transaction::new_transfer(1, 0, sender.address(), to, 500, 100_000, 2);
        tx.sign(&sender);
        let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
        assert!(receipt.success);
        assert_eq!(receipt.gas_used, 21_000);
        assert_eq!(receipt.fee, 42_000);
        assert_eq!(
            state.get_balance(&sender.address()),
            1_000_000 - 500 - 42_000
        );
        assert_eq!(state.get_balance(&to), 500);
    }

    #[test]
    fn test_the_first_executed_transaction_records_the_key() {
        let mut state = temp_state();
        let sender = funded(&mut state, 1_000_000);
        let to = [9u8; 32];
        let tx = |nonce, value| {
            let mut tx =
                Transaction::new_transfer(1, nonce, sender.address(), to, value, 21_000, 1);
            tx.sign(&sender);
            tx
        };
        // Nothing recorded yet: a transaction without its key is refused.
        assert!(matches!(
            state.apply_transaction(&tx(0, 1).without_public_key(), &BLOCK),
            Err(StateError::InvalidSignature)
        ));
        // Refused for its nonce: records nothing either.
        assert!(state.apply_transaction(&tx(5, 1), &BLOCK).is_err());
        assert_eq!(state.public_key(&sender.address()), None);
        let before = state.compute_state_root();

        // A failed execution still consumes the nonce, and records the key.
        let mut no_contract =
            Transaction::new_call(1, 0, sender.address(), to, 0, b"run".to_vec(), 100_000, 1);
        no_contract.sign(&sender);
        assert!(
            !state
                .apply_transaction(&no_contract, &BLOCK)
                .unwrap()
                .success
        );
        assert_eq!(
            state.public_key(&sender.address()),
            Some(sender.public_key())
        );
        assert_ne!(
            state.compute_state_root(),
            before,
            "the key is part of the state"
        );
        state.commit();
        assert_eq!(
            state.public_key(&sender.address()),
            Some(sender.public_key())
        );

        // From now on the key can be left out; a forged one still fails.
        let short = tx(1, 1).without_public_key();
        assert!(state.apply_transaction(&short, &BLOCK).unwrap().success);
        let mut forged = tx(2, 1).without_public_key();
        forged.signature[0] ^= 1;
        assert!(matches!(
            state.apply_transaction(&forged, &BLOCK),
            Err(StateError::InvalidSignature)
        ));
        // Left out, it skips the signature check only when told so; the key
        // must still be recorded.
        let stranger = funded(&mut state, 1_000_000);
        let mut theirs = Transaction::new_transfer(1, 0, stranger.address(), to, 1, 21_000, 1);
        theirs.sign(&stranger);
        assert!(matches!(
            state.apply_transaction_checked(
                &theirs.without_public_key(),
                &BLOCK,
                SignatureCheck::AlreadyVerified
            ),
            Err(StateError::InvalidSignature)
        ));
    }

    #[test]
    fn test_invalid_transactions_change_nothing() {
        let mut state = temp_state();
        let sender = funded(&mut state, 1_000_000);
        let to = [9u8; 32];

        let mut wrong_chain = Transaction::new_transfer(99, 0, sender.address(), to, 1, 21_000, 1);
        wrong_chain.sign(&sender);
        assert!(matches!(
            state.apply_transaction(&wrong_chain, &BLOCK),
            Err(StateError::InvalidChainId {
                expected: 1,
                got: 99
            })
        ));

        let mut low_gas = Transaction::new_transfer(1, 0, sender.address(), to, 1, 20_999, 1);
        low_gas.sign(&sender);
        assert!(matches!(
            state.apply_transaction(&low_gas, &BLOCK),
            Err(StateError::IntrinsicGasTooLow { .. })
        ));

        let mut free = Transaction::new_transfer(1, 0, sender.address(), to, 1, 21_000, 0);
        free.sign(&sender);
        assert!(state.apply_transaction(&free, &BLOCK).is_err());

        let reward = Transaction::new_system_reward(1, 0, to, 1_000);
        assert!(state.apply_transaction(&reward, &BLOCK).is_err());

        let account = state.get_account(&sender.address());
        assert_eq!(account.balance, 1_000_000);
        assert_eq!(account.nonce, 0);
        assert_eq!(state.get_balance(&to), 0);
    }

    /// A contract whose `add(a, b)` stores a + b at slot 0, and whose
    /// `fail` writes slot 1 and reverts at deploy time.
    fn adder() -> CompiledContract {
        let instructions = vec![
            Instruction::new(OpCode::Add),
            Instruction::with_operand(OpCode::Push, 0),
            Instruction::new(OpCode::Swap),
            Instruction::new(OpCode::SStore),
            Instruction::new(OpCode::Halt),
        ];
        CompiledContract {
            name: "Adder".to_string(),
            instructions,
            function_table: BTreeMap::from([("add".to_string(), 0)]),
            state_slots: Default::default(),
            function_params: BTreeMap::from([("add".to_string(), 2)]),
        }
    }

    fn call(sender: &KeyPair, nonce: u64, to: Address, data: Vec<u8>) -> Transaction {
        let mut tx = Transaction::new_call(1, nonce, sender.address(), to, 0, data, 200_000, 1);
        tx.sign(sender);
        tx
    }

    #[test]
    fn test_a_call_reports_its_events_unless_it_fails() {
        // ping(): log topic 7, data 9. fail(): the same log, then revert.
        let log = || {
            vec![
                Instruction::with_operand(OpCode::Push, 9),
                Instruction::with_operand(OpCode::Push, 7),
                Instruction::with_operand(OpCode::Push, 1),
                Instruction::new(OpCode::Log),
            ]
        };
        let mut instructions = log();
        instructions.push(Instruction::new(OpCode::Halt));
        let fail_at = instructions.len();
        instructions.extend(log());
        instructions.push(Instruction::with_operand(OpCode::Push, 0));
        instructions.push(Instruction::new(OpCode::Require));
        let compiled = CompiledContract {
            name: "Events".to_string(),
            instructions,
            function_table: BTreeMap::from([
                ("ping".to_string(), 0),
                ("fail".to_string(), fail_at),
            ]),
            state_slots: Default::default(),
            function_params: Default::default(),
        };
        let mut state = temp_state();
        let contract = [5u8; 32];
        state.set_code(&contract, bincode::serialize(&compiled).unwrap());
        let sender = funded(&mut state, 10_000_000);

        let ok = state
            .apply_transaction(&call(&sender, 0, contract, b"ping".to_vec()), &BLOCK)
            .unwrap();
        assert!(ok.success, "{:?}", ok.error);
        let word = |v: u64| thunder_vm::word_bytes(Word::from(v));
        assert_eq!(
            ok.logs,
            vec![Log {
                address: contract,
                topics: vec![word(7)],
                data: word(9),
            }]
        );

        let failed = state
            .apply_transaction(&call(&sender, 1, contract, b"fail".to_vec()), &BLOCK)
            .unwrap();
        assert!(!failed.success);
        assert!(failed.logs.is_empty(), "a failed call emitted nothing");

        // A plain transfer has no events, and the last call's are gone.
        let mut transfer =
            Transaction::new_transfer(1, 2, sender.address(), [8u8; 32], 1, 21_000, 1);
        transfer.sign(&sender);
        assert!(state
            .apply_transaction(&transfer, &BLOCK)
            .unwrap()
            .logs
            .is_empty());
    }

    #[test]
    fn test_calls_pass_arguments_and_must_pass_them_all() {
        use thunder_vm::abi::encode_call;
        let mut state = temp_state();
        let contract = [5u8; 32];
        state.set_code(&contract, bincode::serialize(&adder()).unwrap());
        let sender = funded(&mut state, 10_000_000);
        let w = |v: u64| Word::from(v);

        let ok = call(&sender, 0, contract, encode_call("add", &[w(2), w(3)]));
        let receipt = state.apply_transaction(&ok, &BLOCK).unwrap();
        assert!(receipt.success, "{:?}", receipt.error);
        assert_eq!(state.slot(&contract, &slot_key(0)), Some(stored(5)));

        // Too few or too many arguments: refused before any code runs.
        for (nonce, args) in [(1, vec![w(2)]), (2, vec![w(1), w(2), w(3)])] {
            let tx = call(&sender, nonce, contract, encode_call("add", &args));
            let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
            assert!(!receipt.success);
            assert!(receipt.error.unwrap().contains("takes 2 arguments"));
            assert_eq!(receipt.gas_used, tx.intrinsic_gas(), "no execution gas");
        }
    }

    #[test]
    fn test_a_call_writes_only_what_it_changes() {
        let mut state = temp_state();
        let contract = [5u8; 32];
        state.set_code(&contract, bincode::serialize(&adder()).unwrap());
        for i in 1..=5_000u64 {
            state.set_slot(&contract, &slot_key(i), stored(i));
        }
        let sender = funded(&mut state, 10_000_000);
        state.commit();

        let data = thunder_vm::abi::encode_call("add", &[Word::from(1u64), Word::from(1u64)]);
        let receipt = state
            .apply_transaction(&call(&sender, 0, contract, data), &BLOCK)
            .unwrap();
        assert!(receipt.success, "{:?}", receipt.error);
        // The sender's account and key (its first transaction records it)
        // and the one slot: not the contract's 5,000.
        let writes = state.pending_writes();
        assert_eq!(writes.len(), 3, "{:?}", writes.keys().collect::<Vec<_>>());
        assert!(writes.contains_key(&slot_key_of(&contract, &slot_key(0))));
    }

    #[test]
    fn test_a_cleared_slot_leaves_no_trace() {
        let mut state = temp_state();
        let before = state.compute_state_root();
        state.set_slot(&[1; 32], &slot_key(3), stored(7));
        state.commit();
        assert_ne!(state.compute_state_root(), before);
        state.set_slot(&[1; 32], &slot_key(3), stored(0));
        state.commit();
        assert_eq!(state.compute_state_root(), before);
        assert!(state.slot(&[1; 32], &slot_key(3)).is_none());
        assert!(state
            .storage()
            .get(&slot_key_of(&[1; 32], &slot_key(3)))
            .is_none());
    }

    #[test]
    fn test_a_failed_deploy_stores_no_code() {
        let mut state = temp_state();
        let sender = funded(&mut state, 10_000_000_000);
        // init writes a slot, then reverts.
        let mut compiled = adder();
        compiled.instructions = vec![
            Instruction::with_operand(OpCode::Push, 1),
            Instruction::with_operand(OpCode::Push, 7),
            Instruction::new(OpCode::SStore),
            Instruction::new(OpCode::Revert),
        ];
        compiled.function_table = BTreeMap::from([("init".to_string(), 0)]);
        compiled.function_params = BTreeMap::new();
        let code = bincode::serialize(&compiled).unwrap();
        let mut deploy = Transaction::new_deploy(1, 0, sender.address(), code, 5_000_000, 1);
        deploy.sign(&sender);
        let receipt = state.apply_transaction(&deploy, &BLOCK).unwrap();
        assert!(!receipt.success);
        let address = state.derive_contract_address(&sender.address(), 0);
        assert!(!state.get_account(&address).is_contract());
        assert!(state.codes.is_empty() && state.slots.is_empty());
    }

    #[test]
    fn test_reverted_call_rolls_back_value_and_storage() {
        let mut state = temp_state();
        let contract = [5u8; 32];
        install_test_contract(&mut state, contract);
        let sender = funded(&mut state, 10_000_000);

        let mut tx = Transaction::new_call(
            1,
            0,
            sender.address(),
            contract,
            1_000,
            b"fail".to_vec(),
            200_000,
            1,
        );
        tx.sign(&sender);
        let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
        assert!(!receipt.success);
        assert!(receipt.error.unwrap().contains("reverted"));

        let after = state.get_account(&sender.address());
        assert_eq!(after.nonce, 1, "nonce is consumed even on failure");
        assert_eq!(
            after.balance,
            10_000_000 - receipt.fee,
            "value is returned, only gas is paid"
        );
        let contract_acc = state.get_account(&contract);
        assert_eq!(contract_acc.balance, 0);
        assert!(
            state.slot(&contract, &slot_key(1)).is_none(),
            "storage writes are rolled back"
        );
    }

    #[test]
    fn test_successful_call_moves_value_and_charges_vm_gas() {
        let mut state = temp_state();
        let contract = [5u8; 32];
        install_test_contract(&mut state, contract);
        let sender = funded(&mut state, 10_000_000);

        let mut tx = Transaction::new_call(
            1,
            0,
            sender.address(),
            contract,
            1_000,
            b"ok".to_vec(),
            200_000,
            1,
        );
        tx.sign(&sender);
        let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
        assert!(receipt.success, "{:?}", receipt.error);
        assert!(
            receipt.gas_used > 21_000,
            "VM gas is charged on top of intrinsic gas"
        );
        assert_eq!(state.get_balance(&contract), 1_000);
        assert_eq!(
            state.get_balance(&sender.address()),
            10_000_000 - 1_000 - receipt.fee
        );
    }

    /// Contract whose `pay` sends `amount` to `to` (or the caller), then halts.
    fn install_payer(state: &mut WorldState, addr: Address, to: Option<Address>, amount: u64) {
        let mut instructions = Vec::new();
        match to {
            Some(to) => instructions.push(Instruction::with_word(
                OpCode::Push,
                thunder_vm::address_word(&to),
            )),
            None => instructions.push(Instruction::new(OpCode::Caller)),
        }
        instructions.push(Instruction::with_operand(OpCode::Push, amount));
        instructions.push(Instruction::new(OpCode::Transfer));
        instructions.push(Instruction::new(OpCode::Halt));
        let mut function_table = std::collections::BTreeMap::new();
        function_table.insert("pay".to_string(), 0);
        let compiled = CompiledContract {
            name: "Payer".to_string(),
            instructions,
            function_table,
            state_slots: Default::default(),
            function_params: Default::default(),
        };
        state.set_code(&addr, bincode::serialize(&compiled).unwrap());
    }

    #[test]
    fn test_contract_transfer_reaches_real_account() {
        let mut state = temp_state();
        let contract = [5u8; 32];
        install_payer(&mut state, contract, None, 400);
        let sender = funded(&mut state, 10_000_000);

        // Send 1,000 in; the contract pays 400 back to caller().
        let mut tx = Transaction::new_call(
            1,
            0,
            sender.address(),
            contract,
            1_000,
            b"pay".to_vec(),
            200_000,
            1,
        );
        tx.sign(&sender);
        let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
        assert!(receipt.success, "{:?}", receipt.error);
        assert_eq!(state.get_balance(&contract), 600);
        assert_eq!(
            state.get_balance(&sender.address()),
            10_000_000 - 600 - receipt.fee
        );
    }

    #[test]
    fn test_contract_transfer_reaches_an_address_sharing_the_callers_prefix() {
        // A 64-bit VM saw both as the same account; full addresses do not.
        let mut state = temp_state();
        let sender = funded(&mut state, 10_000_000);
        let mut neighbour = sender.address();
        neighbour[31] ^= 0xff;
        let contract = [5u8; 32];
        install_payer(&mut state, contract, Some(neighbour), 400);

        let mut tx = Transaction::new_call(
            1,
            0,
            sender.address(),
            contract,
            1_000,
            b"pay".to_vec(),
            200_000,
            1,
        );
        tx.sign(&sender);
        let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
        assert!(receipt.success, "{:?}", receipt.error);
        assert_eq!(state.get_balance(&neighbour), 400);
        assert_eq!(state.get_balance(&contract), 600);
        assert_eq!(
            state.get_balance(&sender.address()),
            10_000_000 - 1_000 - receipt.fee
        );
    }

    #[test]
    fn test_contract_transfer_beyond_its_balance_fails_and_rolls_back() {
        let mut state = temp_state();
        let contract = [5u8; 32];
        install_payer(&mut state, contract, Some([9u8; 32]), 5_000);
        let sender = funded(&mut state, 10_000_000);

        let mut tx = Transaction::new_call(
            1,
            0,
            sender.address(),
            contract,
            1_000,
            b"pay".to_vec(),
            200_000,
            1,
        );
        tx.sign(&sender);
        let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
        assert!(!receipt.success);
        assert!(receipt.error.unwrap().contains("insufficient balance"));
        assert_eq!(state.get_balance(&contract), 0, "value sent in is returned");
        assert_eq!(state.get_balance(&[9u8; 32]), 0);
        assert_eq!(
            state.get_balance(&sender.address()),
            10_000_000 - receipt.fee
        );
    }

    #[test]
    fn test_addresses_sharing_a_prefix_are_separate_accounts() {
        let mut state = temp_state();
        let attacker = funded(&mut state, 1_000_000);
        let victim = funded(&mut state, 1_000_000);

        let mut forged = victim.address();
        forged[31] ^= 0xff;
        let mut squat = Transaction::new_transfer(1, 0, attacker.address(), forged, 0, 21_000, 1);
        squat.sign(&attacker);
        assert!(state.apply_transaction(&squat, &BLOCK).unwrap().success);

        // The victim can still use their account.
        let mut tx = Transaction::new_transfer(1, 0, victim.address(), [9u8; 32], 1, 21_000, 1);
        tx.sign(&victim);
        assert!(state.apply_transaction(&tx, &BLOCK).unwrap().success);
    }

    #[test]
    fn test_gas_limit_is_capped() {
        let mut state = temp_state();
        let sender = funded(&mut state, u64::MAX / 2);
        let mut tx =
            Transaction::new_transfer(1, 0, sender.address(), [9u8; 32], 1, MAX_TX_GAS + 1, 1);
        tx.sign(&sender);
        assert!(state.apply_transaction(&tx, &BLOCK).is_err());
    }

    #[test]
    fn test_init_and_internal_functions_are_not_callable() {
        let mut state = temp_state();
        let contract = [5u8; 32];
        install_test_contract(&mut state, contract);
        let sender = funded(&mut state, 10_000_000);

        for (nonce, name) in [(0u64, "init"), (1, "_internal")] {
            let mut tx = Transaction::new_call(
                1,
                nonce,
                sender.address(),
                contract,
                0,
                name.as_bytes().to_vec(),
                200_000,
                1,
            );
            tx.sign(&sender);
            let receipt = state.apply_transaction(&tx, &BLOCK).unwrap();
            assert!(!receipt.success, "{} must not be callable", name);
        }
        assert!(state.slot(&contract, &slot_key(0)).is_none());
    }

    #[test]
    fn test_deploy_runs_init_and_rejects_invalid_bytecode() {
        let mut state = temp_state();
        let sender = funded(&mut state, 1_000_000_000);

        let mut bad = Transaction::new_deploy(1, 0, sender.address(), vec![1, 2, 3], 1_000_000, 1);
        bad.sign(&sender);
        let receipt = state.apply_transaction(&bad, &BLOCK).unwrap();
        assert!(!receipt.success);
        assert!(!state
            .get_account(&state.derive_contract_address(&sender.address(), 0))
            .is_contract());

        let source = [7u8; 32];
        install_test_contract(&mut state, source);
        let code = state.code(&source);
        let mut deploy = Transaction::new_deploy(
            1,
            1,
            sender.address(),
            code.clone(),
            53_000 + code.len() as u64 * 200 + 100_000,
            1,
        );
        deploy.sign(&sender);
        let receipt = state.apply_transaction(&deploy, &BLOCK).unwrap();
        assert!(receipt.success, "{:?}", receipt.error);
        let address = state.derive_contract_address(&sender.address(), 1);
        assert!(state.get_account(&address).is_contract());
        assert_eq!(state.code(&address), code);
        assert_eq!(
            state.slot(&address, &slot_key(0)),
            Some(stored(42)),
            "init ran at deploy time"
        );
    }

    fn temp_state() -> WorldState {
        let dir = std::env::temp_dir().join(format!("thunder_test_{}", rand::random::<u64>()));
        WorldState::new(dir.to_str().unwrap())
    }

    #[test]
    fn test_default_account() {
        let state = temp_state();
        let addr = [1u8; 32];
        let account = state.get_account(&addr);
        assert_eq!(account.balance, 0);
        assert_eq!(account.nonce, 0);
    }

    #[test]
    fn test_set_and_get_account() {
        let mut state = temp_state();
        let addr = [2u8; 32];
        let mut account = Account::with_balance(1_000_000);
        account.nonce = 5;
        state.set_account(&addr, account.clone());

        let fetched = state.get_account(&addr);
        assert_eq!(fetched.balance, 1_000_000);
        assert_eq!(fetched.nonce, 5);
    }

    #[test]
    fn test_apply_transfer() {
        let mut state = temp_state();
        let sender_kp = KeyPair::generate();
        let recipient_kp = KeyPair::generate();

        // Give the sender some coins.
        state.set_account(&sender_kp.address(), Account::with_balance(1_000_000));

        // Create and sign a transfer.
        let mut tx = Transaction::new_transfer(
            1,
            0,
            sender_kp.address(),
            recipient_kp.address(),
            500,
            21_000,
            1,
        );
        tx.sign(&sender_kp);

        let result = state.apply_transaction(&tx, &BLOCK);
        assert!(result.is_ok());

        let sender_acc = state.get_account(&sender_kp.address());
        let recipient_acc = state.get_account(&recipient_kp.address());

        assert_eq!(recipient_acc.balance, 500);
        assert!(sender_acc.balance < 1_000_000); // balance reduced by value + fee
        assert_eq!(sender_acc.nonce, 1);
    }

    #[test]
    fn test_replayed_transaction_is_rejected() {
        let mut state = temp_state();
        let sender_kp = KeyPair::generate();
        let recipient_kp = KeyPair::generate();
        state.set_account(&sender_kp.address(), Account::with_balance(1_000_000));

        let mut tx = Transaction::new_transfer(
            1,
            0,
            sender_kp.address(),
            recipient_kp.address(),
            500,
            21_000,
            1,
        );
        tx.sign(&sender_kp);

        assert!(state.apply_transaction(&tx, &BLOCK).is_ok());
        // Same signed tx again must fail: its nonce is already used.
        assert!(matches!(
            state.apply_transaction(&tx, &BLOCK),
            Err(StateError::InvalidNonce {
                expected: 1,
                got: 0
            })
        ));
        assert_eq!(state.get_account(&recipient_kp.address()).balance, 500);
    }

    #[test]
    fn test_insufficient_balance() {
        let mut state = temp_state();
        let sender_kp = KeyPair::generate();
        let recipient_kp = KeyPair::generate();

        state.set_account(&sender_kp.address(), Account::with_balance(100));

        let mut tx = Transaction::new_transfer(
            1,
            0,
            sender_kp.address(),
            recipient_kp.address(),
            99999,
            21_000,
            1,
        );
        tx.sign(&sender_kp);

        let result = state.apply_transaction(&tx, &BLOCK);
        assert!(matches!(
            result,
            Err(StateError::InsufficientBalance { .. })
        ));
    }

    #[test]
    fn test_state_root_covers_the_whole_state() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        // The same final state must give the same root, however it was built.
        let mut one = temp_state();
        one.set_account(&a, Account::with_balance(5));
        one.set_account(&b, Account::with_balance(7));
        let uncommitted = one.compute_state_root();
        one.commit();
        assert_eq!(one.compute_state_root(), uncommitted);

        let mut two = temp_state();
        two.set_account(&b, Account::with_balance(99));
        two.commit();
        two.set_account(&b, Account::with_balance(7));
        two.commit();
        two.set_account(&a, Account::with_balance(5));
        assert_eq!(two.compute_state_root(), uncommitted);

        // A difference in an account no recent block touched still shows.
        let mut three = temp_state();
        three.set_account(&a, Account::with_balance(6));
        three.commit();
        three.set_account(&b, Account::with_balance(7));
        assert_ne!(three.compute_state_root(), uncommitted);
    }

    #[test]
    fn test_remembered_root_is_only_reused_for_the_same_changes() {
        let a = [1u8; 32];
        let fresh = |balance| {
            let mut state = temp_state();
            state.set_account(&a, Account::with_balance(balance));
            state.commit();
            state.compute_state_root()
        };
        // A change after the root was taken must not be committed with it.
        let mut state = temp_state();
        state.set_account(&a, Account::with_balance(5));
        let stale = state.compute_state_root();
        state.set_account(&a, Account::with_balance(6));
        state.commit();
        assert_ne!(state.compute_state_root(), stale);
        assert_eq!(state.compute_state_root(), fresh(6));

        // Unchanged in between: the remembered hash is the one committed.
        state.set_account(&a, Account::with_balance(9));
        let root = state.compute_state_root();
        state.commit();
        assert_eq!(state.compute_state_root(), root);
        assert_eq!(root, fresh(9));
    }

    #[test]
    fn test_state_root_ignores_storage_insertion_order() {
        let root = |keys: &[u8]| {
            let mut state = temp_state();
            for k in keys {
                state.set_slot(&[1; 32], &[*k; 32], vec![*k + 1; 32]);
            }
            state.compute_state_root()
        };
        let forward: Vec<u8> = (0..50).collect();
        let backward: Vec<u8> = (0..50).rev().collect();
        assert_eq!(root(&forward), root(&backward));
    }

    #[test]
    fn test_discard_restores_the_committed_state() {
        let mut state = temp_state();
        state.set_account(&[1; 32], Account::with_balance(5));
        state.commit();
        let root = state.compute_state_root();
        state.set_account(&[1; 32], Account::with_balance(6));
        state.system_contracts.insert("X".into(), [3; 32]);
        state.discard();
        assert_eq!(state.compute_state_root(), root);
        assert_eq!(state.get_balance(&[1; 32]), 5);
    }
}
