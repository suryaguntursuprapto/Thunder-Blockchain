// ---------------------------------------------------------------------------
//  Fuzz tests: hostile peers
// ---------------------------------------------------------------------------
//  Real traffic of a two-validator network is recorded, then changed at
//  random and fed to a third node the way its P2P layer would: damaged
//  frames, and well-formed events and blocks with wrong content signed by a
//  real validator. The node must reject or absorb all of it without a panic
//  and keep a database it can open again.
// ---------------------------------------------------------------------------

use thunder_consensus::types::Event;
use thunder_core::block::Block;
use thunder_core::crypto::{Hash, KeyPair};
use thunder_core::transaction::Transaction;
use thunder_vm::fuzzing::{self, Rng};

use crate::genesis::{Genesis, DEFAULT_CHAIN_ID};
use crate::node::{Node, NodeConfig};
use crate::protocol::NetworkMessage;

fn temp_dir() -> String {
    std::env::temp_dir()
        .join(format!("thunder_fuzz_node_{}", rand::random::<u64>()))
        .to_str()
        .unwrap()
        .to_string()
}

fn open(dir: &str, kp: &KeyPair, genesis: &Genesis) -> Node {
    let config = NodeConfig {
        data_dir: dir.to_string(),
    };
    Node::open(kp.clone(), config, genesis).unwrap()
}

/// What a peer could have sent: real messages of a working network.
struct Traffic {
    events: Vec<Event>,
    blocks: Vec<Block>,
    transactions: Vec<Transaction>,
    messages: Vec<NetworkMessage>,
}

fn record_traffic(keys: &[KeyPair], genesis: &Genesis) -> (Traffic, Vec<String>) {
    let dirs: Vec<String> = keys.iter().map(|_| temp_dir()).collect();
    let mut nodes: Vec<Node> = keys
        .iter()
        .zip(&dirs)
        .map(|(kp, dir)| open(dir, kp, genesis))
        .collect();
    let mut transactions = Vec::new();
    let mut events: Vec<Event> = Vec::new();
    for step in 0..20u64 {
        // A payment now and then, so several rounds make blocks.
        if step % 3 == 0 {
            let mut tx = Transaction::new_transfer(
                DEFAULT_CHAIN_ID,
                step / 3,
                keys[0].address(),
                [9; 32],
                1_000 + step,
                21_000,
                1,
            );
            tx.sign(&keys[0]);
            nodes[0].add_transaction(tx.clone()).unwrap();
            transactions.push(tx);
        }
        for to in 0..nodes.len() {
            let from = (to + 1) % nodes.len();
            for event in nodes[from].events_after(&[], usize::MAX) {
                if !events.iter().any(|e| e.hash == event.hash) {
                    events.push(event.clone());
                }
                let _ = nodes[to].add_event(event);
            }
            if nodes[to].needs_event() {
                nodes[to].create_event().unwrap();
            }
            nodes[to].process_consensus();
        }
    }
    let height = nodes.iter().map(Node::height).min().unwrap();
    assert!(height >= 1, "the recording network made no blocks");
    let blocks: Vec<Block> = (1..=height).filter_map(|h| nodes[0].get_block(h)).collect();

    let mut messages = vec![
        NetworkMessage::Status {
            height,
            epoch: 0,
            events_digest: [1; 32],
        },
        NetworkMessage::Hello { listen_port: 7000 },
        NetworkMessage::GetPeers,
        NetworkMessage::Peers(vec!["127.0.0.1:7000".parse().unwrap()]),
        NetworkMessage::GetEvents {
            epoch: 0,
            known: events.iter().take(3).map(|e| e.hash).collect(),
        },
        NetworkMessage::Events(events.iter().take(4).cloned().collect()),
        NetworkMessage::GetBlock { height: 1 },
    ];
    messages.extend(
        transactions
            .iter()
            .map(|tx| NetworkMessage::Transaction(Box::new(tx.clone()))),
    );
    messages.extend(
        events
            .iter()
            .map(|e| NetworkMessage::Event(Box::new(e.clone()))),
    );
    for block in &blocks {
        messages.push(NetworkMessage::Block(Some(Box::new(block.clone()))));
        for signature in &block.certificate {
            messages.push(NetworkMessage::BlockSignature {
                height: block.header.height,
                signature: signature.clone(),
            });
        }
    }
    drop(nodes);
    (
        Traffic {
            events,
            blocks,
            transactions,
            messages,
        },
        dirs,
    )
}

/// Feed a message to the node as the P2P layer does.
fn deliver(node: &mut Node, message: NetworkMessage, rng: &mut Rng) {
    match message {
        NetworkMessage::Transaction(tx) => {
            let _ = node.add_transaction(*tx);
        }
        NetworkMessage::Transactions(txs) => {
            for tx in txs {
                let _ = node.add_transaction(tx);
            }
        }
        NetworkMessage::Event(event) => {
            let _ = node.add_event(*event);
            node.process_consensus();
        }
        NetworkMessage::Events(events) => {
            for event in events {
                let _ = node.add_event(event);
            }
            node.process_consensus();
        }
        NetworkMessage::BlockSignature { height, signature } => {
            node.add_block_signature(height, signature);
        }
        NetworkMessage::Block(Some(block)) => {
            let _ = node.import_block(&block);
        }
        NetworkMessage::GetEvents { known, .. } => {
            let _ = node.events_after(&known, rng.below(1 << 20));
        }
        NetworkMessage::GetBlock { height } => {
            let _ = node.get_block(height);
        }
        _ => {}
    }
}

