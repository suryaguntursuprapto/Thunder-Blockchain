// ---------------------------------------------------------------------------
//  Thunder Blockchain — P2P Network Protocol
// ---------------------------------------------------------------------------
//  Defines the message types exchanged between nodes and their serialisation.
// ---------------------------------------------------------------------------

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use thunder_consensus::types::{Event, MAX_EVENT_TXS};
use thunder_core::block::{Block, BlockSignature};
use thunder_core::crypto::Hash;
use thunder_core::transaction::Transaction;
use thunder_core::upgrades::Schedule;

/// Messages exchanged between peers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NetworkMessage {
    /// Sent once a second: where the sender is.
    Status {
        height: u64,
        epoch: u64,
        /// The sender's latest event of each creator. One the receiver does
        /// not know, also a second later, means it misses events.
        latest: Vec<Hash>,
    },

    /// Sent once after connecting: the port the sender accepts peers on.
    Hello {
        listen_port: u16,
    },
    /// Ask for addresses of other nodes.
    GetPeers,
    /// Addresses the sender has connected to itself (at most `MAX_PEERS_SHARED`).
    Peers(Vec<SocketAddr>),

    /// A new pending transaction.
    Transaction(Box<Transaction>),

    /// A new consensus event.
    Event(Box<Event>),

    /// Ask for the events of `epoch` that are not in the past of `known`.
    GetEvents {
        epoch: u64,
        known: Vec<Hash>,
    },
    Events(Vec<Event>),

    /// A validator confirms the block at `height`.
    BlockSignature {
        height: u64,
        signature: BlockSignature,
    },

    /// Ask for a finalised block.
    GetBlock {
        height: u64,
    },
    Block(Option<Box<Block>>),

    /// New pending transactions, many in one message: at most
    /// `MAX_TX_BATCH` of them. (Last, so earlier variants keep their tags.)
    Transactions(Vec<Transaction>),

    /// `Event` without the transactions the receiver already has.
    CompactEvent(Box<CompactEvent>),

    /// Sent once after connecting: when each network upgrade switches on
    /// for the sender. At most `MAX_UPGRADES` entries.
    Upgrades(Schedule),
}

/// Most entries an `Upgrades` message may hold, and the longest name.
pub const MAX_UPGRADES: usize = 256;
pub const MAX_UPGRADE_NAME: usize = 64;

/// An event whose payload holds only the transactions the receiver may
/// lack. The others are named by their place in the full payload and their
/// `Transaction::hash`, and taken from the receiver's mempool. The event's
/// hash and signature cover the full payload, so a wrong copy is noticed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactEvent {
    pub event: Event,
    /// Places in the full payload, rising, with the hash of what goes there.
    pub left_out: Vec<(u32, Hash)>,
}

/// Why a `CompactEvent` could not be made whole.
#[derive(Debug, PartialEq, Eq)]
pub enum Restore {
    /// Places out of order or out of range: the sender's fault.
    Malformed,
    /// A transaction we do not hold (any more): fetch the event whole.
    Missing,
}

impl CompactEvent {
    /// `event` without the transactions `has` says the peer holds; `hashes`
    /// are those of its payload, in order. None if none can be left out.
    pub fn new(event: &Event, hashes: &[Hash], has: impl Fn(&Hash) -> bool) -> Option<Self> {
        if hashes.len() != event.payload.len() {
            return None;
        }
        let mut left_out = Vec::new();
        let mut payload = Vec::new();
        for (place, (tx, hash)) in event.payload.iter().zip(hashes).enumerate() {
            if has(hash) {
                left_out.push((place as u32, *hash));
            } else {
                payload.push(tx.clone());
            }
        }
        if left_out.is_empty() {
            return None;
        }
        let event = Event {
            hash: event.hash,
            creator: event.creator,
            epoch: event.epoch,
            self_parent: event.self_parent,
            other_parent: event.other_parent,
            payload,
            evidence: event.evidence.clone(),
            timestamp: event.timestamp,
            signature: event.signature.clone(),
        };
        Some(Self { event, left_out })
    }

