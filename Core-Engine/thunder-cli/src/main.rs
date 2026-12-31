// ---------------------------------------------------------------------------
//  Thunder Blockchain — CLI Entry Point
// ---------------------------------------------------------------------------
//  Command-line interface for running a Thunder node, managing wallets,
//  sending transactions, and deploying smart contracts.
// ---------------------------------------------------------------------------

mod keystore;

use clap::{Parser, Subcommand};

use std::collections::BTreeMap;

use thunder_core::crypto::{address_to_hex, KeyPair, SerializableKeyPair};
use thunder_lang::compiler::compile_source;
use thunder_network::genesis::{
    Genesis, GenesisAccount, DEFAULT_MIN_STAKE, DEFAULT_SLASH_PERCENT, DEFAULT_TOTAL_BALANCE,
    DEFAULT_TOTAL_STAKE,
};
use thunder_network::node::{Node, NodeConfig};
use thunder_network::p2p::{P2p, P2pConfig};
use thunder_vm::vm::{ExecutionContext, ThunderVm};

// ── CLI Definition ─────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "thunder",
    about = "⚡ Thunder Blockchain — Blockchain with PoS aBFT & ThunderScript",
    version = "0.1.0",
    author = "Thunder Blockchain Contributors"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start a Thunder Blockchain node.
    Node {
        #[command(subcommand)]
        action: NodeCommands,
    },
    /// Wallet management.
    Wallet {
        #[command(flatten)]
        rpc: RpcArgs,
        #[command(subcommand)]
        action: WalletCommands,
    },
    /// Transaction operations.
    Tx {
        #[command(flatten)]
        rpc: RpcArgs,
        #[command(subcommand)]
        action: TxCommands,
    },
    /// Smart contract operations.
    Contract {
        #[command(flatten)]
        rpc: RpcArgs,
        #[command(subcommand)]
        action: ContractCommands,
    },
}

const DEFAULT_RPC_URL: &str = "http://127.0.0.1:8080";

/// Which node to talk to, and what to sign for.
#[derive(clap::Args, Clone)]
struct RpcArgs {
    /// JSON-RPC address of the node.
    #[arg(long, global = true, env = "THUNDER_RPC_URL", default_value = DEFAULT_RPC_URL)]
    rpc_url: String,
    /// Sign only for this chain id; refuse if the node is on another one.
    /// Without it, the node's chain id is used: give it whenever the node is
    /// not your own.
    #[arg(long, global = true, env = "THUNDER_CHAIN_ID")]
    chain_id: Option<u64>,
    /// Gas price in nano-THDR per gas. Default: what the node suggests.
    #[arg(long, global = true)]
    gas_price: Option<u64>,
    /// Sign with the key in this keystore (see `node keystore`) instead of
    /// typing a secret.
    #[arg(long, global = true)]
    keystore: Option<String>,
    /// File holding the keystore password. Else THUNDER_KEYSTORE_PASSWORD,
    /// else it is asked for.
    #[arg(long, global = true)]
    password_file: Option<String>,
}

// ── Node Subcommands ───────────────────────────────────────────────────────

#[derive(Subcommand)]
enum NodeCommands {
    /// Start the node.
    Start {
        #[arg(short, long, default_value = "./data")]
        data_dir: String,
        #[arg(short, long, default_value_t = 30303)]
        port: u16,
        /// Interface for P2P connections. Use 0.0.0.0 to accept other nodes.
        #[arg(long, default_value = "127.0.0.1")]
        p2p_host: String,
        /// Peer to connect to, as host:port. Can be repeated.
        #[arg(long)]
        bootnode: Vec<String>,
        /// Genesis file of the network (see `node genesis`). Without it the
        /// node runs a private network of its own, as the only validator, and
        /// keeps that network's genesis in <data-dir>/genesis.json.
        #[arg(long)]
        genesis: Option<String>,
        /// Refuse to start unless the genesis makes this network id (printed
        /// by `node genesis`). Protects against a swapped genesis file.
        #[arg(long, value_name = "0x...")]
        genesis_hash: Option<String>,
        /// Most peers to keep connected.
        #[arg(long, default_value_t = 50)]
        max_peers: usize,
        /// Node secret (hex or seed phrase). Prefer --secret-file or the
        /// THUNDER_NODE_SECRET environment variable: command-line arguments
        /// are visible to other users via `ps` and shell history.
        #[arg(short, long)]
        secret: Option<String>,
        /// Path to a file containing the node secret (hex or seed phrase),
        /// unencrypted. Prefer --keystore.
        #[arg(long)]
        secret_file: Option<String>,
        /// Password-protected key file (see `node keystore`).
        #[arg(long)]
        keystore: Option<String>,
        /// File holding the keystore password. Else THUNDER_KEYSTORE_PASSWORD,
        /// else it is asked for.
        #[arg(long)]
        password_file: Option<String>,
        #[arg(long, default_value_t = 8080)]
        rpc_port: u16,
        /// Interface the JSON-RPC server binds to. Use 0.0.0.0 only behind a
        /// firewall or reverse proxy.
        #[arg(long, default_value = "127.0.0.1")]
        rpc_host: String,
        /// Pay testnet coins from this node's balance to anyone who asks over
        /// RPC (thunder_requestFaucet). Off by default.
        #[arg(long)]
        faucet: bool,
        /// Largest amount, in THDR, one faucet request may ask for. Requests
        /// may ask for anything from 0.000000001 up to this.
        #[arg(long, default_value = "1000", value_name = "THDR")]
        faucet_max: String,
        /// Minutes one address waits between faucet payouts; 0 for no wait
        /// (a cap of 30 payouts a minute across all addresses still applies).
        #[arg(long, default_value_t = 60, value_name = "MINUTES")]
        faucet_cooldown: u64,
        /// Most THDR the faucet pays out per hour, to everyone together.
        /// One client (IP address, or IPv6 /64) is also paid at most once
        /// per cooldown, whatever address it asks for.
        #[arg(long, default_value = "20000", value_name = "THDR")]
        faucet_hourly: String,
        /// Address of a proxy (a load balancer on another host) whose
        /// X-Forwarded-For header names the client, for the faucet's limits
        /// per client. Loopback (nginx on this host) is always trusted.
        /// Can be repeated.
        #[arg(long = "rpc-trusted-proxy", value_name = "IP")]
        rpc_trusted_proxies: Vec<std::net::IpAddr>,
        /// Transactions one sender may have waiting in this node's mempool
        /// (1 to 1000). Raise it for an exchange or a service that sends
        /// many at once.
        #[arg(long, default_value_t = thunder_network::node::MAX_PENDING_PER_SENDER, value_name = "COUNT")]
        max_pending_per_sender: usize,
        /// Web origin whose pages may call the RPC from a browser, such as
        /// https://explorer.example. Can be repeated; "*" allows every site.
        /// By default no web page can; browser extensions are not affected.
        #[arg(long = "rpc-cors-origin")]
        rpc_cors_origins: Vec<String>,
    },
    /// Create a password-protected keystore: for a new key, or for the
    /// secret in --secret-file.
    Keystore {
        /// Where to write it. An existing file is never replaced.
        #[arg(long)]
        out: String,
        /// Encrypt this existing secret (hex or seed phrase) instead of a new key.
        #[arg(long)]
        secret_file: Option<String>,
        /// File holding the new password. Else THUNDER_KEYSTORE_PASSWORD,
        /// else it is asked for twice.
        #[arg(long)]
        password_file: Option<String>,
    },
    /// Create a genesis file. Every node of the network must use the same one.
    Genesis {
        /// Chain id of the new network. Transactions signed for one network
        /// are valid on every network with the same chain id, so give each
        /// network its own. 100 is the Thunder testnet the wallet signs for.
        #[arg(long)]
        chain_id: u64,
        /// Public key (hex) of an initial validator. Can be repeated.
        #[arg(long = "validator", required = true)]
        validators: Vec<String>,
        /// Locked stake of each validator. Default: 200,000,000 THDR split
        /// equally.
        #[arg(long, value_name = "THDR", value_parser = parse_thdr)]
        validator_stake: Option<u64>,
        /// Spendable balance of each validator. Default: 1,000,000,000 THDR
        /// split equally.
        #[arg(long, value_name = "THDR", value_parser = parse_thdr)]
        validator_balance: Option<u64>,
        /// Another account that starts with coins, as ADDRESS=THDR (a
        /// treasury, a faucet). Can be repeated.
        #[arg(long = "account", value_name = "ADDRESS=THDR", value_parser = parse_account)]
        accounts: Vec<GenesisAccount>,
        /// Smallest stake that makes an account a validator.
        #[arg(long, value_name = "THDR", value_parser = parse_thdr, default_value = "1000")]
        min_stake: u64,
        /// Decided rounds per epoch; a new stake votes from the next epoch.
        #[arg(long, default_value_t = thunder_consensus::abft::EPOCH_ROUNDS)]
        epoch_rounds: u64,
        /// New coins per block (half to a validator, half to --treasury).
        #[arg(long, value_name = "THDR", value_parser = parse_thdr, default_value = "0.01")]
        block_subsidy: u64,
        /// Percent of its stake a validator loses for signing conflicting events.
        #[arg(long, default_value_t = DEFAULT_SLASH_PERCENT)]
        slash_percent: u64,
        /// Epochs unstaked coins stay slashable before they are paid out.
        #[arg(long, default_value_t = thunder_network::genesis::DEFAULT_UNBONDING_EPOCHS)]
        unbonding_epochs: u64,
        /// Account (0x address) of the development fund: it receives the half
        /// of each block's subsidy and tips not paid to the validator. Without
        /// it, that half is never created (subsidy) or burned (tips). Use a key
        /// kept offline, ideally held by several people.
        #[arg(long, value_name = "ADDRESS")]
        treasury: Option<String>,
        /// Percent of the base fee of a successful contract call paid to the
        /// contract's deployer; the rest of the base fee is burned.
        #[arg(long, default_value_t = thunder_network::genesis::DEFAULT_DEVELOPER_SHARE_PERCENT)]
        developer_share: u64,
        /// Percent of its delegators' part of a reward a validator keeps.
        #[arg(long, default_value_t = thunder_network::genesis::DEFAULT_DELEGATION_COMMISSION_PERCENT)]
        delegation_commission: u64,
        #[arg(long, default_value = "genesis.json")]
        out: String,
        /// Start time of the network, in Unix seconds. Default: now. It is
        /// part of the genesis block, so it is fixed once the file is shared.
        #[arg(long)]
        timestamp: Option<u64>,
    },
    /// Show the status of a node.
    Status {
        #[arg(long, env = "THUNDER_RPC_URL", default_value = DEFAULT_RPC_URL)]
        rpc_url: String,
    },
}

