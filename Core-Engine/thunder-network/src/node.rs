// ---------------------------------------------------------------------------
//  Thunder Blockchain — Node
// ---------------------------------------------------------------------------
//  The main node struct that ties together networking, consensus, state, and
//  the VM.  In production this runs an async event loop; here we provide the
//  synchronous building blocks.
// ---------------------------------------------------------------------------

use std::sync::{Arc, RwLock};
use thunder_consensus::abft::AbftConsensus;
use thunder_consensus::pos::ValidatorSet;
use thunder_consensus::types::Event;
use thunder_core::block::Block;
use thunder_core::crypto::{self, KeyPair};
use thunder_core::state::WorldState;
use thunder_core::transaction::Transaction;

use crate::peer::PeerManager;

/// Maximum number of pending transactions held in the mempool.
pub const MAX_MEMPOOL_TXS: usize = 10_000;

/// Maximum size of a transaction's data payload (contract bytecode / call data).
pub const MAX_TX_DATA_BYTES: usize = 256 * 1024;

/// Configuration for a node.
pub struct NodeConfig {
    pub data_dir: String,
    pub listen_port: u16,
    pub max_peers: usize,
    pub min_stake: u64,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            data_dir: "./data".to_string(),
            listen_port: 30303,
            max_peers: 50,
            min_stake: 1000,
        }
    }
}

/// A Thunder Blockchain node.
pub struct Node {
    /// This node's key pair (validator identity).
    pub key_pair: KeyPair,
    /// World state (accounts, contracts).
    pub state: Arc<RwLock<WorldState>>,
    /// The blockchain (ordered list of finalised blocks).
    pub chain: Vec<Block>,
    /// Transaction mempool (pending transactions).
    pub mempool: Vec<Transaction>,
    /// Consensus engine.
    pub consensus: AbftConsensus,
    /// Validator set.
    pub validator_set: ValidatorSet,
    /// Peer manager.
    pub peers: PeerManager,
    /// Node configuration.
    pub config: NodeConfig,
}

impl Node {
    /// Create a new node with the given key pair and configuration.
    pub fn new(key_pair: KeyPair, config: NodeConfig) -> Self {
        let state = Arc::new(RwLock::new(WorldState::new(&format!(
            "{}/state",
            config.data_dir
        ))));
        
        let genesis = Block::genesis();
        let validator_set = ValidatorSet::new(config.min_stake);
        let consensus = AbftConsensus::new(Vec::new());
        let peers = PeerManager::new(config.max_peers);

        Self {
            key_pair,
            state,
            chain: vec![genesis],
            mempool: Vec::new(),
            consensus,
            validator_set,
            peers,
            config,
        }
    }

    /// Get the latest block in the chain.
    pub fn latest_block(&self) -> &Block {
        self.chain.last().expect("chain should never be empty")
    }

    /// Current chain height.
    pub fn height(&self) -> u64 {
        self.latest_block().header.height
    }

    /// Next nonce the given sender should use, counting its pending mempool txs.
    pub fn next_nonce(&self, address: &crypto::Address) -> u64 {
        let account_nonce = self.state.read().unwrap().get_account(address).nonce;
        let pending = self.mempool.iter().filter(|t| t.from == *address).count() as u64;
        account_nonce.saturating_add(pending)
    }

