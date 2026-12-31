// ---------------------------------------------------------------------------
//  Thunder Blockchain — JSON-RPC API Server (Infura Testnet Architecture)
// ---------------------------------------------------------------------------
//  Provides a JSON-RPC 2.0 interface for external applications.
//  Now wired with RpcContext for integrating WorldState & Mempool.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use thunder_core::transaction::TransactionKind;
use thunder_network::metrics;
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

fn hash_hex(hash: &thunder_core::crypto::Hash) -> String {
    format!("0x{}", thunder_core::crypto::hash_to_hex(hash))
}

/// A transaction as every RPC method shows it. Amounts are decimal strings:
/// u64 nano-THDR does not fit in a JavaScript number.
///
/// `status` is "pending" outside a block, otherwise "success" or "failed",
/// or "unknown" for transactions finalised before nodes kept outcomes.
fn tx_json(
    tx: &thunder_core::transaction::Transaction,
    block: Option<&thunder_core::block::BlockHeader>,
    outcome: Option<&thunder_network::node::TxOutcome>,
) -> serde_json::Value {
    let status = match (block, outcome) {
        (None, _) => "pending",
        (Some(_), _) if tx.kind.is_system() => "success",
        (Some(_), Some(o)) if o.success => "success",
        (Some(_), Some(_)) => "failed",
        (Some(_), None) => "unknown",
    };
    serde_json::json!({
        "hash": hash_hex(&tx.hash()),
        "from": thunder_core::crypto::address_to_hex(&tx.from),
        "to": thunder_core::crypto::address_to_hex(&tx.to),
        "value": tx.value.to_string(),
        "nonce": tx.nonce,
        "gas_limit": tx.gas_limit,
        "gas_price": tx.gas_price,
        "kind": format!("{:?}", tx.kind),
        "contract_address": (tx.kind == TransactionKind::ContractDeploy)
            .then(|| derive_contract_address(&tx.from, tx.nonce)),
        "block_height": block.map(|h| h.height),
        "timestamp": block.map(|h| h.timestamp),
        "status": status,
        "gas_used": outcome.map(|o| o.gas_used),
        "fee": outcome.map(|o| o.fee.to_string()),
        "error": outcome.and_then(|o| o.error.clone()),
        "logs": outcome.map(|o| o.logs.iter().map(log_json).collect::<Vec<_>>()),
        // The validator a Stake delegates to; null for every other transaction.
        "delegate_to": tx.delegates_to().map(|v| thunder_core::crypto::address_to_hex(&v)),
        // The validator an Unstake ended a delegation to, from StakingPool's
        // Undelegate log; null otherwise.
        "undelegated_from": undelegated_from(tx, outcome).map(|v| thunder_core::crypto::address_to_hex(&v)),
        // What a partial unstake takes; null for one that takes everything.
        "unstake_amount": tx.unstake_amount().map(|a| a.to_string()),
    })
}

fn undelegated_from(
    tx: &thunder_core::transaction::Transaction,
    outcome: Option<&thunder_network::node::TxOutcome>,
) -> Option<thunder_core::crypto::Address> {
    if tx.kind != TransactionKind::Unstake {
        return None;
    }
    let topic = thunder_core::state::undelegate_topic();
    outcome?
        .logs
        .iter()
        .find(|log| log.topics.len() == 2 && log.topics[0] == topic)
        .map(|log| log.topics[1])
}

/// Largest contract source the RPC compiles. Deployed code is at most about
/// 150 KB (its gas is paid per byte), so real sources stay well below.
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
/// Compilations running at once. A 1 MiB source takes ~0.1 s of CPU; more
/// requests than this are refused instead of queued, so a public node cannot
/// be made to spend its cores compiling.
pub const MAX_CONCURRENT_COMPILES: usize = 2;
static COMPILES: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(MAX_CONCURRENT_COMPILES);

/// Compile `source` off the async threads, within the limits above.
async fn compile_bounded(source: &str) -> Result<thunder_vm::CompiledContract, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(format!(
            "the source is {} bytes; at most {MAX_SOURCE_BYTES} are compiled here",
            source.len()
        ));
    }
    let permit = COMPILES
        .try_acquire()
        .map_err(|_| "the node is busy compiling: try again in a moment".to_string())?;
    let source = source.to_string();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        thunder_lang::compile_source(&source)
    })
    .await
    .unwrap_or_else(|_| Err("internal compiler error".to_string()))
}

/// A contract event as JSON: 0x-hex address, topics and data.
fn log_json(log: &thunder_core::state::Log) -> serde_json::Value {
    serde_json::json!({
        "address": thunder_core::crypto::address_to_hex(&log.address),
        "topics": log.topics.iter().map(|t| format!("0x{}", hex::encode(t))).collect::<Vec<_>>(),
        "data": format!("0x{}", hex::encode(log.data)),
    })
}

/// Transactions `thunder_getMempool` returns without a `limit`, and at most.
pub const DEFAULT_MEMPOOL_PAGE: usize = 100;
pub const MAX_MEMPOOL_PAGE: usize = 1_000;

/// Most blocks one `thunder_getLogs` call reads.
pub const MAX_LOG_BLOCK_RANGE: u64 = 1_000;
/// Most events one `thunder_getLogs` call returns.
pub const MAX_LOGS_RETURNED: usize = 10_000;

/// Which events `thunder_getLogs` returns.
struct LogFilter {
    address: Option<thunder_core::crypto::Address>,
    /// Each position: any topic (`None`) or one of these.
    topics: Vec<Option<Vec<[u8; 32]>>>,
}

impl LogFilter {
    fn from_params(params: &serde_json::Value) -> Result<Self, String> {
        let address = match params.get("address") {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .and_then(|s| thunder_core::crypto::address_from_hex(s).ok())
                    .ok_or("\"address\" must be a 0x address")?,
            ),
        };
        let word = |v: &serde_json::Value| {
            parse_word(v)
                .map(thunder_vm::word_bytes)
                .ok_or("a topic must be a number, a decimal string or a 0x string")
        };
        let topics = match params.get("topics") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(positions)) => {
                if positions.len() > thunder_vm::vm::MAX_LOG_TOPICS {
                    return Err("too many topic positions".into());
                }
                positions
                    .iter()
                    .map(|p| match p {
                        serde_json::Value::Null => Ok(None),
                        serde_json::Value::Array(any) => {
                            any.iter().map(word).collect::<Result<_, _>>().map(Some)
                        }
                        one => word(one).map(|w| Some(vec![w])),
                    })
                    .collect::<Result<_, _>>()?
            }
            Some(_) => return Err("\"topics\" must be an array".into()),
        };
        Ok(Self { address, topics })
    }

    fn matches(&self, log: &thunder_core::state::Log) -> bool {
        self.address.is_none_or(|a| a == log.address)
            && self
                .topics
                .iter()
                .enumerate()
                .all(|(i, wanted)| match wanted {
                    None => true,
                    Some(any) => log.topics.get(i).is_some_and(|t| any.contains(t)),
                })
    }
}

// ── RPC Context (Infura Foundation) ────────────────────────────────────────

/// Shared state context injected into the RPC Server.
pub struct RpcContext {
    /// The node; also the only source of the chain id and network id.
    pub node: std::sync::Arc<std::sync::RwLock<thunder_network::node::Node>>,
    pub faucet: std::sync::Mutex<FaucetLimiter>,
    /// Whether `thunder_requestFaucet` may pay out of this node's balance.
    pub faucet_enabled: bool,
    /// How much one faucet request may ask for, and how often.
    pub faucet_limits: FaucetLimits,
    pub peer_count: Arc<std::sync::atomic::AtomicUsize>,
    /// Proxies, besides loopback, whose X-Forwarded-For names the client.
    pub trusted_proxies: Vec<std::net::IpAddr>,
}

/// Choices of the node operator for the RPC server.
#[derive(Debug, Clone, Default)]
pub struct RpcOptions {
    /// Pay testnet coins from the node's own balance on request. Off by
    /// default: anyone who can reach the RPC could drain that balance.
    pub faucet: bool,
    /// The faucet's largest payout and the wait between payouts to one address.
    pub faucet_limits: FaucetLimits,
    /// Web origins whose pages may call the RPC from a browser ("*" for any).
    /// Empty by default, so a web page the user happens to visit cannot use
    /// a node on their computer. Browser extensions are not affected.
    pub cors_origins: Vec<String>,
    /// Number of connected peers, kept up to date by the P2P layer.
    pub peer_count: Arc<std::sync::atomic::AtomicUsize>,
    /// Proxies, besides loopback, whose X-Forwarded-For names the client
    /// (e.g. a load balancer on another host).
    pub trusted_proxies: Vec<std::net::IpAddr>,
}

// ── Faucet limits ──────────────────────────────────────────────────────────

/// Gas budget of a read-only `thunder_call`.
const VIEW_CALL_GAS: u64 = 5_000_000;

/// Default largest amount one faucet request may pay out (1,000 THDR in nano-THDR).
pub const FAUCET_MAX_AMOUNT: u64 = 1_000 * 1_000_000_000;
/// Default wait for a recipient address between faucet payouts.
pub const FAUCET_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// What the node operator allows the faucet to pay (`--faucet-max`,
/// `--faucet-cooldown`). Whatever they are, a request picks any amount from
/// 1 nano-THDR up to `max_amount`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaucetLimits {
    /// Largest payout of one request, in nano-THDR.
    pub max_amount: u64,
    /// How long one address, and one client, waits between payouts; zero
    /// for no wait.
    pub cooldown: std::time::Duration,
    /// Most nano-THDR the faucet pays out in any hour, to everyone together.
    pub hourly_budget: u64,
}

impl Default for FaucetLimits {
    fn default() -> Self {
        Self {
            max_amount: FAUCET_MAX_AMOUNT,
            cooldown: FAUCET_COOLDOWN,
            hourly_budget: FAUCET_HOURLY_BUDGET,
        }
    }
}