// ── Wallet Subcommands ─────────────────────────────────────────────────────

#[derive(Subcommand)]
enum WalletCommands {
    /// Generate a new wallet (key pair).
    Create,
    /// Generate a new 24-word (256-bit entropy) Thunder seed phrase.
    GenerateSeed,
    /// Derive an address from a seed phrase and account index.
    DeriveAddress {
        #[arg(short, long)]
        seed: String,
        #[arg(short, long, default_value_t = 0)]
        index: u32,
    },
    /// Login to the interactive wallet shell
    Login,
    /// Show the balance of an address.
    Balance {
        #[arg(short, long)]
        address: String,
    },
}

// ── Transaction Subcommands ────────────────────────────────────────────────

#[derive(Subcommand)]
enum TxCommands {
    /// Send coins to an address.
    Send {
        #[arg(short, long)]
        to: String,
        /// In THDR, e.g. 2.5 (up to 9 decimals).
        #[arg(short, long, value_parser = parse_thdr)]
        amount: u64,
        /// Default: the intrinsic gas of a transfer.
        #[arg(short, long)]
        gas_limit: Option<u64>,
    },
    /// Stake coins to become a validator. Sign with the key your node runs
    /// with: that key becomes the validator.
    Stake {
        /// In THDR, e.g. 2.5 (up to 9 decimals).
        #[arg(short, long, value_parser = parse_thdr)]
        amount: u64,
        #[arg(short, long, default_value_t = 0)]
        duration: u32,
        #[arg(short, long, default_value_t = 200_000)]
        gas_limit: u64,
    },
    /// Delegate coins to a validator: they vote with it and earn a share of
    /// its rewards (less its commission), and are slashed with it if it
    /// cheats. One validator at a time; `tx unstake` ends it.
    Delegate {
        /// Address of the validator.
        #[arg(short, long)]
        validator: String,
        /// In THDR, e.g. 2.5 (up to 9 decimals).
        #[arg(short, long, value_parser = parse_thdr)]
        amount: u64,
        #[arg(short, long, default_value_t = 200_000)]
        gas_limit: u64,
    },
    /// Unstake coins to exit the validator set, or end a delegation.
    Unstake {
        #[arg(short, long, default_value_t = 200_000)]
        gas_limit: u64,
    },
    /// Deploy a compiled contract.
    Deploy {
        /// Path to the .ths compiled file or source file.
        #[arg(short, long)]
        file: String,
        /// Defaults to the intrinsic deploy gas plus 2,000,000 for `init`.
        #[arg(short, long)]
        gas_limit: Option<u64>,
    },
    /// Call an existing contract.
    Call {
        #[arg(short, long)]
        to: String,
        #[arg(short, long)]
        function: String,
        /// In THDR, e.g. 2.5 (up to 9 decimals).
        #[arg(short, long, value_parser = parse_thdr, default_value = "0")]
        amount: u64,
        #[arg(short, long, default_value_t = 200_000)]
        gas_limit: u64,
        /// An argument of the function, in order: a whole number, decimal or
        /// 0x hex (an address is 0x hex). Repeat for each argument.
        #[arg(long = "arg", value_parser = parse_arg)]
        args: Vec<thunder_vm::Word>,
    },
}

// ── Contract Subcommands ───────────────────────────────────────────────────

