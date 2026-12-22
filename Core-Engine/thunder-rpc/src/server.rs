// ---------------------------------------------------------------------------
//  Thunder Blockchain — JSON-RPC API Server (Infura Testnet Architecture)
// ---------------------------------------------------------------------------
//  Provides a JSON-RPC 2.0 interface for external applications.
//  Now wired with RpcContext for integrating WorldState & Mempool.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

// ── JSON-RPC Types ─────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub method: String,
    pub params: serde_json::Value,
    pub id: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
    pub id: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

impl JsonRpcResponse {
    pub fn success(id: u64, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            result: Some(result),
            error: None,
            id,
        }
    }

    pub fn error(id: u64, code: i64, message: &str) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.to_string(),
            }),
            id,
        }
    }
}

fn derive_contract_address(creator: &thunder_core::crypto::Address, nonce: u64) -> String {
    let mut data = Vec::new();
    data.extend_from_slice(creator);
    data.extend_from_slice(&nonce.to_le_bytes());
    let addr = thunder_core::crypto::hash_sha3_256(&data);
    thunder_core::crypto::address_to_hex(&addr)
}

// ── RPC Context (Infura Foundation) ────────────────────────────────────────

/// Shared state context injected into the RPC Server.
pub struct RpcContext {
    pub chain_id: u64,
    pub genesis_addr: String,
    pub node: std::sync::Arc<std::sync::RwLock<thunder_network::node::Node>>,
    pub faucet: std::sync::Mutex<FaucetLimiter>,
    /// Whether `thunder_requestFaucet` may pay out of this node's balance.
    pub faucet_enabled: bool,
    pub peer_count: Arc<std::sync::atomic::AtomicUsize>,
}

/// Choices of the node operator for the RPC server.
#[derive(Debug, Clone, Default)]
pub struct RpcOptions {
    /// Pay testnet coins from the node's own balance on request. Off by
    /// default: anyone who can reach the RPC could drain that balance.
    pub faucet: bool,
    /// Web origins whose pages may call the RPC from a browser ("*" for any).
    /// Empty by default, so a web page the user happens to visit cannot use
    /// a node on their computer. Browser extensions are not affected.
    pub cors_origins: Vec<String>,
    /// Number of connected peers, kept up to date by the P2P layer.
    pub peer_count: Arc<std::sync::atomic::AtomicUsize>,
}

// ── Faucet limits ──────────────────────────────────────────────────────────

/// Gas budget of a read-only `thunder_call`.
const VIEW_CALL_GAS: u64 = 5_000_000;

/// Largest amount one faucet request may pay out (1,000 THDR in nano-THDR).
pub const FAUCET_MAX_AMOUNT: u64 = 1_000 * 1_000_000_000;
/// How long a recipient address must wait between faucet payouts.
pub const FAUCET_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60 * 60);
/// Most faucet payouts allowed across all recipients per window.
pub const FAUCET_GLOBAL_MAX_PER_WINDOW: usize = 30;
pub const FAUCET_GLOBAL_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Tracks faucet payouts so the faucet cannot be drained by repeated requests.
#[derive(Default)]
pub struct FaucetLimiter {
    last_payout: std::collections::HashMap<thunder_core::crypto::Address, std::time::Instant>,
    recent: std::collections::VecDeque<std::time::Instant>,
}