fn pick_hash(rng: &mut Rng, traffic: &Traffic) -> Hash {
    match rng.below(3) {
        0 => [0; 32],
        1 => rng.bytes(32).try_into().unwrap(),
        _ => traffic.events[rng.below(traffic.events.len())].hash,
    }
}

/// A real event with some fields changed, then signed again by its creator:
/// it passes the signature check and has to be judged on its content.
fn forged_event(rng: &mut Rng, traffic: &Traffic, keys: &[KeyPair], network_id: &Hash) -> Event {
    let base = &traffic.events[rng.below(traffic.events.len())];
    let key = keys
        .iter()
        .find(|k| k.address() == base.creator)
        .unwrap_or(&keys[0]);
    let mut epoch = base.epoch;
    let (mut self_parent, mut other_parent) = (base.self_parent, base.other_parent);
    let mut payload = base.payload.clone();
    let mut timestamp = base.timestamp;
    for _ in 0..1 + rng.below(3) {
        match rng.below(6) {
            0 => self_parent = pick_hash(rng, traffic),
            1 => other_parent = pick_hash(rng, traffic),
            2 => epoch = rng.interesting_u64(),
            3 => timestamp = rng.interesting_u64(),
            4 => {
                let tx = &traffic.transactions[rng.below(traffic.transactions.len())];
                payload.push(tx.clone());
            }
            _ => payload.clear(),
        }
    }
    Event::new_signed(
        key,
        network_id,
        epoch,
        self_parent,
        other_parent,
        payload,
        timestamp,
    )
}

/// A real block with its content or certificate changed.
fn forged_block(rng: &mut Rng, traffic: &Traffic) -> Block {
    let mut block = traffic.blocks[rng.below(traffic.blocks.len())].clone();
    match rng.below(5) {
        0 => block.header.height = rng.interesting_u64(),
        1 => block.header.prev_hash = rng.bytes(32).try_into().unwrap(),
        2 => {
            let extra = traffic.transactions[rng.below(traffic.transactions.len())].clone();
            block.transactions.push(extra);
        }
        3 => {
            if let Some(first) = block.certificate.first().cloned() {
                block.certificate.push(first);
            }
        }
        _ => block.certificate.clear(),
    }
    block
}

#[test]
fn fuzz_hostile_peer_messages() {
    let keys: Vec<KeyPair> = (0..2).map(|_| KeyPair::generate()).collect();
    let mut genesis = Genesis::new(
        DEFAULT_CHAIN_ID,
        keys.iter().map(|kp| hex::encode(kp.public_key())).collect(),
    );
    genesis.params.min_stake = 1_000;
    let (traffic, recorder_dirs) = record_traffic(&keys, &genesis);
    let encoded: Vec<Vec<u8>> = traffic
        .messages
        .iter()
        .map(NetworkMessage::to_bytes)
        .collect();

    let target_dir = temp_dir();
    let target_key = KeyPair::generate();
    let mut target = open(&target_dir, &target_key, &genesis);
    let network_id = target.network_id();

    // Genuine messages arrive among the hostile ones, so the node moves on
    // and later forgeries meet a node with history.
    fuzzing::run("peer messages", 800, |rng| match rng.below(5) {
        0 => {
            let message = traffic.messages[rng.below(traffic.messages.len())].clone();
            deliver(&mut target, message, rng);
        }
        1 | 2 => {
            let mut bytes = encoded[rng.below(encoded.len())].clone();
            rng.mutate(&mut bytes);
            if let Ok(message) = NetworkMessage::from_bytes(&bytes) {
                deliver(&mut target, message, rng);
            }
        }
        3 => {
            let event = forged_event(rng, &traffic, &keys, &network_id);
            deliver(&mut target, NetworkMessage::Event(Box::new(event)), rng);
        }
        _ => {
            let block = forged_block(rng, &traffic);
            deliver(
                &mut target,
                NetworkMessage::Block(Some(Box::new(block))),
                rng,
            );
        }
    });

    // Whatever it accepted, the node still catches up with the real chain
    // once the genuine history arrives in order...
    for event in &traffic.events {
        let _ = target.add_event(event.clone());
    }
    target.process_consensus();
    for block in &traffic.blocks {
        if block.header.height > target.height() {
            let result = target.import_block(block);
            assert!(
                result.is_ok(),
                "block {}: {:?}",
                block.header.height,
                result
            );
        }
    }
    let height = target.height();
    assert_eq!(height, traffic.blocks.len() as u64, "did not catch up");
    for block in &traffic.blocks {
        let ours = target.get_block(block.header.height).unwrap();
        assert_eq!(
            ours.hash(),
            block.hash(),
            "block {} differs",
            block.header.height
        );
    }
    // ...still serves peers, and opens again.
    let _ = target.events_after(&[], usize::MAX);
    drop(target);
    let reopened = open(&target_dir, &target_key, &genesis);
    assert_eq!(reopened.height(), height);
    drop(reopened);

    for dir in recorder_dirs.iter().chain([&target_dir]) {
        let _ = std::fs::remove_dir_all(dir);
    }
}
