// ---------------------------------------------------------------------------
//  Thunder Blockchain — P2P Networking
// ---------------------------------------------------------------------------
//  Encrypted TCP connections between nodes (see `pq_transport`), gossip of
//  transactions and events, and catching up:
//    - within an epoch, a node pulls the events it is missing and derives the
//      blocks itself
//    - from an earlier epoch, it downloads finalised blocks and verifies their
//      certificates and results
//
//  Peers are not trusted. Anything provably malformed closes the connection;
//  every connection has a message budget, a bounded send queue and a timeout.
// ---------------------------------------------------------------------------

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Serialize;
use thunder_consensus::abft::EventError;
use thunder_consensus::dag::DagError;
use thunder_consensus::types::Event;
use thunder_core::block::Block;
use thunder_core::crypto::{self, Address, Hash, KeyPair};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tokio::time::{interval, sleep, timeout};

use crate::node::{BlockError, Node};
use crate::pq_transport::{
    ClientHello, FrameOpener, FrameSealer, HandshakeInitiator, HandshakeResponder, SecureSession,
    ServerHello,
};
use crate::protocol::NetworkMessage;

/// Largest encrypted frame: a full block plus its certificate.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Largest handshake message; sent before the peer is authenticated.
const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;
/// Events sent in answer to one request.
const MAX_SYNC_BYTES: usize = 4 * 1024 * 1024;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Peers send a status every second, so silence means a dead connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const STATUS_INTERVAL: Duration = Duration::from_secs(1);
const EVENT_INTERVAL: Duration = Duration::from_millis(50);
const MAX_EVENT_INTERVAL: Duration = Duration::from_secs(30);
/// How long to sync with the first peer before creating our first event of an
/// epoch. If our data was lost, this recovers our earlier events; signing a new
/// first event next to them would be equivocation.
const FIRST_SYNC: Duration = Duration::from_secs(3);
/// Incoming handshakes processed at the same time; each costs signatures.
const MAX_HANDSHAKES: usize = 16;
/// Messages waiting to be sent to one peer before it is dropped as too slow.
const SEND_QUEUE: usize = 1024;
/// Message budget per peer: refill per second, and how much can be saved up.
const BUDGET_PER_SECOND: f64 = 5_000.0;
const BUDGET_MAX: f64 = 10_000.0;

type NetResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct P2pConfig {
    pub listen: SocketAddr,
    /// `host:port` of nodes to stay connected to.
    pub bootnodes: Vec<String>,
    pub max_peers: usize,
}

struct Peer {
    /// Distinguishes a connection from its replacement.
    connection: u64,
    /// The side that opened the connection.
    initiator: Address,
    sender: mpsc::Sender<Arc<NetworkMessage>>,
}

/// The node's connections. Create with [`P2p::start`].
pub struct P2p {
    node: Arc<RwLock<Node>>,
    key_pair: KeyPair,
    network_id: Hash,
    max_peers: usize,
    peers: Mutex<HashMap<Address, Peer>>,
    next_connection: AtomicU64,
    handshakes: Semaphore,
    next_event_at: Mutex<Instant>,
    first_peer_at: OnceLock<Instant>,
}

impl P2p {
    /// Listen for peers and connect to the bootnodes in the background.
    pub async fn start(
        node: Arc<RwLock<Node>>,
        config: P2pConfig,
    ) -> std::io::Result<(Arc<Self>, SocketAddr)> {
        let listener = TcpListener::bind(config.listen).await?;
        let address = listener.local_addr()?;
        let (key_pair, network_id) = {
            let node = node.read().expect("node lock");
            (node.key_pair.clone(), node.network_id())
        };
        let p2p = Arc::new(Self {
            node,
            key_pair,
            network_id,
            max_peers: config.max_peers,
            peers: Mutex::new(HashMap::new()),
            next_connection: AtomicU64::new(0),
            handshakes: Semaphore::new(MAX_HANDSHAKES),
            next_event_at: Mutex::new(Instant::now()),
            first_peer_at: OnceLock::new(),
        });
        tokio::spawn(p2p.clone().accept_loop(listener));
        for bootnode in config.bootnodes {
            tokio::spawn(p2p.clone().dial_loop(bootnode));
        }
        tokio::spawn(p2p.clone().status_loop());
        Ok((p2p, address))
    }

