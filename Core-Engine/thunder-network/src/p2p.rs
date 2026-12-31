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

use std::collections::{HashMap, HashSet, VecDeque};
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
use thunder_core::transaction::{Transaction, VerifiedTransaction};
use thunder_core::upgrades::Schedule;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tokio::time::{interval, sleep, timeout};

use crate::metrics;
use crate::node::{BlockError, Node};
use crate::pq_transport::{
    ClientHello, FrameOpener, FrameSealer, HandshakeInitiator, HandshakeResponder, SecureSession,
    ServerHello,
};
use crate::protocol::{
    CompactEvent, NetworkMessage, Restore, MAX_TX_BATCH, MAX_UPGRADES, MAX_UPGRADE_NAME,
};

/// Largest encrypted frame: a full block plus its certificate.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Largest handshake message; sent before the peer is authenticated.
const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;
/// Events sent in answer to one request.
const MAX_SYNC_BYTES: usize = 4 * 1024 * 1024;

/// Room in a frame for what the size limits leave out: an event's header and
/// payload hashes, a block's header, reward, evidence and certificate.
const FRAME_OVERHEAD: usize = 2 * 1024 * 1024;
// A sync answer may run one event past its limit; a block arrives whole.
const _: () = assert!(
    MAX_SYNC_BYTES + thunder_consensus::types::MAX_EVENT_BYTES + FRAME_OVERHEAD <= MAX_FRAME_BYTES
);
const _: () = assert!(crate::node::MAX_BLOCK_BYTES + FRAME_OVERHEAD <= MAX_FRAME_BYTES);

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Peers send a status every second, so silence means a dead connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const STATUS_INTERVAL: Duration = Duration::from_secs(1);
/// How often `drive` should be called.
pub const DRIVE_INTERVAL: Duration = MIN_EVENT_INTERVAL;
/// Shortest gap between our events, while transactions wait to be ordered:
/// a round takes a few events, so this sets how soon a transaction is final.
const MIN_EVENT_INTERVAL: Duration = Duration::from_millis(20);
/// The busy gap per validator. Every node checks every validator's events,
/// so a large committee keeps the slow pace: at most 200 events a second
/// to verify below ten validators, and no more than before above.
const EVENT_INTERVAL_PER_VALIDATOR: Duration = Duration::from_millis(5);
/// Gap while only an epoch is awaited, which is in no hurry: fewer events
/// to store.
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
/// Budget a gossiped transaction takes: a peer may pass on 25,000 a second.
const TX_COST: f64 = 0.2;
/// Bytes of transactions in one `Transactions` message.
const MAX_TX_BATCH_BYTES: usize = 2 * 1024 * 1024;
/// How long an unanswered request for events blocks the next one to the
/// same peer. One answer brings everything we lack, and can be large: a
/// request per arriving event (every 20 ms from each validator while one
/// is missing) would fetch the same events many times over.
const EVENTS_ANSWER_WAIT: Duration = Duration::from_millis(500);
/// How often the mempool is checked for transactions waiting too long.
const MEMPOOL_EXPIRY_INTERVAL: Duration = Duration::from_secs(60);
/// Transactions remembered per peer as held by it. Forgetting one only
/// means sending it whole once more.
const KNOWN_TXS: usize = 1 << 16;

/// Addresses kept for finding peers, in all and per IP address. The per-IP
/// limit keeps one machine from filling the book (and so from surrounding us
/// with its own nodes); loopback is exempt so local test networks work.
const MAX_KNOWN_ADDRESSES: usize = 1024;
const MAX_ADDRESSES_PER_IP: usize = 8;
/// Incoming connections accepted from one IP address (loopback exempt).
const MAX_INBOUND_PER_IP: usize = 2;
/// Addresses in one `Peers` message.
pub const MAX_PEERS_SHARED: usize = 32;
/// Failed dials after which a learned address is forgotten.
const MAX_DIAL_FAILURES: u8 = 3;
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(2);
/// Ask peers for addresses every this many discovery ticks.
const GET_PEERS_EVERY: u32 = 15;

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
    /// Where the connection comes from.
    remote: SocketAddr,
    /// The side that opened the connection.
    initiator: Address,
    sender: mpsc::Sender<Arc<Outgoing>>,
    /// Transactions it holds, shared with the connection's writer.
    known: Arc<Mutex<KnownTxs>>,
}

/// A message queued for a peer, with the hashes of the transactions it
/// carries (those of a `Transactions` batch or of an event's payload), so
/// they are hashed once and not once per peer.
struct Outgoing {
    message: NetworkMessage,
    txs: Vec<Hash>,
}

/// A new connection's id, its send queue, and what its peer holds.
type Registered = (u64, mpsc::Receiver<Arc<Outgoing>>, Arc<Mutex<KnownTxs>>);

/// Transactions a peer holds as far as we know: we sent them, or it did.
/// The oldest are forgotten first.
#[derive(Default)]
struct KnownTxs {
    set: HashSet<Hash>,
    order: VecDeque<Hash>,
}

impl KnownTxs {
    fn contains(&self, hash: &Hash) -> bool {
        self.set.contains(hash)
    }

    fn extend<'a>(&mut self, hashes: impl IntoIterator<Item = &'a Hash>) {
        for hash in hashes {
            if self.set.insert(*hash) {
                self.order.push_back(*hash);
            }
        }
        while self.order.len() > KNOWN_TXS {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
    }
}

