// ---------------------------------------------------------------------------
//  Thunder Blockchain — CLI Entry Point
// ---------------------------------------------------------------------------
//  Command-line interface for running a Thunder node, managing wallets,
//  sending transactions, and deploying smart contracts.
// ---------------------------------------------------------------------------

use clap::{Parser, Subcommand};

use std::collections::BTreeMap;

use thunder_core::crypto::{address_to_hex, KeyPair, SerializableKeyPair};
use thunder_lang::compiler::compile_source;
use thunder_network::genesis::{Genesis, DEFAULT_CHAIN_ID};
use thunder_network::node::{Node, NodeConfig};
use thunder_network::p2p::{P2p, P2pConfig};
use thunder_vm::opcode::Instruction;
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
        #[command(subcommand)]
        action: WalletCommands,
    },
    /// Transaction operations.
    Tx {
        #[command(subcommand)]
        action: TxCommands,
    },
    /// Smart contract operations.
    Contract {
        #[command(subcommand)]
        action: ContractCommands,
    },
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
        /// node runs a private network of its own, as the only validator.
        #[arg(long)]
        genesis: Option<String>,
        /// Node secret (hex or seed phrase). Prefer --secret-file or the
        /// THUNDER_NODE_SECRET environment variable: command-line arguments
        /// are visible to other users via `ps` and shell history.
        #[arg(short, long)]
        secret: Option<String>,
        /// Path to a file containing the node secret (hex or seed phrase).
        #[arg(long)]
        secret_file: Option<String>,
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
        /// Web origin whose pages may call the RPC from a browser, such as
        /// https://explorer.example. Can be repeated; "*" allows every site.
        /// By default no web page can; browser extensions are not affected.
        #[arg(long = "rpc-cors-origin")]
        rpc_cors_origins: Vec<String>,
    },
    /// Create a genesis file. Every node of the network must use the same one.
    Genesis {
        /// Public key (hex) of an initial validator. Can be repeated; the
        /// initial supply is split equally between them.
        #[arg(long = "validator", required = true)]
        validators: Vec<String>,
        #[arg(long, default_value_t = DEFAULT_CHAIN_ID)]
        chain_id: u64,
        #[arg(long, default_value = "genesis.json")]
        out: String,
        /// Start time of the network, in Unix seconds. Default: now. It is
        /// part of the genesis block, so it is fixed once the file is shared.
        #[arg(long)]
        timestamp: Option<u64>,
    },
    /// Show the status of the node running on this machine.
    Status {
        #[arg(long, default_value = "http://127.0.0.1:8080")]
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
        #[arg(short, long, default_value_t = 21000)]
        gas_limit: u64,
    },
    /// Stake coins to become a validator.
    Stake {
        /// In THDR, e.g. 2.5 (up to 9 decimals).
        #[arg(short, long, value_parser = parse_thdr)]
        amount: u64,
        #[arg(short, long, default_value_t = 0)]
        duration: u32,
        #[arg(short, long, default_value_t = 200_000)]
        gas_limit: u64,
    },
    /// Unstake coins to exit the validator set.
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
    /// Deploy a compiled contract.
    Deploy {
        /// Path to the .thunder file.
        file: String,
    },
    /// Execute a ThunderScript file in a local VM (for testing).
    Run {
        /// Path to the .thunder file.
        file: String,
        /// Function to call.
        #[arg(short, long, default_value = "init")]
        function: String,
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
fn load_node_secret(secret: Option<String>, secret_file: Option<String>) -> Result<String, String> {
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
    serde_json::from_str(&json).map_err(|e| format!("Invalid genesis {}: {}", path, e))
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

/// Ask the node for the next nonce of `address` (includes pending mempool txs).
const NANO_PER_THDR: u64 = 1_000_000_000;

/// Parse an amount in THDR ("2.5", "1000", "0.000000001") into nano-THDR,
/// exactly: no floating point.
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

fn fetch_next_nonce(
    client: &reqwest::blocking::Client,
    rpc_url: &str,
    address: &thunder_core::crypto::Address,
) -> Result<u64, String> {
    let payload = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "thunder_getNonce",
        "params": { "address": address_to_hex(address) },
        "id": 1
    });
    let res = client
        .post(rpc_url)
        .json(&payload)
        .send()
        .map_err(|e| format!("Failed to fetch nonce: {}", e))?;
    let json: serde_json::Value = res
        .json()
        .map_err(|e| format!("Invalid nonce response: {}", e))?;
    json.get("result")
        .and_then(|r| r.get("nonce"))
        .and_then(|n| n.as_u64())
        .ok_or_else(|| format!("RPC did not return a nonce: {:?}", json.get("error")))
}