    pub fn peer_count(&self) -> usize {
        self.peers.lock().unwrap().len()
    }

    /// One step of consensus: create an event if it is time, derive newly
    /// decided blocks, and tell the peers. Call this about every 50 ms.
    pub fn drive(&self) -> Vec<Block> {
        let mut outgoing = Vec::new();
        let blocks = {
            let mut node = self.node.write().expect("node lock");
            for tx in node.take_new_transactions() {
                outgoing.push(NetworkMessage::Transaction(Box::new(tx)));
            }
            if node.needs_event()
                && self.may_sign(&node)
                && Instant::now() >= *self.next_event_at.lock().unwrap()
            {
                match node.create_event() {
                    Ok(event) => outgoing.push(NetworkMessage::Event(Box::new(event))),
                    Err(e) => tracing::error!("Cannot create event: {}", e),
                }
                *self.next_event_at.lock().unwrap() = Instant::now() + event_delay(&node);
            }
            node.process_consensus()
        };
        for block in &blocks {
            for signature in &block.certificate {
                outgoing.push(NetworkMessage::BlockSignature {
                    height: block.header.height,
                    signature: signature.clone(),
                });
            }
        }
        for message in outgoing {
            self.broadcast(message, None);
        }
        blocks
    }

    fn may_sign(&self, node: &Node) -> bool {
        let dag = &node.consensus.dag;
        node.consensus.committee().count() == 1
            || dag.latest_event(&self.key_pair.address()).is_some()
            || self
                .first_peer_at
                .get()
                .is_some_and(|t| t.elapsed() >= FIRST_SYNC)
    }

    // ── Connections ────────────────────────────────────────────────────

