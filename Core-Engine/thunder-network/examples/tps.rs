// ---------------------------------------------------------------------------
//  Thunder Blockchain — Throughput benchmark
// ---------------------------------------------------------------------------
//  cargo run --release -p thunder-network --example tps [-- --txs N --dir PATH]
//      [--parts 1,2,3] [--repeat N]
//
//  `--parts 2 --repeat 10` runs only the one-validator test, ten times over:
//  long enough to watch with a profiler (macOS: `sample <pid> 10`).
//
//  Measures, on this machine:
//    1. what each step costs per transaction: signing, signature checks (one
//       core and all cores), executing a transfer and a contract call, and
//       committing the state;
//    2. one validator: transactions from the mempool to final blocks;
//    3. four validators in one process exchanging events.
//
//  Nodes create events back to back here, with no network in between, so the
//  numbers are what the CPU allows: an upper bound for a real network.
// ---------------------------------------------------------------------------

use std::time::{Duration, Instant};

use thunder_consensus::types::Event;
use thunder_core::crypto::{self, Address, KeyPair};
use thunder_core::state::{BlockContext, WorldState};
use thunder_core::transaction::{Transaction, VerifiedTransaction};
use thunder_network::genesis::{Genesis, GenesisAccount, DEFAULT_CHAIN_ID};
use thunder_network::node::{Node, NodeConfig};

const CHAIN: u64 = DEFAULT_CHAIN_ID;
const TRANSFER_GAS: u64 = 21_000;
const CALL_GAS: u64 = 200_000;
/// The mempool takes at most this many pending transactions per sender.
const PER_SENDER: usize = 5;
const FUNDS: u64 = 1_000_000_000_000;

struct Options {
    txs: usize,
    dir: std::path::PathBuf,
    parts: Vec<u32>,
    repeat: usize,
}