    /// Add a transaction to the mempool.
    pub fn add_transaction(&mut self, tx: Transaction) -> Result<(), String> {
        // SystemReward transactions are created by the block producer only and
        // must never enter through the mempool.
        if tx.kind == thunder_core::transaction::TransactionKind::SystemReward {
            return Err("SystemReward transactions cannot be submitted".to_string());
        }

        if !tx.verify_signature() {
            return Err("invalid transaction signature".to_string());
        }

        if tx.data.len() > MAX_TX_DATA_BYTES {
            return Err(format!(
                "transaction data too large: {} bytes (max {})",
                tx.data.len(),
                MAX_TX_DATA_BYTES
            ));
        }

        if self.mempool.len() >= MAX_MEMPOOL_TXS {
            return Err("mempool is full, try again later".to_string());
        }

        let tx_hash = tx.hash();
        if self.mempool.iter().any(|t| t.hash() == tx_hash) {
            return Err("transaction already in mempool".to_string());
        }

        // Strict sequential nonces: the next tx from a sender must use the
        // account nonce plus the number of its txs already pending.
        let expected_nonce = self.next_nonce(&tx.from);
        if tx.nonce != expected_nonce {
            return Err(format!(
                "invalid nonce: expected {}, got {}",
                expected_nonce, tx.nonce
            ));
        }

        // Strict Balance Pre-Flight Check preventing empty wallets from bypassing EVM
        let sender = self.state.read().unwrap().get_account(&tx.from);
        let total_cost = tx.value.saturating_add(tx.max_fee());
        if sender.balance < total_cost {
            return Err(format!(
                "Insufficient Balance. Required: {:.9} THDR (Amount: {:.9} + Gas: {:.9}), Available: {:.9} THDR",
                total_cost as f64 / 1_000_000_000.0,
                tx.value as f64 / 1_000_000_000.0,
                tx.max_fee() as f64 / 1_000_000_000.0,
                sender.balance as f64 / 1_000_000_000.0
            ));
        }

        // --- Anti-Spam Mempool Rate Limiting ---
        let max_tx_per_sender = 5;
        let sender_tx_count = self.mempool.iter().filter(|t| t.from == tx.from).count();
        if sender_tx_count >= max_tx_per_sender {
            return Err(format!("Mempool rate limit exceeded for address {:?}: Max {} pending transactions allowed", tx.from, max_tx_per_sender));
        }

        self.mempool.push(tx);
        Ok(())
    }