/// Default hourly faucet budget: twenty of the largest payouts.
pub const FAUCET_HOURLY_BUDGET: u64 = 20 * FAUCET_MAX_AMOUNT;
const FAUCET_BUDGET_WINDOW: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Who is asking, for limits per client. New addresses cost nothing, so a
/// limit per recipient alone can be dodged; addresses of a network cost
/// something. An IPv6 client usually holds a whole /64, so that is one
/// client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientId(std::net::IpAddr);

impl ClientId {
    pub fn of(ip: std::net::IpAddr) -> Self {
        match ip {
            std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => Self(std::net::IpAddr::V4(v4)),
                None => {
                    let mut octets = v6.octets();
                    octets[8..].fill(0);
                    Self(std::net::IpAddr::V6(octets.into()))
                }
            },
            v4 => Self(v4),
        }
    }
}

/// The client behind a request that came from `peer`. A proxy (loopback,
/// such as nginx on the same host or ThunderScan's API, or one listed in
/// `trusted`) passes the client on in X-Forwarded-For; anyone else could
/// write any address there, so it is only read from those. Each proxy
/// appends the address it saw: the rightmost one not of a proxy is the
/// client.
pub fn client_ip(
    peer: std::net::IpAddr,
    forwarded_for: Option<&str>,
    trusted: &[std::net::IpAddr],
) -> std::net::IpAddr {
    let is_proxy = |ip: &std::net::IpAddr| ip.is_loopback() || trusted.contains(ip);
    if !is_proxy(&peer) {
        return peer;
    }
    let mut client = peer;
    for hop in forwarded_for.unwrap_or("").rsplit(',') {
        match hop.trim().parse::<std::net::IpAddr>() {
            Ok(ip) => {
                client = ip;
                if !is_proxy(&ip) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    client
}

/// nano-THDR as THDR, exactly: 1500000000 → "1.5".
fn thdr(nano: u64) -> String {
    let (whole, fraction) = (nano / 1_000_000_000, nano % 1_000_000_000);
    if fraction == 0 {
        return whole.to_string();
    }
    let digits = format!("{:09}", fraction);
    format!("{}.{}", whole, digits.trim_end_matches('0'))
}

/// The amount of a faucet request: nano-THDR as a decimal string or a number,
/// or the most allowed when it is left out.
fn faucet_amount(value: Option<&serde_json::Value>, max: u64) -> Result<u64, ()> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(max),
        Some(serde_json::Value::String(s))
            if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) =>
        {
            s.parse().map_err(|_| ())
        }
        Some(v) => v.as_u64().ok_or(()),
    }
}
/// Most faucet payouts allowed across all recipients per window.
pub const FAUCET_GLOBAL_MAX_PER_WINDOW: usize = 30;
pub const FAUCET_GLOBAL_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Tracks faucet payouts so the faucet cannot be drained by repeated
/// requests: per recipient, per client, per minute and per hour.
#[derive(Debug)]
pub struct FaucetLimiter {
    cooldown: std::time::Duration,
    hourly_budget: u64,
    last_payout: std::collections::HashMap<thunder_core::crypto::Address, std::time::Instant>,
    last_client: std::collections::HashMap<ClientId, std::time::Instant>,
    recent: std::collections::VecDeque<std::time::Instant>,
    /// Payouts of the last hour, oldest first.
    paid: std::collections::VecDeque<(std::time::Instant, u64)>,
}

impl Default for FaucetLimiter {
    fn default() -> Self {
        Self::new(FaucetLimits::default())
    }
}

/// A reserved payout, to hand back with `release` if it was not sent.
#[derive(Debug, Clone, Copy)]
pub struct FaucetTicket {
    addr: thunder_core::crypto::Address,
    client: Option<ClientId>,
    amount: u64,
    at: std::time::Instant,
}

impl FaucetLimiter {
    pub fn new(limits: FaucetLimits) -> Self {
        Self {
            cooldown: limits.cooldown,
            hourly_budget: limits.hourly_budget,
            last_payout: Default::default(),
            last_client: Default::default(),
            recent: Default::default(),
            paid: Default::default(),
        }
    }

    /// How long `addr` still has to wait before its next payout, if at all.
    pub fn wait_for(
        &self,
        addr: &thunder_core::crypto::Address,
        now: std::time::Instant,
    ) -> Option<std::time::Duration> {
        let elapsed = now.duration_since(*self.last_payout.get(addr)?);
        (elapsed < self.cooldown).then(|| self.cooldown - elapsed)
    }

    /// What the faucet can still pay out this hour.
    pub fn budget_left(&mut self, now: std::time::Instant) -> u64 {
        self.forget_before(now);
        let spent: u64 = self.paid.iter().map(|(_, a)| a).sum();
        self.hourly_budget.saturating_sub(spent)
    }