#[derive(Subcommand)]
enum ContractCommands {
    /// Compile a ThunderScript file.
    Compile {
        /// Path to the .thunder file.
        file: String,
    },
    /// Compile and deploy a contract (same as `tx deploy`).
    Deploy {
        /// Path to the .thunder file.
        file: String,
        /// Defaults to the intrinsic deploy gas plus 2,000,000 for `init`.
        #[arg(short, long)]
        gas_limit: Option<u64>,
    },
    /// Execute a ThunderScript file in a local VM (for testing).
    Run {
        /// Path to the .thunder file.
        file: String,
        /// Function to call.
        #[arg(short, long, default_value = "init")]
        function: String,
        /// An argument of the function, in order (see `tx call --arg`).
        #[arg(long = "arg", value_parser = parse_arg)]
        args: Vec<thunder_vm::Word>,
    },
    /// Verify a deployed contract's source code by sending it to the Explorer Backend.
    Verify {
        /// Address of the deployed contract.
        #[arg(short, long)]
        address: String,
        /// Path to the .thunder or .ths file.
        #[arg(short, long)]
        path: String,
        /// URL of the Explorer API.
        #[arg(long, default_value = "http://127.0.0.1:5050")]
        api_url: String,
    },
}

// ── Main ───────────────────────────────────────────────────────────────────

/// Resolve the node secret from (in order) --secret, --secret-file, or the
/// THUNDER_NODE_SECRET environment variable. There is deliberately no default
/// key: a well-known default would hand the genesis funds to anyone.
fn load_node_secret(
    secret: Option<String>,
    secret_file: Option<String>,
    keystore: Option<String>,
    password_file: Option<String>,
) -> Result<String, String> {
    if let Some(path) = keystore {
        return keystore::open(&path, password_file.as_deref());
    }
    if let Some(sec) = secret {
        eprintln!("  ⚠ --secret exposes the key in process listings and shell history; prefer --secret-file.");
        return Ok(sec.trim().to_string());
    }
    if let Some(path) = secret_file {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.permissions().mode() & 0o077 != 0 {
                    eprintln!(
                        "  ⚠ Secret file {} is readable by other users; run: chmod 600 {}",
                        path, path
                    );
                }
            }
        }
        eprintln!("  ⚠ {} holds the key unencrypted. Encrypt it with:", path);
        eprintln!(
            "      thunder-cli node keystore --secret-file {} --out <keystore>",
            path
        );
        return std::fs::read_to_string(&path)
            .map(|s| s.trim().to_string())
            .map_err(|e| format!("Cannot read secret file {}: {}", path, e));
    }
    if let Ok(sec) = std::env::var("THUNDER_NODE_SECRET") {
        if !sec.trim().is_empty() {
            return Ok(sec.trim().to_string());
        }
    }
    Err("No node secret provided.".to_string())
}

fn read_genesis(path: &str) -> Result<Genesis, String> {
    let json = std::fs::read_to_string(path)
        .map_err(|e| format!("Cannot read genesis {}: {}", path, e))?;
    let genesis: Genesis = serde_json::from_str(&json).map_err(|e| {
        format!(
            "Invalid genesis {}: {}. Files made before genesis v2 (params, system_contracts) \
             must be created again with `node genesis`.",
            path, e
        )
    })?;
    genesis
        .validate()
        .map_err(|e| format!("Invalid genesis {}: {}", path, e))?;
    Ok(genesis)
}

/// Parse a node secret given as a seed phrase or a 32-byte hex key.
fn parse_secret(sec: &str) -> Result<KeyPair, String> {
    if sec.contains(' ') {
        return thunder_core::crypto::derive_keypair_from_seed(sec, 0)
            .map_err(|e| format!("Error deriving key from mnemonic: {}", e));
    }
    match hex::decode(sec.strip_prefix("0x").unwrap_or(sec)) {
        Ok(b) if b.len() == 32 => {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&b);
            Ok(KeyPair::from_secret_bytes(&arr))
        }
        _ => Err("Invalid secret: expected a seed phrase or 32-byte hex key.".to_string()),
    }
}

const NANO_PER_THDR: u64 = 1_000_000_000;

/// Parse an amount in THDR ("2.5", "1000", "0.000000001") into nano-THDR,
/// exactly: no floating point.
/// A contract argument: decimal, or 0x hex of at most 32 bytes.
fn parse_arg(text: &str) -> Result<thunder_vm::Word, String> {
    text.trim().parse::<thunder_vm::Word>().map_err(|_| {
        format!("'{text}' is not a whole number from 0 to 2^256-1 (decimal or 0x hex)")
    })
}

fn parse_thdr(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) && !(whole.is_empty() && digits(fraction)) {
        return Err(format!("'{}' is not an amount of THDR", text));
    }
    if !fraction.is_empty() && !digits(fraction) {
        return Err(format!("'{}' is not an amount of THDR", text));
    }
    if fraction.len() > 9 {
        return Err("THDR has at most 9 decimals".to_string());
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole
            .parse()
            .map_err(|_| "amount is too large".to_string())?
    };
    let fraction: u64 = format!("{:0<9}", fraction).parse().unwrap_or(0);
    whole
        .checked_mul(NANO_PER_THDR)
        .and_then(|n| n.checked_add(fraction))
        .ok_or_else(|| "amount is too large".to_string())
}

/// Format nano-THDR as THDR without trailing zeros: 2_500_000_000 → "2.5".
fn format_thdr(nano: u64) -> String {
    let (whole, fraction) = (nano / NANO_PER_THDR, nano % NANO_PER_THDR);
    if fraction == 0 {
        return whole.to_string();
    }
    let fraction = format!("{:09}", fraction);
    format!("{}.{}", whole, fraction.trim_end_matches('0'))
}

/// Parse `ADDRESS=THDR` for `node genesis --account`.
fn parse_account(text: &str) -> Result<GenesisAccount, String> {
    let (address, amount) = text
        .split_once('=')
        .ok_or("expected ADDRESS=THDR, such as 0xabc…=5000")?;
    thunder_core::crypto::address_from_hex(address.trim())
        .map_err(|_| format!("'{}' is not an address", address))?;
    Ok(GenesisAccount {
        address: address.trim().to_string(),
        balance: parse_thdr(amount)?,
    })
}

// ── Talking to a node ──────────────────────────────────────────────────────

/// A JSON-RPC connection to a node.
struct Rpc {
    url: String,
    client: reqwest::blocking::Client,
}

impl Rpc {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            client: reqwest::blocking::Client::new(),
        }
    }

    /// The `result` of `method`, or the node's error message.
    fn call(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
        let payload =
            serde_json::json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 1 });
        let reply: serde_json::Value = self
            .client
            .post(&self.url)
            .json(&payload)
            .send()
            .and_then(|r| r.json())
            .map_err(|e| format!("No node answers at {}: {}", self.url, e))?;
        if let Some(result) = reply.get("result") {
            return Ok(result.clone());
        }
        Err(reply
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .map_or_else(
                || format!("Unexpected answer from the node: {}", reply),
                str::to_string,
            ))
    }

    fn balance(&self, address: &str) -> Result<u64, String> {
        let result = self.call(
            "thunder_getBalance",
            serde_json::json!({ "address": address }),
        )?;
        result
            .get("balance")
            .and_then(|b| b.as_str())
            .and_then(|b| b.parse().ok())
            .ok_or_else(|| format!("Unexpected balance from the node: {}", result))
    }

    fn system_info(&self) -> Result<serde_json::Value, String> {
        self.call("thunder_getSystemInfo", serde_json::json!({}))
    }

    fn system_contract(&self, name: &str) -> Result<thunder_core::crypto::Address, String> {
        let info = self.system_info()?;
        info.get("system_contracts")
            .and_then(|c| c.get(name))
            .and_then(|a| a.as_str())
            .and_then(|a| thunder_core::crypto::address_from_hex(a).ok())
            .ok_or_else(|| format!("The node does not report the {} contract", name))
    }
}