    async fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        loop {
            let Ok((stream, address)) = listener.accept().await else {
                sleep(Duration::from_millis(100)).await; // e.g. out of file handles
                continue;
            };
            let p2p = self.clone();
            tokio::spawn(async move {
                let handshake = async {
                    // Too many strangers at once: drop instead of queueing.
                    let _permit = p2p.handshakes.try_acquire()?;
                    timeout(HANDSHAKE_TIMEOUT, p2p.answer_handshake(stream)).await?
                };
                match handshake.await {
                    Ok((stream, session)) => p2p.run_connection(stream, session, false).await,
                    Err(e) => tracing::debug!("Handshake with {} failed: {}", address, e),
                }
            });
        }
    }

    async fn dial_loop(self: Arc<Self>, target: String) {
        let mut delay = Duration::from_secs(1);
        loop {
            match timeout(HANDSHAKE_TIMEOUT, self.dial(&target)).await {
                Ok(Ok((stream, session))) => {
                    let id = crypto::address_from_public_key(&session.peer_identity_pk);
                    if id == self.key_pair.address() {
                        return; // our own address is in the list
                    }
                    delay = Duration::from_secs(1);
                    self.clone().run_connection(stream, session, true).await;
                    // The peer may have connected to us in the meantime.
                    while self.peers.lock().unwrap().contains_key(&id) {
                        sleep(Duration::from_secs(1)).await;
                    }
                }
                Ok(Err(e)) => tracing::warn!("Cannot connect to {}: {}", target, e),
                Err(_) => tracing::warn!("Cannot connect to {}: timed out", target),
            }
            sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(30));
        }
    }

    async fn dial(&self, target: &str) -> NetResult<(TcpStream, SecureSession)> {
        let mut stream = TcpStream::connect(target).await?;
        let initiator = HandshakeInitiator::new(&self.key_pair, self.network_id)?;
        write_plain(&mut stream, initiator.client_hello()).await?;
        let reply: ServerHello = read_plain(&mut stream).await?;
        Ok((stream, initiator.finish(&reply)?))
    }

    async fn answer_handshake(
        &self,
        mut stream: TcpStream,
    ) -> NetResult<(TcpStream, SecureSession)> {
        let hello: ClientHello = read_plain(&mut stream).await?;
        let (reply, session) =
            HandshakeResponder::accept(&self.key_pair, &self.network_id, &hello)?;
        write_plain(&mut stream, &reply).await?;
        Ok((stream, session))
    }

    /// Exchange messages with an authenticated peer until either side stops.
    async fn run_connection(
        self: Arc<Self>,
        stream: TcpStream,
        session: SecureSession,
        outgoing: bool,
    ) {
        let id = crypto::address_from_public_key(&session.peer_identity_pk);
        let Some((connection, queue)) = self.register(id, outgoing) else {
            return;
        };
        let name = crypto::address_to_hex(&id)[..10].to_string();
        tracing::info!("Connected to {}", name);
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        let (sealer, opener) = session.split();

        self.greet(id);
        let result = tokio::select! {
            result = write_loop(writer, sealer, queue) => result,
            result = self.read_loop(id, reader, opener) => result,
        };
        let reason = result.map_or_else(|e| e.to_string(), |_| "closed".to_string());
        tracing::info!("Disconnected from {}: {}", name, reason);
        let mut peers = self.peers.lock().unwrap();
        if peers.get(&id).is_some_and(|p| p.connection == connection) {
            peers.remove(&id);
        }
    }

    /// Add a connection to the table, or refuse it.
    fn register(
        &self,
        id: Address,
        outgoing: bool,
    ) -> Option<(u64, mpsc::Receiver<Arc<NetworkMessage>>)> {
        let me = self.key_pair.address();
        if id == me {
            return None;
        }
        let initiator = if outgoing { me } else { id };
        let committee: HashSet<Address> = {
            let node = self.node.read().ok()?;
            let members = node.consensus.committee().active_validators();
            members.iter().map(|v| v.address).collect()
        };
        let mut peers = self.peers.lock().unwrap();
        if let Some(existing) = peers.get(&id) {
            // Two nodes that dial each other must drop the same connection:
            // keep the one opened by the smaller address.
            if existing.initiator != initiator && initiator == me.max(id) {
                return None;
            }
        } else if peers.len() >= self.max_peers {
            // Strangers must not be able to crowd out validators.
            let stranger = peers.keys().find(|p| !committee.contains(*p)).copied();
            match stranger {
                Some(stranger) if committee.contains(&id) => {
                    peers.remove(&stranger);
                }
                _ => return None,
            }
        }
        self.first_peer_at.get_or_init(Instant::now);
        let connection = self.next_connection.fetch_add(1, Ordering::Relaxed);
        let (sender, queue) = mpsc::channel(SEND_QUEUE);
        // Replacing an entry drops its sender, which ends the old connection.
        peers.insert(
            id,
            Peer {
                connection,
                initiator,
                sender,
            },
        );
        Some((connection, queue))
    }

    async fn read_loop(
        &self,
        id: Address,
        mut reader: impl AsyncRead + Unpin,
        mut opener: FrameOpener,
    ) -> NetResult<()> {
        let (mut budget, mut refilled) = (BUDGET_MAX, Instant::now());
        loop {
            let bytes = timeout(IDLE_TIMEOUT, read_frame(&mut reader, MAX_FRAME_BYTES)).await??;
            let message = opener.open(&bytes)?;

            budget += refilled.elapsed().as_secs_f64() * BUDGET_PER_SECOND;
            budget = budget.min(BUDGET_MAX) - cost(&message);
            refilled = Instant::now();
            if budget < 0.0 {
                return Err("too many messages".into());
            }
            // Verifying signatures and executing blocks is CPU work.
            tokio::task::block_in_place(|| self.handle(id, message))?;
        }
    }

    // ── Messages ───────────────────────────────────────────────────────

    /// Process a message. An error means the peer misbehaved.
    fn handle(&self, from: Address, message: NetworkMessage) -> NetResult<()> {
        match message {
            NetworkMessage::Status {
                height,
                epoch,
                events_digest,
            } => {
                let node = self.read_node()?;
                if epoch > node.consensus.epoch && height > node.height() {
                    let height = node.height() + 1;
                    self.send(&from, NetworkMessage::GetBlock { height });
                } else if epoch == node.consensus.epoch && events_digest != digest(&node) {
                    self.send(&from, get_events(&node));
                }
            }
            NetworkMessage::Transaction(tx) => {
                if !tx.verify_signature() {
                    return Err("transaction with an invalid signature".into());
                }
                // Other reasons to refuse it are normal, e.g. already known.
                // Accepted ones are passed on by `drive`.
                let _ = self.write_node()?.add_transaction(*tx);
            }
            NetworkMessage::Event(event) => {
                let mut node = self.write_node()?;
                // Forks travel only as ancestors of honest events: a cheater
                // could otherwise flood the network with them.
                if node.consensus.dag.forkers().contains_key(&event.creator) {
                    return Ok(());
                }
                match node.add_event((*event).clone()) {
                    Ok(()) => {
                        drop(node);
                        self.broadcast(NetworkMessage::Event(event), Some(&from));
                    }
                    Err(e) if is_missing_parent(&e) => self.send(&from, get_events(&node)),
                    Err(e) => check_event_error(e)?,
                }
            }
            NetworkMessage::GetEvents { epoch, known } => {
                let node = self.read_node()?;
                if epoch == node.consensus.epoch {
                    let events = node.consensus.dag.events_after(&known, MAX_SYNC_BYTES);
                    if !events.is_empty() {
                        self.send(&from, NetworkMessage::Events(events));
                    }
                }
            }
            NetworkMessage::Events(events) => {
                let mut node = self.write_node()?;
                let needed = without_unused_forks(&node, &events);
                for event in events {
                    if !needed.contains(&event.hash) {
                        continue;
                    }
                    match node.add_event(event) {
                        Err(e) if !is_missing_parent(&e) => check_event_error(e)?,
                        _ => {}
                    }
                }
            }
            NetworkMessage::BlockSignature { height, signature } => {
                let is_new = self
                    .write_node()?
                    .add_block_signature(height, signature.clone());
                if is_new {
                    let message = NetworkMessage::BlockSignature { height, signature };
                    self.broadcast(message, Some(&from));
                }
            }
            NetworkMessage::GetBlock { height } => {
                let block = self.read_node()?.get_block(height).cloned().map(Box::new);
                self.send(&from, NetworkMessage::Block(block));
            }
            NetworkMessage::Block(None) => {}
            NetworkMessage::Block(Some(block)) => {
                let height = block.header.height;
                let mut node = self.write_node()?;
                if height <= node.height() {
                    // We asked for its signatures.
                    for signature in block.certificate {
                        node.add_block_signature(height, signature);
                    }
                    return Ok(());
                }
                match node.import_block(&block) {
                    Ok(()) => {
                        let height = height + 1;
                        self.send(&from, NetworkMessage::GetBlock { height });
                    }
                    // The certificate may still be filling up; ask again later.
                    Err(BlockError::NotFinal | BlockError::DoesNotExtendChain) => {}
                    Err(e @ BlockError::WrongRound) => {
                        tracing::debug!("Ignoring block {}: {}", height, e)
                    }
                    Err(e) => {
                        // More than ⅔ of the stake signed something we cannot
                        // reproduce: a bug or incompatible versions.
                        tracing::error!("Cannot apply final block {}: {}", height, e);
                        return Err(e.into());
                    }
                }
            }
        }
        Ok(())
    }

    /// Tell a new peer where we are, and what is waiting in our mempool.
    fn greet(&self, id: Address) {
        let Ok(node) = self.read_node() else { return };
        self.send(&id, status(&node));
        for tx in node.mempool.iter().take(SEND_QUEUE / 2) {
            self.send(&id, NetworkMessage::Transaction(Box::new(tx.clone())));
        }
    }

    /// Repeatedly compare notes with all peers. Anything lost on the way is
    /// recovered here.
    async fn status_loop(self: Arc<Self>) {
        let mut ticker = interval(STATUS_INTERVAL);
        loop {
            ticker.tick().await;
            let (status, uncertified) = {
                let Ok(node) = self.read_node() else { return };
                (status(&node), node.first_uncertified_height())
            };
            self.broadcast(status, None);
            if let Some(height) = uncertified {
                self.broadcast(NetworkMessage::GetBlock { height }, None);
            }
        }
    }

    fn send(&self, to: &Address, message: NetworkMessage) {
        let mut peers = self.peers.lock().unwrap();
        let sent = peers
            .get(to)
            .is_none_or(|p| p.sender.try_send(Arc::new(message)).is_ok());
        if !sent {
            peers.remove(to); // too slow: ends the connection
        }
    }

    fn broadcast(&self, message: NetworkMessage, except: Option<&Address>) {
        let message = Arc::new(message);
        self.peers
            .lock()
            .unwrap()
            .retain(|id, peer| Some(id) == except || peer.sender.try_send(message.clone()).is_ok());
    }

    fn read_node(&self) -> NetResult<std::sync::RwLockReadGuard<'_, Node>> {
        self.node.read().map_err(|_| "node state is broken".into())
    }

    fn write_node(&self) -> NetResult<std::sync::RwLockWriteGuard<'_, Node>> {
        self.node.write().map_err(|_| "node state is broken".into())
    }
}

