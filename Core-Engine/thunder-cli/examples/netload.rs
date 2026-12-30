// ---------------------------------------------------------------------------
//  Thunder Blockchain — Network load generator
// ---------------------------------------------------------------------------
//  Drives real nodes (separate `thunder-cli node start` processes talking
//  over encrypted P2P) through their JSON-RPC, as wallets would. Used by
//  scripts/net-bench.sh:
//
//    netload setup --dir D --nodes 4 --senders 2000
//        writes D/node<i>.secret and D/genesis.json, funding the senders;
//    netload run --rpc http://127.0.0.1:18000,... --senders 2000
//        sends each sender's first transfer (carrying its key) and waits
//        until they are final, then sends 5 more per sender without the
//        key and measures until all of those are final on every node.
//
//  The senders' keys come from a fixed seed, so setup and run agree.
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use thunder_core::crypto::{self, Address, KeyPair};
use thunder_core::transaction::Transaction;
use thunder_network::genesis::{Genesis, GenesisAccount};

const CHAIN: u64 = 4242;
/// The mempool takes at most this many pending transactions per sender.
const PER_SENDER: u64 = 5;
const TRANSFER_GAS: u64 = 21_000;
/// Gas price: comfortably above any suggestion of a busy mempool.
const GAS_PRICE: u64 = 1_000_000;
const SENDER_FUNDS: &str = "1000";
const NANO_PER_THDR: u64 = 1_000_000_000;

fn key(tag: &str, i: usize) -> KeyPair {
    let seed = crypto::hash_sha3_256(format!("thunder-netload-{tag}-{i}").as_bytes());
    KeyPair::from_secret_bytes(&seed)
}

struct Rpc {
    url: String,
    client: reqwest::blocking::Client,
}

impl Rpc {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            client: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("http client"),
        }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let request = json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 1 });
        let reply: Value = self
            .client
            .post(&self.url)
            .json(&request)
            .send()
            .and_then(|r| r.json())
            .map_err(|e| format!("{}: {e}", self.url))?;
        match reply.get("result") {
            Some(result) => Ok(result.clone()),
            None => Err(format!("{}: {}", self.url, reply["error"])),
        }
    }

    fn height(&self) -> u64 {
        self.call("thunder_blockNumber", json!({}))
            .ok()
            .and_then(|r| r["height"].as_u64())
            .unwrap_or(0)
    }

    fn block(&self, height: u64) -> Option<Value> {
        self.call("thunder_getBlock", json!({ "height": height }))
            .ok()
    }

    /// The node's stage counters (see `thunder_network::metrics`), by name.
    fn metrics(&self) -> Option<Vec<Stage>> {
        let reply = self.call("thunder_getMetrics", json!({})).ok()?;
        let stages = reply["stages"].as_array()?;
        stages
            .iter()
            .map(|s| {
                Some(Stage {
                    name: s["name"].as_str()?.to_string(),
                    unit: s["unit"].as_str()?.to_string(),
                    count: s["count"].as_u64()?,
                    micros: s["micros"].as_u64()?,
                })
            })
            .collect()
    }
}

struct Stage {
    name: String,
    unit: String,
    count: u64,
    micros: u64,
}

