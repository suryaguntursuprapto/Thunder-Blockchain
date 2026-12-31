// ---------------------------------------------------------------------------
//  Thunder Blockchain — Genesis
// ---------------------------------------------------------------------------
//  Every node of a network must start from the same genesis file. The genesis
//  block commits to all of it, and events, blocks and the P2P handshake commit
//  to the genesis block, so nodes of different networks cannot be mixed up.
//
//  The file holds everything block 0 is made of, including the bytecode of
//  the system contracts: a node built with another compiler version still
//  derives the same block 0 from it.
// ---------------------------------------------------------------------------

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thunder_consensus::abft::EPOCH_ROUNDS;
use thunder_consensus::pos::ValidatorSet;
use thunder_core::block::Block;
use thunder_core::crypto::{self, Address, Hash, KeyPair};
use thunder_core::state::{BlockContext, WorldState};
use thunder_core::transaction::{Transaction, TransactionKind};
use thunder_core::upgrades::Schedule;

/// Chain id of the Thunder testnet, the one the wallet signs for. Any other
/// network needs a chain id of its own: a transaction signed for one network
/// is valid on every network with the same chain id.
pub const DEFAULT_CHAIN_ID: u64 = 100;

const NANO: u64 = 1_000_000_000;

/// Smallest stake that makes an account a validator: 1,000 THDR.
pub const DEFAULT_MIN_STAKE: u64 = 1_000 * NANO;
/// New coins per block, before half of the block's income is burned: 0.01 THDR.
pub const DEFAULT_BLOCK_SUBSIDY: u64 = 10_000_000;
/// Share of the stake burned when a validator signs conflicting events.
pub const DEFAULT_SLASH_PERCENT: u64 = 10;
/// Epochs an unstaked amount stays slashable before it is paid out. A fork
/// can be proven during its epoch and the next, so it must be at least 2.
pub const DEFAULT_UNBONDING_EPOCHS: u64 = 2;
pub const UNBONDING_EPOCHS_RANGE: std::ops::RangeInclusive<u64> = 2..=1_000;
/// Percent of the base fee of a successful contract call that goes to the
/// account that deployed the contract, instead of being burned.
pub const DEFAULT_DEVELOPER_SHARE_PERCENT: u64 = 20;
/// Percent of its delegators' part of a reward a validator keeps.
pub const DEFAULT_DELEGATION_COMMISSION_PERCENT: u64 = 10;
/// Total locked stake and spendable balance `Genesis::new` hands out.
pub const DEFAULT_TOTAL_STAKE: u64 = 200_000_000 * NANO;
pub const DEFAULT_TOTAL_BALANCE: u64 = 1_000_000_000 * NANO;

/// Range of `epoch_rounds` a genesis may choose.
pub const EPOCH_ROUNDS_RANGE: std::ops::RangeInclusive<u64> = 10..=100_000;

/// The system contracts, in the order they are deployed (which fixes their
/// addresses).
pub const SYSTEM_CONTRACTS: [&str; 2] = ["GenesisPool", "StakingPool"];

// Used only to write new genesis files: a node takes the bytecode from the file.
const GENESIS_POOL_SOURCE: &str = include_str!("../../contracts/genesis/genesiscontract.ths");
const STAKING_POOL_SOURCE: &str = include_str!("../../contracts/staking-pool/StakingPool.ths");

/// The ThunderVM this version runs: 3 is the 256-bit VM with storage kept
/// slot by slot and function arguments. The system contracts in a genesis
/// file are bytecode for one VM, and its storage layout, so a file made for
/// another is refused.
pub const VM_VERSION: u32 = 3;

/// Files made before the field existed were for the 64-bit VM.
fn first_vm() -> u32 {
    1
}

/// The genesis file (JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Genesis {
    /// The ThunderVM the system contracts are compiled for (`VM_VERSION`).
    #[serde(default = "first_vm")]
    pub vm: u32,
    pub chain_id: u64,
    /// Unix seconds; the time of block 0.
    pub timestamp: u64,
    pub params: ChainParams,
    pub validators: Vec<GenesisValidator>,
    /// Other accounts that start with a balance (treasury, faucet, ...).
    #[serde(default)]
    pub accounts: Vec<GenesisAccount>,
    pub system_contracts: Vec<SystemContract>,
    /// Block height from which each network upgrade is on, by name. Not
    /// part of the network id: upgrades are added to a running network.
    /// Every node must have the same section (see `thunder_core::upgrades`).
    #[serde(default, skip_serializing_if = "Schedule::is_empty")]
    pub upgrades: Schedule,
}