// ── Helpers ────────────────────────────────────────────────────────────────

fn status(node: &Node) -> NetworkMessage {
    NetworkMessage::Status {
        height: node.height(),
        epoch: node.consensus.epoch,
        events_digest: digest(node),
    }
}

fn latest_hashes(node: &Node) -> Vec<Hash> {
    let latest = node.consensus.dag.latest_events();
    latest.map(|e| e.event.hash).collect()
}

fn digest(node: &Node) -> Hash {
    crypto::hash_sha3_256(&latest_hashes(node).concat())
}

fn get_events(node: &Node) -> NetworkMessage {
    NetworkMessage::GetEvents {
        epoch: node.consensus.epoch,
        known: latest_hashes(node),
    }
}

/// Events are created quickly while rounds make progress. If they do not (too
/// much stake is offline), slow down instead of piling up useless events.
fn event_delay(node: &Node) -> Duration {
    let me = node.key_pair.address();
    let in_round = node
        .consensus
        .dag
        .latest_event(&me)
        .map_or(0, |e| e.index_in_round);
    let doublings = (in_round.saturating_sub(64) / 8).min(16) as u32;
    (EVENT_INTERVAL * 2u32.pow(doublings)).min(MAX_EVENT_INTERVAL)
}

fn is_missing_parent(error: &EventError) -> bool {
    matches!(
        error,
        EventError::Dag(DagError::MissingSelfParent | DagError::MissingOtherParent)
    )
}