/// Build, sign and submit a Stake transaction; returns the tx hash.
fn submit_stake_tx(
    client: &reqwest::blocking::Client,
    rpc_url: &str,
    key_pair: &KeyPair,
    amount: u64,
    duration: u32,
    gas_limit: u64,
) -> Result<String, String> {
    let sys_payload = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "thunder_getSystemInfo",
        "params": {},
        "id": 1
    });
    let res = client
        .post(rpc_url)
        .json(&sys_payload)
        .send()
        .map_err(|e| format!("Failed to fetch system info: {}", e))?;
    let json: serde_json::Value = res.json().unwrap_or_default();
    let pool_hex = json
        .get("result")
        .and_then(|r| r.get("system_contracts"))
        .and_then(|c| c.get("StakingPool"))
        .and_then(|a| a.as_str())
        .ok_or("StakingPool contract not found in system info")?;
    let pool = thunder_core::crypto::address_from_hex(pool_hex)
        .map_err(|_| "Invalid StakingPool address".to_string())?;

    let nonce = fetch_next_nonce(client, rpc_url, &key_pair.address())?;
    let mut tx = thunder_core::transaction::Transaction::new_stake(
        100,
        nonce,
        key_pair.address(),
        pool,
        amount,
        duration,
        gas_limit,
        1,
    );
    tx.sign(key_pair);
    let hex_data = hex::encode(bincode::serialize(&tx).map_err(|e| e.to_string())?);
    let payload = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "thunder_sendTransaction",
        "params": { "data": hex_data },
        "id": 1
    });
    let res = client
        .post(rpc_url)
        .json(&payload)
        .send()
        .map_err(|e| format!("Failed to submit stake: {}", e))?;
    let json: serde_json::Value = res.json().unwrap_or_default();
    match json
        .get("result")
        .and_then(|r| r.get("tx_hash"))
        .and_then(|h| h.as_str())
    {
        Some(h) => Ok(h.to_string()),
        None => Err(format!("{:?}", json.get("error"))),
    }
}