/// Rules of the network that every node must apply the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainParams {
    /// Smallest stake, in nano-THDR, that makes an account a validator.
    pub min_stake: u64,
    /// Decided rounds per epoch. A new stake votes from the next epoch.
    pub epoch_rounds: u64,
    /// New nano-THDR per block. Half of it and of the block's tips goes to a
    /// validator picked by stake (shared with its delegators); the other
    /// half to `treasury`, or is burned without one.
    pub block_subsidy: u64,
    /// Percent of its stake a validator loses for signing conflicting events.
    pub slash_percent: u64,
    /// Unstaked coins are paid out at the end of the epoch this many epochs
    /// after the unstake. Until then they can still be slashed.
    pub unbonding_epochs: u64,
    /// Account that receives the half of the subsidy and tips not paid to
    /// the validator: the network's development fund. Without one, that half
    /// is not created (subsidy) or burned (tips).
    #[serde(
        default,
        with = "optional_address",
        skip_serializing_if = "Option::is_none"
    )]
    pub treasury: Option<Address>,
    /// Percent of the base fee of each successful contract call paid to the
    /// account that deployed the contract; the rest of the base fee is burned.
    #[serde(default = "default_developer_share")]
    pub developer_share_percent: u64,
    /// Percent of the delegators' part of a reward their validator keeps.
    #[serde(default = "default_commission")]
    pub delegation_commission_percent: u64,
}

fn default_developer_share() -> u64 {
    DEFAULT_DEVELOPER_SHARE_PERCENT
}

fn default_commission() -> u64 {
    DEFAULT_DELEGATION_COMMISSION_PERCENT
}

/// An optional address as a 0x hex string in the genesis file.
mod optional_address {
    use serde::{Deserialize, Deserializer, Serializer};
    use thunder_core::crypto::{self, Address};

