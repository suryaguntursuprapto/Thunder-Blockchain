// ---------------------------------------------------------------------------
//  Thunder Blockchain — Bridge relayer (NOT IMPLEMENTED)
// ---------------------------------------------------------------------------
//  The Ethereum bridge does not exist yet. This program used to log as if it
//  were watching a vault on Ethereum and minting on Thunder, while doing
//  neither, with a fresh random oracle key on every start and a call to an RPC
//  method (`thunder_bridgeMint`) that no node offers. It now says so and stops.
//
//  What a real bridge still needs, at the least:
//    * a vault contract on Ethereum and a finality rule for its deposits;
//    * an on-chain record of the oracle set (keys loaded from a protected file,
//      never generated at start) and a threshold of their signatures per mint;
//    * a mint/burn path in the Thunder state machine that checks those
//      signatures and replays nothing twice.
//  The helpers below are the parts of that design already written and tested.
// ---------------------------------------------------------------------------

use sha3::{Digest, Keccak256};
use std::error::Error;

fn main() {
    eprintln!(
        "thunder-relayer: the Ethereum bridge is not implemented yet.\n\
         Nothing is watched and nothing is minted; this program exits on purpose."
    );
    eprintln!(
        "Deposit event topic it would watch: 0x{}",
        hex::encode(deposit_topic())
    );
    std::process::exit(2);
}

/// topic0 of the vault's `Deposit(address,uint256,bytes32)` event.
fn deposit_topic() -> [u8; 32] {
    Keccak256::digest(b"Deposit(address,uint256,bytes32)").into()
}

/// A 20-byte EVM address from its 0x-prefixed hex form.
#[cfg_attr(not(test), allow(dead_code))]
fn parse_evm_address(s: &str) -> Result<[u8; 20], Box<dyn Error>> {
    let hex_part = s
        .strip_prefix("0x")
        .ok_or("EVM address must start with 0x")?;
    let bytes = hex::decode(hex_part)?;
    bytes
        .try_into()
        .map_err(|_| "EVM address must be 20 bytes".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deposit_topic_and_address() {
        // keccak256("Transfer(address,address,uint256)"), the well-known ERC-20 topic.
        assert_eq!(
            hex::encode(Keccak256::digest(b"Transfer(address,address,uint256)")),
            "ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
        );
        assert_ne!(deposit_topic(), [0u8; 32]);
        assert_eq!(
            parse_evm_address("0x0000000000000000000000000000000000000000").unwrap(),
            [0u8; 20]
        );
        assert!(parse_evm_address("0x1234").is_err());
        assert!(parse_evm_address("1234567890123456789012345678901234567890").is_err());
    }
}