fn options() -> Options {
    let mut options = Options {
        txs: 5_000,
        dir: std::env::temp_dir(),
        parts: vec![1, 2, 3],
        repeat: 1,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    for pair in args.chunks(2) {
        match (pair[0].as_str(), pair.get(1)) {
            ("--txs", Some(n)) => options.txs = n.parse().expect("--txs takes a number"),
            ("--dir", Some(d)) => options.dir = d.into(),
            ("--parts", Some(p)) => {
                options.parts = p
                    .split(',')
                    .map(|n| n.trim().parse().expect("--parts takes e.g. 1,3"))
                    .collect()
            }
            ("--repeat", Some(n)) => options.repeat = n.parse().expect("--repeat takes a number"),
            _ => panic!("usage: tps [--txs N] [--dir PATH] [--parts 1,2,3] [--repeat N]"),
        }
    }
    options.txs = options
        .txs
        .clamp(PER_SENDER, thunder_network::node::MAX_MEMPOOL_TXS);
    options
}

fn temp_dir(base: &std::path::Path, name: &str) -> String {
    let dir = base.join(format!(
        "thunder-bench-{}-{name}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    dir.to_string_lossy().into_owned()
}

fn rate(count: usize, took: Duration) -> String {
    let per_second = count as f64 / took.as_secs_f64().max(1e-9);
    format!(
        "{:>10.0} /s   {:>8.2} µs each",
        per_second,
        1e6 / per_second
    )
}

/// The rate of what is left of `total` without `part`. Two nearly equal
/// timings leave only noise, so below 2% of `total` no rate is shown.
fn rate_without(count: usize, total: Duration, part: Duration) -> String {
    let rest = total.saturating_sub(part);
    if rest.as_secs_f64() < total.as_secs_f64() * 0.02 {
        return format!("{:>27}", "within measurement noise");
    }
    rate(count, rest)
}

/// Transactions of a block that users sent (not rewards or stake releases).
fn user_txs(block: &thunder_core::block::Block) -> usize {
    block
        .transactions
        .iter()
        .filter(|tx| !tx.kind.is_system())
        .count()
}

/// Funded senders and `PER_SENDER` signed transfers from each, to distinct
/// fresh addresses (no two transactions touch the same recipient).
struct Load {
    senders: Vec<KeyPair>,
    txs: Vec<Transaction>,
    signing: Duration,
}

fn load(count: usize) -> Load {
    let senders: Vec<KeyPair> = (0..count.div_ceil(PER_SENDER))
        .map(|_| KeyPair::generate())
        .collect();
    let unsigned: Vec<Transaction> = senders
        .iter()
        .flat_map(|kp| {
            (0..PER_SENDER as u64).map(move |nonce| {
                let to: Address = rand::random();
                Transaction::new_transfer(CHAIN, nonce, kp.address(), to, 1, TRANSFER_GAS, 1)
            })
        })
        .take(count)
        .collect();
    let started = Instant::now();
    let txs = unsigned
        .into_iter()
        .enumerate()
        .map(|(i, mut tx)| {
            tx.sign(&senders[i / PER_SENDER]);
            tx
        })
        .collect();
    Load {
        senders,
        txs,
        signing: started.elapsed(),
    }
}

fn genesis(validators: &[&KeyPair], funded: &[KeyPair]) -> Genesis {
    let mut genesis = Genesis::new(
        CHAIN,
        validators
            .iter()
            .map(|kp| hex::encode(kp.public_key()))
            .collect(),
    );
    genesis.timestamp = 1_700_000_000;
    genesis.accounts = funded
        .iter()
        .map(|kp| GenesisAccount {
            address: crypto::address_to_hex(&kp.address()),
            balance: FUNDS,
        })
        .collect();
    genesis
}

// ── 1. Cost of each step ───────────────────────────────────────────────────

fn steps(options: &Options, work: &Load) {
    let txs = &work.txs;
    let n = txs.len();
    println!("\n1. Cost per transaction ({n} transfers, single-threaded unless noted)");
    println!(
        "   transfer size            {:>10} bytes",
        bincode::serialized_size(&txs[0]).unwrap()
    );
    println!("   sign (wallet)          {}", rate(n, work.signing));

    let started = Instant::now();
    assert!(txs.iter().all(|tx| tx.verify_signature()));
    let verify = started.elapsed();
    println!("   verify signature       {}", rate(n, verify));

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let started = Instant::now();
    std::thread::scope(|scope| {
        for chunk in txs.chunks(n.div_ceil(threads)) {
            scope.spawn(move || assert!(chunk.iter().all(|tx| tx.verify_signature())));
        }
    });
    println!(
        "   verify, {threads} threads       {}",
        rate(n, started.elapsed())
    );

    let mut state = WorldState::new(&temp_dir(&options.dir, "steps"));
    for kp in &work.senders {
        let mut account = state.get_account(&kp.address());
        account.balance = FUNDS;
        state.set_account(&kp.address(), account);
    }
    state.commit();
    let block = BlockContext {
        chain_id: CHAIN,
        height: 1,
        timestamp: 1_700_000_001,
    };
    let started = Instant::now();
    for tx in txs {
        assert!(state.apply_transaction(tx, &block).unwrap().success);
    }
    let apply = started.elapsed();
    println!("   apply transfer         {}", rate(n, apply));
    println!(
        "     minus the signature  {}   (apply − verify: the execution itself)",
        rate_without(n, apply, verify)
    );
    let started = Instant::now();
    let _ = state.compute_state_root();
    let root = started.elapsed();
    let started = Instant::now();
    state.commit();
    let commit = started.elapsed();
    println!(
        "   state root of {n} accounts' changes: {:.1} ms, commit: {:.1} ms",
        root.as_secs_f64() * 1e3,
        commit.as_secs_f64() * 1e3
    );

    // Contract calls: one counter, incremented by every sender.
    let deployer = &work.senders[0];
    let compiled =
        thunder_lang::compile_source(include_str!("../../thunder-sdk/example/Counter.ths"))
            .unwrap();
    let nonce = state.get_account(&deployer.address()).nonce;
    let mut deploy = Transaction::new_deploy(
        CHAIN,
        nonce,
        deployer.address(),
        bincode::serialize(&compiled).unwrap(),
        1_000_000,
        1,
    );
    deploy.sign(deployer);
    assert!(state.apply_transaction(&deploy, &block).unwrap().success);
    let counter = state.derive_contract_address(&deployer.address(), nonce);
    let calls: Vec<Transaction> = work
        .senders
        .iter()
        .map(|kp| {
            let nonce = state.get_account(&kp.address()).nonce;
            let mut tx = Transaction::new_call(
                CHAIN,
                nonce,
                kp.address(),
                counter,
                0,
                b"increment".to_vec(),
                CALL_GAS,
                1,
            );
            tx.sign(kp);
            tx
        })
        .collect();
    let started = Instant::now();
    let mut gas = 0;
    for tx in &calls {
        let receipt = state.apply_transaction(tx, &block).unwrap();
        assert!(receipt.success, "{:?}", receipt.error);
        gas += receipt.gas_used;
    }
    let took = started.elapsed();
    let per_verify = verify.as_secs_f64() / n as f64;
    let verifying = Duration::from_secs_f64(per_verify * calls.len() as f64);
    println!(
        "   apply contract call    {}   ({} gas each)",
        rate(calls.len(), took),
        gas / calls.len() as u64
    );
    println!(
        "     minus the signature  {}",
        rate_without(calls.len(), took, verifying)
    );
}

// ── 2. One validator ───────────────────────────────────────────────────────

fn single(options: &Options, work: &Load) {
    let validator = KeyPair::generate();
    let config = NodeConfig {
        data_dir: temp_dir(&options.dir, "single"),
    };
    let genesis = genesis(&[&validator], &work.senders);
    let mut node =
        Node::open(validator.clone(), config, &genesis).unwrap_or_else(|e| panic!("open: {e}"));
    let n = work.txs.len();
    println!("\n2. One validator ({n} transfers)");

    // One at a time, each checked under the node's lock.
    let mut one_by_one = Node::open(
        validator,
        NodeConfig {
            data_dir: temp_dir(&options.dir, "serial"),
        },
        &genesis,
    )
    .unwrap_or_else(|e| panic!("open: {e}"));
    let started = Instant::now();
    for tx in &work.txs {
        one_by_one.add_transaction(tx.clone()).unwrap();
    }
    println!("   mempool, one by one    {}", rate(n, started.elapsed()));
    drop(one_by_one);

    // As RPC and P2P do it: signatures checked before the lock, many at once.
    let started = Instant::now();
    for tx in VerifiedTransaction::check_all(work.txs.clone()) {
        node.add_verified_transaction(tx.unwrap()).unwrap();
    }
    let admission = started.elapsed();
    println!("   mempool, all cores     {}", rate(n, admission));

    let (mut blocks, mut included, mut events) = (0, 0, 0);
    let started = Instant::now();
    while node.has_work_to_order() {
        node.create_event().unwrap();
        events += 1;
        for block in node.process_consensus() {
            blocks += 1;
            included += user_txs(&block);
        }
    }
    let ordering = started.elapsed();
    assert_eq!(included, n, "every transfer is final");
    println!("   ordered and executed   {}", rate(n, ordering));
    println!(
        "   end to end             {}   ({events} events, {blocks} blocks, {} tx per block)",
        rate(n, admission + ordering),
        n / blocks.max(1)
    );
}

// ── 3. Four validators ─────────────────────────────────────────────────────

fn four(options: &Options, work: &Load) {
    const VALIDATORS: usize = 4;
    let keys: Vec<KeyPair> = (0..VALIDATORS).map(|_| KeyPair::generate()).collect();
    let genesis = genesis(&keys.iter().collect::<Vec<_>>(), &work.senders);
    let mut nodes: Vec<Node> = keys
        .iter()
        .map(|kp| {
            let config = NodeConfig {
                data_dir: temp_dir(&options.dir, "four"),
            };
            Node::open(kp.clone(), config, &genesis).unwrap_or_else(|e| panic!("open: {e}"))
        })
        .collect();
    let n = work.txs.len();
    println!("\n3. Four validators in one process ({n} transfers)");

    let started = Instant::now();
    // Each sender's transfers go to one validator, as a wallet would send them.
    for (i, tx) in work.txs.iter().enumerate() {
        nodes[(i / PER_SENDER) % VALIDATORS]
            .add_transaction(tx.clone())
            .unwrap();
    }
    // Every event goes to every other validator, in the order it was made,
    // so parents always arrive first.
    let mut inbox: Vec<Vec<Event>> = vec![Vec::new(); VALIDATORS];
    let (mut included, mut events, mut steps) = (0, 0, 0);
    while included < n {
        steps += 1;
        assert!(steps < 100_000, "the validators stopped making progress");
        for i in 0..VALIDATORS {
            for event in std::mem::take(&mut inbox[i]) {
                nodes[i].add_event(event).unwrap();
            }
            let event = nodes[i].create_event().unwrap();
            events += 1;
            for (j, other) in inbox.iter_mut().enumerate() {
                if j != i {
                    other.push(event.clone());
                }
            }
            let blocks = nodes[i].process_consensus();
            if i == 0 {
                included += blocks.iter().map(user_txs).sum::<usize>();
            }
        }
    }
    let took = started.elapsed();
    let heights: Vec<u64> = nodes.iter().map(Node::height).collect();
    println!(
        "   all four, one core     {}   ({events} events, height {heights:?})",
        rate(n, took)
    );
    // Every validator does the same work; on four machines it runs at once.
    println!(
        "   one machine each (est.){}",
        rate(n, took / VALIDATORS as u32)
    );
}

fn main() {
    let options = options();
    println!(
        "Thunder throughput benchmark — {} CPU threads, {} transfers per test",
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        options.txs
    );
    let started = Instant::now();
    let work = load(options.txs);
    println!(
        "(signed {} transfers from {} senders in {:.1} s)",
        work.txs.len(),
        work.senders.len(),
        work.signing.as_secs_f64()
    );
    println!("(pid {})", std::process::id());
    for _ in 0..options.repeat {
        if options.parts.contains(&1) {
            steps(&options, &work);
        }
        if options.parts.contains(&2) {
            single(&options, &work);
        }
        if options.parts.contains(&3) {
            four(&options, &work);
        }
    }
    println!("\ntotal {:.1} s", started.elapsed().as_secs_f64());

    // The databases of this run.
    let prefix = format!("thunder-bench-{}-", std::process::id());
    for entry in std::fs::read_dir(&options.dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}