/// The node's connections. Create with [`P2p::start`].
pub struct P2p {
    node: Arc<RwLock<Node>>,
    key_pair: KeyPair,
    network_id: Hash,
    max_peers: usize,
    peers: Mutex<HashMap<Address, Peer>>,
    next_connection: AtomicU64,
    /// Peers dropped because their send queue was full.
    slow_drops: AtomicU64,
    /// Compact events made whole from the mempool, and ones fetched whole
    /// because something was missing.
    restored_events: AtomicU64,
    refetched_events: AtomicU64,
    /// Peers asked for events and not answered yet, with when.
    asked_for_events: Mutex<HashMap<Address, Instant>>,
    /// Per peer, the events in its last status that we did not know.
    unknown_latest: Mutex<HashMap<Address, HashSet<Hash>>>,
    /// Peers whose upgrade schedule differs from ours from a height still
    /// ahead: the upgrade they disagree on, and that height.
    upgrade_mismatch: Mutex<HashMap<Address, (String, u64)>>,
    handshakes: Semaphore,
    next_event_at: Mutex<Instant>,
    /// When to next drop expired mempool transactions.
    next_expiry: Mutex<Instant>,
    first_peer_at: OnceLock<Instant>,
    /// The port we accept peers on, told to every peer.
    listen_port: u16,
    /// Addresses of other nodes, learned from peers.
    address_book: Mutex<HashMap<SocketAddr, KnownAddress>>,
    /// Addresses being dialed right now.
    dialing: Mutex<HashSet<SocketAddr>>,
}