    /// Register this node as a validator.
    pub fn register_as_validator(&mut self, stake: u64) -> Result<(), String> {
        self.validator_set
            .register(self.key_pair.address(), self.key_pair.public_key(), stake, 0)
            .map_err(|e| e.to_string())?;

        // Update consensus engine with the new validator set.
        self.consensus.validators = self
            .validator_set
            .active_validators()
            .iter()
            .map(|v| v.address)
            .collect();

        // If we are at genesis block, inject genesis transactions for Staking Pool
        if self.chain.len() == 1 {
            let mut state = self.state.write().unwrap();
            
            let validator_addr = self.key_pair.address();

            // 1. Mint balance to the genesis validator so they can deploy and stake
            let mut genesis_validator = state.get_account(&validator_addr);
            genesis_validator.balance = 1_000_000_000_000_000_000; // 1 Billion THDR
            state.set_account(&validator_addr, genesis_validator);            // Deploy GenesisPool for locked genesis stake
            let genesis_paths = [
                "Core-Engine/contracts/genesis/genesiscontract.ths",
                "../Core-Engine/contracts/genesis/genesiscontract.ths",
                "/app/Core-Engine/contracts/genesis/genesiscontract.ths",
            ];
            
            let mut genesis_contract_source = None;
            for path in &genesis_paths {
                if let Ok(source) = std::fs::read_to_string(path) {
                    genesis_contract_source = Some(source);
                    break;
                }
            }

            let mut genesis_pool_address = [0u8; 32];
            if let Some(source) = genesis_contract_source {
                if let Ok(compiled) = thunder_lang::compile_source(&source) {
                    let bytecode = bincode::serialize(&compiled).unwrap();
                    let mut deploy_tx = Transaction::new_deploy(
                        1, 
                        0, // Nonce 0
                        validator_addr, 
                        bytecode, 
                        50000, 
                        1
                    );
                    deploy_tx.sign(&self.key_pair); 
                    self.chain[0].transactions.push(deploy_tx.clone());
                    
                    genesis_pool_address = state.derive_contract_address(&validator_addr, 0);
                    
                    if let Err(e) = state.apply_transaction(&deploy_tx) {
                        tracing::error!("Genesis deploy error: {:?}", e);
                    } else {
                        state.system_contracts.insert("GenesisPool".to_string(), genesis_pool_address);
                    }
                } else {
                    tracing::warn!("Failed to compile GenesisPool Contract at genesis");
                }
            } else {
                tracing::warn!("GenesisPool Contract source not found");
            }

            // Deploy public StakingPool for validators
            let possible_paths = [
                "Core-Engine/contracts/staking-pool/StakingPool.ths",
                "../Core-Engine/contracts/staking-pool/StakingPool.ths",
                "/app/Core-Engine/contracts/staking-pool/StakingPool.ths",
            ];
            
            let mut contract_source = None;
            for path in &possible_paths {
                if let Ok(source) = std::fs::read_to_string(path) {
                    contract_source = Some(source);
                    break;
                }
            }


            if let Some(source) = contract_source {
                if let Ok(compiled) = thunder_lang::compile_source(&source) {
                    let bytecode = bincode::serialize(&compiled).unwrap();
                    let mut deploy_tx = Transaction::new_deploy(
                        1, 
                        1, // Nonce 1
                        validator_addr, 
                        bytecode, 
                        50000, 
                        1
                    );
                    deploy_tx.sign(&self.key_pair); 
                    self.chain[0].transactions.push(deploy_tx.clone());
                    
                    let staking_pool_address = state.derive_contract_address(&validator_addr, 1);
                    
                    if let Err(e) = state.apply_transaction(&deploy_tx) {
                        tracing::error!("StakingPool deploy error: {:?}", e);
                    } else {
                        state.system_contracts.insert("StakingPool".to_string(), staking_pool_address);
                    }
                } else {
                    tracing::warn!("Failed to compile System Staking Contract at genesis");
                }
            } else {
                tracing::warn!("System Staking Contract source not found");
            }

            // 2. Genesis Stake as a ContractCall to 'deposit' on GenesisPool
            let mut genesis_tx = Transaction::new_call(
                1,
                2, // User's third nonce (after both deploys)
                validator_addr,
                genesis_pool_address,
                stake,
                b"deposit".to_vec(),
                50000,
                1,
            );
            // Note: We also change its kind to `TransactionKind::Stake` internally so the consensus layer 
            // can easily recognize it without parsing call_data, but it remains a proper ContractCall on-chain!
            genesis_tx.kind = thunder_core::transaction::TransactionKind::Stake;
            genesis_tx.sign(&self.key_pair);
            
            self.chain[0].transactions.push(genesis_tx.clone());
            if let Err(e) = state.apply_transaction(&genesis_tx) {
                tracing::error!("Genesis stake error: {:?}", e);
            }
            
            let _ = state.commit();
        }

        Ok(())
    }

    /// Create a new consensus event from pending transactions.
    pub fn create_event(&mut self) -> Result<Event, String> {
        // Gather transaction hashes from the mempool.
        let tx_hashes: Vec<_> = self.mempool.iter().map(|tx| tx.hash()).collect();

        // Find self-parent (latest event by this node).
        let self_parent = self
            .consensus
            .dag
            .latest_event(&self.key_pair.address())
            .map(|e| e.hash)
            .unwrap_or([0u8; 32]);

        // Find other-parent (pick a random tip from another validator).
        let other_parent = self
            .consensus
            .dag
            .tips()
            .iter()
            .find(|h| {
                self.consensus
                    .dag
                    .get(h)
                    .map(|e| e.creator != self.key_pair.address())
                    .unwrap_or(false)
            })
            .copied()
            .unwrap_or([0u8; 32]);

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let mut event = Event::new(
            self.key_pair.address(),
            self_parent,
            other_parent,
            tx_hashes,
            timestamp,
        );

        // Compute hash and sign.
        event.hash = crypto::hash_sha3_256(&event.signable_bytes());
        event.signature = self.key_pair.sign(&event.hash);

        // Insert into consensus DAG.
        self.consensus
            .add_event(event.clone())
            .map_err(|e| e.to_string())?;

        Ok(event)
    }