/// Signs transactions for the node's chain and sends them to it.
struct Signer {
    rpc: Rpc,
    chain_id: u64,
    gas_price: u64,
}

impl Signer {
    /// Ask the node for its chain id (checked against `--chain-id`) and a gas price.
    fn connect(args: &RpcArgs) -> Result<Self, String> {
        let rpc = Rpc::new(&args.rpc_url);
        let node_chain = rpc
            .call("thunder_chainId", serde_json::json!({}))?
            .get("chain_id")
            .and_then(|c| c.as_u64())
            .ok_or("The node did not tell its chain id")?;
        if let Some(expected) = args.chain_id {
            if expected != node_chain {
                return Err(format!(
                    "The node at {} is on chain {}, not {}. Nothing was signed.",
                    args.rpc_url, node_chain, expected
                ));
            }
        }
        let gas_price = match args.gas_price {
            Some(price) => price,
            None => rpc
                .call("thunder_gasPrice", serde_json::json!({}))?
                .get("gas_price")
                .and_then(|p| p.as_u64())
                .unwrap_or(thunder_core::state::MIN_GAS_PRICE),
        };
        Ok(Self {
            rpc,
            chain_id: node_chain,
            gas_price,
        })
    }

    /// Next nonce of `address`, counting its pending transactions.
    fn nonce(&self, address: &thunder_core::crypto::Address) -> Result<u64, String> {
        self.rpc
            .call(
                "thunder_getNonce",
                serde_json::json!({ "address": address_to_hex(address) }),
            )?
            .get("nonce")
            .and_then(|n| n.as_u64())
            .ok_or_else(|| "The node did not return a nonce".to_string())
    }

    /// Whether the chain recorded `address`'s public key, so its
    /// transactions can leave the key out. A node that does not say: no.
    fn key_recorded(&self, address: &thunder_core::crypto::Address) -> Result<bool, String> {
        Ok(self
            .rpc
            .call(
                "thunder_getNonce",
                serde_json::json!({ "address": address_to_hex(address) }),
            )?
            .get("key_recorded")
            .and_then(|k| k.as_bool())
            .unwrap_or(false))
    }

    /// Sign `tx` with `key_pair` and submit it; returns its hash. The public
    /// key goes along only until the chain has recorded it.
    fn send(
        &self,
        mut tx: thunder_core::transaction::Transaction,
        key_pair: &KeyPair,
    ) -> Result<String, String> {
        tx.sign(key_pair);
        if self.key_recorded(&key_pair.address())? {
            tx = tx.without_public_key();
        }
        let data = hex::encode(bincode::serialize(&tx).map_err(|e| e.to_string())?);
        let result = self.rpc.call(
            "thunder_sendTransaction",
            serde_json::json!({ "data": data }),
        )?;
        result
            .get("tx_hash")
            .and_then(|h| h.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("Unexpected answer from the node: {}", result))
    }
}

fn parse_address(text: &str) -> Result<thunder_core::crypto::Address, String> {
    thunder_core::crypto::address_from_hex(text.trim())
        .map_err(|_| format!("'{}' is not an address", text))
}

fn read_line(prompt: &str) -> String {
    use std::io::Write;
    print!("{}", prompt);
    let _ = std::io::stdout().flush();
    let mut input = String::new();
    let _ = std::io::stdin().read_line(&mut input);
    input.trim().to_string()
}

fn prompt_for_keypair(args: &RpcArgs) -> Result<KeyPair, String> {
    if let Some(path) = &args.keystore {
        return parse_secret(&keystore::open(path, args.password_file.as_deref())?);
    }
    println!("  To authenticate, please provide your Wallet Secret Key.");
    parse_secret(&read_line(
        "  [🔑] Enter Wallet Seed Phrase (or Hex Secret Key): ",
    ))
}

/// `node keystore`: encrypt a new or existing key with a password.
fn create_keystore(
    out: &str,
    secret_file: Option<String>,
    password_file: Option<String>,
) -> Result<(), String> {
    let secret = match &secret_file {
        Some(path) => std::fs::read_to_string(path)
            .map(|s| s.trim().to_string())
            .map_err(|e| format!("Cannot read secret file {}: {}", path, e))?,
        None => SerializableKeyPair::from(&KeyPair::generate()).secret_key,
    };
    let key_pair = parse_secret(&secret)?;
    let password =
        keystore::read_password(password_file.as_deref(), "  [🔑] New keystore password: ")?;
    if password.chars().count() < keystore::MIN_PASSWORD_LEN {
        return Err(format!(
            "The password must have at least {} characters.",
            keystore::MIN_PASSWORD_LEN
        ));
    }
    if password_file.is_none() && std::env::var("THUNDER_KEYSTORE_PASSWORD").is_err() {
        let again = keystore::read_password(None, "  [🔑] Repeat the password: ")?;
        if again != password {
            return Err("The passwords differ. Nothing was written.".into());
        }
    }
    let address = address_to_hex(&key_pair.address());
    let ks = keystore::Keystore::encrypt(&secret, &address, &password, keystore::LOG_N)?;
    keystore::write_new(out, &ks)?;
    println!("✅ Wrote {} (readable by you only).", out);
    println!("  Address    : {}", address);
    println!("  Public Key : {}", hex::encode(key_pair.public_key()));
    if let Some(path) = secret_file {
        println!(
            "  The key is still unencrypted in {}: delete it once the keystore works.",
            path
        );
    } else {
        println!("  ⚠ Without the password the key cannot be recovered. Keep both safe.");
    }
    Ok(())
}

/// The genesis of a node started without --genesis: its own private network,
/// kept in the data directory so that it is the same at every restart.
fn private_genesis(data_dir: &str, key_pair: &KeyPair) -> Result<Genesis, String> {
    let path = std::path::Path::new(data_dir).join("genesis.json");
    if path.exists() {
        return read_genesis(&path.to_string_lossy());
    }
    let state_dir = std::path::Path::new(data_dir).join("state");
    if std::fs::read_dir(&state_dir).is_ok_and(|mut d| d.next().is_some()) {
        return Err(format!(
            "{} holds a chain but no genesis.json: it was made by an older version. \
             It is left as it is; start with a new --data-dir.",
            data_dir
        ));
    }
    let genesis = Genesis::single(key_pair);
    std::fs::create_dir_all(data_dir).map_err(|e| format!("Cannot create {}: {}", data_dir, e))?;
    write_new_file(&path.to_string_lossy(), &genesis)?;
    Ok(genesis)
}

/// Write `genesis` to `path`, refusing to replace a file that exists.
fn write_new_file(path: &str, genesis: &Genesis) -> Result<(), String> {
    let json = serde_json::to_string_pretty(genesis).expect("serialize genesis");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, json.as_bytes()))
        .map_err(|e| format!("Cannot write {}: {}", path, e))
}