/// Each node's stages over the measured window, from counters read at its
/// start and end: how much each did, what one unit took, and how much of
/// the window it was busy (summed over threads, so it can pass 100%).
fn print_stages(before: &[Option<Vec<Stage>>], after: &[Option<Vec<Stage>>], window: Duration) {
    let pairs: Vec<(&Vec<Stage>, &Vec<Stage>)> = before
        .iter()
        .zip(after)
        .filter_map(|(b, a)| Some((b.as_ref()?, a.as_ref()?)))
        .collect();
    if pairs.is_empty() || pairs.len() < before.len() {
        println!("   stages                 (a node does not report thunder_getMetrics)");
        return;
    }
    let window_us = window.as_micros().max(1) as f64;
    println!(
        "   stages over the {:.2} s window, per node: busy = time in the stage / window",
        window.as_secs_f64()
    );
    let nodes: String = (0..pairs.len()).map(|i| format!("  node{i:<2}")).collect();
    println!(
        "     {:<20} {:>12} {:>11}   busy{nodes}",
        "stage", "per node", "each"
    );
    for (row, stage) in pairs[0].1.iter().enumerate() {
        let diff: Vec<(u64, u64)> = pairs
            .iter()
            .map(|(b, a)| {
                let (b, a) = (&b[row], &a[row]);
                (a.count - b.count, a.micros - b.micros)
            })
            .collect();
        let count = diff.iter().map(|d| d.0).sum::<u64>() as f64 / pairs.len() as f64;
        let micros: u64 = diff.iter().map(|d| d.1).sum();
        let total: u64 = diff.iter().map(|d| d.0).sum();
        let amount = if stage.unit == "bytes" {
            format!("{:.0} MB", count / 1e6)
        } else {
            format!("{count:.0} {}", stage.unit)
        };
        let each = if micros == 0 || total == 0 {
            String::from("-")
        } else {
            let us = micros as f64 / total as f64;
            if us >= 1000.0 {
                format!("{:.1} ms", us / 1000.0)
            } else {
                format!("{us:.0} µs")
            }
        };
        let busy: String = if stage.unit == "bytes" {
            diff.iter()
                .map(|d| format!("{:>6.0}MB/s", d.0 as f64 / window.as_secs_f64() / 1e6))
                .collect()
        } else {
            diff.iter()
                .map(|d| format!("{:>8.0}%", d.1 as f64 / window_us * 100.0))
                .collect()
        };
        println!("     {:<20} {amount:>12} {each:>11}   {busy}", stage.name);
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let senders: usize = arg(&args, "--senders").map_or(2_000, |n| n.parse().expect("--senders"));
    match args.first().map(String::as_str) {
        Some("setup") => {
            let dir = arg(&args, "--dir").expect("--dir");
            let nodes: usize = arg(&args, "--nodes").map_or(4, |n| n.parse().expect("--nodes"));
            setup(&dir, nodes, senders);
        }
        Some("run") => {
            let urls = arg(&args, "--rpc").expect("--rpc url,url,...");
            let rpcs: Vec<Rpc> = urls.split(',').map(Rpc::new).collect();
            run(&rpcs, senders);
        }
        _ => panic!(
            "usage: netload setup --dir D [--nodes N] [--senders S] | run --rpc URLS [--senders S]"
        ),
    }
}

fn setup(dir: &str, nodes: usize, senders: usize) {
    std::fs::create_dir_all(dir).expect("create dir");
    let validators: Vec<KeyPair> = (0..nodes).map(|i| key("validator", i)).collect();
    for (i, kp) in validators.iter().enumerate() {
        let path = format!("{dir}/node{i}.secret");
        std::fs::write(&path, hex::encode(kp.secret_bytes())).expect("write secret");
    }
    let mut genesis = Genesis::new(
        CHAIN,
        validators
            .iter()
            .map(|kp| hex::encode(kp.public_key()))
            .collect(),
    );
    genesis.timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let funds: u64 = SENDER_FUNDS.parse::<u64>().unwrap() * NANO_PER_THDR;
    genesis.accounts = (0..senders)
        .map(|i| GenesisAccount {
            address: crypto::address_to_hex(&key("sender", i).address()),
            balance: funds,
        })
        .collect();
    let json = serde_json::to_string_pretty(&genesis).expect("genesis json");
    std::fs::write(format!("{dir}/genesis.json"), json).expect("write genesis");
    println!("{nodes} validators, {senders} funded senders in {dir}");
}

fn transfer(kp: &KeyPair, nonce: u64, keyless: bool) -> Transaction {
    let to: Address = rand::random();
    let mut tx =
        Transaction::new_transfer(CHAIN, nonce, kp.address(), to, 1, TRANSFER_GAS, GAS_PRICE);
    tx.sign(kp);
    if keyless {
        tx.without_public_key()
    } else {
        tx
    }
}

/// Send `txs[s]` (all of sender s, in nonce order) to node `s % nodes`, from
/// many threads at once. Returns how many the nodes refused.
fn submit(rpcs: &[Rpc], txs: &[Vec<Transaction>]) -> usize {
    const THREADS: usize = 32;
    let refused = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let refused = &refused;
            scope.spawn(move || {
                // Each thread its own connection to every node.
                let clients: Vec<Rpc> = rpcs.iter().map(|r| Rpc::new(&r.url)).collect();
                for s in (t..txs.len()).step_by(THREADS) {
                    let rpc = &clients[s % clients.len()];
                    for tx in &txs[s] {
                        let data = hex::encode(bincode::serialize(tx).unwrap());
                        if let Err(e) = rpc.call("thunder_sendTransaction", json!({ "data": data }))
                        {
                            if refused.fetch_add(1, Ordering::Relaxed) < 3 {
                                eprintln!("   refused: {e}");
                            }
                        }
                    }
                }
            });
        }
    });
    refused.into_inner()
}