    /// Run one round of consensus and produce a block if possible.
    pub fn try_produce_block(&mut self) -> Option<Block> {
        let output = self.consensus.process()?;

        // Apply ordered transactions to the state.
        let mut block_txs = Vec::new();
        for tx_hash in &output.ordered_tx_hashes {
            if let Some(pos) = self.mempool.iter().position(|t| t.hash() == *tx_hash) {
                let tx = self.mempool.remove(pos);
                
                // Process staking directly before applying state
                if tx.kind == thunder_core::transaction::TransactionKind::Stake {
                    let duration = if tx.data.len() == 4 {
                        let mut bytes = [0u8; 4];
                        bytes.copy_from_slice(&tx.data);
                        u32::from_le_bytes(bytes)
                    } else {
                        0
                    };
                    if self.validator_set.get(&tx.from).is_some() {
                        let _ = self.validator_set.add_stake(&tx.from, tx.value);
                    } else {
                        let _ = self.validator_set.register(tx.from, tx.public_key.clone(), tx.value, duration);
                    }
                } else if tx.kind == thunder_core::transaction::TransactionKind::Unstake {
                    let genesis_miner = self.chain.first().map(|b| b.header.validator).unwrap_or([0u8; 32]);
                    if tx.from == genesis_miner {
                        tracing::warn!("Genesis node attempted to unstake. Transaction rejected (Locked Stake).");
                        continue; // Skip applying this transaction
                    }
                    let _ = self.validator_set.unregister(&tx.from);
                }
                
                let result = self.state.write().unwrap().apply_transaction(&tx);
                if let Err(e) = result {
                    tracing::error!("Transaction execution failed for tx {:?}: {:?}", tx.hash(), e);
                }
                block_txs.push(tx);
            }
        }

        if block_txs.is_empty() {
            return None;
        }

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let prev_block = self.latest_block();

        // --- Dynamic Tokenomics (EIP-1559 Overhaul) ---
        let mut base_fee = 1; // 1 Gwei min
        let mut total_gas_burned = 0;

        // Network Congestion / aBFT Capacity Curve (High-TPS optimized)
        let target_capacity = 10_000; // Expected average comfortable txs per batch

        if block_txs.len() as u64 > target_capacity {
            // High Congestion Penalty Surge (Logarithmic Growth)
            let overflow = block_txs.len() as u64 - target_capacity;
            base_fee += 1 + (overflow / 1000); // Super cheap! Only +1 Gwei per 1,000 excess TXs
        }

        // Hard Cap Ceiling - Anti Spam Pricing Shield
        let max_base_fee = 10;
        if base_fee > max_base_fee {
            base_fee = max_base_fee;
        }

        // Tally Total Burnt Gas
        for tx in &block_txs {
            total_gas_burned += tx.max_fee();
        }

        let combined_pool = total_gas_burned + 10_000_000; // Total Burnt Gas + 0.01 THDR Micro-Subsidy

        // Deflationary 50/50 Protocol Split
        let validator_reward = combined_pool / 2; // 50% Minted strictly to Validator
                                                  // The remaining 50% is Cryptographically BURNED (Never minted into existence)

        // -------------------------------------------------------------
        // DPoS Yield Splitting & Genesis Tokenomics
        // -------------------------------------------------------------
        
        let genesis_miner = self.chain.first().map(|b| b.header.validator).unwrap_or([0u8; 32]);
        let is_genesis_node = genesis_miner == self.key_pair.address();
        
        let mut system_reward_txs = Vec::new();
        
        if is_genesis_node {
            // Genesis Node Tokenomics: 50% Burned, 50% Distributed to other validators
            // The 50% is already set in `validator_reward` (combined_pool / 2)
            
            let other_validators: Vec<_> = self.validator_set.active_validators()
                .into_iter()
                .filter(|v| v.address != self.key_pair.address())
                .collect();
                
            let total_other_stake: u64 = other_validators.iter().map(|v| v.stake).sum();
            
            let mut state = self.state.write().unwrap();
            
            if total_other_stake > 0 {
                let staking_pool_address = state.system_contracts.get("StakingPool").copied();
                
                for val in other_validators {
                    let proportion = (val.stake as u128 * validator_reward as u128) / total_other_stake as u128;
                    let amount = proportion as u64;
                    
                    let mut acc = state.get_account(&val.address);
                    acc.balance = acc.balance.saturating_add(amount);
                    state.set_account(&val.address, acc);
                    
                    // Synthesize SystemReward transaction for the block ledger
                    let reward_tx = thunder_core::transaction::Transaction::new_system_reward(
                        1, 
                        0,
                        val.address,
                        amount
                    );
                    system_reward_txs.push(reward_tx);
                    
                    // Inject natively into StakingPool memory
                    if let Some(pool_addr) = staking_pool_address {
                        let mut pool_acc = state.get_account(&pool_addr);
                        
                        // Slot 2: total_rewards_distributed
                        let key_slot2 = 2u64.to_le_bytes().to_vec();
                        let mut total_rew = pool_acc.storage.get(&key_slot2)
                            .map(|v| u64::from_le_bytes(v[..8].try_into().unwrap()))
                            .unwrap_or(0);
                        total_rew = total_rew.saturating_add(amount);
                        pool_acc.storage.insert(key_slot2, total_rew.to_le_bytes().to_vec());
                        
                        // Slot 3: validator_rewards map
                        let caller_key = u64::from_le_bytes(val.address[..8].try_into().unwrap());
                        let map_key = 3u64 * 1_000_000 + caller_key;
                        let key_slot3 = map_key.to_le_bytes().to_vec();
                        let mut val_rew = pool_acc.storage.get(&key_slot3)
                            .map(|v| u64::from_le_bytes(v[..8].try_into().unwrap()))
                            .unwrap_or(0);
                        val_rew = val_rew.saturating_add(amount);
                        pool_acc.storage.insert(key_slot3, val_rew.to_le_bytes().to_vec());
                        
                        state.set_account(&pool_addr, pool_acc);
                    }
                }
            }
            // If no other validators, the reward is effectively burned (not assigned to anyone).
        } else {
            // Normal Validator Tokenomics: Takes 100% of the validator_reward
            let mut state = self.state.write().unwrap();
            let mut val_account = state.get_account(&self.key_pair.address());
            val_account.balance = val_account.balance.saturating_add(validator_reward);
            state.set_account(&self.key_pair.address(), val_account);
            
            // Synthesize SystemReward transaction for the block ledger
            let reward_tx = thunder_core::transaction::Transaction::new_system_reward(
                1, 
                0,
                self.key_pair.address(),
                validator_reward
            );
            system_reward_txs.push(reward_tx);
            
            let staking_pool_address = state.system_contracts.get("StakingPool").copied();
            
            // Inject natively into StakingPool memory
            if let Some(pool_addr) = staking_pool_address {
                let mut pool_acc = state.get_account(&pool_addr);
                
                // Slot 2: total_rewards_distributed
                let key_slot2 = 2u64.to_le_bytes().to_vec();
                let mut total_rew = pool_acc.storage.get(&key_slot2)
                    .map(|v| u64::from_le_bytes(v[..8].try_into().unwrap()))
                    .unwrap_or(0);
                total_rew = total_rew.saturating_add(validator_reward);
                pool_acc.storage.insert(key_slot2, total_rew.to_le_bytes().to_vec());
                
                // Slot 3: validator_rewards map
                let caller_key = u64::from_le_bytes(self.key_pair.address()[..8].try_into().unwrap());
                let map_key = 3u64 * 1_000_000 + caller_key;
                let key_slot3 = map_key.to_le_bytes().to_vec();
                let mut val_rew = pool_acc.storage.get(&key_slot3)
                    .map(|v| u64::from_le_bytes(v[..8].try_into().unwrap()))
                    .unwrap_or(0);
                val_rew = val_rew.saturating_add(validator_reward);
                pool_acc.storage.insert(key_slot3, val_rew.to_le_bytes().to_vec());
                
                state.set_account(&pool_addr, pool_acc);
            }
        }
        
        // Append all system reward transactions to the block
        block_txs.extend(system_reward_txs);

        let state_root = self.state.read().unwrap().compute_state_root();

        let mut block = Block::new(
            prev_block,
            block_txs,
            state_root,
            self.key_pair.address(),
            self.key_pair.public_key(),
            timestamp,
            base_fee,
            validator_reward, // Track ONLY the actual tokens injected into the supply
        );
        block.sign(&self.key_pair);

        // Commit state changes and append block.
        self.state.write().unwrap().commit();
        self.chain.push(block.clone());

        Some(block)
    }