fn hex_id(hash: &[u8]) -> String {
    format!("0x{}", hex::encode(hash))
}

fn main() {
    tracing_subscriber::fmt()
        .with_target(false)
        .with_level(true)
        .init();

    let cli = Cli::parse();

    match cli.command {
        // ── Node Commands ──────────────────────────────────────────────
        Commands::Node { action } => match action {
            NodeCommands::Start {
                data_dir,
                port,
                p2p_host,
                bootnode,
                genesis,
                genesis_hash,
                keystore,
                password_file,
                max_peers,
                secret,
                secret_file,
                rpc_port,
                rpc_host,
                faucet,
                faucet_max,
                faucet_cooldown,
                faucet_hourly,
                rpc_trusted_proxies,
                max_pending_per_sender,
                rpc_cors_origins,
            } => {
                // Checked before anything starts, so a typo cannot leave a
                // half-started node behind.
                let faucet_limits = match parse_thdr(&faucet_max) {
                    Ok(0) | Err(_) => {
                        eprintln!("  ❌ --faucet-max must be an amount of THDR above zero, such as 1000 or 2.5");
                        std::process::exit(2);
                    }
                    Ok(max_amount) => thunder_rpc::FaucetLimits {
                        max_amount,
                        cooldown: std::time::Duration::from_secs(
                            faucet_cooldown.saturating_mul(60),
                        ),
                        hourly_budget: match parse_thdr(&faucet_hourly) {
                            Ok(budget) if budget >= max_amount => budget,
                            _ => {
                                eprintln!("  ❌ --faucet-hourly must be an amount of THDR at least --faucet-max");
                                std::process::exit(2);
                            }
                        },
                    },
                };

                println!("⚡ Thunder Blockchain");
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

                let rpc_ip: std::net::IpAddr = match rpc_host.parse() {
                    Ok(ip) => ip,
                    Err(_) => {
                        eprintln!(
                            "  ❌ Invalid --rpc-host '{}': must be an IP address.",
                            rpc_host
                        );
                        std::process::exit(1);
                    }
                };

                let p2p_ip: std::net::IpAddr = match p2p_host.parse() {
                    Ok(ip) => ip,
                    Err(_) => {
                        eprintln!(
                            "  ❌ Invalid --p2p-host '{}': must be an IP address.",
                            p2p_host
                        );
                        std::process::exit(1);
                    }
                };
                if genesis.is_none() && !bootnode.is_empty() {
                    eprintln!("  ❌ --bootnode needs --genesis: nodes can only connect if they");
                    eprintln!("     share the same genesis file.");
                    std::process::exit(1);
                }

                let secret = match load_node_secret(secret, secret_file, keystore, password_file) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("  ❌ {}", e);
                        eprintln!(
                            "     Provide a node key with --keystore <path> (or --secret-file,"
                        );
                        eprintln!("     or the THUNDER_NODE_SECRET environment variable).");
                        eprintln!("     Create one with: thunder-cli node keystore --out <path>");
                        std::process::exit(1);
                    }
                };
                let key_pair = match parse_secret(&secret) {
                    Ok(kp) => kp,
                    Err(e) => {
                        eprintln!("  ❌ {}", e);
                        std::process::exit(1);
                    }
                };
                drop(secret);
                let genesis_addr = address_to_hex(&key_pair.address());
                println!("  Node Address : {}", genesis_addr);
                println!("  Data Dir     : {}", data_dir);
                println!("  Listen Port  : {}", port);
                for bn in &bootnode {
                    println!("  Bootnode     : {}", bn);
                }
                println!("  Consensus    : PoS aBFT (Hashgraph)");
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

                let genesis = match genesis {
                    Some(path) => read_genesis(&path),
                    None => private_genesis(&data_dir, &key_pair),
                };
                let genesis = match genesis {
                    Ok(genesis) => genesis,
                    Err(e) => {
                        eprintln!("  ❌ {}", e);
                        std::process::exit(1);
                    }
                };
                // Before the data directory is touched.
                if let Some(expected) = &genesis_hash {
                    let actual = match genesis.network_id() {
                        Ok(id) => hex_id(&id),
                        Err(e) => {
                            eprintln!("  ❌ {}", e);
                            std::process::exit(1);
                        }
                    };
                    let normalise =
                        |h: &str| h.trim().trim_start_matches("0x").to_ascii_lowercase();
                    if normalise(expected) != normalise(&actual) {
                        eprintln!("  ❌ This genesis makes network {},", actual);
                        eprintln!("     not the {} given with --genesis-hash.", expected);
                        eprintln!("     Get the genesis file of that network from its operators.");
                        std::process::exit(1);
                    }
                }
                let config = NodeConfig {
                    data_dir: data_dir.clone(),
                };
                let mut node = match Node::open(key_pair, config, &genesis) {
                    Ok(node) => node,
                    Err(e) => {
                        eprintln!("  ❌ Cannot open {}: {}", data_dir, e);
                        std::process::exit(1);
                    }
                };
                if let Err(e) = node.set_max_pending_per_sender(max_pending_per_sender) {
                    eprintln!("  ❌ --max-pending-per-sender: {e}");
                    std::process::exit(2);
                }

                let network_id = hex_id(&node.network_id());
                println!("  Status       : ✅ Node ready");
                println!("  Network      : {}", network_id);
                println!("  Chain ID     : {}", node.chain_id);
                println!(
                    "  Role         : {}",
                    if node.is_validator() {
                        "validator"
                    } else {
                        "observer (not in the current validator committee)"
                    }
                );
                println!("  Validators   : {}", node.validator_set.active_count());
                println!("  Chain Height : {}", node.height());
                println!();

                let shared_node = std::sync::Arc::new(std::sync::RwLock::new(node));
                let rt = tokio::runtime::Runtime::new().unwrap();

                let p2p_config = P2pConfig {
                    listen: std::net::SocketAddr::new(p2p_ip, port),
                    bootnodes: bootnode,
                    max_peers,
                };
                thunder_network::metrics::start();
                let p2p = match rt.block_on(P2p::start(shared_node.clone(), p2p_config)) {
                    Ok((p2p, address)) => {
                        println!("  P2P listening on {}", address);
                        p2p
                    }
                    Err(e) => {
                        eprintln!("  ❌ Cannot listen on P2P port {}: {}", port, e);
                        std::process::exit(1);
                    }
                };

                // Consensus loop. `drive` panics if an earlier panic left the node
                // state unusable; the supervisor below then stops the process.
                let peer_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let peers_seen = peer_count.clone();
                let forger = rt.spawn(async move {
                    let mut interval = tokio::time::interval(thunder_network::p2p::DRIVE_INTERVAL);
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        interval.tick().await;
                        peers_seen.store(p2p.peer_count(), std::sync::atomic::Ordering::Relaxed);
                        for block in tokio::task::block_in_place(|| p2p.drive()) {
                            println!(
                                "\n  🔨 BLOCK #{} | {} txns | Hash: 0x{} | {} peers",
                                block.header.height,
                                block.transactions.len(),
                                &hex::encode(block.hash())[0..10],
                                p2p.peer_count()
                            );
                        }
                    }
                });
                rt.spawn(async move {
                    if forger.await.is_err() {
                        eprintln!("  ❌ Block forger panicked; shutting down.");
                        std::process::exit(1);
                    }
                });

                // Mount the HTTP JSON-RPC Server
                let served = rt.block_on(thunder_rpc::start_server(
                    rpc_ip,
                    rpc_port,
                    shared_node,
                    thunder_rpc::RpcOptions {
                        faucet,
                        faucet_limits,
                        cors_origins: rpc_cors_origins,
                        peer_count,
                        trusted_proxies: rpc_trusted_proxies,
                    },
                ));
                if let Err(e) = served {
                    eprintln!("  ❌ JSON-RPC on {}:{} failed: {}", rpc_ip, rpc_port, e);
                    std::process::exit(1);
                }
            }
            NodeCommands::Keystore {
                out,
                secret_file,
                password_file,
            } => exit_on_error(create_keystore(&out, secret_file, password_file)),
            NodeCommands::Genesis {
                chain_id,
                validators,
                validator_stake,
                validator_balance,
                accounts,
                min_stake,
                epoch_rounds,
                block_subsidy,
                slash_percent,
                unbonding_epochs,
                treasury,
                developer_share,
                delegation_commission,
                out,
                timestamp,
            } => {
                let n = validators.len() as u64;
                let mut genesis = Genesis::new(chain_id, validators);
                genesis.timestamp = timestamp.unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs())
                });
                for validator in &mut genesis.validators {
                    validator.stake = validator_stake.unwrap_or(DEFAULT_TOTAL_STAKE / n);
                    validator.balance = validator_balance.unwrap_or(DEFAULT_TOTAL_BALANCE / n);
                }
                genesis.accounts = accounts;
                genesis.params.min_stake = min_stake;
                genesis.params.epoch_rounds = epoch_rounds;
                genesis.params.block_subsidy = block_subsidy;
                genesis.params.slash_percent = slash_percent;
                genesis.params.unbonding_epochs = unbonding_epochs;
                genesis.params.treasury = match treasury.as_deref().map(parse_address).transpose() {
                    Ok(treasury) => treasury,
                    Err(e) => {
                        eprintln!("❌ --treasury: {}", e);
                        std::process::exit(2);
                    }
                };
                if genesis.params.treasury.is_none() {
                    println!("⚠ No --treasury: half of every block's subsidy and tips is burned.");
                }
                genesis.params.developer_share_percent = developer_share;
                genesis.params.delegation_commission_percent = delegation_commission;
                let network_id = match genesis.network_id() {
                    Ok(id) => id,
                    Err(e) => {
                        eprintln!("❌ {}", e);
                        std::process::exit(2);
                    }
                };
                // Never overwrite: nodes with the old file would be cut off.
                if let Err(e) = write_new_file(&out, &genesis) {
                    eprintln!("❌ {}", e);
                    std::process::exit(1);
                }
                if chain_id == thunder_network::genesis::DEFAULT_CHAIN_ID {
                    println!(
                        "⚠ Chain id {} is the Thunder testnet's. Transactions signed for one",
                        chain_id
                    );
                    println!(
                        "  network with it are valid on the other. Use another id unless this"
                    );
                    println!("  file replaces the testnet.");
                }
                println!("✅ Wrote {}. Give the same file to every node.", out);
                println!("  Network id : {}", hex_id(&network_id));
                println!("  Chain id   : {}", chain_id);
                println!("  Publish the network id: operators start with");
                println!(
                    "    --genesis {} --genesis-hash {}",
                    out,
                    hex_id(&network_id)
                );
            }
            NodeCommands::Status { rpc_url } => {
                let payload = serde_json::json!({
                    "jsonrpc": "2.0", "method": "thunder_nodeStatus", "params": {}, "id": 1
                });
                let reply = reqwest::blocking::Client::new()
                    .post(&rpc_url)
                    .json(&payload)
                    .send()
                    .and_then(|r| r.json::<serde_json::Value>());
                let status = match reply {
                    Ok(json) => match json.get("result") {
                        Some(result) => result.clone(),
                        None => {
                            eprintln!(
                                "❌ The node answered with an error: {:?}",
                                json.get("error")
                            );
                            std::process::exit(1);
                        }
                    },
                    Err(e) => {
                        eprintln!("❌ No node answers at {}: {}", rpc_url, e);
                        std::process::exit(1);
                    }
                };
                let field = |name: &str| status.get(name).cloned().unwrap_or_default();
                println!("⚡ Thunder Blockchain — Node Status");
                println!(
                    "  Network      : {}",
                    field("network_id").as_str().unwrap_or("?")
                );
                println!("  Chain ID     : {}", field("chain_id"));
                println!("  Chain Height : {}", field("height"));
                println!(
                    "  Epoch        : {} (round {})",
                    field("epoch"),
                    field("round")
                );
                println!("  Peers        : {}", field("peers"));
                println!("  Mempool      : {} transactions", field("mempool"));
                println!(
                    "  Role         : {} (committee of {})",
                    if field("is_validator").as_bool() == Some(true) {
                        "validator"
                    } else {
                        "observer"
                    },
                    field("committee_size")
                );
                println!(
                    "  Faucet       : {}",
                    if field("faucet").as_bool() == Some(true) {
                        "on"
                    } else {
                        "off"
                    }
                );
            }
        },

        // ── Wallet and Transaction Commands ────────────────────────────
        Commands::Wallet { rpc, action } => exit_on_error(run_wallet(&rpc, action)),
        Commands::Tx { rpc, action } => exit_on_error(run_tx(&rpc, action)),

        // ── Contract Commands ──────────────────────────────────────────
        Commands::Contract { rpc, action } => match action {
            ContractCommands::Compile { file } => {
                println!("⚡ Compiling {}", file);
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

                match std::fs::read_to_string(&file) {
                    Ok(source) => match compile_source(&source) {
                        Ok(compiled) => {
                            println!("  ✅ Compilation successful!");
                            println!("  Contract     : {}", compiled.name);
                            println!("  Instructions : {}", compiled.instructions.len());
                            println!(
                                "  Functions    : {:?}",
                                compiled.function_table.keys().collect::<Vec<_>>()
                            );
                            println!("  State Slots  : {:?}", compiled.state_slots);
                        }
                        Err(e) => {
                            println!("  ❌ Compilation failed: {}", e);
                        }
                    },
                    Err(e) => {
                        println!("  ❌ Could not read file: {}", e);
                    }
                }
            }
            ContractCommands::Deploy { file, gas_limit } => {
                exit_on_error(run_tx(&rpc, TxCommands::Deploy { file, gas_limit }))
            }
            ContractCommands::Verify {
                address,
                path,
                api_url,
            } => {
                println!("⚡ Verifying contract at {} using {}", address, path);

                match std::fs::read_to_string(&path) {
                    Ok(source) => {
                        let client = reqwest::blocking::Client::new();
                        let payload = serde_json::json!({
                            "address": address,
                            "sourceCode": source,
                        });

                        let url = format!("{}/api/contract/verify", api_url.trim_end_matches('/'));
                        println!("  📡 Sending request to {}...", url);

                        match client.post(&url).json(&payload).send() {
                            Ok(response) => {
                                if response.status().is_success() {
                                    println!("  ✅ Contract successfully verified and published to Explorer!");
                                } else {
                                    let status = response.status();
                                    let body = response.text().unwrap_or_default();
                                    println!("  ❌ Verification failed ({}): {}", status, body);
                                }
                            }
                            Err(e) => {
                                println!("  ❌ Failed to connect to Explorer API: {}", e);
                            }
                        }
                    }
                    Err(e) => {
                        println!("  ❌ Could not read file: {}", e);
                    }
                }
            }
            ContractCommands::Run {
                file,
                function,
                args,
            } => {
                println!("⚡ Running {}.{}()", file, function);
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

                match std::fs::read_to_string(&file) {
                    Ok(source) => match compile_source(&source) {
                        Ok(compiled) => {
                            println!(
                                "  ✅ Compiled {} ({} instructions)",
                                compiled.name,
                                compiled.instructions.len()
                            );

                            // Find the function entry point.
                            let params = compiled
                                .function_params
                                .get(&function)
                                .copied()
                                .unwrap_or(0);
                            if let Some(&entry) = compiled.function_table.get(&function) {
                                if args.len() != params {
                                    println!(
                                        "  ❌ {function}() takes {params} arguments, not {}: give each with --arg",
                                        args.len()
                                    );
                                    std::process::exit(1);
                                }
                                let ctx = ExecutionContext {
                                    caller: [1u8; 32],
                                    contract_address: [2u8; 32],
                                    value: 0,
                                    timestamp: 1000,
                                    block_height: 1,
                                };

                                // Start at the function itself: calls inside
                                // the code jump to absolute positions.
                                let mut vm = ThunderVm::new(
                                    compiled.instructions.clone(),
                                    ctx,
                                    10_000_000,
                                    1,
                                    BTreeMap::new(),
                                );
                                vm.set_pc(entry);
                                vm.set_args(&args);

                                match vm.execute() {
                                    Ok(result) => {
                                        println!("  Gas Used     : {}", result.gas_used);
                                        if let Some(val) = result.return_value {
                                            println!("  Return Value : {}", val);
                                        }
                                        if result.reverted {
                                            println!(
                                                "  ⚠ Execution reverted: {}",
                                                result.revert_reason.unwrap_or_default()
                                            );
                                        } else {
                                            println!("  ✅ Execution successful!");
                                        }
                                        for log in &result.logs {
                                            let topics: Vec<String> = log
                                                .topics
                                                .iter()
                                                .map(|t| format!("{t:#x}"))
                                                .collect();
                                            println!(
                                                "  Event        : topics [{}], data {:#x}",
                                                topics.join(", "),
                                                log.data
                                            );
                                        }
                                        if !result.storage.is_empty() {
                                            println!(
                                                "  Storage      : {} slots written",
                                                result.storage.len()
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        println!("  ❌ VM Error: {}", e);
                                    }
                                }
                            } else {
                                println!(
                                    "  ❌ Function '{}' not found. Available: {:?}",
                                    function,
                                    compiled.function_table.keys().collect::<Vec<_>>()
                                );
                            }
                        }
                        Err(e) => {
                            println!("  ❌ Compilation failed: {}", e);
                        }
                    },
                    Err(e) => {
                        println!("  ❌ Could not read file: {}", e);
                    }
                }
            }
        },
    }
}