#[derive(Debug, Clone, Default)]
struct KnownAddress {
    /// Set once we connected to it ourselves: only then do we pass it on.
    node: Option<Address>,
    failures: u8,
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
            slow_drops: AtomicU64::new(0),
            restored_events: AtomicU64::new(0),
            refetched_events: AtomicU64::new(0),
            asked_for_events: Mutex::new(HashMap::new()),
            unknown_latest: Mutex::new(HashMap::new()),
            upgrade_mismatch: Mutex::new(HashMap::new()),
            handshakes: Semaphore::new(MAX_HANDSHAKES),
            next_event_at: Mutex::new(Instant::now()),
            next_expiry: Mutex::new(Instant::now() + MEMPOOL_EXPIRY_INTERVAL),
            first_peer_at: OnceLock::new(),
            listen_port: address.port(),
            address_book: Mutex::new(HashMap::new()),
            dialing: Mutex::new(HashSet::new()),
        });
        tokio::spawn(p2p.clone().accept_loop(listener));
        for bootnode in config.bootnodes {
            tokio::spawn(p2p.clone().dial_loop(bootnode));
        }
        tokio::spawn(p2p.clone().status_loop());
        tokio::spawn(p2p.clone().discovery_loop());
        Ok((p2p, address))
    }

    pub fn peer_count(&self) -> usize {
        self.peers.lock().unwrap().len()
    }

    /// One step of consensus: create an event if it is time, derive newly
    /// decided blocks, and tell the peers. Call this about every 50 ms.
    pub fn drive(&self) -> Vec<Block> {
        let mut outgoing = Vec::new();
        // The node is held only to choose the event and to add it: hashing,
        // signing and the synced write happen while it serves others.
        let (draft, state) = {
            let mut node = self.node.write().expect("node lock");
            outgoing.extend(tx_batches(node.take_new_transactions()));
            let mut next_expiry = self.next_expiry.lock().unwrap();
            if Instant::now() >= *next_expiry {
                *next_expiry = Instant::now() + MEMPOOL_EXPIRY_INTERVAL;
                let dropped = node.expire_mempool();
                if dropped > 0 {
                    tracing::info!("{dropped} transactions expired from the mempool");
                }
            }
            drop(next_expiry);
            let due = node.needs_event()
                && self.may_sign(&node)
                && Instant::now() >= *self.next_event_at.lock().unwrap();
            let draft = due.then(|| {
                *self.next_event_at.lock().unwrap() = Instant::now() + event_delay(&node);
                node.draft_event()
            });
            (draft, node.state.clone())
        };
        if let Some(draft) = draft {
            let since = Instant::now();
            let (event, header) = draft.sign(&self.key_pair, &self.network_id);
            let added = self
                .node
                .write()
                .expect("node lock")
                .add_own_event(event, header);
            match added {
                // On disk before anyone sees it.
                Ok(own) => {
                    let event = own.store(&state);
                    self.node.write().expect("node lock").own_event_stored();
                    metrics::OWN_EVENT.record(1, since);
                    let txs = thunder_core::parallel::map(&event.payload, 64, Transaction::hash);
                    outgoing.push((NetworkMessage::Event(Box::new(event)), txs));
                }
                // Another of ours came first (e.g. synced back after a
                // restart): this one is dropped unsent.
                Err(EventError::OutdatedDraft) => {}
                Err(e) => tracing::error!("Cannot create event: {}", e),
            }
        }
        let blocks = self.node.write().expect("node lock").process_consensus();
        for block in &blocks {
            for signature in &block.certificate {
                let message = NetworkMessage::BlockSignature {
                    height: block.header.height,
                    signature: signature.clone(),
                };
                outgoing.push((message, Vec::new()));
            }
        }
        for (message, txs) in outgoing {
            self.broadcast_with(message, txs, None);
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
                    Ok((stream, session)) => {
                        p2p.run_connection(stream, session, false, address).await
                    }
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
                    let remote = stream.peer_addr();
                    if let Ok(remote) = remote {
                        self.learned_by_dialing(remote, id);
                        self.clone()
                            .run_connection(stream, session, true, remote)
                            .await;
                    }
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
        remote: SocketAddr,
    ) {
        let id = crypto::address_from_public_key(&session.peer_identity_pk);
        let Some((connection, queue, known)) = self.register(id, outgoing, remote) else {
            return;
        };
        let name = crypto::address_to_hex(&id)[..10].to_string();
        tracing::info!("Connected to {}", name);
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        let (sealer, opener) = session.split();

        self.greet(id);
        let result = tokio::select! {
            result = write_loop(writer, sealer, queue, known) => result,
            result = self.read_loop(id, reader, opener) => result,
        };
        let reason = result.map_or_else(|e| e.to_string(), |_| "closed".to_string());
        tracing::info!("Disconnected from {}: {}", name, reason);
        let mut peers = self.peers.lock().unwrap();
        if peers.get(&id).is_some_and(|p| p.connection == connection) {
            peers.remove(&id);
            self.asked_for_events.lock().unwrap().remove(&id);
            self.unknown_latest.lock().unwrap().remove(&id);
            self.forget_upgrade_mismatch(&id);
        }
    }

    /// Add a connection to the table, or refuse it.
    fn register(&self, id: Address, outgoing: bool, remote: SocketAddr) -> Option<Registered> {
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
        if !outgoing && !remote.ip().is_loopback() && !committee.contains(&id) {
            let same_ip = peers
                .values()
                .filter(|p| p.remote.ip() == remote.ip())
                .count();
            if same_ip >= MAX_INBOUND_PER_IP {
                return None;
            }
        }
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
        let known = Arc::new(Mutex::new(KnownTxs::default()));
        // Replacing an entry drops its sender, which ends the old connection.
        peers.insert(
            id,
            Peer {
                connection,
                remote,
                initiator,
                sender,
                known: known.clone(),
            },
        );
        Some((connection, queue, known))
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
            metrics::P2P_BYTES_IN.add(bytes.len() as u64);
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
            NetworkMessage::Upgrades(theirs) => {
                if theirs.entries().count() > MAX_UPGRADES
                    || theirs
                        .entries()
                        .any(|(name, _)| name.len() > MAX_UPGRADE_NAME)
                {
                    return Err("upgrade schedule is too large".into());
                }
                let (difference, ours, height) = {
                    let node = self.read_node()?;
                    let difference = node.upgrades().first_difference(&theirs);
                    let ours = difference
                        .as_ref()
                        .map(|(name, _)| describe_height(node.upgrades(), name));
                    (difference, ours, node.height())
                };
                self.forget_upgrade_mismatch(&from);
                if let (Some((name, at)), Some(ours)) = (difference, ours) {
                    let peer = &crypto::address_to_hex(&from)[..10];
                    tracing::warn!(
                        "Peer {peer} switches upgrade \"{name}\" on at another height than \
                         we do (ours: {ours}, theirs: {}); it is dropped from block {at}",
                        describe_height(&theirs, &name),
                    );
                    self.upgrade_mismatch
                        .lock()
                        .unwrap()
                        .insert(from, (name, at));
                    metrics::PEERS_UPGRADE_MISMATCH.fetch_add(1, Ordering::Relaxed);
                    self.check_upgrade_mismatch(&from, height)?;
                }
            }
            NetworkMessage::Hello { listen_port } => {
                let remote = self.peers.lock().unwrap().get(&from).map(|p| p.remote);
                if let Some(remote) = remote {
                    self.learn(SocketAddr::new(remote.ip(), listen_port));
                }
            }
            NetworkMessage::GetPeers => {
                let shared = self.shareable_addresses(&from);
                self.send(&from, NetworkMessage::Peers(shared));
            }
            NetworkMessage::Peers(addresses) => {
                if addresses.len() > MAX_PEERS_SHARED {
                    return Err("too many addresses".into());
                }
                for address in addresses {
                    self.learn(address);
                }
            }
            NetworkMessage::Status {
                height,
                epoch,
                latest,
            } => {
                let node = self.read_node()?;
                self.check_upgrade_mismatch(&from, node.height())?;
                if epoch > node.consensus.epoch && height > node.height() {
                    let height = node.height() + 1;
                    self.send(&from, NetworkMessage::GetBlock { height });
                } else if epoch == node.consensus.epoch {
                    // Under load the newest events are usually still on their
                    // way, so only one still unknown a status later shows a gap.
                    let dag = &node.consensus.dag;
                    let unknown: HashSet<Hash> = latest
                        .into_iter()
                        .filter(|hash| dag.get(hash).is_none())
                        .collect();
                    let before = self.unknown_latest.lock().unwrap().insert(from, unknown);
                    if before.is_some_and(|before| before.iter().any(|h| dag.get(h).is_none())) {
                        self.ask_for_events(&from, &node);
                    }
                }
            }
            NetworkMessage::Transaction(tx) => self.take_transactions(&from, vec![*tx])?,
            NetworkMessage::Transactions(txs) => {
                if txs.len() > MAX_TX_BATCH {
                    return Err("too many transactions in one message".into());
                }
                self.take_transactions(&from, txs)?;
            }
            NetworkMessage::Event(event) => self.take_event(&from, *event, false)?,
            NetworkMessage::CompactEvent(compact) => {
                let restored = {
                    let node = self.read_node()?;
                    if node.consensus.dag.get(&compact.event.hash).is_some() {
                        return Ok(());
                    }
                    // Pending, or already in a block (an event can come late).
                    compact.restore(|hash| {
                        node.mempool
                            .get(hash)
                            .cloned()
                            .or_else(|| node.find_transaction(hash).map(|(tx, _)| tx))
                    })
                };
                match restored {
                    Ok(event) => {
                        self.restored_events.fetch_add(1, Ordering::Relaxed);
                        self.take_event(&from, event, true)?
                    }
                    Err(Restore::Missing) => self.refetch(&from)?,
                    Err(Restore::Malformed) => return Err("malformed compact event".into()),
                }
            }
            NetworkMessage::GetEvents { epoch, known } => {
                let node = self.read_node()?;
                if epoch == node.consensus.epoch {
                    let events = node.events_after(&known, MAX_SYNC_BYTES);
                    if !events.is_empty() {
                        self.send(&from, NetworkMessage::Events(events));
                    }
                }
            }
            NetworkMessage::Events(events) => {
                self.asked_for_events.lock().unwrap().remove(&from);
                let mut node = self.write_node()?;
                let needed = without_unused_forks(&node, &events);
                for event in events {
                    if !needed.contains(&event.hash) {
                        continue;
                    }
                    let since = Instant::now();
                    let added = node.add_event(event);
                    metrics::PEER_EVENT_ADD.record(1, since);
                    match added {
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
                let block = self.read_node()?.get_block(height).map(Box::new);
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
        self.send(
            &id,
            NetworkMessage::Hello {
                listen_port: self.listen_port,
            },
        );
        self.send(&id, NetworkMessage::GetPeers);
        let Ok(node) = self.read_node() else { return };
        self.send(&id, NetworkMessage::Upgrades(node.upgrades().clone()));
        self.send(&id, status(&node));
        let pending = node
            .mempool
            .entries()
            .map(|(h, tx)| (*h, tx.clone()))
            .collect();
        drop(node);
        for (batch, txs) in tx_batches(pending) {
            self.send_with(&id, batch, txs);
        }
    }

    /// A peer whose rules differ from ours for the next block must go: it
    /// would execute blocks another way.
    fn check_upgrade_mismatch(&self, peer: &Address, height: u64) -> NetResult<()> {
        let mismatch = self.upgrade_mismatch.lock().unwrap().get(peer).cloned();
        match mismatch {
            Some((name, at)) if at <= height + 1 => Err(format!(
                "it runs other rules from block {at}: upgrade \"{name}\" is scheduled \
                 differently"
            )
            .into()),
            _ => Ok(()),
        }
    }

    fn forget_upgrade_mismatch(&self, peer: &Address) {
        if self.upgrade_mismatch.lock().unwrap().remove(peer).is_some() {
            metrics::PEERS_UPGRADE_MISMATCH.fetch_sub(1, Ordering::Relaxed);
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

    // ── Finding peers ──────────────────────────────────────────────────

    /// Remember an address someone told us about. Nothing about it is
    /// trusted until we connect to it ourselves.
    fn learn(&self, address: SocketAddr) {
        let ip = address.ip();
        if address.port() == 0 || ip.is_unspecified() || ip.is_multicast() {
            return;
        }
        if address.port() == self.listen_port && ip.is_loopback() {
            return; // most likely ourselves
        }
        let mut book = self.address_book.lock().unwrap();
        if book.contains_key(&address) || book.len() >= MAX_KNOWN_ADDRESSES {
            return;
        }
        if !ip.is_loopback() && book.keys().filter(|a| a.ip() == ip).count() >= MAX_ADDRESSES_PER_IP
        {
            return;
        }
        book.insert(address, KnownAddress::default());
    }

    /// We dialed `address` and reached `node` there.
    fn learned_by_dialing(&self, address: SocketAddr, node: Address) {
        let mut book = self.address_book.lock().unwrap();
        if node == self.key_pair.address() {
            book.remove(&address);
            return;
        }
        let entry = book.entry(address).or_default();
        entry.node = Some(node);
        entry.failures = 0;
    }

    /// Addresses we reached ourselves, for a peer that asked.
    fn shareable_addresses(&self, asking: &Address) -> Vec<SocketAddr> {
        use rand::seq::IteratorRandom;
        let book = self.address_book.lock().unwrap();
        book.iter()
            .filter(|(_, k)| k.node.is_some_and(|n| n != *asking))
            .map(|(a, _)| *a)
            .choose_multiple(&mut rand::thread_rng(), MAX_PEERS_SHARED)
    }

    /// Keep enough connections: dial addresses learned from peers, the
    /// committee's first. Bootnodes are redialed by their own loops.
    async fn discovery_loop(self: Arc<Self>) {
        let mut ticker = interval(DISCOVERY_INTERVAL);
        let mut ticks: u32 = 0;
        loop {
            ticker.tick().await;
            ticks = ticks.wrapping_add(1);
            if ticks.is_multiple_of(GET_PEERS_EVERY) {
                self.broadcast(NetworkMessage::GetPeers, None);
            }
            let target = (self.max_peers * 2 / 3).max(1);
            if self.peer_count() >= target {
                continue;
            }
            match self.next_to_dial() {
                Some(address) => {
                    tokio::spawn(self.clone().dial_once(address));
                }
                // Short of peers and nobody left to try: ask around now.
                None => self.broadcast(NetworkMessage::GetPeers, None),
            }
        }
    }

    fn next_to_dial(&self) -> Option<SocketAddr> {
        use rand::seq::IteratorRandom;
        let committee: HashSet<Address> = match self.read_node() {
            Ok(node) => node
                .consensus
                .committee()
                .active_validators()
                .iter()
                .map(|v| v.address)
                .collect(),
            Err(_) => return None,
        };
        let connected: HashSet<Address> = self.peers.lock().unwrap().keys().copied().collect();
        let dialing = self.dialing.lock().unwrap();
        let book = self.address_book.lock().unwrap();
        let candidates = book.iter().filter(|(address, known)| {
            !dialing.contains(address) && known.node.is_none_or(|n| !connected.contains(&n))
        });
        let (members, others): (Vec<_>, Vec<_>) =
            candidates.partition(|(_, k)| k.node.is_some_and(|n| committee.contains(&n)));
        let mut rng = rand::thread_rng();
        members
            .into_iter()
            .choose(&mut rng)
            .or_else(|| others.into_iter().choose(&mut rng))
            .map(|(address, _)| *address)
    }

    async fn dial_once(self: Arc<Self>, address: SocketAddr) {
        if !self.dialing.lock().unwrap().insert(address) {
            return;
        }
        let target = address.to_string();
        match timeout(HANDSHAKE_TIMEOUT, self.dial(&target)).await {
            Ok(Ok((stream, session))) => {
                let id = crypto::address_from_public_key(&session.peer_identity_pk);
                self.learned_by_dialing(address, id);
                self.dialing.lock().unwrap().remove(&address);
                if id != self.key_pair.address() {
                    self.clone()
                        .run_connection(stream, session, true, address)
                        .await;
                }
            }
            _ => {
                self.dialing.lock().unwrap().remove(&address);
                let mut book = self.address_book.lock().unwrap();
                if let Some(known) = book.get_mut(&address) {
                    known.failures += 1;
                    if known.failures >= MAX_DIAL_FAILURES {
                        book.remove(&address);
                    }
                }
            }
        }
    }

    fn send(&self, to: &Address, message: NetworkMessage) {
        self.send_with(to, message, Vec::new());
    }

    /// `send` of a message carrying the transactions `txs` hashes to.
    fn send_with(&self, to: &Address, message: NetworkMessage, txs: Vec<Hash>) {
        let message = Arc::new(Outgoing { message, txs });
        let mut peers = self.peers.lock().unwrap();
        let sent = peers
            .get(to)
            .is_none_or(|p| p.sender.try_send(message).is_ok());
        if !sent {
            peers.remove(to); // too slow: ends the connection
            self.slow_drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn broadcast(&self, message: NetworkMessage, except: Option<&Address>) {
        self.broadcast_with(message, Vec::new(), except);
    }

    /// `broadcast` of a message carrying the transactions `txs` hashes to.
    fn broadcast_with(&self, message: NetworkMessage, txs: Vec<Hash>, except: Option<&Address>) {
        let message = Arc::new(Outgoing { message, txs });
        self.peers.lock().unwrap().retain(|id, peer| {
            let kept = Some(id) == except || peer.sender.try_send(message.clone()).is_ok();
            if !kept {
                self.slow_drops.fetch_add(1, Ordering::Relaxed);
            }
            kept
        });
    }

    /// Admit transactions from a peer. Signatures are checked on all cores
    /// before taking the node's lock, and only for ones not pending already:
    /// every peer passes each transaction on.
    fn take_transactions(&self, from: &Address, txs: Vec<Transaction>) -> NetResult<()> {
        let hashes: Vec<Hash> = txs.iter().map(Transaction::hash).collect();
        self.peer_holds(from, &hashes);
        let (fresh, keys): (Vec<Transaction>, Vec<_>) = {
            let node = self.read_node()?;
            txs.into_iter()
                .zip(&hashes)
                .filter(|(tx, hash)| node.mempool.get(hash) != Some(tx))
                // One the node would refuse anyway (a used or far-off nonce,
                // too low a price, no funds…) costs no signature check: a
                // peer cannot make us verify what we would not keep.
                .filter(|(tx, _)| node.precheck_batched(tx).is_ok())
                .map(|(tx, _)| {
                    let key = node.recorded_key(&tx);
                    (tx, key)
                })
                // Without its key, and the key not recorded here yet (we are
                // behind): not checkable now, and no fault of the peer.
                .filter(|(tx, key)| tx.carries_public_key() || key.is_some())
                .unzip()
        };
        metrics::GOSSIP_TX_SKIPPED.add((hashes.len() - fresh.len()) as u64);
        let since = Instant::now();
        let checked = VerifiedTransaction::check_all(fresh, &keys);
        metrics::GOSSIP_TX_CHECK.record(checked.len() as u64, since);
        let forged = checked.iter().any(Option::is_none);
        let mut node = self.write_node()?;
        let since = Instant::now();
        let count = checked.len() as u64;
        for tx in checked.into_iter().flatten() {
            // Other reasons to refuse one are normal, e.g. a used nonce.
            // Accepted ones are passed on by `drive`.
            let _ = node.add_gossiped_transaction(tx, from);
        }
        metrics::GOSSIP_TX_ADMIT.record(count, since);
        if forged {
            return Err("transaction with an invalid signature".into());
        }
        Ok(())
    }

    /// Add an event from a peer and pass it on. One `restored` from a
    /// `CompactEvent` that turns out wrong (we hold another copy of one of
    /// its transactions, e.g. one with its key) is fetched whole instead.
    fn take_event(&self, from: &Address, event: Event, restored: bool) -> NetResult<()> {
        let mut node = self.write_node()?;
        // Forks travel only as ancestors of honest events: a cheater
        // could otherwise flood the network with them.
        if node.consensus.dag.forkers().contains_key(&event.creator) {
            return Ok(());
        }
        let since = Instant::now();
        let added = node.add_event(event.clone());
        metrics::PEER_EVENT_ADD.record(1, since);
        match added {
            Ok(()) => {
                drop(node);
                let txs = thunder_core::parallel::map(&event.payload, 64, Transaction::hash);
                self.peer_holds(from, &txs);
                self.broadcast_with(NetworkMessage::Event(Box::new(event)), txs, Some(from));
            }
            Err(e) if is_missing_parent(&e) => self.ask_for_events(from, &node),
            Err(EventError::WrongHash) if restored => {
                drop(node);
                self.refetch(from)?
            }
            Err(e) => check_event_error(e)?,
        }
        Ok(())
    }

    /// Ask `from` for the events we lack, whole, after a compact one could
    /// not be made whole.
    fn refetch(&self, from: &Address) -> NetResult<()> {
        self.refetched_events.fetch_add(1, Ordering::Relaxed);
        self.ask_for_events(from, &*self.read_node()?);
        Ok(())
    }

    /// Ask `from` for the events we lack, unless an earlier request is
    /// still unanswered (see `EVENTS_ANSWER_WAIT`).
    fn ask_for_events(&self, from: &Address, node: &Node) {
        {
            let mut asked = self.asked_for_events.lock().unwrap();
            let now = Instant::now();
            if asked
                .get(from)
                .is_some_and(|t| now < *t + EVENTS_ANSWER_WAIT)
            {
                return;
            }
            asked.insert(*from, now);
        }
        metrics::EVENTS_FETCHED.add(1);
        self.send(from, get_events(node));
    }

    /// `from` holds these transactions: events need not carry them to it.
    fn peer_holds(&self, from: &Address, txs: &[Hash]) {
        let known = self
            .peers
            .lock()
            .unwrap()
            .get(from)
            .map(|p| p.known.clone());
        if let Some(known) = known {
            known.lock().unwrap().extend(txs);
        }
    }

    fn read_node(&self) -> NetResult<std::sync::RwLockReadGuard<'_, Node>> {
        let since = Instant::now();
        let node = self.node.read().map_err(|_| "node state is broken".into());
        metrics::NODE_LOCK_WAIT.record(1, since);
        node
    }

    fn write_node(&self) -> NetResult<std::sync::RwLockWriteGuard<'_, Node>> {
        let since = Instant::now();
        let node = self.node.write().map_err(|_| "node state is broken".into());
        metrics::NODE_LOCK_WAIT.record(1, since);
        node
    }
}

// ── Helpers ────────────────────────────────────────────────────────────────

fn status(node: &Node) -> NetworkMessage {
    NetworkMessage::Status {
        height: node.height(),
        epoch: node.consensus.epoch,
        latest: latest_hashes(node),
    }
}

fn latest_hashes(node: &Node) -> Vec<Hash> {
    let latest = node.consensus.dag.latest_events();
    latest.map(|e| e.event.hash).collect()
}

/// `txs` as `Transactions` messages, each within the count and byte limits.
/// With the hashes of each batch's transactions.
fn tx_batches(txs: Vec<(Hash, Transaction)>) -> Vec<(NetworkMessage, Vec<Hash>)> {
    let mut batches = Vec::new();
    let (mut batch, mut hashes, mut bytes) = (Vec::new(), Vec::new(), 0);
    for (hash, tx) in txs {
        let size = bincode::serialized_size(&tx).unwrap_or(u64::MAX) as usize;
        if !batch.is_empty() && (batch.len() == MAX_TX_BATCH || bytes + size > MAX_TX_BATCH_BYTES) {
            let full = NetworkMessage::Transactions(std::mem::take(&mut batch));
            batches.push((full, std::mem::take(&mut hashes)));
            bytes = 0;
        }
        bytes += size;
        batch.push(tx);
        hashes.push(hash);
    }
    if !batch.is_empty() {
        batches.push((NetworkMessage::Transactions(batch), hashes));
    }
    batches
}

fn get_events(node: &Node) -> NetworkMessage {
    NetworkMessage::GetEvents {
        epoch: node.consensus.epoch,
        known: latest_hashes(node),
    }
}

/// Events are created quickly while rounds make progress. If they do not (too
/// much stake is offline), slow down instead of piling up useless events.
/// A round that is merely slow (a busy machine) must not count as stuck, so
/// how long one may take is the same at either pace: about 3 s at full
/// speed, then the gap doubles about every 0.4 s of events.
fn event_delay(node: &Node) -> Duration {
    let me = node.key_pair.address();
    let in_round = node
        .consensus
        .dag
        .latest_event(&me)
        .map_or(0, |e| e.index_in_round);
    let base = if node.has_work_to_order() {
        let members = node.consensus.committee().count() as u32;
        (EVENT_INTERVAL_PER_VALIDATOR * members).clamp(MIN_EVENT_INTERVAL, EVENT_INTERVAL)
    } else {
        EVENT_INTERVAL
    };
    let per_slow = (EVENT_INTERVAL.as_millis() / base.as_millis()) as u64;
    let doublings = (in_round.saturating_sub(64 * per_slow) / (8 * per_slow)).min(16) as u32;
    (base * 2u32.pow(doublings)).min(MAX_EVENT_INTERVAL)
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

/// "block 1500", or "never" for an upgrade the schedule does not list.
fn describe_height(schedule: &Schedule, name: &str) -> String {
    schedule
        .entries()
        .find(|(n, _)| *n == name)
        .map_or("never".to_string(), |(_, h)| format!("block {h}"))
}

fn cost(message: &NetworkMessage) -> f64 {
    match message {
        // Each new one costs a signature check, a known one only a lookup.
        NetworkMessage::Transactions(txs) => (txs.len() as f64 * TX_COST).max(1.0),
        NetworkMessage::GetEvents { .. } => 200.0,
        NetworkMessage::GetBlock { .. } => 20.0,
        NetworkMessage::GetPeers | NetworkMessage::Peers(_) => 50.0,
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

/// Sends the queue in order. An event goes without the transactions the
/// peer holds; what is sent, the peer holds from then on. In order on one
/// connection, so a batch reaches the peer before an event built on it.
async fn write_loop(
    mut writer: impl AsyncWrite + Unpin,
    mut sealer: FrameSealer,
    mut queue: mpsc::Receiver<Arc<Outgoing>>,
    known: Arc<Mutex<KnownTxs>>,
) -> NetResult<()> {
    while let Some(outgoing) = queue.recv().await {
        let compact = {
            let mut known = known.lock().unwrap();
            let compact = match &outgoing.message {
                NetworkMessage::Event(event) => {
                    CompactEvent::new(event, &outgoing.txs, |hash| known.contains(hash))
                }
                _ => None,
            };
            known.extend(&outgoing.txs);
            compact
        };
        let bytes = match compact {
            Some(compact) => sealer.seal(&NetworkMessage::CompactEvent(Box::new(compact)))?,
            None => sealer.seal(&outgoing.message)?,
        };
        timeout(IDLE_TIMEOUT, write_frame(&mut writer, &bytes)).await??;
        metrics::P2P_BYTES_OUT.add(bytes.len() as u64);
    }
    Ok(())
}

async fn read_plain<T: DeserializeOwned>(stream: &mut TcpStream) -> NetResult<T> {
    let bytes = read_frame(stream, MAX_HANDSHAKE_BYTES).await?;
    Ok(thunder_core::codec::decode(&bytes)?)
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
                let node = n.node.read().unwrap();
                (0..=node.height())
                    .map(|h| node.get_block(h).unwrap().hash())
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

    /// Two validators, and a funded sender, connected.
    async fn pair_with_sender() -> (TestNode, TestNode, KeyPair, [KeyPair; 2]) {
        let keys = [KeyPair::generate(), KeyPair::generate()];
        let sender = KeyPair::generate();
        let mut genesis = genesis(&keys);
        genesis.accounts = vec![crate::genesis::GenesisAccount {
            address: crypto::address_to_hex(&sender.address()),
            balance: 1_000_000_000,
        }];
        let a = start(&keys[0], &genesis, &[]).await;
        let b = start(&keys[1], &genesis, &[a.address]).await;
        until("connected", || {
            a.p2p.peer_count() == 1 && b.p2p.peer_count() == 1
        })
        .await;
        (a, b, sender, keys)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_events_leave_out_transactions_the_peer_holds() {
        let (a, b, sender, _) = pair_with_sender().await;
        for amount in 1..=5 {
            pay(&a, &sender, [9; 32], amount);
        }
        until("every transfer runs on both", || {
            [&a, &b].iter().all(|n| balance(n, &[9; 32]) == 15)
        })
        .await;
        let restored = |n: &TestNode| n.p2p.restored_events.load(Ordering::Relaxed);
        assert!(restored(&b) > 0, "b had every transaction before a's event");
        assert_same_chain(&[&a, &b]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_a_compact_event_missing_a_transaction_is_fetched_whole() {
        let (a, b, sender, keys) = pair_with_sender().await;
        // a makes its event by hand, carrying a transaction b never got.
        a.driver.abort();
        let mut tx =
            Transaction::new_transfer(DEFAULT_CHAIN_ID, 0, sender.address(), [9; 32], 7, 21_000, 1);
        tx.sign(&sender);
        let event = {
            let mut node = a.node.write().unwrap();
            let checked = VerifiedTransaction::check(tx.clone(), None).unwrap();
            node.add_verified_transaction(checked).unwrap();
            node.create_event().unwrap()
        };
        assert_eq!(event.payload, vec![tx]);
        let hashes: Vec<Hash> = event.payload.iter().map(Transaction::hash).collect();
        let compact = CompactEvent::new(&event, &hashes, |_| true).unwrap();
        assert!(compact.event.payload.is_empty());

        b.p2p
            .handle(
                keys[0].address(),
                NetworkMessage::CompactEvent(Box::new(compact)),
            )
            .unwrap();
        assert_eq!(b.p2p.refetched_events.load(Ordering::Relaxed), 1);
        assert_eq!(b.p2p.restored_events.load(Ordering::Relaxed), 0);
        // Asked for at once; the status sync every second would also bring
        // it, so this does not tell the two apart.
        until("b has the event, whole", || {
            b.node
                .read()
                .unwrap()
                .consensus
                .dag
                .get(&event.hash)
                .is_some()
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_a_status_asks_for_events_only_when_one_stays_unknown() {
        let (a, b, _, _) = pair_with_sender().await;
        a.driver.abort();
        let tip = |n: &TestNode, who: &Address| {
            let node = n.node.read().unwrap();
            node.consensus.dag.latest_event(who).map(|e| e.event.hash)
        };
        let a_id = a.node.read().unwrap().key_pair.address();
        let a_tip = tip(&a, &a_id);
        until("b has a's events so far", || tip(&b, &a_id) == a_tip).await;
        let event = a.node.write().unwrap().create_event().unwrap();

        // Statuses from a stranger, so no real one gets in between.
        let peer = KeyPair::generate().address();
        let epoch = b.node.read().unwrap().consensus.epoch;
        let status = |latest: Vec<Hash>| {
            let message = NetworkMessage::Status {
                height: 0,
                epoch,
                latest,
            };
            b.p2p.handle(peer, message).unwrap();
        };
        let asked = || b.p2p.asked_for_events.lock().unwrap().contains_key(&peer);

        // Still on its way at one status, here by the next: nothing to ask.
        status(vec![event.hash]);
        b.node.write().unwrap().add_event(event).unwrap();
        status(Vec::new());
        assert!(!asked());

        // Still missing a status later: a gap, so ask.
        status(vec![[5; 32]]);
        assert!(!asked());
        status(Vec::new());
        assert!(asked());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_a_transaction_with_a_used_nonce_is_dropped_unchecked() {
        let (a, b, sender, keys) = pair_with_sender().await;
        pay(&a, &sender, [9; 32], 1);
        until("the transfer runs on b", || balance(&b, &[9; 32]) == 1).await;

        // Nonce 0 again, with a broken signature: dropped before checking,
        // so not taken for a forgery.
        let mut late =
            Transaction::new_transfer(DEFAULT_CHAIN_ID, 0, sender.address(), [8; 32], 2, 21_000, 1);
        late.sign(&sender);
        late.value = 3;
        assert!(VerifiedTransaction::check(late.clone(), None).is_none());
        b.p2p
            .handle(
                keys[0].address(),
                NetworkMessage::Transactions(vec![late.clone()]),
            )
            .unwrap();
        assert!(b.node.read().unwrap().mempool.get(&late.hash()).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_a_burst_of_transactions_reaches_peers_in_batches() {
        let keys: Vec<KeyPair> = (0..2).map(|_| KeyPair::generate()).collect();
        let senders: Vec<KeyPair> = (0..300).map(|_| KeyPair::generate()).collect();
        let mut genesis = genesis(&keys);
        genesis.accounts = senders
            .iter()
            .map(|kp| crate::genesis::GenesisAccount {
                address: crypto::address_to_hex(&kp.address()),
                balance: 1_000_000_000,
            })
            .collect();
        let a = start(&keys[0], &genesis, &[]).await;
        let b = start(&keys[1], &genesis, &[a.address]).await;
        until("connected", || {
            a.p2p.peer_count() == 1 && b.p2p.peer_count() == 1
        })
        .await;

        // More at once than a peer's send queue holds as single messages.
        let txs: Vec<Transaction> =
            thunder_core::parallel::map(&(0..senders.len() * 5).collect::<Vec<_>>(), 16, |i| {
                let kp = &senders[i / 5];
                let mut tx = Transaction::new_transfer(
                    DEFAULT_CHAIN_ID,
                    (i % 5) as u64,
                    kp.address(),
                    [9; 32],
                    1,
                    21_000,
                    1,
                );
                tx.sign(kp);
                tx
            });
        assert!(txs.len() > SEND_QUEUE);
        let keys_known = vec![None; txs.len()];
        {
            let mut node = a.node.write().unwrap();
            for tx in VerifiedTransaction::check_all(txs.clone(), &keys_known) {
                node.add_verified_transaction(tx.unwrap()).unwrap();
            }
        }
        until("every transfer runs on both", || {
            [&a, &b]
                .iter()
                .all(|n| balance(n, &[9; 32]) == txs.len() as u64)
        })
        .await;
        let drops = |n: &TestNode| n.p2p.slow_drops.load(Ordering::Relaxed);
        assert_eq!(
            (drops(&a), drops(&b)),
            (0, 0),
            "the burst cost the connection"
        );
        assert_same_chain(&[&a, &b]);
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
    async fn test_peers_part_where_their_upgrade_schedules_part() {
        use thunder_core::upgrades::{Feature, Schedule};
        let keys = [KeyPair::generate(), KeyPair::generate()];
        let sender = KeyPair::generate();
        let mut upgraded = genesis(&keys);
        upgraded.accounts = vec![crate::genesis::GenesisAccount {
            address: crypto::address_to_hex(&sender.address()),
            balance: 1_000_000_000,
        }];
        upgraded.upgrades = Schedule::new();
        upgraded.upgrades.insert(Feature::Noop, 3);
        // The other validator never got the new schedule. Same network id.
        let outdated = Genesis {
            upgrades: Schedule::new(),
            ..upgraded.clone()
        };
        assert_eq!(upgraded.network_id(), outdated.network_id());

        let a = start(&keys[0], &upgraded, &[]).await;
        let b = start(&keys[1], &outdated, &[a.address]).await;
        // Rules still agree for the next block: they work together, warned.
        until("connected", || {
            a.p2p.peer_count() == 1 && b.p2p.peer_count() == 1
        })
        .await;
        until("mismatch noticed", || {
            a.p2p
                .upgrade_mismatch
                .lock()
                .unwrap()
                .get(&keys[1].address())
                == Some(&("noop".to_string(), 3))
        })
        .await;
        for height in 1..=2 {
            pay(&a, &sender, [7; 32], height);
            until("block", || {
                a.node.read().unwrap().height() >= height
                    && b.node.read().unwrap().height() >= height
            })
            .await;
        }
        // Block 3 would run under different rules: they part, and the
        // chain halts instead of forking.
        until("parted", || {
            a.p2p.peer_count() == 0 && b.p2p.peer_count() == 0
        })
        .await;
        pay(&a, &sender, [7; 32], 3);
        sleep(Duration::from_millis(1500)).await;
        assert_eq!(a.node.read().unwrap().height(), 2);
        assert_eq!(b.node.read().unwrap().height(), 2);
        assert_same_chain(&[&a, &b]);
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_nodes_find_each_other_through_a_common_bootnode() {
        let keys: Vec<KeyPair> = (0..4).map(|_| KeyPair::generate()).collect();
        let genesis = genesis(&keys);
        let hub = start(&keys[0], &genesis, &[]).await;
        let mut others = Vec::new();
        for key in &keys[1..] {
            others.push(start(key, &genesis, &[hub.address]).await);
        }
        until("the others connect without knowing each other", || {
            others.iter().enumerate().all(|(i, node)| {
                let peers = node.p2p.peers.lock().unwrap();
                (1..4)
                    .filter(|j| *j != i + 1)
                    .all(|j| peers.contains_key(&keys[j].address()))
            })
        })
        .await;

        // The bootnode goes away; three of four validators still finalise.
        hub.driver.abort();
        hub.p2p.peers.lock().unwrap().clear();
        for node in &others {
            node.p2p.peers.lock().unwrap().remove(&keys[0].address());
        }
        pay(&others[0], &keys[1], [9; 32], 5);
        until("payment is final without the bootnode", || {
            others.iter().all(|n| balance(n, &[9; 32]) == 5)
        })
        .await;
        assert_same_chain(&others.iter().collect::<Vec<_>>());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_address_book_limits() {
        let kp = KeyPair::generate();
        let node = start(&kp, &genesis(std::slice::from_ref(&kp)), &[]).await;
        let p2p = &node.p2p;
        let ip = |i: u8| std::net::IpAddr::from([203, 0, 113, i]);
        for port in 1..=20u16 {
            p2p.learn(SocketAddr::new(ip(1), 9000 + port));
        }
        for bad in ["0.0.0.0:9000", "203.0.113.2:0", "224.0.0.1:9000"] {
            p2p.learn(bad.parse().unwrap());
        }
        p2p.learn(SocketAddr::new([127, 0, 0, 1].into(), p2p.listen_port));
        let book = p2p.address_book.lock().unwrap().clone();
        assert_eq!(book.len(), MAX_ADDRESSES_PER_IP, "{book:?}");
        assert!(book.keys().all(|a| a.ip() == ip(1)));
        drop(book);
        // Unverified addresses are never passed on.
        assert!(p2p.shareable_addresses(&[1; 32]).is_empty());
        p2p.learned_by_dialing(SocketAddr::new(ip(1), 9001), [5; 32]);
        assert_eq!(p2p.shareable_addresses(&[1; 32]).len(), 1);
        assert!(
            p2p.shareable_addresses(&[5; 32]).is_empty(),
            "not its own address"
        );
        // Reaching ourselves removes the address.
        p2p.learned_by_dialing(SocketAddr::new(ip(1), 9002), kp.address());
        assert!(!p2p
            .address_book
            .lock()
            .unwrap()
            .contains_key(&SocketAddr::new(ip(1), 9002)));
    }
}