    /// The full event, its left-out transactions found with `find`.
    pub fn restore(
        self,
        mut find: impl FnMut(&Hash) -> Option<Transaction>,
    ) -> Result<Event, Restore> {
        let Self {
            mut event,
            left_out,
        } = self;
        let total = event.payload.len() + left_out.len();
        if total > MAX_EVENT_TXS
            || left_out.windows(2).any(|w| w[0].0 >= w[1].0)
            || left_out
                .last()
                .is_some_and(|(place, _)| *place as usize >= total)
        {
            return Err(Restore::Malformed);
        }
        let mut sent = std::mem::take(&mut event.payload).into_iter();
        let mut left_out = left_out.into_iter().peekable();
        let mut payload = Vec::with_capacity(total);
        for place in 0..total {
            if left_out.peek().is_some_and(|(p, _)| *p as usize == place) {
                let (_, hash) = left_out.next().expect("peeked");
                payload.push(find(&hash).ok_or(Restore::Missing)?);
            } else {
                payload.push(sent.next().ok_or(Restore::Malformed)?);
            }
        }
        event.payload = payload;
        Ok(event)
    }
}

/// Most transactions in one `Transactions` message.
pub const MAX_TX_BATCH: usize = 1_000;

impl NetworkMessage {
    /// Serialise the message to bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        thunder_core::codec::encode(self)
    }

    /// Deserialise bytes received from a peer.
    pub fn from_bytes(data: &[u8]) -> Result<Self, thunder_core::codec::CodecError> {
        thunder_core::codec::decode(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use thunder_core::block::BlockHeader;
    use thunder_core::crypto::hash_sha3_256;
    use thunder_core::evidence::{EquivocationProof, EventHeader};
    use thunder_core::transaction::TransactionKind;

    fn transaction() -> Transaction {
        Transaction {
            chain_id: 100,
            nonce: 3,
            from: [1; 32],
            to: [2; 32],
            value: 2_500_000_000,
            data: vec![0xde, 0xad],
            gas_limit: 21_000,
            gas_price: 1,
            kind: TransactionKind::Transfer,
            signature: vec![7; 5],
            public_key: vec![8; 4],
        }
    }

    fn header(timestamp: u64) -> EventHeader {
        EventHeader {
            creator: [3; 32],
            epoch: 1,
            self_parent: [4; 32],
            other_parent: [5; 32],
            timestamp,
            payload: vec![[6; 32]],
            evidence: vec![],
            signature: vec![9; 3],
        }
    }

    fn event() -> Event {
        Event {
            hash: [10; 32],
            creator: [3; 32],
            epoch: 1,
            self_parent: [4; 32],
            other_parent: [5; 32],
            payload: vec![transaction()],
            evidence: vec![EquivocationProof {
                first: header(1),
                second: header(2),
            }],
            timestamp: 1_700_000_000,
            signature: vec![11; 6],
        }
    }

    fn block() -> Block {
        Block {
            header: BlockHeader {
                height: 42,
                timestamp: 1_700_000_001,
                prev_hash: [12; 32],
                state_root: [13; 32],
                tx_root: [14; 32],
                validator: [15; 32],
                validator_pubkey: vec![16; 2],
                base_fee: 1,
                gas_used: 21_000,
                tx_bytes: 3_500,
                reward: 5,
                epoch: 1,
                round: 9,
                evidence_root: [17; 32],
            },
            transactions: vec![transaction()],
            evidence: vec![],
            certificate: vec![BlockSignature {
                validator: [18; 32],
                signature: vec![19; 2],
            }],
        }
    }

    /// The encodings are part of consensus: event and transaction hashes and
    /// every signature cover them. These digests must never change, also not
    /// when the serialisation library is replaced.
    /// `event()` with five distinct transactions.
    fn event_of_five() -> (Event, Vec<Hash>) {
        let mut event = event();
        event.payload = (0..5)
            .map(|nonce| Transaction {
                nonce,
                ..transaction()
            })
            .collect();
        let hashes = event.payload.iter().map(Transaction::hash).collect();
        (event, hashes)
    }

    fn encoded(event: &Event) -> Vec<u8> {
        NetworkMessage::Event(Box::new(event.clone())).to_bytes()
    }

    #[test]
    fn test_compact_event_leaves_out_what_the_peer_holds() {
        let (event, hashes) = event_of_five();
        let held = [hashes[0], hashes[3], hashes[4]];
        let compact = CompactEvent::new(&event, &hashes, |h| held.contains(h)).unwrap();
        assert_eq!(
            compact.event.payload,
            vec![event.payload[1].clone(), event.payload[2].clone()]
        );
        assert_eq!(
            compact.left_out,
            vec![(0, hashes[0]), (3, hashes[3]), (4, hashes[4])]
        );
        let mempool: HashMap<Hash, Transaction> = hashes
            .iter()
            .copied()
            .zip(event.payload.iter().cloned())
            .collect();
        let restored = compact.restore(|h| mempool.get(h).cloned()).unwrap();
        assert_eq!(encoded(&restored), encoded(&event));

        // Nothing held: the plain event goes.
        assert!(CompactEvent::new(&event, &hashes, |_| false).is_none());
        // Hashes that do not fit the payload: likewise.
        assert!(CompactEvent::new(&event, &hashes[..4], |_| true).is_none());
    }

    #[test]
    fn test_compact_event_refuses_what_it_cannot_restore() {
        let (event, hashes) = event_of_five();
        let compact = CompactEvent::new(&event, &hashes, |h| *h == hashes[2]).unwrap();
        assert_eq!(
            compact.clone().restore(|_| None).unwrap_err(),
            Restore::Missing
        );

        let all = |c: CompactEvent| c.restore(|_| Some(transaction()));
        let mut swapped = compact.clone();
        swapped.left_out = vec![(3, hashes[3]), (1, hashes[1])];
        assert_eq!(all(swapped).unwrap_err(), Restore::Malformed);
        let mut repeated = compact.clone();
        repeated.left_out = vec![(1, hashes[1]), (1, hashes[1])];
        assert_eq!(all(repeated).unwrap_err(), Restore::Malformed);
        let mut beyond = compact.clone();
        beyond.left_out = vec![(5, hashes[2])];
        assert_eq!(all(beyond).unwrap_err(), Restore::Malformed);
        let mut huge = compact;
        huge.left_out = (0..=MAX_EVENT_TXS as u32).map(|i| (i, [0; 32])).collect();
        assert_eq!(all(huge).unwrap_err(), Restore::Malformed);
    }

    #[test]
    fn test_wire_format_is_unchanged() {
        let digest = |bytes: Vec<u8>| hex::encode(hash_sha3_256(&bytes));
        // The codec writes what plain bincode 1 wrote before it existed.
        assert_eq!(
            thunder_core::codec::encode(&event()),
            bincode::serialize(&event()).unwrap()
        );
        assert_eq!(
            thunder_core::codec::encode(&block()),
            bincode::serialize(&block()).unwrap()
        );
        let cases = [
            (
                "transaction",
                digest(thunder_core::codec::encode(&transaction())),
                "dd71b5dc37e63c3ab701321a49b208448b88594e599a7366cdb27755b138fccf",
            ),
            (
                "event",
                digest(thunder_core::codec::encode(&event())),
                "2358b182aaa83d62cc7e018a60b408a525a20110560d0c068642674d174e0a44",
            ),
            (
                "block",
                digest(thunder_core::codec::encode(&block())),
                // Changed with ThunderVM v3: headers carry gas_used and tx_bytes.
                "79be6382885bcdb7aab41649d2bafda3d938ab2669f3540e251d658327354f54",
            ),
            (
                "message",
                digest(NetworkMessage::Events(vec![event()]).to_bytes()),
                "87ee6e772068dc7ca7e6bc1c625720229af043154187c3d5729a92789c948043",
            ),
            (
                "tx hash",
                hex::encode(transaction().hash()),
                "8035617ae04543a48ca9e3fd24ef686f3a69af50a13ffcd35a04273adba3f604",
            ),
        ];
        let mut wrong = Vec::new();
        for (name, actual, expected) in cases {
            if actual != expected {
                wrong.push(format!("{name}: {actual}"));
            }
        }
        assert!(wrong.is_empty(), "encoding changed:\n{}", wrong.join("\n"));
    }

    #[test]
    fn test_messages_round_trip_and_reject_trailing_bytes() {
        let message = NetworkMessage::Block(Some(Box::new(block())));
        let mut bytes = message.to_bytes();
        let back = NetworkMessage::from_bytes(&bytes).unwrap();
        assert_eq!(back.to_bytes(), bytes);
        bytes.push(0);
        assert!(NetworkMessage::from_bytes(&bytes).is_err());
    }
}