impl FaucetLimiter {
    /// Record a payout for `addr` if allowed, otherwise explain why not.
    pub fn try_acquire(
        &mut self,
        addr: &thunder_core::crypto::Address,
        now: std::time::Instant,
    ) -> Result<(), String> {
        while let Some(t) = self.recent.front() {
            if now.duration_since(*t) >= FAUCET_GLOBAL_WINDOW {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        if self.recent.len() >= FAUCET_GLOBAL_MAX_PER_WINDOW {
            return Err("Faucet is busy, try again in a minute".to_string());
        }
        if let Some(last) = self.last_payout.get(addr) {
            let elapsed = now.duration_since(*last);
            if elapsed < FAUCET_COOLDOWN {
                let wait = (FAUCET_COOLDOWN - elapsed).as_secs() / 60 + 1;
                return Err(format!("Faucet cooldown: try again in {} minute(s)", wait));
            }
        }
        // Drop expired entries so the map cannot grow without bound.
        self.last_payout
            .retain(|_, t| now.duration_since(*t) < FAUCET_COOLDOWN);
        self.last_payout.insert(*addr, now);
        self.recent.push_back(now);
        Ok(())
    }

    /// Undo a payout reservation (e.g. when the tx was rejected).
    pub fn release(&mut self, addr: &thunder_core::crypto::Address) {
        self.last_payout.remove(addr);
        self.recent.pop_back();
    }
}

impl RpcContext {
    pub fn new(
        chain_id: u64,
        genesis_addr: String,
        node: std::sync::Arc<std::sync::RwLock<thunder_network::node::Node>>,
    ) -> Self {
        Self {
            chain_id,
            genesis_addr,
            node,
            faucet: std::sync::Mutex::new(FaucetLimiter::default()),
            faucet_enabled: false,
            peer_count: Arc::default(),
        }
    }
}

// ── RPC Handler ────────────────────────────────────────────────────────────

/// Handles JSON-RPC method dispatch.
pub struct RpcHandler;

impl RpcHandler {
    /// Route a JSON-RPC request to the appropriate handler asynchronously.
    pub async fn handle(request: &JsonRpcRequest, ctx: Arc<RwLock<RpcContext>>) -> JsonRpcResponse {
        let context = ctx.read().await;

        match request.method.as_str() {
            "thunder_chainId" => JsonRpcResponse::success(
                request.id,
                serde_json::json!({ "chain_id": context.chain_id }),
            ),

            "thunder_getSystemInfo" => {
                let node = context.node.read().unwrap();
                let state = node.state.read().unwrap();

                // Collect system contracts as a JSON object
                let mut contracts_json = serde_json::Map::new();
                for (name, address) in &state.system_contracts {
                    contracts_json.insert(
                        name.clone(),
                        serde_json::json!(thunder_core::crypto::address_to_hex(address)),
                    );
                }

                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "system_contracts": contracts_json,
                    }),
                )
            }

            "thunder_nodeStatus" => {
                let node = context.node.read().unwrap();
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "height": node.height(),
                        "epoch": node.consensus.epoch,
                        "round": node.consensus.last_decided_round(),
                        "mempool": node.mempool.len(),
                        "peers": context.peer_count.load(std::sync::atomic::Ordering::Relaxed),
                        "is_validator": node.is_validator(),
                        "committee_size": node.consensus.committee().count(),
                        "faucet": context.faucet_enabled,
                    }),
                )
            }

            "thunder_blockNumber" => {
                let height = context.node.read().unwrap().height();
                JsonRpcResponse::success(request.id, serde_json::json!({ "height": height }))
            }

            "thunder_getBalance" => {
                let address_str = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0x0");

                let mut balance = 0;
                if let Ok(addr) = thunder_core::crypto::address_from_hex(address_str) {
                    balance = context
                        .node
                        .read()
                        .unwrap()
                        .state
                        .read()
                        .unwrap()
                        .get_balance(&addr);
                }

                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({ "address": address_str, "balance": balance.to_string() }),
                )
            }

            "thunder_getAccount" => {
                let address_str = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0x0");

                if let Ok(addr) = thunder_core::crypto::address_from_hex(address_str) {
                    let account = context
                        .node
                        .read()
                        .unwrap()
                        .state
                        .read()
                        .unwrap()
                        .get_account(&addr);

                    let is_contract = !account.code.is_empty();

                    JsonRpcResponse::success(
                        request.id,
                        serde_json::json!({
                            "address": address_str,
                            "balance": account.balance.to_string(),
                            "nonce": account.nonce,
                            "is_contract": is_contract,
                            "code_length": account.code.len()
                        }),
                    )
                } else {
                    JsonRpcResponse::success(
                        request.id,
                        serde_json::json!({
                            "address": address_str,
                            "balance": "0",
                            "nonce": 0,
                            "is_contract": false,
                            "code_length": 0
                        }),
                    )
                }
            }

            "thunder_verifyContract" => {
                let address_str = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0x0");
                let source_code = request
                    .params
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                if let Ok(addr) = thunder_core::crypto::address_from_hex(address_str) {
                    let account = context
                        .node
                        .read()
                        .unwrap()
                        .state
                        .read()
                        .unwrap()
                        .get_account(&addr);

                    if account.code.is_empty() {
                        JsonRpcResponse::error(request.id, -32002, "Account has no contract code")
                    } else if let Ok(compiled) = thunder_lang::compile_source(source_code) {
                        if let Ok(bytecode) = bincode::serialize(&compiled) {
                            let verified = bytecode == account.code;
                            JsonRpcResponse::success(
                                request.id,
                                serde_json::json!({
                                    "verified": verified
                                }),
                            )
                        } else {
                            JsonRpcResponse::error(request.id, -32003, "Serialization failed")
                        }
                    } else {
                        JsonRpcResponse::error(request.id, -32004, "Compilation failed")
                    }
                } else {
                    JsonRpcResponse::error(request.id, -32005, "Invalid address format")
                }
            }

            "thunder_getNonce" => {
                let address_str = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0x0");

                // Next usable nonce, including the sender's pending mempool txs.
                let mut nonce = 0;
                if let Ok(addr) = thunder_core::crypto::address_from_hex(address_str) {
                    nonce = context.node.read().unwrap().next_nonce(&addr);
                }

                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({ "address": address_str, "nonce": nonce }),
                )
            }

            "thunder_gasPrice" => {
                let node = context.node.read().unwrap();
                // Dynamic EIP-1559 logic: Base 1 Gwei + 5 Gwei penalty per pending mempool transaction (Congestion/Difficulty)
                let congestion_penalty = (node.mempool.len() as u64) * 5;
                let dynamic_gwei = 1 + congestion_penalty;
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({ "gas_price": dynamic_gwei }),
                )
            }

            "thunder_sendTransaction" => {
                let data = request
                    .params
                    .get("data")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                let parse_res = hex::decode(data)
                    .map_err(|_| "Invalid Hex")
                    .and_then(|bytes| {
                        thunder_core::codec::decode::<thunder_core::transaction::Transaction>(
                            &bytes,
                        )
                        .map_err(|_| "Deserialization failed")
                    });

                match parse_res {
                    Ok(tx) => {
                        if tx.chain_id != context.chain_id {
                            return JsonRpcResponse::error(
                                request.id,
                                -32000,
                                &format!(
                                    "Invalid Chain ID. Expected {}, got {}",
                                    context.chain_id, tx.chain_id
                                ),
                            );
                        }

                        let hash = thunder_core::crypto::hash_to_hex(&tx.hash());
                        match context.node.write().unwrap().add_transaction(tx) {
                            Ok(_) => JsonRpcResponse::success(
                                request.id,
                                serde_json::json!({ "tx_hash": format!("0x{}", hash) }),
                            ),
                            Err(e) => JsonRpcResponse::error(request.id, -32001, &e),
                        }
                    }
                    Err(e) => JsonRpcResponse::error(request.id, -32602, e),
                }
            }

            "thunder_requestFaucet" => {
                if !context.faucet_enabled {
                    return JsonRpcResponse::error(
                        request.id,
                        -32004,
                        "the faucet is disabled on this node (start it with --faucet)",
                    );
                }
                let recipient_hex = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let requested_amount = request
                    .params
                    .get("amount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(FAUCET_MAX_AMOUNT);
                if requested_amount == 0 || requested_amount > FAUCET_MAX_AMOUNT {
                    return JsonRpcResponse::error(
                        request.id,
                        -32602,
                        &format!(
                            "Faucet amount must be between 1 and {} nano-THDR ({} THDR)",
                            FAUCET_MAX_AMOUNT,
                            FAUCET_MAX_AMOUNT / 1_000_000_000
                        ),
                    );
                }
                match thunder_core::crypto::address_from_hex(recipient_hex) {
                    Ok(to_addr) => {
                        if let Err(e) = context
                            .faucet
                            .lock()
                            .unwrap()
                            .try_acquire(&to_addr, std::time::Instant::now())
                        {
                            return JsonRpcResponse::error(request.id, -32005, &e);
                        }

                        let mut n = context.node.write().unwrap();
                        let faucet_addr = n.key_pair.address();
                        let nonce = n.next_nonce(&faucet_addr);
                        // Gas price is fixed: the requester must not choose how
                        // much of the faucet's balance is spent on fees.
                        let mut tx = thunder_core::transaction::Transaction::new_transfer(
                            context.chain_id,
                            nonce,
                            faucet_addr,
                            to_addr,
                            requested_amount,
                            21000,
                            1,
                        );
                        tx.sign(&n.key_pair);
                        let hash = thunder_core::crypto::hash_to_hex(&tx.hash());
                        match n.add_transaction(tx) {
                            Ok(_) => JsonRpcResponse::success(
                                request.id,
                                serde_json::json!({ "tx_hash": format!("0x{}", hash), "amount": requested_amount }),
                            ),
                            Err(e) => {
                                context.faucet.lock().unwrap().release(&to_addr);
                                JsonRpcResponse::error(request.id, -32001, &e)
                            }
                        }
                    }
                    Err(_) => JsonRpcResponse::error(request.id, -32602, "Invalid Address Format"),
                }
            }

            "thunder_getMempool" => {
                let node = context.node.read().unwrap();
                let mempool = &node.mempool;

                let mapped_pool: Vec<serde_json::Value> = mempool
                    .iter()
                    .map(|tx| {
                        serde_json::json!({
                            "hash": format!("0x{}", thunder_core::crypto::hash_to_hex(&tx.hash())),
                            "from": thunder_core::crypto::address_to_hex(&tx.from),
                            "to": thunder_core::crypto::address_to_hex(&tx.to),
                            "value": tx.value,
                            "gas_limit": tx.gas_limit,
                            "gas_price": tx.gas_price,
                                "kind": match tx.kind {
                                    thunder_core::transaction::TransactionKind::Transfer => "Transfer".to_string(),
                                    thunder_core::transaction::TransactionKind::ContractDeploy => "ContractDeploy".to_string(),
                                    thunder_core::transaction::TransactionKind::ContractCall => "ContractCall".to_string(),
                                    thunder_core::transaction::TransactionKind::Stake => "Stake".to_string(),
                                    thunder_core::transaction::TransactionKind::Unstake => "Unstake".to_string(),
                                    thunder_core::transaction::TransactionKind::SystemReward => "SystemReward".to_string(),
                                },
                            "contract_address": if tx.kind == thunder_core::transaction::TransactionKind::ContractDeploy { Some(derive_contract_address(&tx.from, tx.nonce)) } else { None }
                        })
                    })
                    .collect();

                JsonRpcResponse::success(request.id, serde_json::json!({ "mempool": mapped_pool }))
            }

            "thunder_getBlock" => {
                let height = request
                    .params
                    .get("height")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);

                let node = context.node.read().unwrap();
                if let Some(block) = node.get_block(height) {
                    let mut gas_used = 0u64;
                    let mut fees_nanothdr = 0u64;

                    let mapped_txs: Vec<serde_json::Value> = block.transactions.iter().map(|tx| {
                        gas_used += tx.gas_limit;
                        fees_nanothdr += tx.gas_limit * tx.gas_price;

                        serde_json::json!({
                            "hash": format!("0x{}", thunder_core::crypto::hash_to_hex(&tx.hash())),
                            "from": thunder_core::crypto::address_to_hex(&tx.from),
                            "to": thunder_core::crypto::address_to_hex(&tx.to),
                            "value": tx.value,
                            "gas_limit": tx.gas_limit,
                            "gas_price": tx.gas_price,
                                "kind": match tx.kind {
                                    thunder_core::transaction::TransactionKind::Transfer => "Transfer".to_string(),
                                    thunder_core::transaction::TransactionKind::ContractDeploy => "ContractDeploy".to_string(),
                                    thunder_core::transaction::TransactionKind::ContractCall => "ContractCall".to_string(),
                                    thunder_core::transaction::TransactionKind::Stake => "Stake".to_string(),
                                    thunder_core::transaction::TransactionKind::Unstake => "Unstake".to_string(),
                                    thunder_core::transaction::TransactionKind::SystemReward => "SystemReward".to_string(),
                                },
                            "contract_address": if tx.kind == thunder_core::transaction::TransactionKind::ContractDeploy { Some(derive_contract_address(&tx.from, tx.nonce)) } else { None },
                            "time": 0,
                            "timestamp": block.header.timestamp
                        })
                    }).collect();

                    let block_size = 1284 + (block.transactions.len() * 256);
                    let final_reward = block.header.reward as f64 / 1_000_000_000.0;

                    JsonRpcResponse::success(
                        request.id,
                        serde_json::json!({
                            "height": block.header.height,
                            "hash": format!("0x{}", thunder_core::crypto::hash_to_hex(&block.hash())),
                            "transactions": mapped_txs,
                            "timestamp": block.header.timestamp,
                            "validator": thunder_core::crypto::address_to_hex(&block.header.validator),
                            "txn_count": block.transactions.len(),
                            "gas_used": gas_used,
                            "gas_limit": 30_000_000,
                            "base_fee": block.header.base_fee,
                            "reward": final_reward,
                            "size": block_size
                        }),
                    )
                } else {
                    JsonRpcResponse::error(request.id, -32602, "block not found")
                }
            }

            "thunder_getTransactionByHash" => {
                let tx_hash_str = request
                    .params
                    .get("hash")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                let Some(hash) = tx_hash_str
                    .strip_prefix("0x")
                    .and_then(|h| hex::decode(h).ok())
                    .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
                else {
                    return JsonRpcResponse::error(request.id, -32602, "invalid transaction hash");
                };

                let node = context.node.read().unwrap();
                let found_tx = node
                    .mempool
                    .iter()
                    .find(|tx| tx.hash() == hash)
                    .map(|tx| (tx.clone(), None))
                    .or_else(|| {
                        node.find_transaction(&hash)
                            .map(|(tx, header)| (tx, Some((header.height, header.timestamp))))
                    });
                drop(node);

                if let Some((tx, height_opt)) = found_tx {
                    let mut payload = serde_json::json!({
                        "hash": format!("0x{}", thunder_core::crypto::hash_to_hex(&tx.hash())),
                        "from": thunder_core::crypto::address_to_hex(&tx.from),
                        "to": thunder_core::crypto::address_to_hex(&tx.to),
                        "value": tx.value,
                        "gas_limit": tx.gas_limit,
                        "gas_price": tx.gas_price,
                                                    "kind": match tx.kind {
                                thunder_core::transaction::TransactionKind::Transfer => "Transfer".to_string(),
                                thunder_core::transaction::TransactionKind::ContractDeploy => "ContractDeploy".to_string(),
                                thunder_core::transaction::TransactionKind::ContractCall => "ContractCall".to_string(),
                                thunder_core::transaction::TransactionKind::Stake => "Stake".to_string(),
                                thunder_core::transaction::TransactionKind::Unstake => "Unstake".to_string(),
                                thunder_core::transaction::TransactionKind::SystemReward => "SystemReward".to_string(),
                            },
                            "contract_address": if tx.kind == thunder_core::transaction::TransactionKind::ContractDeploy { Some(derive_contract_address(&tx.from, tx.nonce)) } else { None },
                        "time": 0
                    });

                    if let Some((h, ts)) = height_opt {
                        payload
                            .as_object_mut()
                            .unwrap()
                            .insert("block_height".to_string(), serde_json::json!(h));
                        payload
                            .as_object_mut()
                            .unwrap()
                            .insert("timestamp".to_string(), serde_json::json!(ts));
                    } else {
                        payload
                            .as_object_mut()
                            .unwrap()
                            .insert("block_height".to_string(), serde_json::json!(null));
                        payload
                            .as_object_mut()
                            .unwrap()
                            .insert("timestamp".to_string(), serde_json::json!(null));
                    }

                    JsonRpcResponse::success(request.id, payload)
                } else {
                    JsonRpcResponse::error(request.id, -32602, "transaction not found")
                }
            }

            // ── Account Specific History ──
            "thunder_getTransactionsByAddress" => {
                let address_str = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0x0");

                let Ok(address) = thunder_core::crypto::address_from_hex(address_str) else {
                    return JsonRpcResponse::error(request.id, -32602, "invalid address");
                };
                let limit = request
                    .params
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map_or(thunder_network::node::MAX_ADDRESS_HISTORY, |l| l as usize);

                let found = context
                    .node
                    .read()
                    .unwrap()
                    .transactions_of(&address, limit);
                let mut txs = Vec::new();
                for (tx, header) in found {
                    let from_hex = thunder_core::crypto::address_to_hex(&tx.from);
                    let to_hex = thunder_core::crypto::address_to_hex(&tx.to);
                    let contract_addr =
                        if tx.kind == thunder_core::transaction::TransactionKind::ContractDeploy {
                            Some(derive_contract_address(&tx.from, tx.nonce))
                        } else {
                            None
                        };
                    txs.push(serde_json::json!({
                        "hash": format!("0x{}", thunder_core::crypto::hash_to_hex(&tx.hash())),
                        "from": from_hex,
                        "to": to_hex,
                        "value": tx.value,
                        "gas_limit": tx.gas_limit,
                        "gas_price": tx.gas_price,
                        "kind": format!("{:?}", tx.kind),
                        "contract_address": contract_addr,
                        "time": 0,
                        "timestamp": header.timestamp,
                        "block_height": header.height
                    }));
                }
                JsonRpcResponse::success(request.id, serde_json::json!({ "transactions": txs }))
            }

            "thunder_getValidators" => {
                let node = context.node.read().unwrap();
                let mut vals = Vec::new();
                for val in node.validator_set.active_validators() {
                    vals.push(serde_json::json!({
                        "address": thunder_core::crypto::address_to_hex(&val.address),
                        "name": "ThunderNode (Testnet)",
                        "public_key": format!("0x{}", hex::encode(&val.public_key)),
                        "stake": val.stake,
                        "is_active": true
                    }));
                }

                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "validators": vals
                    }),
                )
            }

            "thunder_compileContract" => {
                let source = request
                    .params
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                match thunder_lang::compile_source(source) {
                    Ok(compiled) => {
                        let bytecode = hex::encode(bincode::serialize(&compiled).unwrap());
                        JsonRpcResponse::success(
                            request.id,
                            serde_json::json!({
                                "name": compiled.name,
                                "bytecode_length": compiled.instructions.len(),
                                "functions": compiled.function_table.keys()
                                    .collect::<Vec<_>>(),
                                "state_slots": compiled.state_slots,
                                "bytecode": bytecode,
                            }),
                        )
                    }
                    Err(e) => JsonRpcResponse::error(request.id, -32000, &e),
                }
            }

            // Read-only call of a contract function; nothing is persisted.
            "thunder_call" => {
                let to_hex = request
                    .params
                    .get("to")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let function = request
                    .params
                    .get("function")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let Ok(to_addr) = thunder_core::crypto::address_from_hex(to_hex) else {
                    return JsonRpcResponse::error(request.id, -32602, "Invalid address format");
                };
                if !thunder_core::state::is_externally_callable(&function) {
                    return JsonRpcResponse::error(
                        request.id,
                        -32602,
                        "Missing or non-callable 'function'",
                    );
                }

                // Copy what execution needs, then release the node locks.
                let (account, height, timestamp) = {
                    let node = context.node.read().unwrap();
                    let account = node.state.read().unwrap().get_account(&to_addr);
                    let header = &node.latest_block().header;
                    (account, header.height, header.timestamp)
                };

                let outcome = tokio::task::spawn_blocking(move || {
                    if account.code.is_empty() {
                        return Err("Address is not a contract".to_string());
                    }
                    let compiled: thunder_lang::compiler::CompiledContract =
                        bincode::deserialize(&account.code)
                            .map_err(|_| "Failed to deserialize contract code".to_string())?;
                    let start_pc = *compiled
                        .function_table
                        .get(&function)
                        .ok_or_else(|| format!("Function '{}' not found", function))?;
                    let ctx = thunder_vm::vm::ExecutionContext {
                        caller: [0u8; 32],
                        contract_address: to_addr,
                        value: 0,
                        timestamp,
                        block_height: height,
                    };
                    let mut vm = thunder_vm::vm::ThunderVm::new(
                        compiled.instructions,
                        ctx,
                        VIEW_CALL_GAS,
                        1,
                        account.storage,
                    );
                    vm.set_contract_balance(account.balance);
                    vm.set_pc(start_pc);
                    vm.execute().map_err(|e| format!("VM Error: {}", e))
                })
                .await;

                match outcome {
                    Ok(Ok(res)) => JsonRpcResponse::success(
                        request.id,
                        serde_json::json!({
                            "return_value": res.return_value,
                            "reverted": res.reverted,
                            "revert_reason": res.revert_reason,
                        }),
                    ),
                    Ok(Err(e)) => JsonRpcResponse::error(request.id, -32000, &e),
                    Err(_) => JsonRpcResponse::error(request.id, -32603, "Internal error"),
                }
            }

            _ => JsonRpcResponse::error(
                request.id,
                -32601,
                &format!("method '{}' not found", request.method),
            ),
        }
    }
}