/// User transactions in blocks after `from`, read from `rpc` until `count`
/// are final or `limit` passes. Returns when the last one was seen and the
/// height reached.
fn wait_final(rpc: &Rpc, from: u64, count: usize, started: Instant, limit: Duration) -> Final {
    let (mut seen, mut next) = (0usize, from + 1);
    let mut blocks = Vec::new();
    while started.elapsed() < limit {
        let height = rpc.height();
        while next <= height {
            let Some(block) = rpc.block(next) else { break };
            let user = block["transactions"].as_array().map_or(0, |txs| {
                txs.iter().filter(|tx| tx["kind"] == "Transfer").count()
            });
            seen += user;
            blocks.push(Seen {
                round: block["round"].as_u64().unwrap_or(0),
                transfers: user,
                at: started.elapsed(),
            });
            next += 1;
        }
        if seen >= count {
            return (Some(started.elapsed()), next - 1, blocks);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    (None, next - 1, blocks)
}

/// A block as node 0 showed it: its round, its transfers, and when.
struct Seen {
    round: u64,
    transfers: usize,
    at: Duration,
}

/// When all were final (if they were), the height then, and the blocks.
type Final = (Option<Duration>, u64, Vec<Seen>);

fn run(rpcs: &[Rpc], senders: usize) {
    let keys: Vec<KeyPair> = (0..senders).map(|i| key("sender", i)).collect();
    println!(
        "Thunder network benchmark — {} nodes, {} senders",
        rpcs.len(),
        senders
    );

    // Warm-up: every sender's first transfer records its key.
    let first: Vec<Vec<Transaction>> = keys.iter().map(|kp| vec![transfer(kp, 0, false)]).collect();
    let start = rpcs[0].height();
    let started = Instant::now();
    let refused = submit(rpcs, &first);
    assert_eq!(refused, 0, "warm-up transfers refused");
    let (done, warm_height, _) =
        wait_final(&rpcs[0], start, senders, started, Duration::from_secs(120));
    let warm = done.expect("warm-up transfers never became final");
    println!(
        "   warm-up                {senders} transfers final in {:.2} s (height {warm_height})",
        warm.as_secs_f64()
    );

    // Measured: PER_SENDER more each, without the key.
    let signing = Instant::now();
    let txs: Vec<Vec<Transaction>> = keys
        .iter()
        .map(|kp| {
            (1..=PER_SENDER)
                .map(|nonce| transfer(kp, nonce, true))
                .collect()
        })
        .collect();
    let n: usize = txs.iter().map(Vec::len).sum();
    println!(
        "   signed                 {n} transfers in {:.2} s (not counted)",
        signing.elapsed().as_secs_f64()
    );
    let size = bincode::serialized_size(&txs[0][0]).unwrap();

    let before: Vec<_> = rpcs.iter().map(Rpc::metrics).collect();
    let started = Instant::now();
    let watcher = std::thread::scope(|scope| {
        let watcher =
            scope.spawn(|| wait_final(&rpcs[0], warm_height, n, started, Duration::from_secs(300)));
        let refused = submit(rpcs, &txs);
        let submitted = started.elapsed();
        println!(
            "   submitted              {:>8.0} tx/s   ({n} in {:.2} s, {refused} refused, {size} bytes each)",
            n as f64 / submitted.as_secs_f64(),
            submitted.as_secs_f64()
        );
        watcher.join().unwrap()
    });
    let (Some(final_after), height, blocks) = watcher else {
        panic!("not all transfers became final within 300 s");
    };
    let window = started.elapsed();
    let after: Vec<_> = rpcs.iter().map(Rpc::metrics).collect();
    println!(
        "   final on node 0        {:>8.0} tx/s   ({n} in {:.2} s, {} blocks)",
        n as f64 / final_after.as_secs_f64(),
        final_after.as_secs_f64(),
        height - warm_height
    );
    let rounds = blocks.last().map_or(0, |b| b.round) - blocks.first().map_or(0, |b| b.round);
    let span = blocks.last().map_or(0.0, |b| b.at.as_secs_f64())
        - blocks.first().map_or(0.0, |b| b.at.as_secs_f64());
    println!(
        "   rounds                 {:>8.1} /s    ({rounds} decided in {span:.2} s after the first block at {:.2} s)",
        rounds as f64 / span.max(f64::EPSILON),
        blocks.first().map_or(0.0, |b| b.at.as_secs_f64())
    );
    for b in &blocks {
        println!(
            "     round {:>4}  {:>5} transfers  at {:.2} s",
            b.round,
            b.transfers,
            b.at.as_secs_f64()
        );
    }
    print_stages(&before, &after, window);

    // Every node holds the same chain, and every transfer ran.
    let hash_at = |rpc: &Rpc| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while rpc.height() < height && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        rpc.block(height).map(|b| b["hash"].clone())
    };
    let hashes: Vec<_> = rpcs.iter().map(hash_at).collect();
    assert!(
        hashes.iter().all(|h| h.is_some() && *h == hashes[0]),
        "nodes disagree at height {height}: {hashes:?}"
    );
    let all_ran = keys.iter().all(|kp| {
        rpcs[0]
            .call(
                "thunder_getNonce",
                json!({ "address": crypto::address_to_hex(&kp.address()) }),
            )
            .is_ok_and(|r| r["nonce"].as_u64() == Some(PER_SENDER + 1))
    });
    assert!(all_ran, "some sender's transfers did not all run");
    println!(
        "   checked                all {} nodes agree at height {height}; every nonce is {}",
        rpcs.len(),
        PER_SENDER + 1
    );
}
