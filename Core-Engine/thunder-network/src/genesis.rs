// ---------------------------------------------------------------------------
//  Thunder Blockchain — Genesis
// ---------------------------------------------------------------------------
//  Every node of a network must start from the same genesis file. The genesis
//  block commits to all of it, and events, blocks and the P2P handshake commit
//  to the genesis block, so nodes of different networks cannot be mixed up.
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thunder_consensus::pos::ValidatorSet;
use thunder_core::block::{Block, GENESIS_TIMESTAMP};
use thunder_core::crypto::{self, Address, Hash, KeyPair};
use thunder_core::state::{BlockContext, WorldState};
use thunder_core::transaction::{Transaction, TransactionKind};

/// Chain id of the Thunder testnet; transactions for other chains are rejected.
pub const DEFAULT_CHAIN_ID: u64 = 100;

const NANO: u64 = 1_000_000_000;

/// Smallest stake that makes an account a validator: 1,000 THDR.
pub const DEFAULT_MIN_STAKE: u64 = 1_000 * NANO;

// Compiled in: nodes must not depend on whatever files are on their disk.
const GENESIS_POOL_SOURCE: &str = include_str!("../../contracts/genesis/genesiscontract.ths");
const STAKING_POOL_SOURCE: &str = include_str!("../../contracts/staking-pool/StakingPool.ths");

/// The genesis file (JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Genesis {
    pub chain_id: u64,
    pub timestamp: u64,
    /// Smallest stake, in nano-THDR, that makes an account a validator.
    pub min_stake: u64,
    pub validators: Vec<GenesisValidator>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenesisValidator {
    /// Hybrid public key, hex.
    pub public_key: String,
    /// Locked stake in nano-THDR. It can never be withdrawn.
    pub stake: u64,
    /// Spendable balance in nano-THDR.
    pub balance: u64,
}

/// What a genesis file expands to.
pub(crate) struct GenesisState {
    pub block: Block,
    pub validator_set: ValidatorSet,
    pub locked_stake: BTreeMap<Address, u64>,
}

impl Genesis {
    /// Equal validators with 200M THDR staked and 1B THDR spendable in total.
    pub fn new(chain_id: u64, public_keys: Vec<String>) -> Self {
        let n = public_keys.len().max(1) as u64;
        Self {
            chain_id,
            timestamp: GENESIS_TIMESTAMP,
            min_stake: DEFAULT_MIN_STAKE,
            validators: public_keys
                .into_iter()
                .map(|public_key| GenesisValidator {
                    public_key,
                    stake: 200_000_000 * NANO / n,
                    balance: 1_000_000_000 * NANO / n,
                })
                .collect(),
        }
    }

    /// A private network whose only validator is `key_pair`.
    pub fn single(key_pair: &KeyPair) -> Self {
        Self::new(DEFAULT_CHAIN_ID, vec![hex::encode(key_pair.public_key())])
    }

    /// Commitment to the whole file.
    pub fn config_hash(&self) -> Hash {
        let bytes = bincode::serialize(self).expect("serialize genesis");
        crypto::hash_sha3_256(&[b"thunder-genesis-v1".as_slice(), &bytes].concat())
    }

    /// Write the genesis accounts and contracts into an empty state.
    pub(crate) fn build(&self, state: &mut WorldState) -> Result<GenesisState, String> {
        if self.validators.is_empty() {
            return Err("genesis needs at least one validator".into());
        }
        let ctx = BlockContext {
            chain_id: self.chain_id,
            height: 0,
            timestamp: self.timestamp,
        };
        let mut transactions = Vec::new();

        // System contracts are deployed by the zero address, which no key owns.
        let deployer = [0u8; 32];
        for (nonce, (name, source)) in [
            ("GenesisPool", GENESIS_POOL_SOURCE),
            ("StakingPool", STAKING_POOL_SOURCE),
        ]
        .into_iter()
        .enumerate()
        {
            let nonce = nonce as u64;
            let compiled = thunder_lang::compile_source(source)
                .map_err(|e| format!("{name} does not compile: {e}"))?;
            let bytecode = bincode::serialize(&compiled).expect("serialize contract");
            let tx = Transaction::new_deploy(self.chain_id, nonce, deployer, bytecode, 0, 0);
            state
                .apply_genesis(&tx, &ctx)
                .map_err(|e| format!("{name} deploy failed: {e}"))?;
            let address = state.derive_contract_address(&deployer, nonce);
            state.system_contracts.insert(name.to_string(), address);
            transactions.push(tx);
        }

        let genesis_pool = state.system_contracts["GenesisPool"];
        let mut validator_set = ValidatorSet::new(self.min_stake);
        let mut locked_stake = BTreeMap::new();
        for validator in &self.validators {
            let public_key = hex::decode(&validator.public_key)
                .ok()
                .filter(|k| k.len() == crypto::HYBRID_PUBLIC_KEY_LEN)
                .ok_or("genesis validator has an invalid public key")?;
            let address = crypto::address_from_public_key(&public_key);
            validator_set
                .register(address, public_key.clone(), validator.stake, 0)
                .map_err(|e| format!("genesis validator: {e}"))?;
            locked_stake.insert(address, validator.stake);

            let mut account = state.get_account(&address);
            account.balance = validator
                .balance
                .checked_add(validator.stake)
                .ok_or("genesis balance overflows")?;
            state.set_account(&address, account);
            state.register_id(&address).map_err(|e| e.to_string())?;

            let mut tx = Transaction::new_stake(
                self.chain_id,
                0,
                address,
                genesis_pool,
                validator.stake,
                0,
                0,
                0,
            );
            tx.public_key = public_key;
            debug_assert_eq!(tx.kind, TransactionKind::Stake);
            state
                .apply_genesis(&tx, &ctx)
                .map_err(|e| format!("genesis stake failed: {e}"))?;
            transactions.push(tx);
        }

        Ok(GenesisState {
            block: Block::genesis(
                self.config_hash(),
                self.timestamp,
                state.compute_state_root(),
                transactions,
            ),
            validator_set,
            locked_stake,
        })
    }
}