// ── HTTP API Server (axum) ─────────────────────────────────────────────────

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use std::net::SocketAddr;
use std::time::Duration;
use tower_http::{cors::CorsLayer, timeout::TimeoutLayer};

/// Largest accepted JSON-RPC request body (hex-encoded txs double in size).
const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;
/// Longest time one request may take, body upload included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Most requests handled at the same time; more wait for a free slot.
const MAX_CONCURRENT_REQUESTS: usize = 256;

#[derive(Clone)]
struct ServerState {
    ctx: Arc<RwLock<RpcContext>>,
    slots: Arc<tokio::sync::Semaphore>,
}

/// One JSON-RPC call: the body is parsed here, so a malformed request gets a
/// JSON-RPC error instead of a plain-text HTTP rejection.
async fn rpc_endpoint(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("application/json")
        })
        .unwrap_or(false);
    if !is_json {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        )
            .into_response();
    }
    let request: JsonRpcRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            let res = JsonRpcResponse::error(0, -32700, &format!("parse error: {}", e));
            return (StatusCode::BAD_REQUEST, Json(res)).into_response();
        }
    };
    let Ok(_slot) = state.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    Json(RpcHandler::handle(&request, state.ctx).await).into_response()
}

/// CORS rules for the allowed origins; `None` sends no CORS headers at all,
/// so browsers refuse cross-origin calls (they need a preflight, because the
/// server only takes `application/json`).
fn cors_layer(origins: &[String]) -> std::io::Result<Option<CorsLayer>> {
    if origins.is_empty() {
        return Ok(None);
    }
    let allow = if origins.iter().any(|o| o == "*") {
        tower_http::cors::AllowOrigin::any()
    } else {
        let values = origins
            .iter()
            .map(|o| {
                axum::http::HeaderValue::from_str(o.trim_end_matches('/')).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("invalid CORS origin '{}'", o),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        tower_http::cors::AllowOrigin::list(values)
    };
    Ok(Some(
        CorsLayer::new()
            .allow_origin(allow)
            .allow_methods([Method::POST, Method::OPTIONS])
            .allow_headers([header::CONTENT_TYPE]),
    ))
}

/// The HTTP routes of the JSON-RPC server.
fn router(context: Arc<RwLock<RpcContext>>, cors: Option<CorsLayer>) -> Router {
    let router = Router::new()
        .route("/", post(rpc_endpoint))
        .with_state(ServerState {
            ctx: context,
            slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        })
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            REQUEST_TIMEOUT,
        ));
    match cors {
        Some(cors) => router.layer(cors),
        None => router,
    }
}