    fn forget_before(&mut self, now: std::time::Instant) {
        while let Some(t) = self.recent.front() {
            if now.duration_since(*t) >= FAUCET_GLOBAL_WINDOW {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        while let Some((t, _)) = self.paid.front() {
            if now.duration_since(*t) >= FAUCET_BUDGET_WINDOW {
                self.paid.pop_front();
            } else {
                break;
            }
        }
        let cooldown = self.cooldown;
        self.last_payout
            .retain(|_, t| now.duration_since(*t) < cooldown);
        self.last_client
            .retain(|_, t| now.duration_since(*t) < cooldown);
    }

    /// Reserve a payout of `amount` to `addr` for `client` (None for one
    /// with no network address, such as a call inside the node), or explain
    /// why not.
    pub fn try_acquire(
        &mut self,
        addr: &thunder_core::crypto::Address,
        client: Option<ClientId>,
        amount: u64,
        now: std::time::Instant,
    ) -> Result<FaucetTicket, String> {
        self.forget_before(now);
        if self.recent.len() >= FAUCET_GLOBAL_MAX_PER_WINDOW {
            return Err("Faucet is busy, try again in a minute".to_string());
        }
        if amount > self.budget_left(now) {
            let minutes = self.paid.front().map_or(60, |(t, _)| {
                (FAUCET_BUDGET_WINDOW - now.duration_since(*t)).as_secs() / 60 + 1
            });
            return Err(format!(
                "The faucet has paid out its hourly budget: try a smaller amount, or again in {minutes} minute(s)"
            ));
        }
        if let Some(wait) = self.wait_for(addr, now) {
            let minutes = wait.as_secs() / 60 + 1;
            return Err(format!(
                "Faucet cooldown: try again in {} minute(s)",
                minutes
            ));
        }
        if let Some(at) = client.and_then(|c| self.last_client.get(&c)) {
            let minutes = (self.cooldown - now.duration_since(*at)).as_secs() / 60 + 1;
            return Err(format!(
                "Faucet cooldown: this network already received coins; try again in {minutes} minute(s)"
            ));
        }
        self.last_payout.insert(*addr, now);
        if let Some(client) = client {
            self.last_client.insert(client, now);
        }
        self.recent.push_back(now);
        self.paid.push_back((now, amount));
        Ok(FaucetTicket {
            addr: *addr,
            client,
            amount,
            at: now,
        })
    }

    /// Undo a payout reservation (e.g. when the tx was rejected).
    pub fn release(&mut self, ticket: FaucetTicket) {
        self.last_payout.remove(&ticket.addr);
        if let Some(client) = ticket.client {
            self.last_client.remove(&client);
        }
        self.recent.pop_back();
        if let Some(i) = self
            .paid
            .iter()
            .rposition(|&(t, a)| t == ticket.at && a == ticket.amount)
        {
            self.paid.remove(i);
        }
    }
}

impl RpcContext {
    pub fn new(node: std::sync::Arc<std::sync::RwLock<thunder_network::node::Node>>) -> Self {
        Self {
            node,
            faucet: std::sync::Mutex::new(FaucetLimiter::default()),
            faucet_enabled: false,
            faucet_limits: FaucetLimits::default(),
            peer_count: Arc::default(),
            trusted_proxies: Vec::new(),
        }
    }

    /// Use these faucet limits from now on; payouts so far are forgotten.
    pub fn set_faucet_limits(&mut self, limits: FaucetLimits) {
        self.faucet_limits = limits;
        self.faucet = std::sync::Mutex::new(FaucetLimiter::new(limits));
    }
}

// ── RPC Handler ────────────────────────────────────────────────────────────

/// Handles JSON-RPC method dispatch.
pub struct RpcHandler;

impl RpcHandler {
    /// Route a JSON-RPC request to the appropriate handler asynchronously.
    pub async fn handle(request: &JsonRpcRequest, ctx: Arc<RwLock<RpcContext>>) -> JsonRpcResponse {
        Self::handle_from(request, ctx, None).await
    }

    /// `handle` for a request from `client`, the network the HTTP server
    /// saw it come from (None inside the node), for limits per client.
    pub async fn handle_from(
        request: &JsonRpcRequest,
        ctx: Arc<RwLock<RpcContext>>,
        client: Option<ClientId>,
    ) -> JsonRpcResponse {
        let context = ctx.read().await;

        match request.method.as_str() {
            "thunder_chainId" => JsonRpcResponse::success(
                request.id,
                serde_json::json!({ "chain_id": context.node.read().unwrap().chain_id }),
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

                let p = node.params;
                // Whether the next block limits delegations, and from how
                // many validators on: wallets warn before a refused one.
                let next = node.upgrades().features_at(node.height() + 1);
                let cap_on = next.contains(thunder_core::upgrades::Feature::ValidatorShareCap);
                let share_cap = cap_on.then(|| {
                    let min = thunder_core::state::MIN_VALIDATORS_FOR_SHARE_CAP;
                    serde_json::json!({
                        "percent": thunder_core::state::MAX_VALIDATOR_SHARE_PERCENT,
                        "min_validators": min,
                        "applies": node.validator_set.active_count() >= min,
                    })
                });
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "chain_id": node.chain_id,
                        "network_id": format!("0x{}", hex::encode(node.network_id())),
                        "validator_share_cap": share_cap,
                        // Whether an Unstake may name an amount (the rest
                        // stays staked) in the next block.
                        "partial_unstake": next.contains(thunder_core::upgrades::Feature::PartialUnstake),
                        "params": {
                            "min_stake": p.min_stake.to_string(),
                            "epoch_rounds": p.epoch_rounds,
                            "block_subsidy": p.block_subsidy.to_string(),
                            "slash_percent": p.slash_percent,
                            "unbonding_epochs": p.unbonding_epochs,
                            "treasury": p.treasury.as_ref().map(thunder_core::crypto::address_to_hex),
                            "developer_share_percent": p.developer_share_percent,
                            "delegation_commission_percent": p.delegation_commission_percent,
                        },
                        "system_contracts": contracts_json,
                    }),
                )
            }

            "thunder_nodeStatus" => {
                let node = context.node.read().unwrap();
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "chain_id": node.chain_id,
                        "network_id": format!("0x{}", hex::encode(node.network_id())),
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
                    let (account, code_length) = {
                        let node = context.node.read().unwrap();
                        let state = node.state.read().unwrap();
                        (state.get_account(&addr), state.code(&addr).len())
                    };
                    let is_contract = account.is_contract();

                    JsonRpcResponse::success(
                        request.id,
                        serde_json::json!({
                            "address": address_str,
                            "balance": account.balance.to_string(),
                            "nonce": account.nonce,
                            "is_contract": is_contract,
                            "code_length": code_length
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
                    let code = context
                        .node
                        .read()
                        .unwrap()
                        .state
                        .read()
                        .unwrap()
                        .code(&addr);

                    if code.is_empty() {
                        JsonRpcResponse::error(request.id, -32002, "Account has no contract code")
                    } else {
                        match compile_bounded(source_code).await {
                            Ok(compiled) => match bincode::serialize(&compiled) {
                                Ok(bytecode) => JsonRpcResponse::success(
                                    request.id,
                                    serde_json::json!({ "verified": bytecode == code }),
                                ),
                                Err(_) => JsonRpcResponse::error(
                                    request.id,
                                    -32003,
                                    "Serialization failed",
                                ),
                            },
                            Err(e) => JsonRpcResponse::error(
                                request.id,
                                -32004,
                                &format!("Compilation failed: {e}"),
                            ),
                        }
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

                // Next usable nonce, including the sender's pending mempool txs,
                // and whether the chain recorded the sender's public key: then
                // its transactions may leave the key out.
                let (mut nonce, mut key_recorded) = (0, false);
                if let Ok(addr) = thunder_core::crypto::address_from_hex(address_str) {
                    let node = context.node.read().unwrap();
                    nonce = node.next_nonce(&addr);
                    key_recorded = node.state.read().unwrap().public_key(&addr).is_some();
                }

                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "address": address_str,
                        "nonce": nonce,
                        "key_recorded": key_recorded,
                    }),
                )
            }

            "thunder_gasPrice" => {
                let node = context.node.read().unwrap();
                // In nano-THDR per gas. The next block takes nothing below its
                // base fee; a full mempool takes only offers above its
                // cheapest. Paying more than needed buys only an earlier place.
                let base_fee = node.next_base_fee();
                let floor = (node.mempool.len() >= thunder_network::node::MAX_MEMPOOL_TXS)
                    .then(|| node.mempool.cheapest_last())
                    .flatten()
                    .map_or(0, |(_, price)| price.saturating_add(1));
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "gas_price": base_fee.max(floor),
                        "base_fee": base_fee,
                    }),
                )
            }

            "thunder_getMetrics" => {
                let stages: Vec<_> = metrics::ALL
                    .iter()
                    .map(|stage| {
                        serde_json::json!({
                            "name": stage.name,
                            "unit": stage.unit,
                            "count": stage.count(),
                            "micros": stage.micros(),
                        })
                    })
                    .collect();
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "uptime_micros": metrics::uptime_micros(),
                        "stages": stages,
                    }),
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

                let tx = match parse_res {
                    Ok(tx) => tx,
                    Err(e) => return JsonRpcResponse::error(request.id, -32602, e),
                };
                // Checking the signature is CPU work and the node's lock can
                // be held while a block runs: neither may hold up the async
                // threads, which also carry the peer connections.
                let node = context.node.clone();
                let id = request.id;
                tokio::task::spawn_blocking(move || {
                    let chain_id = node.read().unwrap().chain_id;
                    if tx.chain_id != chain_id {
                        return JsonRpcResponse::error(
                            id,
                            -32000,
                            &format!(
                                "Invalid Chain ID. Expected {}, got {}",
                                chain_id, tx.chain_id
                            ),
                        );
                    }

                    let hash = thunder_core::crypto::hash_to_hex(&tx.hash());
                    // The signature check is the slow part: done before
                    // the node's lock, so requests check theirs at once,
                    // and only for one the node would otherwise keep.
                    let (key, precheck) = {
                        let node = node.read().unwrap();
                        (node.recorded_key(&tx), node.precheck(&tx))
                    };
                    if let Err(e) = precheck {
                        return JsonRpcResponse::error(id, -32001, &e);
                    }
                    let since = std::time::Instant::now();
                    let checked =
                        thunder_core::transaction::VerifiedTransaction::check(tx, key.as_ref());
                    metrics::RPC_TX_CHECK.record(1, since);
                    let Some(tx) = checked else {
                        return JsonRpcResponse::error(id, -32001, "invalid transaction signature");
                    };
                    let since = std::time::Instant::now();
                    let added = node.write().unwrap().add_verified_transaction(tx);
                    metrics::RPC_TX_ADMIT.record(1, since);
                    match added {
                        Ok(_) => JsonRpcResponse::success(
                            id,
                            serde_json::json!({ "tx_hash": format!("0x{}", hash) }),
                        ),
                        Err(e) => JsonRpcResponse::error(id, -32001, &e),
                    }
                })
                .await
                .unwrap_or_else(|_| JsonRpcResponse::error(id, -32603, "Internal error"))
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
                let max = context.faucet_limits.max_amount;
                let requested_amount = match faucet_amount(request.params.get("amount"), max) {
                    Ok(n) if (1..=max).contains(&n) => n,
                    _ => {
                        return JsonRpcResponse::error(
                            request.id,
                            -32602,
                            &format!(
                                "Faucet amount must be between 0.000000001 and {} THDR ({} nano-THDR)",
                                thdr(max),
                                max
                            ),
                        );
                    }
                };
                match thunder_core::crypto::address_from_hex(recipient_hex) {
                    Ok(to_addr) => {
                        let ticket = match context.faucet.lock().unwrap().try_acquire(
                            &to_addr,
                            client,
                            requested_amount,
                            std::time::Instant::now(),
                        ) {
                            Ok(ticket) => ticket,
                            Err(e) => return JsonRpcResponse::error(request.id, -32005, &e),
                        };

                        let mut n = context.node.write().unwrap();
                        let faucet_addr = n.key_pair.address();
                        let nonce = n.next_nonce(&faucet_addr);
                        // Gas price is fixed: the requester must not choose how
                        // much of the faucet's balance is spent on fees.
                        // Signed for the chain the node is on, which is the one it accepts.
                        let mut tx = thunder_core::transaction::Transaction::new_transfer(
                            n.chain_id,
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
                                serde_json::json!({ "tx_hash": format!("0x{}", hash), "amount": requested_amount.to_string() }),
                            ),
                            Err(e) => {
                                context.faucet.lock().unwrap().release(ticket);
                                JsonRpcResponse::error(request.id, -32001, &e)
                            }
                        }
                    }
                    Err(_) => JsonRpcResponse::error(request.id, -32602, "Invalid Address Format"),
                }
            }

            // What the faucet allows, so a page can offer exactly that; with an
            // address, also how long that address still has to wait.
            "thunder_faucetInfo" => {
                if !context.faucet_enabled {
                    return JsonRpcResponse::success(
                        request.id,
                        serde_json::json!({ "enabled": false }),
                    );
                }
                let wait = match request.params.get("address").and_then(|v| v.as_str()) {
                    None => None,
                    Some(hex) => match thunder_core::crypto::address_from_hex(hex) {
                        Ok(addr) => context
                            .faucet
                            .lock()
                            .unwrap()
                            .wait_for(&addr, std::time::Instant::now()),
                        Err(_) => {
                            return JsonRpcResponse::error(
                                request.id,
                                -32602,
                                "Invalid Address Format",
                            )
                        }
                    },
                };
                let node = context.node.read().unwrap();
                let address = node.key_pair.address();
                let balance = node.state.read().unwrap().get_balance(&address);
                let limits = context.faucet_limits;
                let budget_left = context
                    .faucet
                    .lock()
                    .unwrap()
                    .budget_left(std::time::Instant::now());
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "enabled": true,
                        "max_amount": limits.max_amount.to_string(),
                        "cooldown_secs": limits.cooldown.as_secs(),
                        "hourly_budget": limits.hourly_budget.to_string(),
                        "budget_left": budget_left.to_string(),
                        "address": thunder_core::crypto::address_to_hex(&address),
                        "balance": balance.to_string(),
                        "wait_secs": wait.map(|w| w.as_secs() + u64::from(w.subsec_nanos() > 0)),
                    }),
                )
            }

            // One address's waiting transactions, in nonce order, with their
            // data: what a wallet needs to sign a replacement that pays more
            // (same nonce, a higher gas price).
            "thunder_getPendingTransactions" => {
                let Some(address) = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .and_then(|hex| thunder_core::crypto::address_from_hex(hex).ok())
                else {
                    return JsonRpcResponse::error(request.id, -32602, "invalid address");
                };
                let pending: Vec<thunder_core::transaction::Transaction> = {
                    let node = context.node.read().unwrap();
                    let first = node.state.read().unwrap().get_account(&address).nonce;
                    (first..)
                        .map_while(|nonce| node.mempool.get_by_nonce(&address, nonce))
                        .map(|(_, tx)| tx.clone())
                        .collect()
                };
                let transactions: Vec<serde_json::Value> = pending
                    .iter()
                    .map(|tx| {
                        let mut json = tx_json(tx, None, None);
                        json["data"] = serde_json::json!(format!("0x{}", hex::encode(&tx.data)));
                        json
                    })
                    .collect();
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "transactions": transactions,
                        "replace_bump_percent": thunder_network::node::REPLACE_PRICE_BUMP_PERCENT,
                    }),
                )
            }

            // A page of the waiting transactions, oldest first: the whole
            // mempool (up to 10,000) made a response of megabytes.
            "thunder_getMempool" => {
                let number = |name: &str| {
                    request
                        .params
                        .get(name)
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize)
                };
                let limit = number("limit")
                    .unwrap_or(DEFAULT_MEMPOOL_PAGE)
                    .min(MAX_MEMPOOL_PAGE);
                let offset = number("offset").unwrap_or(0);
                // Copies under the lock; JSON is made after it is released.
                let (page, total) = {
                    let node = context.node.read().unwrap();
                    let page: Vec<thunder_core::transaction::Transaction> = node
                        .mempool
                        .iter()
                        .skip(offset)
                        .take(limit)
                        .cloned()
                        .collect();
                    (page, node.mempool.len())
                };
                let pending: Vec<serde_json::Value> =
                    page.iter().map(|tx| tx_json(tx, None, None)).collect();
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "mempool": pending,
                        "total": total,
                        "offset": offset,
                        "limit": limit,
                    }),
                )
            }

            "thunder_getBlock" => {
                let Some(height) = request.params.get("height").and_then(|v| v.as_u64()) else {
                    return JsonRpcResponse::error(
                        request.id,
                        -32602,
                        "\"height\" must be a number",
                    );
                };
                // Only what tells where the block is, under the node's lock:
                // reading and listing thousands of transactions there held
                // up consensus for milliseconds at every poll.
                let (latest, storage) = {
                    let node = context.node.read().unwrap();
                    if height > node.height() {
                        return JsonRpcResponse::error(request.id, -32602, "block not found");
                    }
                    let latest = (height == node.height()).then(|| node.latest_block().clone());
                    let storage = node.state.read().unwrap().shared_storage();
                    (latest, storage)
                };
                let id = request.id;
                tokio::task::spawn_blocking(move || {
                    let Some(block) =
                        latest.or_else(|| thunder_network::node::stored_block(&storage, height))
                    else {
                        return JsonRpcResponse::error(id, -32602, "block not found");
                    };
                    let header = &block.header;
                    let txs: Vec<serde_json::Value> = block
                        .transactions
                        .iter()
                        .map(|tx| {
                            let outcome =
                                thunder_network::node::stored_outcome(&storage, &tx.hash());
                            tx_json(tx, Some(header), outcome.as_ref())
                        })
                        .collect();
                    JsonRpcResponse::success(
                        id,
                        serde_json::json!({
                            "height": header.height,
                            "hash": hash_hex(&block.hash()),
                            "prev_hash": hash_hex(&header.prev_hash),
                            "state_root": hash_hex(&header.state_root),
                            "timestamp": header.timestamp,
                            "epoch": header.epoch,
                            "round": header.round,
                            "validator": thunder_core::crypto::address_to_hex(&header.validator),
                            "transactions": txs,
                            "txn_count": block.transactions.len(),
                            "gas_used": header.gas_used,
                            "gas_limit": thunder_network::node::BLOCK_GAS_LIMIT,
                            "tx_bytes": header.tx_bytes,
                            "base_fee": header.base_fee,
                            "next_base_fee": thunder_core::fees::next_base_fee(header),
                            "reward": header.reward.to_string(),
                            "signatures": block.certificate.len(),
                            "evidence": block.evidence.len(),
                            "size": thunder_core::codec::encode(&block).len(),
                        }),
                    )
                })
                .await
                .unwrap_or_else(|_| JsonRpcResponse::error(id, -32603, "Internal error"))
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
                if let Some((tx, header)) = node.find_transaction(&hash) {
                    let outcome = node.transaction_outcome(&hash);
                    return JsonRpcResponse::success(
                        request.id,
                        tx_json(&tx, Some(&header), outcome.as_ref()),
                    );
                }
                match node.mempool.get(&hash) {
                    Some(tx) => JsonRpcResponse::success(request.id, tx_json(tx, None, None)),
                    None => JsonRpcResponse::error(request.id, -32602, "transaction not found"),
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

                let node = context.node.read().unwrap();
                let txs: Vec<serde_json::Value> = node
                    .transactions_of(&address, limit)
                    .iter()
                    .map(|(tx, header)| {
                        let outcome = node.transaction_outcome(&tx.hash());
                        tx_json(tx, Some(header), outcome.as_ref())
                    })
                    .collect();
                JsonRpcResponse::success(request.id, serde_json::json!({ "transactions": txs }))
            }

            "thunder_getValidators" => {
                let node = context.node.read().unwrap();
                let committee = node.consensus.committee();
                let state = node.state.read().unwrap();
                let vals: Vec<serde_json::Value> = node
                    .validator_set
                    .active_validators()
                    .into_iter()
                    .map(|val| {
                        let pool = state.delegation_pool(&val.address);
                        serde_json::json!({
                            "address": thunder_core::crypto::address_to_hex(&val.address),
                            "public_key": format!("0x{}", hex::encode(&val.public_key)),
                            // Its own and its delegators' coins: its vote.
                            "stake": val.stake.to_string(),
                            "delegated": pool.amount.to_string(),
                            "is_active": true,
                            // Votes in the current epoch.
                            "in_committee": committee.get(&val.address).is_some(),
                        })
                    })
                    .collect();
                let slashed: Vec<String> = node
                    .tombstoned
                    .iter()
                    .map(thunder_core::crypto::address_to_hex)
                    .collect();
                // Unstaked coins still slashable, and when each is paid out.
                let unbonding: Vec<serde_json::Value> = node
                    .unbonding
                    .iter()
                    .map(|u| {
                        serde_json::json!({
                            "address": thunder_core::crypto::address_to_hex(&u.address),
                            "amount": u.amount().to_string(),
                            "delegated_to": u.delegated_to.as_ref().map(thunder_core::crypto::address_to_hex),
                            "release_epoch": u.release_epoch,
                        })
                    })
                    .collect();
                drop(state);
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        "validators": vals,
                        "epoch": node.consensus.epoch,
                        "slashed": slashed,
                        "unbonding": unbonding,
                    }),
                )
            }

            // Events of a block range, oldest first, filtered by contract
            // and topics (position by position; null matches anything).
            "thunder_getLogs" => {
                let filter = match LogFilter::from_params(&request.params) {
                    Ok(filter) => filter,
                    Err(e) => return JsonRpcResponse::error(request.id, -32602, &e),
                };
                let block_param = |name: &str| request.params.get(name).and_then(|v| v.as_u64());
                let (latest, storage, height) = {
                    let node = context.node.read().unwrap();
                    let storage = node.state.read().unwrap().shared_storage();
                    (node.latest_block().clone(), storage, node.height())
                };
                // The range asked for is checked, then cut at the latest block.
                let to = block_param("to_block").unwrap_or(height);
                let from = block_param("from_block")
                    .unwrap_or_else(|| to.saturating_sub(MAX_LOG_BLOCK_RANGE - 1));
                if from > to {
                    return JsonRpcResponse::error(
                        request.id,
                        -32602,
                        "\"from_block\" is above \"to_block\"",
                    );
                }
                if to - from >= MAX_LOG_BLOCK_RANGE {
                    return JsonRpcResponse::error(
                        request.id,
                        -32602,
                        &format!("ask for at most {MAX_LOG_BLOCK_RANGE} blocks at a time"),
                    );
                }
                let to = to.min(height);
                let id = request.id;
                tokio::task::spawn_blocking(move || {
                    let mut logs = Vec::new();
                    for h in from..=to {
                        let block = if h == latest.header.height {
                            Some(latest.clone())
                        } else {
                            thunder_network::node::stored_block(&storage, h)
                        };
                        let Some(block) = block else { continue };
                        for tx in block.transactions.iter().filter(|tx| !tx.kind.is_system()) {
                            let hash = tx.hash();
                            let Some(outcome) = thunder_network::node::stored_outcome(&storage, &hash)
                            else {
                                continue;
                            };
                            for (index, log) in outcome.logs.iter().enumerate() {
                                if !filter.matches(log) {
                                    continue;
                                }
                                if logs.len() == MAX_LOGS_RETURNED {
                                    return JsonRpcResponse::error(
                                        id,
                                        -32602,
                                        &format!(
                                            "more than {MAX_LOGS_RETURNED} events: ask for fewer blocks"
                                        ),
                                    );
                                }
                                let mut entry = log_json(log);
                                entry["block_height"] = h.into();
                                entry["tx_hash"] = hash_hex(&hash).into();
                                entry["log_index"] = index.into();
                                logs.push(entry);
                            }
                        }
                    }
                    JsonRpcResponse::success(
                        id,
                        serde_json::json!({ "from_block": from, "to_block": to, "logs": logs }),
                    )
                })
                .await
                .unwrap_or_else(|_| JsonRpcResponse::error(id, -32603, "internal error"))
            }

            // Whom an account delegates to, and what its shares are worth.
            "thunder_getDelegation" => {
                let Some(address) = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .and_then(|s| thunder_core::crypto::address_from_hex(s).ok())
                else {
                    return JsonRpcResponse::error(request.id, -32602, "invalid address");
                };
                let node = context.node.read().unwrap();
                let state = node.state.read().unwrap();
                let delegation = state.delegation_of(&address).map(|d| {
                    let pool = state.delegation_pool(&d.validator);
                    serde_json::json!({
                        "validator": thunder_core::crypto::address_to_hex(&d.validator),
                        "amount": pool.value_of(d.shares).to_string(),
                        "shares": d.shares.to_string(),
                    })
                });
                let pool = state.delegation_pool(&address);
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({
                        // What this account delegates, if anything.
                        "delegation": delegation,
                        // What is delegated to it, as a validator.
                        "delegated_to_it": pool.amount.to_string(),
                        "accepts_delegations": !pool.closed && state.own_stake(&address) > 0,
                        "commission_percent": node.params.delegation_commission_percent,
                    }),
                )
            }

            "thunder_getCode" => {
                let address_str = request
                    .params
                    .get("address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let Ok(address) = thunder_core::crypto::address_from_hex(address_str) else {
                    return JsonRpcResponse::error(request.id, -32602, "invalid address");
                };
                let code = context
                    .node
                    .read()
                    .unwrap()
                    .state
                    .read()
                    .unwrap()
                    .code(&address);
                JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({ "address": address_str, "code": format!("0x{}", hex::encode(code)) }),
                )
            }

            "thunder_compileContract" => {
                let source = request
                    .params
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                match compile_bounded(source).await {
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

                let args = match request.params.get("args") {
                    None => Vec::new(),
                    Some(serde_json::Value::Array(values)) => {
                        match values.iter().map(parse_word).collect::<Option<Vec<_>>>() {
                            Some(args) if args.len() <= thunder_vm::abi::MAX_CALL_ARGS => args,
                            _ => {
                                return JsonRpcResponse::error(
                                    request.id,
                                    -32602,
                                    "'args' must be numbers or decimal / 0x-hex strings \
                                     of at most 256 bits",
                                )
                            }
                        }
                    }
                    Some(_) => {
                        return JsonRpcResponse::error(
                            request.id,
                            -32602,
                            "'args' must be an array",
                        )
                    }
                };

                // Read finalised state from the database: no node lock is
                // held while the contract runs.
                let (storage, height, timestamp) = {
                    let node = context.node.read().unwrap();
                    let storage = node.state.read().unwrap().shared_storage();
                    let header = &node.latest_block().header;
                    (storage, header.height, header.timestamp)
                };

                let outcome = tokio::task::spawn_blocking(move || {
                    let host = thunder_core::state::CommittedHost(storage);
                    let code = host.code(&to_addr);
                    if code.is_empty() {
                        return Err("Address is not a contract".to_string());
                    }
                    let compiled: thunder_lang::compiler::CompiledContract =
                        bincode::deserialize(&code)
                            .map_err(|_| "Failed to deserialize contract code".to_string())?;
                    let start_pc = *compiled
                        .function_table
                        .get(&function)
                        .ok_or_else(|| format!("Function '{}' not found", function))?;
                    let params = compiled
                        .function_params
                        .get(&function)
                        .copied()
                        .unwrap_or(0);
                    if args.len() != params {
                        return Err(format!(
                            "Function '{function}' takes {params} arguments, not {}",
                            args.len()
                        ));
                    }
                    let ctx = thunder_vm::vm::ExecutionContext {
                        caller: [0u8; 32],
                        contract_address: to_addr,
                        value: 0,
                        timestamp,
                        block_height: height,
                    };
                    let mut vm = thunder_vm::vm::ThunderVm::new(
                        compiled.instructions.as_slice(),
                        ctx,
                        VIEW_CALL_GAS,
                        1,
                        std::collections::BTreeMap::new(),
                    )
                    .with_host(&host);
                    vm.set_contract_balance(thunder_vm::Host::balance(&host, &to_addr));
                    vm.set_pc(start_pc);
                    vm.set_args(&args);
                    vm.execute().map_err(|e| format!("VM Error: {}", e))
                })
                .await;

                match outcome {
                    Ok(Ok(res)) => JsonRpcResponse::success(
                        request.id,
                        serde_json::json!({
                            // 256-bit words: decimal, like amounts, and as
                            // 32 hex bytes for hashes and addresses.
                            "return_value": res.return_value.map(|v| v.to_string()),
                            "return_hex": res.return_value.map(|v| hex::encode(thunder_vm::word_bytes(v))),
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

/// A call argument: a JSON number, or a decimal or 0x-hex string.
fn parse_word(value: &serde_json::Value) -> Option<thunder_vm::Word> {
    match value {
        serde_json::Value::Number(n) => n.as_u64().map(thunder_vm::Word::from),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

// ── HTTP API Server (axum) ─────────────────────────────────────────────────

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::FutureExt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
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
    counters: Arc<Counters>,
}

/// Request counts for /metrics.
#[derive(Default)]
struct Counters {
    requests: AtomicU64,
    /// Requests that hit a bug or a node stopped by one.
    internal_errors: AtomicU64,
}

/// One JSON-RPC call: the body is parsed here, so a malformed request gets a
/// JSON-RPC error instead of a plain-text HTTP rejection.
async fn rpc_endpoint(
    State(state): State<ServerState>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<SocketAddr>>>,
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
    state.counters.requests.fetch_add(1, Ordering::Relaxed);
    // A panic here (a bug, or node state left unusable by an earlier panic)
    // becomes an error the caller can read, not a dropped connection.
    let id = request.id;
    let client = match peer {
        Some(axum::Extension(axum::extract::ConnectInfo(addr))) => {
            let forwarded = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok());
            let trusted = state.ctx.read().await.trusted_proxies.clone();
            Some(ClientId::of(client_ip(addr.ip(), forwarded, &trusted)))
        }
        None => None,
    };
    match std::panic::AssertUnwindSafe(RpcHandler::handle_from(&request, state.ctx, client))
        .catch_unwind()
        .await
    {
        Ok(response) => Json(response).into_response(),
        Err(_) => {
            state
                .counters
                .internal_errors
                .fetch_add(1, Ordering::Relaxed);
            tracing::error!("JSON-RPC {} failed with an internal error", request.method);
            let res = JsonRpcResponse::error(
                id,
                -32603,
                "internal error: the node cannot answer; check its log",
            );
            (StatusCode::INTERNAL_SERVER_ERROR, Json(res)).into_response()
        }
    }
}

/// What a load balancer or monitor needs: 200 while the node works, 503 once
/// its state is unusable (a panic left a lock poisoned).
async fn health_endpoint(State(state): State<ServerState>) -> Response {
    let ctx = state.ctx.read().await;
    let snapshot = node_snapshot(&ctx);
    match snapshot {
        Some(s) => Json(serde_json::json!({
            "ok": true,
            "height": s.height,
            "epoch": s.epoch,
            "round": s.round,
            "peers": s.peers,
            "is_validator": s.is_validator,
            "last_block_time": s.last_block_time,
            "upgrades": {
                "active": s.active_upgrades,
                "next": s.next_upgrade.map(|(name, height)| {
                    serde_json::json!({ "name": name, "height": height })
                }),
            },
        }))
        .into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "ok": false, "error": "node state is unusable after an internal error" })),
        )
            .into_response(),
    }
}

/// The node's numbers in the Prometheus text format.
async fn metrics_endpoint(State(state): State<ServerState>) -> Response {
    let ctx = state.ctx.read().await;
    let mut out = String::new();
    let mut metric = |name: &str, kind: &str, help: &str, value: u64| {
        out.push_str(&format!(
            "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}\n"
        ));
    };
    let up = node_snapshot(&ctx);
    metric(
        "thunder_up",
        "gauge",
        "1 while the node state is usable.",
        up.is_some() as u64,
    );
    if let Some(s) = up {
        metric(
            "thunder_block_height",
            "gauge",
            "Height of the newest final block.",
            s.height,
        );
        metric(
            "thunder_last_block_timestamp_seconds",
            "gauge",
            "Unix time of the newest final block.",
            s.last_block_time,
        );
        metric("thunder_epoch", "gauge", "Current epoch.", s.epoch);
        metric(
            "thunder_round",
            "gauge",
            "Last decided round of the epoch.",
            s.round,
        );
        metric("thunder_peers", "gauge", "Connected peers.", s.peers);
        metric(
            "thunder_mempool_transactions",
            "gauge",
            "Transactions waiting for a block.",
            s.mempool,
        );
        metric(
            "thunder_committee_size",
            "gauge",
            "Validators voting this epoch.",
            s.committee,
        );
        metric(
            "thunder_is_validator",
            "gauge",
            "1 if this node votes this epoch.",
            s.is_validator as u64,
        );
        metric(
            "thunder_unbonding_entries",
            "gauge",
            "Unstakes waiting to be paid out.",
            s.unbonding,
        );
        metric(
            "thunder_slashed_validators",
            "gauge",
            "Validators punished for equivocation.",
            s.slashed,
        );
        metric(
            "thunder_upgrades_active",
            "gauge",
            "Network upgrades on for the next block.",
            s.active_upgrades.len() as u64,
        );
        metric(
            "thunder_upgrade_next_height",
            "gauge",
            "Height at which the next scheduled upgrade switches on; 0 if none.",
            s.next_upgrade.map_or(0, |(_, height)| height),
        );
        metric(
            "thunder_peers_upgrade_mismatch",
            "gauge",
            "Peers that schedule an upcoming upgrade at another height.",
            thunder_network::metrics::PEERS_UPGRADE_MISMATCH.load(Ordering::Relaxed),
        );
    }
    metric(
        "thunder_rpc_requests_total",
        "counter",
        "JSON-RPC requests handled.",
        state.counters.requests.load(Ordering::Relaxed),
    );
    metric(
        "thunder_rpc_internal_errors_total",
        "counter",
        "JSON-RPC requests that failed with an internal error.",
        state.counters.internal_errors.load(Ordering::Relaxed),
    );
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], out).into_response()
}