fn exit_on_error(result: Result<(), String>) {
    if let Err(e) = result {
        eprintln!("  ❌ {}", e);
        std::process::exit(1);
    }
}

fn run_wallet(args: &RpcArgs, action: WalletCommands) -> Result<(), String> {
    match action {
        WalletCommands::GenerateSeed => {
            let mnemonic = thunder_core::crypto::generate_mnemonic();
            println!("{{ \"mnemonic\": \"{}\" }}", mnemonic);
        }
        WalletCommands::DeriveAddress { seed, index } => {
            let kp = thunder_core::crypto::derive_keypair_from_seed(&seed, index)
                .map_err(|e| format!("Error deriving address: {}", e))?;
            let serializable = SerializableKeyPair::from(&kp);
            let json = serde_json::json!({
                "address": serializable.address,
                "public_key": serializable.public_key,
                "private_key": serializable.secret_key
            });
            println!("{}", json);
        }
        WalletCommands::Create => {
            let kp = KeyPair::generate();
            let serializable = SerializableKeyPair::from(&kp);
            println!("⚡ New Thunder Wallet Created");
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            println!("  Address    : {}", serializable.address);
            println!("  Public Key : {}", serializable.public_key);
            println!("  Secret Key : {}", serializable.secret_key);
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            println!("  ⚠ SAVE YOUR SECRET KEY! It cannot be recovered.");
        }
        WalletCommands::Balance { address } => {
            let balance = Rpc::new(&args.rpc_url).balance(&address)?;
            println!("  ✅ Balance of {}: {} THDR", address, format_thdr(balance));
        }
        WalletCommands::Login => login(args)?,
    }
    Ok(())
}