/// Honest peers can send events we already have, or from an epoch we left.
fn check_event_error(error: EventError) -> NetResult<()> {
    match error {
        EventError::Dag(DagError::DuplicateEvent) | EventError::WrongEpoch { .. } => Ok(()),
        error => Err(error.into()),
    }
}

/// Which of these events to accept: all, except events of known forkers that
/// no other event in the batch builds on.
fn without_unused_forks(node: &Node, events: &[Event]) -> HashSet<Hash> {
    let forkers = node.consensus.dag.forkers();
    let mut needed: HashSet<Hash> = HashSet::new();
    let mut referenced: HashSet<Hash> = HashSet::new();
    for event in events.iter().rev() {
        if !forkers.contains_key(&event.creator) || referenced.contains(&event.hash) {
            needed.insert(event.hash);
            referenced.extend([event.self_parent, event.other_parent]);
        }
    }
    needed
}

fn cost(message: &NetworkMessage) -> f64 {
    match message {
        NetworkMessage::GetEvents { .. } => 200.0,
        NetworkMessage::GetBlock { .. } => 20.0,
        _ => 1.0,
    }
}

// ── Framing: 4-byte little-endian length, then the bytes ───────────────────

async fn read_frame(reader: &mut (impl AsyncRead + Unpin), max: usize) -> NetResult<Vec<u8>> {
    let length = reader.read_u32_le().await? as usize;
    if length > max {
        return Err("frame is too large".into());
    }
    // Grows with the data that really arrives, not with what was announced.
    let mut bytes = Vec::new();
    reader.take(length as u64).read_to_end(&mut bytes).await?;
    if bytes.len() != length {
        return Err("connection closed inside a frame".into());
    }
    Ok(bytes)
}

