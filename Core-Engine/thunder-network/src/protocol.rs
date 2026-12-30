// ---------------------------------------------------------------------------
//  Thunder Blockchain — P2P Network Protocol
// ---------------------------------------------------------------------------
//  Defines the message types exchanged between nodes and their serialisation.
// ---------------------------------------------------------------------------

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use thunder_consensus::types::Event;
use thunder_core::block::{Block, BlockSignature};
use thunder_core::crypto::Hash;
use thunder_core::transaction::Transaction;

/// Messages exchanged between peers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NetworkMessage {
    /// Sent once a second: where the sender is.
    Status {
        height: u64,
        epoch: u64,
        /// Hash of its latest events; differs if one side misses some.
        events_digest: Hash,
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
                "7983058547e712321d9821d7a4283787a7ec199451d2fe2c4046f45d5f2f3fdb",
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