fn prompt_for_keypair() -> Option<KeyPair> {
    use std::io::{self, Write};
    print!("  [🔑] Enter Wallet Seed Phrase (or Hex Secret Key): ");
    io::stdout().flush().unwrap();
    let mut input = String::new();
    io::stdin().read_line(&mut input).unwrap();
    let input = input.trim();

    if input.contains(' ') {
        // It's likely a 12- or 24-word seed phrase
        match thunder_core::crypto::derive_keypair_from_seed(input, 0) {
            Ok(kp) => Some(kp),
            Err(e) => {
                println!("  ❌ Error: {}", e);
                None
            }
        }
    } else {
        // Assume it's a hex secret key
        let secret_bytes = match hex::decode(input) {
            Ok(b) if b.len() == 32 => {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&b);
                arr
            }
            _ => {
                println!("  ❌ Error: Invalid seed phrase or secret key format.");
                return None;
            }
        };
        Some(thunder_core::crypto::KeyPair::from_secret_bytes(
            &secret_bytes,
        ))
    }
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
                secret,
                secret_file,
                rpc_port,
                rpc_host,
                faucet,
                faucet_max,
                faucet_cooldown,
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

                let secret = match load_node_secret(secret, secret_file) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("  ❌ {}", e);
                        eprintln!("     Provide a node key with --secret-file <path> or the");
                        eprintln!("     THUNDER_NODE_SECRET environment variable.");
                        eprintln!("     Create one with: thunder-cli wallet create");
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

                let genesis = match genesis.map(|path| read_genesis(&path)) {
                    None => Genesis::single(&key_pair),
                    Some(Ok(genesis)) => genesis,
                    Some(Err(e)) => {
                        eprintln!("  ❌ {}", e);
                        std::process::exit(1);
                    }
                };
                let config = NodeConfig {
                    data_dir: data_dir.clone(),
                };
                let node = match Node::open(key_pair, config, &genesis) {
                    Ok(node) => node,
                    Err(e) => {
                        eprintln!("  ❌ Cannot open {}: {}", data_dir, e);
                        std::process::exit(1);
                    }
                };

                println!("  Status       : ✅ Node ready");
                println!(
                    "  Network      : 0x{}",
                    &hex::encode(node.network_id())[..16]
                );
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

                let chain_id = node.chain_id;
                let shared_node = std::sync::Arc::new(std::sync::RwLock::new(node));
                let rt = tokio::runtime::Runtime::new().unwrap();

                let p2p_config = P2pConfig {
                    listen: std::net::SocketAddr::new(p2p_ip, port),
                    bootnodes: bootnode,
                    max_peers: 50,
                };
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
                    let mut interval =
                        tokio::time::interval(tokio::time::Duration::from_millis(50));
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
                let genesis_addr = genesis_addr.clone();
                let served = rt.block_on(thunder_rpc::start_server(
                    rpc_ip,
                    rpc_port,
                    chain_id,
                    genesis_addr,
                    shared_node,
                    thunder_rpc::RpcOptions {
                        faucet,
                        faucet_limits,
                        cors_origins: rpc_cors_origins,
                        peer_count,
                    },
                ));
                if let Err(e) = served {
                    eprintln!("  ❌ JSON-RPC on {}:{} failed: {}", rpc_ip, rpc_port, e);
                    std::process::exit(1);
                }
            }
            NodeCommands::Genesis {
                validators,
                chain_id,
                out,
                timestamp,
            } => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let genesis = Genesis {
                    timestamp: timestamp.unwrap_or(now),
                    ..Genesis::new(chain_id, validators)
                };
                let json = serde_json::to_string_pretty(&genesis).expect("serialize genesis");
                // Never overwrite: nodes with the old file would be cut off.
                let written = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&out)
                    .and_then(|mut f| std::io::Write::write_all(&mut f, json.as_bytes()));
                match written {
                    Ok(()) => println!("✅ Wrote {}. Give the same file to every node.", out),
                    Err(e) => {
                        eprintln!("❌ Cannot write {}: {}", out, e);
                        std::process::exit(1);
                    }
                }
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

        // ── Wallet Commands ────────────────────────────────────────────
        Commands::Wallet { action } => match action {
            WalletCommands::GenerateSeed => {
                let mnemonic = thunder_core::crypto::generate_mnemonic();
                println!("{{ \"mnemonic\": \"{}\" }}", mnemonic);
            }
            WalletCommands::DeriveAddress { seed, index } => {
                match thunder_core::crypto::derive_keypair_from_seed(&seed, index) {
                    Ok(kp) => {
                        let serializable = SerializableKeyPair::from(&kp);
                        let json = serde_json::json!({
                            "address": serializable.address,
                            "public_key": serializable.public_key,
                            "private_key": serializable.secret_key
                        });
                        println!("{}", json);
                    }
                    Err(e) => {
                        eprintln!("Error deriving address: {}", e);
                    }
                }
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
            WalletCommands::Login => {
                println!("⚡ Thunder Interactive Wallet ⚡");
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                print!("  [🔑] Enter Secret Key (Hex): ");
                std::io::Write::flush(&mut std::io::stdout()).unwrap();
                let mut secret_input = String::new();
                std::io::stdin().read_line(&mut secret_input).unwrap();
                let secret_input = secret_input.trim();

                let secret_array = match hex::decode(secret_input) {
                    Ok(b) if b.len() == 32 => {
                        let mut arr = [0u8; 32];
                        arr.copy_from_slice(&b);
                        arr
                    }
                    _ => {
                        println!("  ❌ Invalid Secret Key format (must be 32 bytes hex).");
                        return;
                    }
                };
                let key_pair = KeyPair::from_secret_bytes(&secret_array);
                let my_address = hex::encode(key_pair.address());
                println!("  ✅ Logged in as: 0x{}\n", my_address);

                let rpc_url = "http://127.0.0.1:8080";
                let client = reqwest::blocking::Client::new();

                loop {
                    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                    println!("  [1] Check Balance");
                    println!("  [2] Request Testnet THDR (Faucet)");
                    println!("  [3] Send THDR");
                    println!("  [4] Stake 1,000 THDR (become a validator)");
                    println!("  [5] Exit");
                    print!("  > Choose an option (1-5): ");
                    std::io::Write::flush(&mut std::io::stdout()).unwrap();

                    let mut choice = String::new();
                    std::io::stdin().read_line(&mut choice).unwrap();
                    match choice.trim() {
                        "1" => {
                            let payload = serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "thunder_getBalance",
                                "params": { "address": format!("0x{}", my_address) },
                                "id": 1
                            });
                            match client.post(rpc_url).json(&payload).send() {
                                Ok(res) => {
                                    let json: serde_json::Value = res.json().unwrap_or_default();
                                    let bal_str = json
                                        .get("result")
                                        .and_then(|r| r.get("balance"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("0");
                                    let bal_u64: u64 = bal_str.parse().unwrap_or(0);
                                    println!("  💰 Balance: {} THDR", format_thdr(bal_u64));
                                }
                                Err(e) => println!("  ❌ RPC Error: {}", e),
                            }
                        }
                        "2" => {
                            print!("  ↳ Enter amount of Testnet THDR to request: ");
                            std::io::Write::flush(&mut std::io::stdout()).unwrap();
                            let mut req_am_str = String::new();
                            std::io::stdin().read_line(&mut req_am_str).unwrap();
                            let nano_requested = match parse_thdr(&req_am_str) {
                                Ok(n) => n,
                                Err(e) => {
                                    println!("  ❌ {}", e);
                                    continue;
                                }
                            };
                            println!(
                                "  ↳ Requesting {} THDR from the faucet...",
                                format_thdr(nano_requested)
                            );

                            // Dynamic Gas Price Oracles
                            let gas_payload = serde_json::json!({ "jsonrpc": "2.0", "method": "thunder_gasPrice", "id": 1 });
                            let dynamic_gas_price =
                                match client.post(rpc_url).json(&gas_payload).send() {
                                    Ok(res) => res
                                        .json::<serde_json::Value>()
                                        .unwrap_or_default()
                                        .get("result")
                                        .and_then(|r| r.get("gas_price"))
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(1),
                                    Err(_) => 1,
                                };

                            let payload = serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "thunder_requestFaucet",
                                "params": { "address": format!("0x{}", my_address), "amount": nano_requested, "gas_price": dynamic_gas_price },
                                "id": 1
                            });
                            match client.post(rpc_url).json(&payload).send() {
                                Ok(res) => {
                                    let json: serde_json::Value = res.json().unwrap_or_default();
                                    if let Some(res) = json.get("result") {
                                        println!(
                                            "  ✅ Faucet Success! Tx Hash: {}",
                                            res.get("tx_hash")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("")
                                        );
                                    } else {
                                        println!("  ❌ Faucet Failed: {:?}", json.get("error"));
                                    }
                                }
                                Err(e) => println!("  ❌ Connection Error: {}", e),
                            }
                        }
                        "3" => {
                            print!("  ↳ Enter Recipient Address (0x...): ");
                            std::io::Write::flush(&mut std::io::stdout()).unwrap();
                            let mut to_str = String::new();
                            std::io::stdin().read_line(&mut to_str).unwrap();
                            let to_str = to_str.trim();

                            print!("  ↳ Enter Amount (THDR): ");
                            std::io::Write::flush(&mut std::io::stdout()).unwrap();
                            let mut am_str = String::new();
                            std::io::stdin().read_line(&mut am_str).unwrap();
                            let nano_amount = match parse_thdr(&am_str) {
                                Ok(n) => n,
                                Err(e) => {
                                    println!("  ❌ {}", e);
                                    continue;
                                }
                            };

                            if let Ok(to_addr) = thunder_core::crypto::address_from_hex(to_str) {
                                let next_nonce = match fetch_next_nonce(
                                    &reqwest::blocking::Client::new(),
                                    "http://127.0.0.1:8080",
                                    &key_pair.address(),
                                ) {
                                    Ok(n) => n,
                                    Err(e) => {
                                        println!("  ❌ {}", e);
                                        continue;
                                    }
                                };

                                // Fetch Congestion Difficulty
                                let gas_payload = serde_json::json!({ "jsonrpc": "2.0", "method": "thunder_gasPrice", "id": 1 });
                                let dynamic_gas_price =
                                    match client.post(rpc_url).json(&gas_payload).send() {
                                        Ok(res) => res
                                            .json::<serde_json::Value>()
                                            .unwrap_or_default()
                                            .get("result")
                                            .and_then(|r| r.get("gas_price"))
                                            .and_then(|v| v.as_u64())
                                            .unwrap_or(1),
                                        Err(_) => 1,
                                    };

                                let mut tx = thunder_core::transaction::Transaction::new_transfer(
                                    100,
                                    next_nonce,
                                    key_pair.address(),
                                    to_addr,
                                    nano_amount,
                                    21000,
                                    dynamic_gas_price,
                                );
                                tx.sign(&key_pair);
                                let hex_data = hex::encode(bincode::serialize(&tx).unwrap());

                                let payload = serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "method": "thunder_sendTransaction",
                                    "params": { "data": hex_data },
                                    "id": 1
                                });
                                match client.post(rpc_url).json(&payload).send() {
                                    Ok(res) => {
                                        let json: serde_json::Value =
                                            res.json().unwrap_or_default();
                                        if let Some(result) = json.get("result") {
                                            println!(
                                                "  ✅ Transaction Submitted! Hash: {}",
                                                result
                                                    .get("tx_hash")
                                                    .and_then(|v| v.as_str())
                                                    .unwrap_or("")
                                            );
                                        } else {
                                            println!(
                                                "  ❌ JSON-RPC Error: {:?}",
                                                json.get("error")
                                            );
                                        }
                                    }
                                    Err(e) => println!("  ❌ Fallback Error: {}", e),
                                }
                            } else {
                                println!("  ❌ Invalid recipient address format.");
                            }
                        }

                        "4" => {
                            println!(
                                "  ⏳ Submitting a signed Stake transaction for 1,000 THDR..."
                            );

                            match submit_stake_tx(
                                &client,
                                rpc_url,
                                &key_pair,
                                1_000_000_000_000u64,
                                0,
                                200_000,
                            ) {
                                Ok(tx_hash) => {
                                    println!("  ✅ Stake transaction submitted: {}", tx_hash);
                                    println!("  Your key joins the validator committee in the next epoch.");
                                    println!("  Run it as a node of this network from now on:");
                                    println!(
                                        "    thunder-cli node start --secret-file <key file> \\"
                                    );
                                    println!(
                                        "      --genesis <genesis.json> --bootnode <host:port>"
                                    );
                                }
                                Err(e) => println!("  ❌ Staking Failed: {}", e),
                            }
                        }

                        "5" => {
                            println!("  👋 Exiting Wallet Console.");
                            break;
                        }
                        _ => println!("  ⚠ Invalid option, please try again."),
                    }
                }
            }
            WalletCommands::Balance { address } => {
                println!("⚡ Fetching Balance for {}", address);

                let rpc_url = "http://127.0.0.1:8080";
                let client = reqwest::blocking::Client::new();

                let payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_getBalance",
                    "params": { "address": address },
                    "id": 1
                });

                match client.post(rpc_url).json(&payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(result) = json.get("result") {
                            let bal = result
                                .get("balance")
                                .and_then(|v| v.as_str())
                                .unwrap_or("0");
                            match bal.parse::<u64>() {
                                Ok(nano) => println!("  ✅ Balance: {} THDR", format_thdr(nano)),
                                Err(_) => {
                                    println!("  ❌ Unexpected balance from the node: {}", bal)
                                }
                            }
                        } else {
                            println!("  ❌ RPC Error: {:?}", json.get("error"));
                        }
                    }
                    Err(e) => println!("  ❌ Failed to connect to node: {}", e),
                }
            }
        },

        // ── Transaction Commands ───────────────────────────────────────
        Commands::Tx { action } => match action {
            TxCommands::Send {
                to,
                amount,
                gas_limit,
            } => {
                println!("⚡ Initiating Transaction to {}", to);
                println!("  To authenticate, please provide your Wallet Secret Key.");

                let key_pair = match prompt_for_keypair() {
                    Some(kp) => kp,
                    None => return,
                };
                let to_addr = match thunder_core::crypto::address_from_hex(&to) {
                    Ok(addr) => addr,
                    Err(_) => {
                        println!("  ❌ Invalid Recipient Address.");
                        return;
                    }
                };

                println!(
                    "  ↳ Signing transaction as 0x{}...",
                    hex::encode(key_pair.address())
                );
                // Use the next sequential nonce from the node (replay protection).
                let next_nonce = match fetch_next_nonce(
                    &reqwest::blocking::Client::new(),
                    "http://127.0.0.1:8080",
                    &key_pair.address(),
                ) {
                    Ok(n) => n,
                    Err(e) => {
                        println!("  ❌ {}", e);
                        return;
                    }
                };
                let mut tx = thunder_core::transaction::Transaction::new_transfer(
                    100,
                    next_nonce,
                    key_pair.address(),
                    to_addr,
                    amount,
                    gas_limit,
                    1,
                );
                tx.sign(&key_pair);
                let serialized_tx =
                    bincode::serialize(&tx).expect("Failed to serialize transaction");
                let hex_data = hex::encode(serialized_tx);

                let rpc_url = "http://127.0.0.1:8080";
                let client = reqwest::blocking::Client::new();

                let payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_sendTransaction",
                    "params": {
                        "data": hex_data
                    },
                    "id": 1
                });

                match client.post(rpc_url).json(&payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(result) = json.get("result") {
                            println!("  ✅ Transaction Submitted Successfully!");
                            println!(
                                "  tx_hash : {}",
                                result.get("tx_hash").and_then(|v| v.as_str()).unwrap_or("")
                            );
                            println!("  amount  : {} THDR", format_thdr(amount));
                            println!("  gas     : {}", gas_limit);
                        } else {
                            println!("  ❌ RPC Error: {:?}", json.get("error"));
                        }
                    }
                    Err(e) => println!("  ❌ Failed to connect to node: {}", e),
                }
            }
            TxCommands::Stake {
                amount,
                duration,
                gas_limit,
            } => {
                println!("⚡ Initiating Stake Transaction");
                println!("  To authenticate, please provide your Wallet Secret Key.");

                let key_pair = match prompt_for_keypair() {
                    Some(kp) => kp,
                    None => return,
                };

                println!(
                    "  ↳ Signing stake transaction as 0x{}...",
                    hex::encode(key_pair.address())
                );

                let next_nonce = match fetch_next_nonce(
                    &reqwest::blocking::Client::new(),
                    "http://127.0.0.1:8080",
                    &key_pair.address(),
                ) {
                    Ok(n) => n,
                    Err(e) => {
                        println!("  ❌ {}", e);
                        return;
                    }
                };

                let rpc_url = "http://127.0.0.1:8080";
                let client = reqwest::blocking::Client::new();

                // Fetch dynamic StakingPool address
                let sys_payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_getSystemInfo",
                    "params": {},
                    "id": 1
                });
                let staking_pool_addr = match client.post(rpc_url).json(&sys_payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(contracts) =
                            json.get("result").and_then(|r| r.get("system_contracts"))
                        {
                            if let Some(addr_str) =
                                contracts.get("StakingPool").and_then(|a| a.as_str())
                            {
                                thunder_core::crypto::address_from_hex(addr_str)
                                    .expect("Invalid StakingPool address")
                            } else {
                                println!("  ❌ StakingPool contract not found in system info");
                                return;
                            }
                        } else {
                            println!("  ❌ Could not parse system info from RPC");
                            return;
                        }
                    }
                    Err(e) => {
                        println!("  ❌ Failed to fetch system info: {}", e);
                        return;
                    }
                };

                let mut tx = thunder_core::transaction::Transaction::new_stake(
                    100,
                    next_nonce,
                    key_pair.address(),
                    staking_pool_addr,
                    amount,
                    duration,
                    gas_limit,
                    1,
                );
                tx.sign(&key_pair);
                let serialized_tx =
                    bincode::serialize(&tx).expect("Failed to serialize transaction");
                let hex_data = hex::encode(serialized_tx);

                let rpc_url = "http://127.0.0.1:8080";
                let client = reqwest::blocking::Client::new();

                let payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_sendTransaction",
                    "params": {
                        "data": hex_data
                    },
                    "id": 1
                });

                match client.post(rpc_url).json(&payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(result) = json.get("result") {
                            println!("  ✅ Stake Transaction Submitted Successfully!");
                            println!(
                                "  tx_hash : {}",
                                result.get("tx_hash").and_then(|v| v.as_str()).unwrap_or("")
                            );
                            println!("  amount  : {} THDR", format_thdr(amount));
                            println!("  gas     : {}", gas_limit);
                        } else {
                            println!("  ❌ RPC Error: {:?}", json.get("error"));
                        }
                    }
                    Err(e) => println!("  ❌ Failed to connect to node: {}", e),
                }
            }
            TxCommands::Unstake { gas_limit } => {
                println!("\n  ⚡ Initiating Unstake Transaction...");
                println!("  To authenticate, please provide your Wallet Secret Key.");

                let key_pair = match prompt_for_keypair() {
                    Some(kp) => kp,
                    None => return,
                };

                let next_nonce = match fetch_next_nonce(
                    &reqwest::blocking::Client::new(),
                    "http://127.0.0.1:8080",
                    &key_pair.address(),
                ) {
                    Ok(n) => n,
                    Err(e) => {
                        println!("  ❌ {}", e);
                        return;
                    }
                };

                let rpc_url = "http://127.0.0.1:8080";
                let client = reqwest::blocking::Client::new();

                // Fetch dynamic StakingPool address
                let sys_payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_getSystemInfo",
                    "params": {},
                    "id": 1
                });
                let staking_pool_addr = match client.post(rpc_url).json(&sys_payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(contracts) =
                            json.get("result").and_then(|r| r.get("system_contracts"))
                        {
                            if let Some(addr_str) =
                                contracts.get("StakingPool").and_then(|a| a.as_str())
                            {
                                thunder_core::crypto::address_from_hex(addr_str)
                                    .expect("Invalid StakingPool address")
                            } else {
                                println!("  ❌ StakingPool contract not found in system info");
                                return;
                            }
                        } else {
                            println!("  ❌ Could not parse system info from RPC");
                            return;
                        }
                    }
                    Err(e) => {
                        println!("  ❌ Failed to fetch system info: {}", e);
                        return;
                    }
                };

                let mut tx = thunder_core::transaction::Transaction::new_unstake(
                    100,
                    next_nonce,
                    key_pair.address(),
                    staking_pool_addr,
                    gas_limit,
                    1,
                );
                tx.sign(&key_pair);
                let serialized_tx =
                    bincode::serialize(&tx).expect("Failed to serialize transaction");
                let hex_data = hex::encode(serialized_tx);

                let rpc_url = "http://127.0.0.1:8080";
                let client = reqwest::blocking::Client::new();

                let payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_sendTransaction",
                    "params": {
                        "data": hex_data
                    },
                    "id": 1
                });

                match client.post(rpc_url).json(&payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(result) = json.get("result") {
                            println!("  ✅ Unstake Transaction Submitted Successfully!");
                            println!(
                                "  tx_hash : {}",
                                result.get("tx_hash").and_then(|v| v.as_str()).unwrap_or("")
                            );
                            println!("  gas     : {}", gas_limit);
                        } else {
                            println!("  ❌ RPC Error: {:?}", json.get("error"));
                        }
                    }
                    Err(e) => println!("  ❌ Failed to connect to node: {}", e),
                }
            }
            TxCommands::Deploy { file, gas_limit } => {
                println!("  To authenticate, please provide your Wallet Secret Key.");
                let key_pair = match prompt_for_keypair() {
                    Some(kp) => kp,
                    None => return,
                };

                let source = std::fs::read_to_string(&file).expect("Could not read file");
                let compiled = compile_source(&source).expect("Compilation failed");
                let bytecode = bincode::serialize(&compiled).expect("Failed to serialize contract");

                let next_nonce = match fetch_next_nonce(
                    &reqwest::blocking::Client::new(),
                    "http://127.0.0.1:8080",
                    &key_pair.address(),
                ) {
                    Ok(n) => n,
                    Err(e) => {
                        println!("  ❌ {}", e);
                        return;
                    }
                };
                let mut tx = thunder_core::transaction::Transaction::new_deploy(
                    100,
                    next_nonce,
                    key_pair.address(),
                    bytecode,
                    0,
                    1,
                );
                tx.gas_limit = gas_limit.unwrap_or_else(|| tx.intrinsic_gas() + 2_000_000);
                tx.sign(&key_pair);

                let hex_data = hex::encode(bincode::serialize(&tx).unwrap());
                let payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_sendTransaction",
                    "params": { "data": hex_data },
                    "id": 1
                });
                let client = reqwest::blocking::Client::new();
                match client.post("http://127.0.0.1:8080").json(&payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(result) = json.get("result") {
                            println!("  ✅ Contract Deploy Submitted Successfully!");
                            println!(
                                "  tx_hash : {}",
                                result.get("tx_hash").and_then(|v| v.as_str()).unwrap_or("")
                            );
                        } else {
                            println!("  ❌ RPC Error: {:?}", json.get("error"));
                        }
                    }
                    Err(e) => println!("  ❌ Connection failed: {}", e),
                }
            }
            TxCommands::Call {
                to,
                function,
                amount,
                gas_limit,
            } => {
                println!("\n  ⚡ Initiating Contract Call Transaction...");
                println!("  To authenticate, please provide your Wallet Secret Key.");
                let key_pair = match prompt_for_keypair() {
                    Some(kp) => kp,
                    None => return,
                };

                let to_addr =
                    thunder_core::crypto::address_from_hex(&to).expect("Invalid to address");
                let next_nonce = match fetch_next_nonce(
                    &reqwest::blocking::Client::new(),
                    "http://127.0.0.1:8080",
                    &key_pair.address(),
                ) {
                    Ok(n) => n,
                    Err(e) => {
                        println!("  ❌ {}", e);
                        return;
                    }
                };
                let mut tx = thunder_core::transaction::Transaction::new_call(
                    100,
                    next_nonce,
                    key_pair.address(),
                    to_addr,
                    amount,
                    function.into_bytes(),
                    gas_limit,
                    1,
                );
                tx.sign(&key_pair);

                let hex_data = hex::encode(bincode::serialize(&tx).unwrap());
                let payload = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "thunder_sendTransaction",
                    "params": { "data": hex_data },
                    "id": 1
                });
                let client = reqwest::blocking::Client::new();
                match client.post("http://127.0.0.1:8080").json(&payload).send() {
                    Ok(res) => {
                        let json: serde_json::Value = res.json().unwrap_or_default();
                        if let Some(result) = json.get("result") {
                            println!("  ✅ Contract Call Submitted Successfully!");
                            println!(
                                "  tx_hash : {}",
                                result.get("tx_hash").and_then(|v| v.as_str()).unwrap_or("")
                            );
                        } else {
                            println!("  ❌ RPC Error: {:?}", json.get("error"));
                        }
                    }
                    Err(e) => println!("  ❌ Connection failed: {}", e),
                }
            }
        },

        // ── Contract Commands ──────────────────────────────────────────
        Commands::Contract { action } => match action {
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
            ContractCommands::Deploy { file } => {
                println!("⚡ Deploying contract from {}", file);

                match std::fs::read_to_string(&file) {
                    Ok(source) => match compile_source(&source) {
                        Ok(compiled) => {
                            println!(
                                "  ✅ Compiled {} ({} instructions)",
                                compiled.name,
                                compiled.instructions.len()
                            );
                            println!("  Contract would be deployed to the network.");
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
            ContractCommands::Run { file, function } => {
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
                            if let Some(&entry) = compiled.function_table.get(&function) {
                                let ctx = ExecutionContext {
                                    caller: [1u8; 32],
                                    contract_address: [2u8; 32],
                                    value: 0,
                                    timestamp: 1000,
                                    block_height: 1,
                                };

                                // Run VM starting at the function entry point.
                                let instructions = compiled.instructions.clone();
                                // Prepend a jump to the function entry.
                                let mut exec_instructions = vec![Instruction::with_operand(
                                    thunder_vm::opcode::OpCode::Jump,
                                    (entry + 1) as u64,
                                )];
                                exec_instructions.extend(instructions);

                                let mut vm = ThunderVm::new(
                                    exec_instructions,
                                    ctx,
                                    10_000_000,
                                    10, // base fee
                                    BTreeMap::new(),
                                );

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
                                        if !result.logs.is_empty() {
                                            println!(
                                                "  Logs         : {} events emitted",
                                                result.logs.len()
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
}