/// The interactive wallet console.
fn login(args: &RpcArgs) -> Result<(), String> {
    println!("⚡ Thunder Interactive Wallet ⚡");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    let key_pair = prompt_for_keypair(args)?;
    let me = address_to_hex(&key_pair.address());
    let signer = Signer::connect(args)?;
    let min_stake = signer
        .rpc
        .system_info()?
        .get("params")
        .and_then(|p| p.get("min_stake"))
        .and_then(|m| m.as_str())
        .and_then(|m| m.parse().ok())
        .unwrap_or(DEFAULT_MIN_STAKE);
    println!("  ✅ Logged in as {} on chain {}\n", me, signer.chain_id);

    loop {
        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
        println!("  [1] Check Balance");
        println!("  [2] Request Testnet THDR (Faucet)");
        println!("  [3] Send THDR");
        println!(
            "  [4] Stake {} THDR (become a validator)",
            format_thdr(min_stake)
        );
        println!("  [5] Exit");
        let outcome = match read_line("  > Choose an option (1-5): ").as_str() {
            "1" => signer
                .rpc
                .balance(&me)
                .map(|b| format!("💰 Balance: {} THDR", format_thdr(b))),
            "2" => parse_thdr(&read_line("  ↳ Amount of testnet THDR to request: ")).and_then(|amount| {
                signer
                    .rpc
                    .call(
                        "thunder_requestFaucet",
                        serde_json::json!({ "address": me, "amount": amount.to_string() }),
                    )
                    .map(|r| format!("✅ Faucet paid. Tx hash: {}", r["tx_hash"].as_str().unwrap_or("")))
            }),
            "3" => (|| {
                let to = parse_address(&read_line("  ↳ Recipient address (0x...): "))?;
                let amount = parse_thdr(&read_line("  ↳ Amount (THDR): "))?;
                let hash = send_transfer(&signer, &key_pair, to, amount, None)?;
                Ok(format!("✅ Transaction submitted. Hash: {}", hash))
            })(),
            "4" => send_stake(&signer, &key_pair, min_stake, 0, 200_000).map(|hash| {
                format!(
                    "✅ Stake submitted: {}\n  Your key joins the validator committee in the next epoch.\n  \
                     Run a node of this network with this key from now on:\n    \
                     thunder-cli node start --secret-file <key file> --genesis <genesis.json> --bootnode <host:port>",
                    hash
                )
            }),
            "5" => {
                println!("  👋 Exiting Wallet Console.");
                return Ok(());
            }
            _ => Err("Invalid option, please try again.".to_string()),
        };
        match outcome {
            Ok(text) => println!("  {}", text),
            Err(e) => println!("  ❌ {}", e),
        }
    }
}