    pub fn serialize<S: Serializer>(value: &Option<Address>, s: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(address) => s.serialize_str(&crypto::address_to_hex(address)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Address>, D::Error> {
        match Option::<String>::deserialize(d)? {
            None => Ok(None),
            Some(text) => crypto::address_from_hex(&text)
                .map(Some)
                .map_err(|_| serde::de::Error::custom(format!("not an address: {text}"))),
        }
    }
}

impl Default for ChainParams {
    fn default() -> Self {
        Self {
            min_stake: DEFAULT_MIN_STAKE,
            epoch_rounds: EPOCH_ROUNDS,
            block_subsidy: DEFAULT_BLOCK_SUBSIDY,
            slash_percent: DEFAULT_SLASH_PERCENT,
            unbonding_epochs: DEFAULT_UNBONDING_EPOCHS,
            treasury: None,
            developer_share_percent: DEFAULT_DEVELOPER_SHARE_PERCENT,
            delegation_commission_percent: DEFAULT_DELEGATION_COMMISSION_PERCENT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenesisValidator {
    /// Hybrid public key, hex.
    pub public_key: String,
    /// Stake in nano-THDR. Unstaking it unbonds it like any other stake.
    pub stake: u64,
    /// Spendable balance in nano-THDR.
    pub balance: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenesisAccount {
    /// 0x-prefixed address.
    pub address: String,
    /// Spendable balance in nano-THDR.
    pub balance: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemContract {
    pub name: String,
    /// Compiled contract, hex.
    pub code: String,
}

/// What a genesis file expands to.
pub(crate) struct GenesisState {
    pub block: Block,
    pub validator_set: ValidatorSet,
}

impl Genesis {
    /// Equal validators sharing `DEFAULT_TOTAL_STAKE` and `DEFAULT_TOTAL_BALANCE`,
    /// with the default rules and today's system contracts.
    pub fn new(chain_id: u64, public_keys: Vec<String>) -> Self {
        let n = public_keys.len().max(1) as u64;
        Self {
            vm: VM_VERSION,
            chain_id,
            timestamp: 0,
            params: ChainParams::default(),
            validators: public_keys
                .into_iter()
                .map(|public_key| GenesisValidator {
                    public_key,
                    stake: DEFAULT_TOTAL_STAKE / n,
                    balance: DEFAULT_TOTAL_BALANCE / n,
                })
                .collect(),
            accounts: Vec::new(),
            system_contracts: compile_system_contracts(),
            upgrades: Schedule::all_from_genesis(),
        }
    }

    /// A private network whose only validator is `key_pair`, starting now.
    pub fn single(key_pair: &KeyPair) -> Self {
        Self {
            timestamp: unix_now(),
            ..Self::new(DEFAULT_CHAIN_ID, vec![hex::encode(key_pair.public_key())])
        }
    }

    /// Commitment to the whole file except `upgrades`, which may be added
    /// later. Files without upgrades hash as they did before the section
    /// existed, so their network ids stay the same.
    pub fn config_hash(&self) -> Hash {
        let without_upgrades = Genesis {
            upgrades: Schedule::new(),
            ..self.clone()
        };
        let bytes = bincode::serialize(&without_upgrades).expect("serialize genesis");
        crypto::hash_sha3_256(&[b"thunder-genesis-v3".as_slice(), &bytes].concat())
    }

    /// Hash of the block 0 this file makes: the network id that nodes,
    /// ThunderScan and `node start --genesis-hash` show. Builds block 0 in a
    /// temporary directory.
    pub fn network_id(&self) -> Result<Hash, String> {
        let dir = std::env::temp_dir().join(format!(
            "thunder-genesis-{}-{}",
            std::process::id(),
            hex::encode(rand::random::<[u8; 8]>())
        ));
        let result = {
            let mut state = WorldState::new(&dir.to_string_lossy());
            self.build(&mut state).map(|built| built.block.hash())
        };
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Everything that can be checked without building the state.
    pub fn validate(&self) -> Result<(), String> {
        if self.vm != VM_VERSION {
            return Err(format!(
                "this genesis file is for ThunderVM v{} ({}); this node runs v{} (256-bit, \
                 storage by slot). Create a new genesis file with `node genesis`",
                self.vm,
                match self.vm {
                    1 => "64-bit",
                    2 => "256-bit, storage in one record",
                    _ => "unknown",
                },
                VM_VERSION
            ));
        }
        self.upgrades.check_known()?;
        let p = &self.params;
        if p.min_stake == 0 {
            return Err("params.min_stake must be above 0".into());
        }
        if !EPOCH_ROUNDS_RANGE.contains(&p.epoch_rounds) {
            return Err(format!(
                "params.epoch_rounds must be between {} and {}",
                EPOCH_ROUNDS_RANGE.start(),
                EPOCH_ROUNDS_RANGE.end()
            ));
        }
        if p.slash_percent > 100 {
            return Err("params.slash_percent must be at most 100".into());
        }
        if p.developer_share_percent > 100 {
            return Err("params.developer_share_percent must be at most 100".into());
        }
        if p.delegation_commission_percent > 100 {
            return Err("params.delegation_commission_percent must be at most 100".into());
        }
        if !UNBONDING_EPOCHS_RANGE.contains(&p.unbonding_epochs) {
            return Err(format!(
                "params.unbonding_epochs must be between {} and {}",
                UNBONDING_EPOCHS_RANGE.start(),
                UNBONDING_EPOCHS_RANGE.end()
            ));
        }
        if self.validators.is_empty() {
            return Err("genesis needs at least one validator".into());
        }
        let names: Vec<&str> = self
            .system_contracts
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        if names != SYSTEM_CONTRACTS {
            return Err(format!(
                "system_contracts must be {:?}, in that order",
                SYSTEM_CONTRACTS
            ));
        }

        let mut supply: u64 = 0;
        let mut add = |amount: u64| {
            supply = supply
                .checked_add(amount)
                .ok_or("the genesis supply does not fit in 64 bits")?;
            Ok::<(), String>(())
        };
        let mut seen = BTreeSet::new();
        for validator in &self.validators {
            let address = crypto::address_from_public_key(&validator_key(validator)?);
            if !seen.insert(address) {
                return Err(format!(
                    "{} is listed twice",
                    crypto::address_to_hex(&address)
                ));
            }
            if validator.stake < p.min_stake {
                return Err(format!(
                    "validator {} stakes less than params.min_stake",
                    crypto::address_to_hex(&address)
                ));
            }
            add(validator.stake)?;
            add(validator.balance)?;
        }
        for account in &self.accounts {
            let address = crypto::address_from_hex(&account.address)
                .map_err(|_| format!("account {} is not an address", account.address))?;
            if !seen.insert(address) {
                return Err(format!("{} is listed twice", account.address));
            }
            add(account.balance)?;
        }
        Ok(())
    }

    /// Write the genesis accounts and contracts into an empty state.
    pub(crate) fn build(&self, state: &mut WorldState) -> Result<GenesisState, String> {
        self.validate()?;
        let ctx = BlockContext {
            chain_id: self.chain_id,
            height: 0,
            timestamp: self.timestamp,
            features: self.upgrades.features_at(0),
            base_fee: thunder_core::fees::MIN_BASE_FEE,
            // Genesis stakes are no delegations.
            share_cap_total: None,
            min_stake: 0,
        };
        let mut transactions = Vec::new();

        // System contracts are deployed by the zero address, which no key owns.
        let deployer = [0u8; 32];
        for (nonce, contract) in self.system_contracts.iter().enumerate() {
            let nonce = nonce as u64;
            let bytecode = hex::decode(&contract.code)
                .map_err(|_| format!("{}: code is not hex", contract.name))?;
            let tx = Transaction::new_deploy(self.chain_id, nonce, deployer, bytecode, 0, 0);
            state
                .apply_genesis(&tx, &ctx)
                .map_err(|e| format!("{} deploy failed: {e}", contract.name))?;
            let address = state.derive_contract_address(&deployer, nonce);
            state
                .system_contracts
                .insert(contract.name.clone(), address);
            transactions.push(tx);
        }

        let genesis_pool = state.system_contracts["GenesisPool"];
        let mut validator_set = ValidatorSet::new(self.params.min_stake);
        for validator in &self.validators {
            let public_key = validator_key(validator)?;
            let address = crypto::address_from_public_key(&public_key);
            validator_set
                .register(address, public_key.clone(), validator.stake, 0)
                .map_err(|e| format!("genesis validator: {e}"))?;

            let mut account = state.get_account(&address);
            account.balance = validator
                .balance
                .checked_add(validator.stake)
                .ok_or("genesis balance overflows")?;
            state.set_account(&address, account);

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
        for funded in &self.accounts {
            let address = crypto::address_from_hex(&funded.address)
                .map_err(|_| format!("account {} is not an address", funded.address))?;
            let mut account = state.get_account(&address);
            account.balance = funded.balance;
            state.set_account(&address, account);
        }

        Ok(GenesisState {
            block: Block::genesis(
                self.config_hash(),
                self.timestamp,
                state.compute_state_root(),
                transactions,
            ),
            validator_set,
        })
    }
}

fn validator_key(validator: &GenesisValidator) -> Result<Vec<u8>, String> {
    hex::decode(&validator.public_key)
        .ok()
        .filter(|k| k.len() == crypto::HYBRID_PUBLIC_KEY_LEN)
        .ok_or_else(|| "genesis validator has an invalid public key".to_string())
}

/// Compile the system contracts shipped with this version.
pub fn compile_system_contracts() -> Vec<SystemContract> {
    SYSTEM_CONTRACTS
        .iter()
        .zip([GENESIS_POOL_SOURCE, STAKING_POOL_SOURCE])
        .map(|(name, source)| {
            let compiled = thunder_lang::compile_source(source)
                .unwrap_or_else(|e| panic!("{name} does not compile: {e}"));
            SystemContract {
                name: name.to_string(),
                code: hex::encode(bincode::serialize(&compiled).expect("serialize contract")),
            }
        })
        .collect()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn genesis() -> Genesis {
        let keys = (0..2)
            .map(|_| hex::encode(KeyPair::generate().public_key()))
            .collect();
        Genesis::new(DEFAULT_CHAIN_ID, keys)
    }

    #[test]
    fn test_the_network_id_depends_only_on_the_file() {
        let g = genesis();
        let id = g.network_id().unwrap();
        assert_eq!(g.network_id().unwrap(), id);
        let json = serde_json::to_string(&g).unwrap();
        let read: Genesis = serde_json::from_str(&json).unwrap();
        assert_eq!(read.network_id().unwrap(), id);

        let mut other = g.clone();
        other.params.block_subsidy += 1;
        assert_ne!(other.network_id().unwrap(), id);
    }

    #[test]
    fn test_upgrades_are_not_part_of_the_network_id() {
        use thunder_core::upgrades::{Feature, Schedule};
        let g = genesis();
        assert_eq!(g.upgrades, Schedule::all_from_genesis());
        let id = g.network_id().unwrap();
        let mut later = g.clone();
        later.upgrades = Schedule::new();
        assert_eq!(later.network_id().unwrap(), id);
        later.upgrades.insert(Feature::Noop, 1_000);
        assert_eq!(later.network_id().unwrap(), id);

        // A file without the section reads as one that never upgraded.
        let mut json: serde_json::Value = serde_json::to_value(&g).unwrap();
        json.as_object_mut().unwrap().remove("upgrades");
        let old: Genesis = serde_json::from_value(json).unwrap();
        assert!(old.upgrades.is_empty());
        assert_eq!(old.network_id().unwrap(), id);
        // And is written without it.
        assert!(!serde_json::to_string(&old).unwrap().contains("upgrades"));
    }

    #[test]
    fn test_an_unknown_upgrade_is_refused() {
        let mut json: serde_json::Value = serde_json::to_value(genesis()).unwrap();
        json["upgrades"]["warp-drive"] = 10.into();
        let g: Genesis = serde_json::from_value(json).unwrap();
        assert!(g.validate().unwrap_err().contains("warp-drive"));
    }

    #[test]
    fn test_block_zero_uses_the_bytecode_in_the_file() {
        let g = genesis();
        let id = g.network_id().unwrap();
        // Another compiler would produce other bytes; the file decides.
        let mut other = g.clone();
        let mut code = hex::decode(&other.system_contracts[1].code).unwrap();
        code.extend_from_slice(&[0; 4]);
        other.system_contracts[1].code = hex::encode(code);
        assert_ne!(other.network_id().ok(), Some(id));
    }

    #[test]
    fn test_bad_files_are_refused() {
        let base = genesis();
        type Change = Box<dyn Fn(&mut Genesis)>;
        let cases: Vec<(&str, Change)> = vec![
            ("ThunderVM v1", Box::new(|g| g.vm = 1)),
            ("min_stake", Box::new(|g| g.params.min_stake = 0)),
            ("epoch_rounds", Box::new(|g| g.params.epoch_rounds = 1)),
            ("slash_percent", Box::new(|g| g.params.slash_percent = 101)),
            (
                "unbonding_epochs",
                Box::new(|g| g.params.unbonding_epochs = 1),
            ),
            ("validator", Box::new(|g| g.validators.clear())),
            (
                "system_contracts",
                Box::new(|g| g.system_contracts.reverse()),
            ),
            (
                "twice",
                Box::new(|g| {
                    let v = g.validators[0].clone();
                    g.validators.push(v)
                }),
            ),
            ("less than", Box::new(|g| g.validators[0].stake = 1)),
            ("64 bits", Box::new(|g| g.validators[0].balance = u64::MAX)),
            (
                "not an address",
                Box::new(|g| {
                    g.accounts.push(GenesisAccount {
                        address: "0x12".into(),
                        balance: 1,
                    })
                }),
            ),
        ];
        for (expected, change) in cases {
            let mut g = base.clone();
            change(&mut g);
            let error = g.validate().unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        }
    }

    #[test]
    fn test_genesis_accounts_start_with_their_balance() {
        let mut g = genesis();
        let address = crypto::address_to_hex(&KeyPair::generate().address());
        g.accounts.push(GenesisAccount {
            address: address.clone(),
            balance: 42,
        });
        let dir =
            std::env::temp_dir().join(format!("thunder-genesis-test-{}", rand::random::<u64>()));
        let mut state = WorldState::new(&dir.to_string_lossy());
        g.build(&mut state).unwrap();
        assert_eq!(
            state.get_balance(&crypto::address_from_hex(&address).unwrap()),
            42
        );
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn test_files_of_the_old_format_are_refused() {
        let old = r#"{"chain_id":100,"timestamp":0,"min_stake":1,"validators":[]}"#;
        assert!(serde_json::from_str::<Genesis>(old).is_err());
    }
}