struct NodeSnapshot {
    height: u64,
    last_block_time: u64,
    epoch: u64,
    round: u64,
    peers: u64,
    mempool: u64,
    committee: u64,
    is_validator: bool,
    unbonding: u64,
    slashed: u64,
    /// Network upgrades on for the next block.
    active_upgrades: Vec<String>,
    /// The next upgrade to switch on, and its height.
    next_upgrade: Option<(String, u64)>,
}

/// The numbers health and metrics report; `None` if the node lock is poisoned.
fn node_snapshot(ctx: &RpcContext) -> Option<NodeSnapshot> {
    let node = ctx.node.read().ok()?;
    Some(NodeSnapshot {
        height: node.height(),
        last_block_time: node.latest_block().header.timestamp,
        epoch: node.consensus.epoch,
        round: node.consensus.last_decided_round(),
        peers: ctx.peer_count.load(Ordering::Relaxed) as u64,
        mempool: node.mempool.len() as u64,
        committee: node.consensus.committee().count() as u64,
        is_validator: node.is_validator(),
        unbonding: node.unbonding.len() as u64,
        slashed: node.tombstoned.len() as u64,
        active_upgrades: node
            .upgrades()
            .entries()
            .filter(|&(_, from)| from <= node.height() + 1)
            .map(|(name, _)| name.to_string())
            .collect(),
        next_upgrade: node
            .upgrades()
            .next_after(node.height() + 1)
            .map(|(name, height)| (name.to_string(), height)),
    })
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
        .route("/health", get(health_endpoint))
        .route("/metrics", get(metrics_endpoint))
        .with_state(ServerState {
            ctx: context,
            slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            counters: Arc::default(),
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
    shared_node: Arc<std::sync::RwLock<thunder_network::node::Node>>,
    options: RpcOptions,
) -> std::io::Result<()> {
    let mut context = RpcContext::new(shared_node);
    context.faucet_enabled = options.faucet;
    context.set_faucet_limits(options.faucet_limits);
    context.trusted_proxies = options.trusted_proxies.clone();
    context.peer_count = options.peer_count.clone();
    let context = Arc::new(RwLock::new(context));
    let cors = cors_layer(&options.cors_origins)?;
    if options.faucet {
        tracing::warn!(
            "Faucet enabled: anyone who reaches the RPC can request this node's coins (up to {} THDR, every {} min per address and per client, at most {} THDR an hour in all)",
            thdr(options.faucet_limits.max_amount),
            options.faucet_limits.cooldown.as_secs() / 60,
            thdr(options.faucet_limits.hourly_budget)
        );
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
    axum::serve(
        listener,
        router(context, cors).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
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
        let mut ctx = RpcContext::new(node);
        ctx.faucet_enabled = true;
        Arc::new(RwLock::new(ctx))
    }

    #[tokio::test]
    async fn test_chain_id() {
        let req = make_request("thunder_chainId", serde_json::json!({}));
        let res = RpcHandler::handle(&req, get_ctx().await).await;
        assert_eq!(
            res.result.unwrap()["chain_id"],
            thunder_network::genesis::DEFAULT_CHAIN_ID
        );
    }

    #[tokio::test]
    async fn test_system_info_tells_the_network_and_its_rules() {
        let ctx = get_ctx().await;
        let (network_id, params) = {
            let c = ctx.read().await;
            let node = c.node.read().unwrap();
            (format!("0x{}", hex::encode(node.network_id())), node.params)
        };
        let req = make_request("thunder_getSystemInfo", serde_json::json!({}));
        let info = RpcHandler::handle(&req, ctx.clone()).await.result.unwrap();
        assert_eq!(info["network_id"], network_id);
        assert_eq!(info["chain_id"], thunder_network::genesis::DEFAULT_CHAIN_ID);
        assert_eq!(info["params"]["min_stake"], params.min_stake.to_string());
        assert_eq!(info["params"]["epoch_rounds"], params.epoch_rounds);
        assert!(info["system_contracts"]["StakingPool"].is_string());
        // A new network has the share cap on; one validator is too few for it.
        let cap = &info["validator_share_cap"];
        assert_eq!(
            cap["percent"],
            thunder_core::state::MAX_VALIDATOR_SHARE_PERCENT
        );
        assert_eq!(cap["min_validators"], 4);
        assert_eq!(cap["applies"], false);

        let req = make_request("thunder_nodeStatus", serde_json::json!({}));
        let status = RpcHandler::handle(&req, ctx).await.result.unwrap();
        assert_eq!(status["network_id"], network_id);
    }

    #[tokio::test]
    async fn test_pending_transactions_come_with_what_a_replacement_needs() {
        use thunder_core::crypto::KeyPair;
        let ctx = get_ctx().await;
        let user = KeyPair::generate();
        let sent = {
            let c = ctx.read().await;
            let mut node = c.node.write().unwrap();
            node.state.write().unwrap().set_account(
                &user.address(),
                thunder_core::state::Account::with_balance(10_000_000),
            );
            let chain_id = node.chain_id;
            let mut sent = Vec::new();
            for nonce in 0..2 {
                let mut tx = thunder_core::transaction::Transaction::new_call(
                    chain_id,
                    nonce,
                    user.address(),
                    [7; 32],
                    0,
                    vec![0xab, nonce as u8],
                    50_000,
                    5,
                );
                tx.sign(&user);
                node.add_transaction(tx.clone()).unwrap();
                sent.push(tx);
            }
            sent
        };
        let address = thunder_core::crypto::address_to_hex(&user.address());
        let req = make_request(
            "thunder_getPendingTransactions",
            serde_json::json!({ "address": address }),
        );
        let res = RpcHandler::handle(&req, ctx.clone()).await.result.unwrap();
        let txs = res["transactions"].as_array().unwrap();
        assert_eq!(txs.len(), 2);
        for (json, tx) in txs.iter().zip(&sent) {
            assert_eq!(json["nonce"], tx.nonce);
            assert_eq!(json["gas_price"], 5);
            assert_eq!(json["data"], format!("0x{}", hex::encode(&tx.data)));
            assert_eq!(json["status"], "pending");
        }
        assert_eq!(res["replace_bump_percent"], 10);
        // Taken out again: the shared node must not keep making blocks for it.
        {
            let c = ctx.read().await;
            let mut node = c.node.write().unwrap();
            for tx in &sent {
                node.mempool.remove(&tx.hash());
            }
        }
        let bad = make_request(
            "thunder_getPendingTransactions",
            serde_json::json!({ "address": "0x12" }),
        );
        assert_eq!(
            RpcHandler::handle(&bad, ctx).await.error.unwrap().code,
            -32602
        );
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
        let source = "contract V { fn one() -> u64 { return 1; } fn two() -> u64 { return 2; } \
            fn big() -> u256 { return 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF; } \
            fn sub2(a: u256, b: u256) -> u256 { return a - b; } }";
        let code = bincode::serialize(&thunder_lang::compile_source(source).unwrap()).unwrap();
        let addr = [5u8; 32];
        {
            let c = ctx.read().await;
            let node = c.node.read().unwrap();
            let mut state = node.state.write().unwrap();
            state.set_code(&addr, code);
            state.commit();
        }
        let with_args = |args: serde_json::Value| {
            make_request(
                "thunder_call",
                serde_json::json!({ "to": thunder_core::crypto::address_to_hex(&addr), "function": "sub2", "args": args }),
            )
        };
        let res = RpcHandler::handle(&with_args(serde_json::json!([9, "0x4"])), ctx.clone()).await;
        assert_eq!(res.result.unwrap()["return_value"], "5");
        for wrong in [
            serde_json::json!([9]),
            serde_json::json!(["x", 1]),
            serde_json::json!(7),
        ] {
            let res = RpcHandler::handle(&with_args(wrong.clone()), ctx.clone()).await;
            assert!(res.error.is_some(), "{wrong}");
        }
        let call = |function: &str| {
            make_request(
                "thunder_call",
                serde_json::json!({ "to": thunder_core::crypto::address_to_hex(&addr), "function": function }),
            )
        };
        let res = RpcHandler::handle(&call("two"), ctx.clone()).await;
        assert_eq!(res.result.unwrap()["return_value"], "2");
        let res = RpcHandler::handle(&call("big"), ctx.clone())
            .await
            .result
            .unwrap();
        assert_eq!(
            res["return_value"],
            "115792089237316195423570985008687907853269984665640564039457584007913129639935"
        );
        assert_eq!(res["return_hex"], "ff".repeat(32));
        assert!(RpcHandler::handle(&call("init"), ctx.clone())
            .await
            .error
            .is_some());
        assert!(RpcHandler::handle(&call("nope"), ctx).await.error.is_some());
    }

    #[tokio::test]
    async fn test_the_mempool_is_read_a_page_at_a_time() {
        use thunder_core::crypto::KeyPair;
        use thunder_core::transaction::Transaction;
        let ctx = get_ctx().await;
        let user = KeyPair::generate();
        let hashes: Vec<String> = {
            let c = ctx.read().await;
            let mut node = c.node.write().unwrap();
            node.state.write().unwrap().set_account(
                &user.address(),
                thunder_core::state::Account::with_balance(10_000_000_000),
            );
            (0..5)
                .map(|nonce| {
                    let mut tx = Transaction::new_transfer(
                        node.chain_id,
                        nonce,
                        user.address(),
                        [7; 32],
                        1,
                        21_000,
                        1,
                    );
                    tx.sign(&user);
                    node.add_transaction(tx.clone()).unwrap();
                    hash_hex(&tx.hash())
                })
                .collect()
        };
        let page = |params: serde_json::Value| {
            let ctx = ctx.clone();
            async move {
                let req = make_request("thunder_getMempool", params);
                RpcHandler::handle(&req, ctx).await.result.unwrap()
            }
        };
        let hashes_of = |res: &serde_json::Value| -> Vec<String> {
            res["mempool"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tx| tx["hash"].as_str().unwrap().to_string())
                .collect()
        };
        let all = page(serde_json::json!({})).await;
        assert_eq!(all["total"], 5);
        assert_eq!(hashes_of(&all), hashes, "oldest first");
        let middle = page(serde_json::json!({ "offset": 1, "limit": 2 })).await;
        assert_eq!(hashes_of(&middle), hashes[1..3]);
        assert_eq!(middle["total"], 5);
        let capped = page(serde_json::json!({ "limit": 1_000_000 })).await;
        assert_eq!(capped["limit"], MAX_MEMPOOL_PAGE);
    }

    #[tokio::test]
    async fn test_compiling_is_bounded() {
        let ctx = get_ctx().await;
        let compile = |source: String| {
            let ctx = ctx.clone();
            async move {
                let req = make_request(
                    "thunder_compileContract",
                    serde_json::json!({ "source": source }),
                );
                RpcHandler::handle(&req, ctx).await
            }
        };
        let ok = compile("contract C { fn f() -> u256 { return 1; } }".into()).await;
        assert!(ok.result.is_some(), "{:?}", ok.error);
        let huge = compile(format!("contract C {{ {} }}", " ".repeat(MAX_SOURCE_BYTES))).await;
        assert!(huge.error.unwrap().message.contains("at most"));

        // Every permit taken: the next request is refused, not queued.
        let _held = COMPILES
            .acquire_many(MAX_CONCURRENT_COMPILES as u32)
            .await
            .unwrap();
        let busy = compile("contract C { }".into()).await;
        assert!(busy.error.unwrap().message.contains("busy"));
    }

    #[tokio::test]
    async fn test_contract_events_can_be_read_back() {
        use thunder_core::crypto::KeyPair;
        use thunder_core::transaction::Transaction;
        use thunder_vm::abi::{encode_call, event_topic};
        let ctx = get_ctx().await;
        let user = KeyPair::generate();
        let contract = [6u8; 32];
        let compiled =
            thunder_lang::compile_source("contract E { fn ping(x: u256) { emit Pinged(x, 5); } }")
                .unwrap();
        let tx = {
            let c = ctx.read().await;
            let mut node = c.node.write().unwrap();
            {
                let mut state = node.state.write().unwrap();
                state.set_account(
                    &user.address(),
                    thunder_core::state::Account::with_balance(10_000_000_000),
                );
                state.set_code(&contract, bincode::serialize(&compiled).unwrap());
            }
            let data = encode_call("ping", &[thunder_vm::Word::from(3)]);
            let mut tx = Transaction::new_call(
                node.chain_id,
                0,
                user.address(),
                contract,
                0,
                data,
                200_000,
                1,
            );
            tx.sign(&user);
            node.add_transaction(tx.clone()).unwrap();
            for _ in 0..20 {
                if !node.needs_event() {
                    break;
                }
                node.create_event().unwrap();
                node.process_consensus();
            }
            tx
        };
        let ask = |method: &str, params: serde_json::Value| {
            let ctx = ctx.clone();
            let req = make_request(method, params);
            async move { RpcHandler::handle(&req, ctx).await }
        };
        let word = |v: thunder_vm::Word| format!("0x{}", hex::encode(thunder_vm::word_bytes(v)));
        let pinged = word(event_topic("Pinged"));

        let found = ask(
            "thunder_getTransactionByHash",
            serde_json::json!({ "hash": hash_hex(&tx.hash()) }),
        )
        .await
        .result
        .unwrap();
        assert_eq!(found["status"], "success", "{found}");
        let expected = serde_json::json!({
            "address": thunder_core::crypto::address_to_hex(&contract),
            "topics": [pinged, word(thunder_vm::Word::from(3))],
            "data": word(thunder_vm::Word::from(5)),
        });
        assert_eq!(found["logs"], serde_json::json!([expected]));

        let address = thunder_core::crypto::address_to_hex(&contract);
        let logs = ask(
            "thunder_getLogs",
            serde_json::json!({ "address": address, "topics": [pinged.clone()] }),
        )
        .await
        .result
        .unwrap();
        let logs = logs["logs"].as_array().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0]["tx_hash"], hash_hex(&tx.hash()));
        assert_eq!(logs[0]["log_index"], 0);
        assert_eq!(logs[0]["data"], expected["data"]);

        // Another topic, any first topic but a wrong second, another contract.
        for params in [
            serde_json::json!({ "topics": ["0x01"] }),
            serde_json::json!({ "topics": [null, 4] }),
            serde_json::json!({ "address": thunder_core::crypto::address_to_hex(&[7u8; 32]) }),
        ] {
            let res = ask("thunder_getLogs", params.clone()).await.result.unwrap();
            assert!(res["logs"].as_array().unwrap().is_empty(), "{params}");
        }
        let res = ask(
            "thunder_getLogs",
            serde_json::json!({ "topics": [null, [3, 4]] }),
        )
        .await
        .result
        .unwrap();
        assert_eq!(
            res["logs"].as_array().unwrap().len(),
            1,
            "one of several topics"
        );

        let too_wide = ask(
            "thunder_getLogs",
            serde_json::json!({ "from_block": 0, "to_block": MAX_LOG_BLOCK_RANGE }),
        )
        .await;
        assert!(too_wide.error.unwrap().message.contains("at most"));
    }

    #[test]
    fn test_a_delegation_names_its_validator() {
        use thunder_core::transaction::Transaction;
        let validator = [0x42; 32];
        let delegate = Transaction::new_delegate(100, 0, [1; 32], [2; 32], validator, 5, 50_000, 1);
        let json = tx_json(&delegate, None, None);
        assert_eq!(json["kind"], "Stake");
        assert_eq!(
            json["delegate_to"],
            thunder_core::crypto::address_to_hex(&validator)
        );
        // A validator's own stake delegates to nobody.
        let own = Transaction::new_stake(100, 0, [1; 32], [2; 32], 5, 0, 50_000, 1);
        assert!(tx_json(&own, None, None)["delegate_to"].is_null());

        // An unstake that ended a delegation names its validator, from the
        // Undelegate log; one that did not, or another kind, names none.
        let mut unstake = own.clone();
        unstake.kind = TransactionKind::Unstake;
        let outcome = |logs| thunder_network::node::TxOutcome {
            success: true,
            gas_used: 1,
            fee: 1,
            error: None,
            logs,
        };
        let log = thunder_core::state::Log {
            address: [2; 32],
            topics: vec![thunder_core::state::undelegate_topic(), validator],
            data: [0; 32],
        };
        let json = tx_json(&unstake, None, Some(&outcome(vec![log.clone()])));
        assert_eq!(
            json["undelegated_from"],
            thunder_core::crypto::address_to_hex(&validator)
        );
        assert!(tx_json(&unstake, None, Some(&outcome(vec![])))["undelegated_from"].is_null());
        assert!(tx_json(&own, None, Some(&outcome(vec![log])))["undelegated_from"].is_null());
    }

    #[tokio::test]
    async fn test_transactions_show_their_outcome_and_exact_amounts() {
        use thunder_core::crypto::KeyPair;
        use thunder_core::transaction::Transaction;
        let ctx = get_ctx().await;
        // More than 2^53 nano-THDR: a JSON number would round it.
        let value: u64 = (1 << 53) + 1;
        let user = KeyPair::generate();
        let (ok, failed) = {
            let c = ctx.read().await;
            let mut node = c.node.write().unwrap();
            node.state.write().unwrap().set_account(
                &user.address(),
                thunder_core::state::Account::with_balance(value * 2),
            );
            let mut ok = Transaction::new_transfer(
                node.chain_id,
                0,
                user.address(),
                [7; 32],
                value,
                21_000,
                1,
            );
            ok.sign(&user);
            // Valid, but there is no contract at [7; 32] to call.
            let mut failed = Transaction::new_call(
                node.chain_id,
                1,
                user.address(),
                [7; 32],
                0,
                vec![1],
                50_000,
                1,
            );
            failed.sign(&user);
            node.add_transaction(ok.clone()).unwrap();
            node.add_transaction(failed.clone()).unwrap();
            for _ in 0..20 {
                if !node.needs_event() {
                    break;
                }
                node.create_event().unwrap();
                node.process_consensus();
            }
            (ok, failed)
        };
        let get = |hash: &thunder_core::crypto::Hash| {
            make_request(
                "thunder_getTransactionByHash",
                serde_json::json!({ "hash": hash_hex(hash) }),
            )
        };
        let tx = RpcHandler::handle(&get(&ok.hash()), ctx.clone())
            .await
            .result
            .unwrap();
        assert_eq!(tx["status"], "success");
        assert_eq!(tx["value"], value.to_string());
        assert_eq!(tx["gas_used"], 21_000);
        assert_eq!(tx["fee"], "21000");
        let tx = RpcHandler::handle(&get(&failed.hash()), ctx.clone())
            .await
            .result
            .unwrap();
        assert_eq!(tx["status"], "failed");
        assert!(tx["error"].as_str().is_some());

        let height = tx["block_height"].as_u64().unwrap();
        let req = make_request("thunder_getBlock", serde_json::json!({ "height": height }));
        let block = RpcHandler::handle(&req, ctx.clone()).await.result.unwrap();
        let block_hash = block["hash"].as_str().unwrap().to_string();
        let stored = ctx
            .read()
            .await
            .node
            .read()
            .unwrap()
            .get_block(height)
            .unwrap();
        assert_eq!(block_hash, hash_hex(&stored.hash()));
        assert_eq!(block["size"], thunder_core::codec::encode(&stored).len());
        assert_eq!(block["reward"], stored.header.reward.to_string());
        assert!(block["gas_used"].as_u64().unwrap() > 21_000);

        // An older block comes from storage, read outside the node's lock;
        // one not made yet is not found.
        let latest = ctx.read().await.node.read().unwrap().height();
        assert!(latest >= 1);
        let older = ctx.read().await.node.read().unwrap().get_block(0).unwrap();
        let req = make_request("thunder_getBlock", serde_json::json!({ "height": 0 }));
        let block = RpcHandler::handle(&req, ctx.clone()).await.result.unwrap();
        assert_eq!(block["hash"].as_str().unwrap(), hash_hex(&older.hash()));
        assert_eq!(block["height"], 0);
        let req = make_request(
            "thunder_getBlock",
            serde_json::json!({ "height": latest + 1 }),
        );
        let missing = RpcHandler::handle(&req, ctx.clone()).await;
        assert!(missing.result.is_none());

        let req = make_request(
            "thunder_getTransactionsByAddress",
            serde_json::json!({ "address": thunder_core::crypto::address_to_hex(&user.address()) }),
        );
        let history = RpcHandler::handle(&req, ctx.clone()).await.result.unwrap();
        assert_eq!(history["transactions"].as_array().unwrap().len(), 2);

        // Its key is recorded now: the next transaction may leave it out.
        let nonce_of = |address: &thunder_core::crypto::Address| {
            make_request(
                "thunder_getNonce",
                serde_json::json!({ "address": thunder_core::crypto::address_to_hex(address) }),
            )
        };
        let answer = RpcHandler::handle(&nonce_of(&user.address()), ctx.clone())
            .await
            .result
            .unwrap();
        assert_eq!(answer["nonce"], 2);
        assert_eq!(answer["key_recorded"], true);
        let stranger = RpcHandler::handle(&nonce_of(&[8; 32]), ctx.clone())
            .await
            .result
            .unwrap();
        assert_eq!(stranger["key_recorded"], false);
        let chain_id = ctx.read().await.node.read().unwrap().chain_id;
        let mut short =
            Transaction::new_transfer(chain_id, 2, user.address(), [7; 32], 1, 21_000, 1);
        short.sign(&user);
        let short = short.without_public_key();
        let req = make_request(
            "thunder_sendTransaction",
            serde_json::json!({ "data": hex::encode(bincode::serialize(&short).unwrap()) }),
        );
        let sent = RpcHandler::handle(&req, ctx.clone()).await;
        assert!(sent.error.is_none(), "{:?}", sent.error);

        // Code is returned as it is stored.
        let addr = [5u8; 32];
        {
            let c = ctx.read().await;
            let node = c.node.read().unwrap();
            node.state
                .write()
                .unwrap()
                .set_code(&addr, vec![0xde, 0xad]);
        }
        let req = make_request(
            "thunder_getCode",
            serde_json::json!({ "address": thunder_core::crypto::address_to_hex(&addr) }),
        );
        let code = RpcHandler::handle(&req, ctx).await.result.unwrap();
        assert_eq!(code["code"], "0xdead");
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
        assert!(limiter.try_acquire(&a, None, 1, now).is_ok());
        // Same address within cooldown is refused.
        assert!(limiter.try_acquire(&a, None, 1, now).is_err());
        // After cooldown it is allowed again.
        assert!(limiter
            .try_acquire(&a, None, 1, now + FAUCET_COOLDOWN)
            .is_ok());

        // Global cap per window.
        let mut limiter = FaucetLimiter::default();
        for i in 0..FAUCET_GLOBAL_MAX_PER_WINDOW {
            let mut addr = [0u8; 32];
            addr[..8].copy_from_slice(&(i as u64).to_le_bytes());
            assert!(limiter.try_acquire(&addr, None, 1, now).is_ok());
        }
        assert!(limiter.try_acquire(&[0xffu8; 32], None, 1, now).is_err());
        assert!(limiter
            .try_acquire(&[0xffu8; 32], None, 1, now + FAUCET_GLOBAL_WINDOW)
            .is_ok());
    }

    #[test]
    fn test_new_addresses_do_not_dodge_the_faucet_limits() {
        let now = std::time::Instant::now();
        let ip = |s: &str| Some(ClientId::of(s.parse().unwrap()));
        let mut limiter = FaucetLimiter::default();
        // One client, a fresh address each time: only the first is paid.
        assert!(limiter
            .try_acquire(&[1; 32], ip("203.0.113.7"), 1, now)
            .is_ok());
        let err = limiter
            .try_acquire(&[2; 32], ip("203.0.113.7"), 1, now)
            .unwrap_err();
        assert!(err.contains("network"), "{err}");
        // An IPv6 client holds its whole /64.
        assert!(limiter
            .try_acquire(&[3; 32], ip("2001:db8::1"), 1, now)
            .is_ok());
        assert!(limiter
            .try_acquire(&[4; 32], ip("2001:db8::ffff:2"), 1, now)
            .is_err());
        assert!(limiter
            .try_acquire(&[5; 32], ip("2001:db8:0:1::1"), 1, now)
            .is_ok());
        // A payout that was not sent hands its place back.
        let ticket = limiter
            .try_acquire(&[6; 32], ip("198.51.100.1"), 1, now)
            .unwrap();
        limiter.release(ticket);
        assert!(limiter
            .try_acquire(&[6; 32], ip("198.51.100.1"), 1, now)
            .is_ok());

        // Everyone together stays within the hourly budget.
        let mut limiter = FaucetLimiter::new(FaucetLimits {
            max_amount: 10,
            cooldown: std::time::Duration::ZERO,
            hourly_budget: 25,
        });
        for i in 0..2u8 {
            assert!(limiter.try_acquire(&[i; 32], None, 10, now).is_ok());
        }
        assert_eq!(limiter.budget_left(now), 5);
        let err = limiter.try_acquire(&[9; 32], None, 10, now).unwrap_err();
        assert!(err.contains("hourly budget"), "{err}");
        assert!(limiter.try_acquire(&[9; 32], None, 5, now).is_ok());
        let later = now + std::time::Duration::from_secs(3600);
        assert_eq!(limiter.budget_left(later), 25);
    }

    #[test]
    fn test_the_client_is_read_from_proxies_only() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        let lb = ip("10.0.0.5");
        // Straight from the internet: a forged header is ignored.
        assert_eq!(
            client_ip(ip("203.0.113.7"), Some("1.2.3.4"), &[]),
            ip("203.0.113.7")
        );
        // Through nginx on this host, or a trusted load balancer.
        assert_eq!(
            client_ip(ip("127.0.0.1"), Some("203.0.113.7"), &[]),
            ip("203.0.113.7")
        );
        assert_eq!(client_ip(lb, Some("203.0.113.7"), &[lb]), ip("203.0.113.7"));
        // The client wrote its own header first; proxies appended theirs.
        assert_eq!(
            client_ip(
                ip("127.0.0.1"),
                Some("1.2.3.4, 203.0.113.7, 10.0.0.5"),
                &[lb]
            ),
            ip("203.0.113.7")
        );
        // An untrusted host's header counts for nothing.
        assert_eq!(client_ip(lb, Some("203.0.113.7"), &[]), lb);
        // No header from a local process: the local machine is the client.
        assert_eq!(client_ip(ip("127.0.0.1"), None, &[]), ip("127.0.0.1"));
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
        let app = router(get_ctx().await, cors_layer(&origins).unwrap())
            .into_make_service_with_connect_info::<SocketAddr>();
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

    fn get_request(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_health_and_metrics_tell_when_the_node_breaks() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ctx = get_ctx().await;
        let node = ctx.read().await.node.clone();
        tokio::spawn(async move { axum::serve(listener, router(ctx, None)).await });

        let (status, body) = http(addr, get_request("/health")).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("\"ok\":true"), "{body}");
        let (status, body) = http(addr, get_request("/metrics")).await;
        assert_eq!(status, 200);
        for line in [
            "thunder_up 1",
            "thunder_block_height 0",
            "# TYPE thunder_rpc_requests_total counter",
        ] {
            assert!(body.contains(line), "{line} missing in\n{body}");
        }

        // A panic while the node is locked leaves its state unusable.
        let poisoner = node.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.write().unwrap();
            panic!("simulated bug");
        })
        .join();
        assert!(node.is_poisoned());

        let call = r#"{"jsonrpc":"2.0","method":"thunder_blockNumber","params":{},"id":3}"#;
        let (status, body) = http(addr, post("application/json", call)).await;
        assert_eq!(status, 500, "{body}");
        let res: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (res["id"].as_u64(), res["error"]["code"].as_i64()),
            (Some(3), Some(-32603))
        );
        let (status, _) = http(addr, get_request("/health")).await;
        assert_eq!(status, 503);
        let (_, body) = http(addr, get_request("/metrics")).await;
        assert!(
            body.contains("thunder_up 0") && body.contains("thunder_rpc_internal_errors_total 1"),
            "{body}"
        );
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
    async fn test_faucet_pays_any_amount_up_to_the_operators_limit() {
        let ctx = get_ctx().await;
        ctx.write().await.set_faucet_limits(FaucetLimits {
            max_amount: 2_500_000_000,
            cooldown: std::time::Duration::ZERO,
            hourly_budget: FAUCET_HOURLY_BUDGET,
        });
        let to = |b: &str| format!("0x{}", b.repeat(32));
        let ask = |address: String, amount: serde_json::Value| {
            make_request(
                "thunder_requestFaucet",
                serde_json::json!({ "address": address, "amount": amount }),
            )
        };

        // The page learns the limits before asking.
        let info = RpcHandler::handle(
            &make_request("thunder_faucetInfo", serde_json::json!({})),
            ctx.clone(),
        )
        .await
        .result
        .unwrap();
        assert_eq!(info["enabled"], true);
        assert_eq!(info["max_amount"], "2500000000");
        assert_eq!(info["cooldown_secs"], 0);
        assert!(info["wait_secs"].is_null());

        // Any amount within it, as an exact string or a number.
        for (who, amount) in [
            ("21", serde_json::json!("1")),
            ("22", serde_json::json!("2500000000")),
            ("23", serde_json::json!(123)),
        ] {
            let res = RpcHandler::handle(&ask(to(who), amount.clone()), ctx.clone()).await;
            assert!(
                res.error.is_none(),
                "{amount}: {:?}",
                res.error.map(|e| e.message)
            );
        }
        // Over it, zero, negative, fractional or not a number: refused, naming the limit.
        for amount in [
            serde_json::json!("2500000001"),
            serde_json::json!("0"),
            serde_json::json!(-1),
            serde_json::json!("1.5"),
            serde_json::json!("lots"),
        ] {
            let err = RpcHandler::handle(&ask(to("24"), amount), ctx.clone())
                .await
                .error
                .unwrap();
            assert_eq!(err.code, -32602);
            assert!(err.message.contains("2.5 THDR"), "{}", err.message);
        }
        // With no cooldown the same address may ask again at once.
        assert!(
            RpcHandler::handle(&ask(to("21"), serde_json::json!("1")), ctx.clone())
                .await
                .error
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_faucet_info_tells_an_address_how_long_to_wait() {
        let ctx = get_ctx().await;
        let address = format!("0x{}", "31".repeat(32));
        let paid = make_request(
            "thunder_requestFaucet",
            serde_json::json!({ "address": address, "amount": "5" }),
        );
        assert!(RpcHandler::handle(&paid, ctx.clone()).await.error.is_none());
        let info = make_request(
            "thunder_faucetInfo",
            serde_json::json!({ "address": address }),
        );
        let wait = RpcHandler::handle(&info, ctx.clone()).await.result.unwrap()["wait_secs"]
            .as_u64()
            .unwrap();
        assert!(wait > 3500 && wait <= 3600, "{wait}");

        ctx.write().await.faucet_enabled = false;
        let off = RpcHandler::handle(
            &make_request("thunder_faucetInfo", serde_json::json!({})),
            ctx,
        )
        .await
        .result
        .unwrap();
        assert_eq!(off, serde_json::json!({ "enabled": false }));
    }

    #[test]
    fn test_thdr_is_exact() {
        assert_eq!(thdr(0), "0");
        assert_eq!(thdr(1), "0.000000001");
        assert_eq!(thdr(1_500_000_000), "1.5");
        assert_eq!(thdr(u64::MAX), "18446744073.709551615");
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