/// Start the JSON-RPC API server. Returns only if it cannot run.
pub async fn start_server(
    host: std::net::IpAddr,
    port: u16,
    chain_id: u64,
    genesis_addr: String,
    shared_node: Arc<std::sync::RwLock<thunder_network::node::Node>>,
    options: RpcOptions,
) -> std::io::Result<()> {
    let mut context = RpcContext::new(chain_id, genesis_addr, shared_node);
    context.faucet_enabled = options.faucet;
    context.peer_count = options.peer_count.clone();
    let context = Arc::new(RwLock::new(context));
    let cors = cors_layer(&options.cors_origins)?;
    if options.faucet {
        tracing::warn!("Faucet enabled: anyone who reaches the RPC can request this node's coins");
    }

    let addr = SocketAddr::new(host, port);
    if !host.is_loopback() {
        tracing::warn!(
            "JSON-RPC is listening on {} (not loopback): make sure a firewall or reverse proxy protects it",
            host
        );
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("Starting Thunder JSON-RPC node on http://{} ⚡", addr);
    axum::serve(listener, router(context, cors)).await
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_request(method: &str, params: serde_json::Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            method: method.to_string(),
            params,
            id: 1,
        }
    }

    async fn get_ctx() -> Arc<RwLock<RpcContext>> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use thunder_core::crypto::KeyPair;
        use thunder_network::node::NodeConfig;

        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);

        let config = NodeConfig {
            data_dir: format!(
                "/tmp/thunder_test_node_rpc_{}_{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                id
            ),
        };
        let kp = KeyPair::generate();
        let genesis = thunder_network::genesis::Genesis::single(&kp);
        let node = thunder_network::node::Node::open(kp, config, &genesis).unwrap();
        let node = std::sync::Arc::new(std::sync::RwLock::new(node));
        let mut ctx = RpcContext::new(1, "0x0".to_string(), node);
        ctx.faucet_enabled = true;
        Arc::new(RwLock::new(ctx))
    }

    #[tokio::test]
    async fn test_chain_id() {
        let req = make_request("thunder_chainId", serde_json::json!({}));
        let res = RpcHandler::handle(&req, get_ctx().await).await;
        assert!(res.result.is_some());
        assert_eq!(res.result.unwrap()["chain_id"], 1);
    }

    #[tokio::test]
    async fn test_register_validator_is_not_exposed() {
        let req = make_request(
            "thunder_registerValidator",
            serde_json::json!({ "address": "0x00", "public_key": "", "stake": 1 }),
        );
        let res = RpcHandler::handle(&req, get_ctx().await).await;
        assert_eq!(res.error.unwrap().code, -32601);
    }

    #[tokio::test]
    async fn test_view_call_runs_the_requested_function() {
        let ctx = get_ctx().await;
        let source = "contract V { fn one() -> u64 { return 1; } fn two() -> u64 { return 2; } }";
        let code = bincode::serialize(&thunder_lang::compile_source(source).unwrap()).unwrap();
        let addr = [5u8; 32];
        {
            let c = ctx.read().await;
            let node = c.node.read().unwrap();
            let mut account = thunder_core::state::Account::new();
            account.code = code;
            node.state.write().unwrap().set_account(&addr, account);
        }
        let call = |function: &str| {
            make_request(
                "thunder_call",
                serde_json::json!({ "to": thunder_core::crypto::address_to_hex(&addr), "function": function }),
            )
        };
        let res = RpcHandler::handle(&call("two"), ctx.clone()).await;
        assert_eq!(res.result.unwrap()["return_value"], 2);
        assert!(RpcHandler::handle(&call("init"), ctx.clone())
            .await
            .error
            .is_some());
        assert!(RpcHandler::handle(&call("nope"), ctx).await.error.is_some());
    }

    #[tokio::test]
    async fn test_faucet_rejects_amount_above_cap() {
        let req = make_request(
            "thunder_requestFaucet",
            serde_json::json!({ "address": format!("0x{}", "11".repeat(32)), "amount": FAUCET_MAX_AMOUNT + 1 }),
        );
        let res = RpcHandler::handle(&req, get_ctx().await).await;
        assert_eq!(res.error.unwrap().code, -32602);
    }

    #[test]
    fn test_faucet_limiter_cooldown_and_global_cap() {
        let mut limiter = FaucetLimiter::default();
        let now = std::time::Instant::now();
        let a = [1u8; 32];
        assert!(limiter.try_acquire(&a, now).is_ok());
        // Same address within cooldown is refused.
        assert!(limiter.try_acquire(&a, now).is_err());
        // After cooldown it is allowed again.
        assert!(limiter.try_acquire(&a, now + FAUCET_COOLDOWN).is_ok());

        // Global cap per window.
        let mut limiter = FaucetLimiter::default();
        for i in 0..FAUCET_GLOBAL_MAX_PER_WINDOW {
            let mut addr = [0u8; 32];
            addr[..8].copy_from_slice(&(i as u64).to_le_bytes());
            assert!(limiter.try_acquire(&addr, now).is_ok());
        }
        assert!(limiter.try_acquire(&[0xffu8; 32], now).is_err());
        assert!(limiter
            .try_acquire(&[0xffu8; 32], now + FAUCET_GLOBAL_WINDOW)
            .is_ok());
    }

    #[tokio::test]
    async fn test_unknown_method() {
        let req = make_request("unknown_method", serde_json::json!({}));
        let res = RpcHandler::handle(&req, get_ctx().await).await;
        assert!(res.error.is_some());
        assert_eq!(res.error.unwrap().code, -32601);
    }

    /// Send one raw HTTP/1.1 request to a running server; returns the status
    /// code and body.
    async fn http(addr: SocketAddr, raw: String) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
        conn.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        conn.read_to_end(&mut out).await.unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        let status = text[9..12].parse().unwrap();
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    /// The `Access-Control-Allow-Origin` a preflight from `origin` gets.
    async fn preflight(addr: SocketAddr, origin: &str) -> Option<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
        let raw = format!(
            "OPTIONS / HTTP/1.1\r\nHost: x\r\nConnection: close\r\nOrigin: {}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type\r\n\r\n",
            origin
        );
        conn.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        conn.read_to_end(&mut out).await.unwrap();
        String::from_utf8_lossy(&out).lines().find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("access-control-allow-origin:")
                .map(|v| v.trim().to_string())
        })
    }

    fn post(content_type: &str, body: &str) -> String {
        format!(
            "POST / HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n{}",
            content_type,
            body.len(),
            body
        )
    }

    async fn serve() -> SocketAddr {
        serve_with_cors(&["http://a.example"]).await
    }

    async fn serve_with_cors(origins: &[&str]) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origins: Vec<String> = origins.iter().map(|o| o.to_string()).collect();
        let app = router(get_ctx().await, cors_layer(&origins).unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        addr
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_http_server() {
        let addr = serve().await;

        let call = r#"{"jsonrpc":"2.0","method":"thunder_chainId","params":{},"id":7}"#;
        let (status, body) = http(addr, post("application/json", call)).await;
        assert_eq!(status, 200);
        let res: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(res["id"], 7);
        assert!(res.get("result").is_some(), "{}", body);

        let (status, body) = http(addr, post("application/json", "{not json")).await;
        assert_eq!(status, 400);
        let res: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(res["error"]["code"], -32700);

        let (status, _) = http(addr, post("text/plain", call)).await;
        assert_eq!(status, 415);

        // Deeply nested input must be refused, not crash the server.
        let nested = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let (status, _) = http(addr, post("application/json", &nested)).await;
        assert_eq!(status, 400);

        let big = format!("\"{}\"", "a".repeat(MAX_REQUEST_BODY_BYTES + 1));
        let (status, _) = http(addr, post("application/json", &big)).await;
        assert_eq!(status, 413);

        let (status, _) = http(
            addr,
            "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n".to_string(),
        )
        .await;
        assert_eq!(status, 405);

        let (status, _) = http(
            addr,
            "OPTIONS / HTTP/1.1\r\nHost: x\r\nConnection: close\r\nOrigin: http://a.example\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type\r\n\r\n".to_string(),
        )
        .await;
        assert_eq!(status, 200);

        // The server still answers after all of the above.
        let (status, _) = http(addr, post("application/json", call)).await;
        assert_eq!(status, 200);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_cors_allows_only_configured_origins() {
        let none = serve_with_cors(&[]).await;
        assert_eq!(preflight(none, "http://evil.example").await, None);

        let listed = serve_with_cors(&["http://a.example/", "http://b.example"]).await;
        assert_eq!(
            preflight(listed, "http://a.example").await.as_deref(),
            Some("http://a.example")
        );
        assert_eq!(
            preflight(listed, "http://b.example").await.as_deref(),
            Some("http://b.example")
        );
        assert_eq!(preflight(listed, "http://evil.example").await, None);

        let any = serve_with_cors(&["*"]).await;
        assert_eq!(
            preflight(any, "http://evil.example").await.as_deref(),
            Some("*")
        );

        assert!(cors_layer(&["bad\norigin".to_string()]).is_err());
    }

    #[tokio::test]
    async fn test_faucet_is_off_unless_enabled() {
        let ctx = get_ctx().await;
        ctx.write().await.faucet_enabled = false;
        let req = make_request(
            "thunder_requestFaucet",
            serde_json::json!({ "address": format!("0x{}", "11".repeat(32)), "amount": 1 }),
        );
        let res = RpcHandler::handle(&req, ctx).await;
        assert_eq!(res.error.unwrap().code, -32004);
    }
}