fn send_transfer(
    signer: &Signer,
    key_pair: &KeyPair,
    to: thunder_core::crypto::Address,
    amount: u64,
    gas_limit: Option<u64>,
) -> Result<String, String> {
    let nonce = signer.nonce(&key_pair.address())?;
    let mut tx = thunder_core::transaction::Transaction::new_transfer(
        signer.chain_id,
        nonce,
        key_pair.address(),
        to,
        amount,
        0,
        signer.gas_price,
    );
    tx.gas_limit = gas_limit.unwrap_or_else(|| tx.intrinsic_gas());
    signer.send(tx, key_pair)
}

fn send_stake(
    signer: &Signer,
    key_pair: &KeyPair,
    amount: u64,
    duration: u32,
    gas_limit: u64,
) -> Result<String, String> {
    let pool = signer.rpc.system_contract("StakingPool")?;
    let nonce = signer.nonce(&key_pair.address())?;
    let tx = thunder_core::transaction::Transaction::new_stake(
        signer.chain_id,
        nonce,
        key_pair.address(),
        pool,
        amount,
        duration,
        gas_limit,
        signer.gas_price,
    );
    signer.send(tx, key_pair)
}

fn run_tx(args: &RpcArgs, action: TxCommands) -> Result<(), String> {
    // Check everything that needs no key or node first.
    let bytecode = match &action {
        TxCommands::Deploy { file, .. } => {
            let source = std::fs::read_to_string(file)
                .map_err(|e| format!("Cannot read {}: {}", file, e))?;
            let compiled =
                compile_source(&source).map_err(|e| format!("Compilation failed: {}", e))?;
            Some(bincode::serialize(&compiled).map_err(|e| e.to_string())?)
        }
        _ => None,
    };
    let to = match &action {
        TxCommands::Send { to, .. } | TxCommands::Call { to, .. } => Some(parse_address(to)?),
        _ => None,
    };
    let signer = Signer::connect(args)?;
    let key_pair = prompt_for_keypair(args)?;
    let from = key_pair.address();
    println!(
        "  ↳ Signing as {} for chain {} at {} nano-THDR/gas",
        address_to_hex(&from),
        signer.chain_id,
        signer.gas_price
    );
    let (what, hash) = match action {
        TxCommands::Send {
            amount, gas_limit, ..
        } => (
            format!("Transfer of {} THDR", format_thdr(amount)),
            send_transfer(&signer, &key_pair, to.expect("checked"), amount, gas_limit)?,
        ),
        TxCommands::Stake {
            amount,
            duration,
            gas_limit,
        } => (
            format!("Stake of {} THDR", format_thdr(amount)),
            send_stake(&signer, &key_pair, amount, duration, gas_limit)?,
        ),
        TxCommands::Delegate {
            validator,
            amount,
            gas_limit,
        } => {
            let validator = parse_address(&validator)?;
            let pool = signer.rpc.system_contract("StakingPool")?;
            let tx = thunder_core::transaction::Transaction::new_delegate(
                signer.chain_id,
                signer.nonce(&from)?,
                from,
                pool,
                validator,
                amount,
                gas_limit,
                signer.gas_price,
            );
            (
                format!(
                    "Delegation of {} THDR to {}",
                    format_thdr(amount),
                    thunder_core::crypto::address_to_hex(&validator)
                ),
                signer.send(tx, &key_pair)?,
            )
        }
        TxCommands::Unstake { gas_limit } => {
            let pool = signer.rpc.system_contract("StakingPool")?;
            let tx = thunder_core::transaction::Transaction::new_unstake(
                signer.chain_id,
                signer.nonce(&from)?,
                from,
                pool,
                gas_limit,
                signer.gas_price,
            );
            ("Unstake".to_string(), signer.send(tx, &key_pair)?)
        }
        TxCommands::Deploy { gas_limit, .. } => {
            let mut tx = thunder_core::transaction::Transaction::new_deploy(
                signer.chain_id,
                signer.nonce(&from)?,
                from,
                bytecode.expect("compiled above"),
                0,
                signer.gas_price,
            );
            tx.gas_limit = gas_limit.unwrap_or_else(|| tx.intrinsic_gas() + 2_000_000);
            ("Contract deploy".to_string(), signer.send(tx, &key_pair)?)
        }
        TxCommands::Call {
            function,
            amount,
            gas_limit,
            args,
            ..
        } => {
            let tx = thunder_core::transaction::Transaction::new_call(
                signer.chain_id,
                signer.nonce(&from)?,
                from,
                to.expect("checked"),
                amount,
                thunder_vm::abi::encode_call(&function, &args),
                gas_limit,
                signer.gas_price,
            );
            (
                format!("Call of {}()", function),
                signer.send(tx, &key_pair)?,
            )
        }
    };
    println!("  ✅ {} submitted.", what);
    println!("  tx_hash : {}", hash);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_thdr_amounts() {
        for (text, nano) in [
            ("1", 1_000_000_000),
            ("2.5", 2_500_000_000),
            ("0.000000001", 1),
            (".5", 500_000_000),
            ("1000", 1_000_000_000_000),
            ("0", 0),
        ] {
            assert_eq!(parse_thdr(text), Ok(nano), "{text}");
        }
        for bad in [
            "",
            ".",
            "abc",
            "1.2.3",
            "-1",
            "1e3",
            "0.0000000001",
            "18446744074",
        ] {
            assert!(parse_thdr(bad).is_err(), "{bad}");
        }
        assert_eq!(format_thdr(2_500_000_000), "2.5");
        assert_eq!(format_thdr(1), "0.000000001");
        assert_eq!(format_thdr(1_000_000_000_000_000_000), "1000000000");
        assert_eq!(format_thdr(0), "0");
    }

    #[test]
    fn test_genesis_flag_defaults_are_the_library_defaults() {
        use clap::CommandFactory;
        let cli = Cli::command();
        let genesis = cli
            .find_subcommand("node")
            .and_then(|n| n.find_subcommand("genesis"))
            .unwrap();
        let default = |name: &str| {
            let arg = genesis
                .get_arguments()
                .find(|a| a.get_id() == name)
                .unwrap();
            arg.get_default_values()[0].to_str().unwrap().to_string()
        };
        assert_eq!(parse_thdr(&default("min_stake")), Ok(DEFAULT_MIN_STAKE));
        assert_eq!(
            parse_thdr(&default("block_subsidy")),
            Ok(thunder_network::genesis::DEFAULT_BLOCK_SUBSIDY)
        );
    }

    #[test]
    fn test_genesis_accounts_are_parsed_exactly() {
        let address = address_to_hex(&KeyPair::generate().address());
        let account = parse_account(&format!("{address}=2.5")).unwrap();
        assert_eq!((account.address, account.balance), (address, 2_500_000_000));
        assert!(parse_account("0x12=1").is_err());
        assert!(parse_account("no-equals").is_err());
    }
}
