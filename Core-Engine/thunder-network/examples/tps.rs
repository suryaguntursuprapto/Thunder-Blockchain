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
//
//  Every sender first sends one transfer carrying its public key, executed
//  before any measurement; the measured ones leave the key out, as a wallet
//  does once the chain has recorded it.
// ---------------------------------------------------------------------------

use std::time::{Duration, Instant};

use thunder_consensus::types::Event;
use thunder_core::crypto::{self, Address, KeyPair, PublicKey};
use thunder_core::state::{BlockContext, WorldState};
use thunder_core::transaction::{Transaction, VerifiedTransaction};
use thunder_network::genesis::{Genesis, GenesisAccount, DEFAULT_CHAIN_ID};
use thunder_network::node::{Node, NodeConfig};

const CHAIN: u64 = DEFAULT_CHAIN_ID;
const TRANSFER_GAS: u64 = 21_000;
/// Well above the base fee, which rises while the benchmark fills blocks:
/// a fixed price of 1 is refused once it does.
const GAS_PRICE: u64 = 1_000;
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

/// Bytes of all files under `dir`: the database, its log included.
fn disk_used(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => disk_used(&entry.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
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
    /// Each sender's first transfer, carrying its key: run before measuring.
    first: Vec<Transaction>,
    /// The measured transfers, without their keys.
    txs: Vec<Transaction>,
    /// The sender's key of each of `txs`.
    keys: Vec<PublicKey>,
    signing: Duration,
}

fn load(count: usize) -> Load {
    let senders: Vec<KeyPair> = (0..count.div_ceil(PER_SENDER))
        .map(|_| KeyPair::generate())
        .collect();
    let transfer = |kp: &KeyPair, nonce| {
        let to: Address = rand::random();
        Transaction::new_transfer(CHAIN, nonce, kp.address(), to, 1, TRANSFER_GAS, GAS_PRICE)
    };
    let first = senders
        .iter()
        .map(|kp| {
            let mut tx = transfer(kp, 0);
            tx.sign(kp);
            tx
        })
        .collect();
    let unsigned: Vec<Transaction> = senders
        .iter()
        .flat_map(|kp| (1..=PER_SENDER as u64).map(move |nonce| transfer(kp, nonce)))
        .take(count)
        .collect();
    let started = Instant::now();
    let txs = unsigned
        .into_iter()
        .enumerate()
        .map(|(i, mut tx)| {
            tx.sign(&senders[i / PER_SENDER]);
            tx.without_public_key()
        })
        .collect();
    let signing = started.elapsed();
    let keys = (0..count)
        .map(|i| senders[i / PER_SENDER].public_key())
        .collect();
    Load {
        senders,
        first,
        txs,
        keys,
        signing,
    }
}

/// Add `txs` to one validator and run it until its mempool is final;
/// returns the events and blocks it took.
fn finalize(node: &mut Node, txs: &[Transaction], expected: usize) -> (usize, usize) {
    for tx in txs {
        node.add_transaction(tx.clone()).unwrap();
    }
    let (mut blocks, mut included, mut events) = (0, 0, 0);
    while node.has_work_to_order() {
        node.create_event().unwrap();
        events += 1;
        for block in node.process_consensus() {
            blocks += 1;
            included += user_txs(&block);
        }
    }
    assert_eq!(included, expected, "every transfer is final");
    (events, blocks)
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
        "   transfer size            {:>10} bytes, {} with the key",
        bincode::serialized_size(&txs[0]).unwrap(),
        bincode::serialized_size(&work.first[0]).unwrap()
    );
    println!("   sign (wallet)          {}", rate(n, work.signing));

    let verified = |txs: &[Transaction], keys: &[PublicKey]| {
        txs.iter()
            .zip(keys)
            .all(|(tx, key)| tx.verify_signature_with(Some(key)))
    };
    let started = Instant::now();
    assert!(verified(txs, &work.keys));
    let verify = started.elapsed();
    println!("   verify signature       {}", rate(n, verify));

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let started = Instant::now();
    std::thread::scope(|scope| {
        let chunk = n.div_ceil(threads);
        for (part, keys) in txs.chunks(chunk).zip(work.keys.chunks(chunk)) {
            scope.spawn(move || assert!(verified(part, keys)));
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
    let block = BlockContext {
        chain_id: CHAIN,
        height: 1,
        timestamp: 1_700_000_001,
        features: thunder_core::upgrades::FeatureSet::NONE,
        base_fee: thunder_core::fees::MIN_BASE_FEE,
        share_cap_total: None,
        min_stake: 0,
    };
    for tx in &work.first {
        assert!(state.apply_transaction(tx, &block).unwrap().success);
    }
    state.commit();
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
            tx.without_public_key()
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
    let data_dir = std::path::PathBuf::from(&config.data_dir);
    let genesis = genesis(&[&validator], &work.senders);
    let mut node =
        Node::open(validator.clone(), config, &genesis).unwrap_or_else(|e| panic!("open: {e}"));
    let n = work.txs.len();
    println!("\n2. One validator ({n} transfers)");
    finalize(&mut node, &work.first, work.first.len());

    // One at a time, each checked under the node's lock.
    let mut one_by_one = Node::open(
        validator,
        NodeConfig {
            data_dir: temp_dir(&options.dir, "serial"),
        },
        &genesis,
    )
    .unwrap_or_else(|e| panic!("open: {e}"));
    finalize(&mut one_by_one, &work.first, work.first.len());
    let started = Instant::now();
    for tx in &work.txs {
        one_by_one.add_transaction(tx.clone()).unwrap();
    }
    println!("   mempool, one by one    {}", rate(n, started.elapsed()));
    drop(one_by_one);

    // As RPC and P2P do it: signatures checked before the lock, many at once.
    let started = Instant::now();
    let keys: Vec<_> = work.txs.iter().map(|tx| node.recorded_key(tx)).collect();
    for tx in VerifiedTransaction::check_all(work.txs.clone(), &keys) {
        node.add_verified_transaction(tx.unwrap()).unwrap();
    }
    let admission = started.elapsed();
    println!("   mempool, all cores     {}", rate(n, admission));

    let started = Instant::now();
    let (events, blocks) = finalize(&mut node, &[], n);
    let ordering = started.elapsed();
    println!("   ordered and executed   {}", rate(n, ordering));
    println!(
        "   end to end             {}   ({events} events, {blocks} blocks, {} tx per block)",
        rate(n, admission + ordering),
        n / blocks.max(1)
    );
    println!(
        "   on disk                {:>10.1} MB   (events, blocks, state and log)",
        disk_used(&data_dir) as f64 / 1e6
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
    // Events not delivered yet carry over, so parents always arrive first.
    let mut inbox: Vec<Vec<Event>> = vec![Vec::new(); VALIDATORS];
    exchange(&mut nodes, &mut inbox, &work.first, 1);

    let started = Instant::now();
    let (events, _) = exchange(&mut nodes, &mut inbox, &work.txs, PER_SENDER);
    let took = started.elapsed();
    let heights: Vec<u64> = nodes.iter().map(Node::height).collect();
    println!(
        "   all four, in turn      {}   ({events} events, height {heights:?})",
        rate(n, took)
    );
    // The validators take turns, each using the whole machine; on four
    // machines they would run at once.
    println!(
        "   one machine each (est.){}",
        rate(n, took / VALIDATORS as u32)
    );
}

/// Run `txs` (`per_sender` in a row from each sender) through the validators
/// until all are final; returns the events and steps it took.
fn exchange(
    nodes: &mut [Node],
    inbox: &mut [Vec<Event>],
    txs: &[Transaction],
    per_sender: usize,
) -> (usize, usize) {
    let validators = nodes.len();
    let n = txs.len();
    // Each sender's transfers go to one validator, as a wallet would send
    // them; it checks them as RPC and P2P do, on all cores before its lock.
    for (v, node) in nodes.iter_mut().enumerate() {
        let mine: Vec<Transaction> = txs
            .iter()
            .enumerate()
            .filter(|(i, _)| (i / per_sender) % validators == v)
            .map(|(_, tx)| tx.clone())
            .collect();
        let keys: Vec<_> = mine.iter().map(|tx| node.recorded_key(tx)).collect();
        for tx in VerifiedTransaction::check_all(mine, &keys) {
            node.add_verified_transaction(tx.unwrap()).unwrap();
        }
    }
    // Every event goes to every other validator, in the order it was made,
    // so parents always arrive first.
    let (mut included, mut events, mut steps) = (0, 0, 0);
    while included < n {
        steps += 1;
        assert!(steps < 100_000, "the validators stopped making progress");
        for i in 0..validators {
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
    (events, steps)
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