async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> NetResult<()> {
    writer.write_u32_le(u32::try_from(bytes.len())?).await?;
    writer.write_all(bytes).await?;
    Ok(writer.flush().await?)
}

async fn write_loop(
    mut writer: impl AsyncWrite + Unpin,
    mut sealer: FrameSealer,
    mut queue: mpsc::Receiver<Arc<NetworkMessage>>,
) -> NetResult<()> {
    while let Some(message) = queue.recv().await {
        let bytes = sealer.seal(&message)?;
        timeout(IDLE_TIMEOUT, write_frame(&mut writer, &bytes)).await??;
    }
    Ok(())
}

async fn read_plain<T: DeserializeOwned>(stream: &mut TcpStream) -> NetResult<T> {
    let bytes = read_frame(stream, MAX_HANDSHAKE_BYTES).await?;
    Ok(bincode::deserialize(&bytes)?)
}

async fn write_plain(stream: &mut TcpStream, value: &impl Serialize) -> NetResult<()> {
    write_frame(stream, &bincode::serialize(value)?).await
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genesis::{Genesis, DEFAULT_CHAIN_ID};
    use crate::node::NodeConfig;
    use thunder_core::transaction::Transaction;

    struct TestNode {
        node: Arc<RwLock<Node>>,
        p2p: Arc<P2p>,
        address: SocketAddr,
        driver: tokio::task::JoinHandle<()>,
    }

    async fn start(kp: &KeyPair, genesis: &Genesis, bootnodes: &[SocketAddr]) -> TestNode {
        let dir = std::env::temp_dir().join(format!("thunder_p2p_{}", rand::random::<u64>()));
        let config = NodeConfig {
            data_dir: dir.to_str().unwrap().to_string(),
        };
        let node = Node::open(kp.clone(), config, genesis).unwrap();
        let node = Arc::new(RwLock::new(node));
        let config = P2pConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            bootnodes: bootnodes.iter().map(|a| a.to_string()).collect(),
            max_peers: 10,
        };
        let (p2p, address) = P2p::start(node.clone(), config).await.unwrap();
        let drive = p2p.clone();
        let driver = tokio::spawn(async move {
            let mut ticker = interval(Duration::from_millis(20));
            loop {
                ticker.tick().await;
                tokio::task::block_in_place(|| drive.drive());
            }
        });
        TestNode {
            node,
            p2p,
            address,
            driver,
        }
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..600 {
            if done() {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out: {what}");
    }

    fn genesis(keys: &[KeyPair]) -> Genesis {
        let keys = keys.iter().map(|k| hex::encode(k.public_key())).collect();
        Genesis::new(DEFAULT_CHAIN_ID, keys)
    }

    fn balance(node: &TestNode, address: &Address) -> u64 {
        let node = node.node.read().unwrap();
        let state = node.state.read().unwrap();
        state.get_balance(address)
    }

    fn pay(node: &TestNode, from: &KeyPair, to: Address, amount: u64) {
        let mut node = node.node.write().unwrap();
        let nonce = node.next_nonce(&from.address());
        let mut tx = Transaction::new_transfer(
            DEFAULT_CHAIN_ID,
            nonce,
            from.address(),
            to,
            amount,
            21_000,
            1,
        );
        tx.sign(from);
        node.add_transaction(tx).unwrap();
    }

    fn assert_same_chain(nodes: &[&TestNode]) {
        let chains: Vec<Vec<Hash>> = nodes
            .iter()
            .map(|n| {
                n.node
                    .read()
                    .unwrap()
                    .chain
                    .iter()
                    .map(Block::hash)
                    .collect()
            })
            .collect();
        for a in &chains {
            for b in &chains {
                let shared = a.len().min(b.len());
                assert_eq!(a[..shared], b[..shared], "nodes disagree");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_four_validators_and_an_observer_agree_over_tcp() {
        let keys: Vec<KeyPair> = (0..4).map(|_| KeyPair::generate()).collect();
        let genesis = genesis(&keys);
        // Each node only knows the one before it; gossip has to do the rest.
        let mut nodes = vec![start(&keys[0], &genesis, &[]).await];
        for key in &keys[1..] {
            let previous = nodes.last().unwrap().address;
            nodes.push(start(key, &genesis, &[previous]).await);
        }
        let last = nodes.last().unwrap().address;
        let observer = start(&KeyPair::generate(), &genesis, &[last]).await;

        // Submitted to a node that is not a validator.
        pay(&observer, &keys[0], [9; 32], 700);
        until("transfer reaches everyone", || {
            nodes
                .iter()
                .chain([&observer])
                .all(|n| balance(n, &[9; 32]) == 700)
        })
        .await;

        // One of four validators disappears; the others continue.
        let gone = nodes.pop().unwrap();
        gone.driver.abort();
        gone.p2p.peers.lock().unwrap().clear();
        pay(&nodes[1], &keys[1], [9; 32], 50);
        until("three of four continue", || {
            nodes.iter().all(|n| balance(n, &[9; 32]) == 750)
        })
        .await;
        until("blocks get certified", || {
            let node = nodes[0].node.read().unwrap();
            node.first_uncertified_height().is_none()
        })
        .await;
        assert_same_chain(&nodes.iter().collect::<Vec<_>>());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_newcomer_syncs_past_epochs_from_certified_blocks() {
        let key = KeyPair::generate();
        let genesis = genesis(std::slice::from_ref(&key));
        let old = start(&key, &genesis, &[]).await;
        pay(&old, &key, [9; 32], 700);
        // Advance two epochs without waiting for the clock.
        tokio::task::block_in_place(|| loop {
            let mut node = old.node.write().unwrap();
            if node.consensus.epoch >= 2 {
                break;
            }
            node.create_event().unwrap();
            node.process_consensus();
        });

        let new = start(&KeyPair::generate(), &genesis, &[old.address]).await;
        until("newcomer catches up", || {
            new.node.read().unwrap().consensus.epoch == 2
        })
        .await;
        assert_eq!(balance(&new, &[9; 32]), 700);
        assert_same_chain(&[&old, &new]);

        // And it follows live transactions from there.
        pay(&new, &key, [9; 32], 1);
        until("live again", || balance(&new, &[9; 32]) == 701).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_nodes_of_another_network_cannot_connect() {
        let key = KeyPair::generate();
        let a = start(&key, &genesis(std::slice::from_ref(&key)), &[]).await;
        let other = KeyPair::generate();
        let b = start(&other, &genesis(std::slice::from_ref(&other)), &[a.address]).await;
        sleep(Duration::from_millis(1500)).await;
        assert_eq!(a.p2p.peer_count() + b.p2p.peer_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_garbage_and_forged_messages_close_the_connection() {
        let key = KeyPair::generate();
        let genesis = genesis(std::slice::from_ref(&key));
        let target = start(&key, &genesis, &[]).await;

        // A stranger announcing a 4 GB handshake is cut off.
        let mut stream = TcpStream::connect(target.address).await.unwrap();
        stream.write_u32_le(u32::MAX).await.unwrap();
        let read = timeout(Duration::from_secs(5), stream.read_u8()).await;
        assert!(read.unwrap().is_err());

        // So is an authenticated peer that invents an event.
        let bad = start(&KeyPair::generate(), &genesis, &[target.address]).await;
        until("connected", || bad.p2p.peer_count() == 1).await;
        let network_id = target.node.read().unwrap().network_id();
        let mut forged = Event::new_signed(&key, &network_id, 0, [0; 32], [0; 32], vec![], 1);
        forged.signature = bad.p2p.key_pair.sign(&forged.hash);
        let id = bad.p2p.key_pair.address();
        let before = target.p2p.peers.lock().unwrap()[&id].connection;
        bad.p2p
            .broadcast(NetworkMessage::Event(Box::new(forged)), None);
        until("disconnected", || {
            let peers = target.p2p.peers.lock().unwrap();
            peers.get(&id).is_none_or(|p| p.connection != before)
        })
        .await;
        assert!(target.node.read().unwrap().consensus.dag.is_empty());
    }
}
