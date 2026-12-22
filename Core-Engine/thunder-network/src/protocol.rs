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
}

impl NetworkMessage {
    /// Serialise the message to bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        bincode::serialize(self).expect("serialize network message")
    }

    /// Deserialise from bytes.
    pub fn from_bytes(data: &[u8]) -> Result<Self, bincode::Error> {
        bincode::deserialize(data)
    }
}