    /// Get a block by height.
    pub fn get_block(&self, height: u64) -> Option<&Block> {
        self.chain.get(height as usize)
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use thunder_core::state::Account;

    fn temp_node() -> Node {
        let kp = KeyPair::generate();
        let dir = std::env::temp_dir().join(format!("thunder_node_{}", rand::random::<u64>()));
        let config = NodeConfig {
            data_dir: dir.to_str().unwrap().to_string(),
            ..Default::default()
        };
        Node::new(kp, config)
    }

    #[test]
    fn test_node_genesis() {
        let node = temp_node();
        assert_eq!(node.height(), 0);
        assert_eq!(node.chain.len(), 1);
    }

    #[test]
    fn test_register_validator() {
        let mut node = temp_node();
        node.register_as_validator(10_000).unwrap();
        assert_eq!(node.validator_set.active_count(), 1);
    }

    #[test]
    fn test_add_transaction() {
        let mut node = temp_node();
        let sender = KeyPair::generate();
        let recipient = KeyPair::generate();

        // Give the sender some coins.
        node.state
            .write()
            .unwrap()
            .set_account(&sender.address(), Account::with_balance(1_000_000));

        let mut tx =
            Transaction::new_transfer(1, 0, sender.address(), recipient.address(), 100, 21_000, 1);
        tx.sign(&sender);
        node.add_transaction(tx).unwrap();
        assert_eq!(node.mempool.len(), 1);
    }

    #[test]
    fn test_mempool_enforces_nonces_and_rejects_duplicates() {
        let mut node = temp_node();
        let sender = KeyPair::generate();
        let recipient = KeyPair::generate();
        node.state
            .write()
            .unwrap()
            .set_account(&sender.address(), Account::with_balance(1_000_000));

        let make = |nonce| {
            let mut tx = Transaction::new_transfer(1, nonce, sender.address(), recipient.address(), 1, 21_000, 1);
            tx.sign(&sender);
            tx
        };

        // Wrong nonce (gap) rejected.
        assert!(node.add_transaction(make(5)).is_err());
        // Sequential nonces accepted.
        node.add_transaction(make(0)).unwrap();
        assert_eq!(node.next_nonce(&sender.address()), 1);
        node.add_transaction(make(1)).unwrap();
        // Exact duplicate rejected.
        assert!(node.add_transaction(make(1)).is_err());
        assert_eq!(node.mempool.len(), 2);
    }

    #[test]
    fn test_mempool_rejects_system_reward() {
        let mut node = temp_node();
        let tx = Transaction::new_system_reward(1, 0, [7u8; 32], 0);
        assert!(node.add_transaction(tx).is_err());
        assert!(node.mempool.is_empty());
    }
}
