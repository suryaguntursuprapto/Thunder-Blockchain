// ---------------------------------------------------------------------------
//  Thunder Blockchain — Binary codec
// ---------------------------------------------------------------------------
//  The one place that knows the binary format of transactions, events, blocks
//  and P2P messages. The format is bincode 1 with fixed-width little-endian
//  integers. It is part of consensus (hashes and signatures cover it), so a
//  replacement library must produce the same bytes: the golden tests in
//  `thunder-network/src/protocol.rs` pin them.
//
//  bincode 1 is unmaintained (RUSTSEC-2025-0141) but has no known flaw. On
//  untrusted bytes it allocates at most what the input can fill: lengths
//  claimed by the input only pre-allocate a bounded amount.
// ---------------------------------------------------------------------------

use bincode::Options;
use serde::{de::DeserializeOwned, Serialize};

pub type CodecError = bincode::Error;

fn options() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_little_endian()
}

/// Encode a value. Never fails for the types of this workspace.
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    options()
        .allow_trailing_bytes()
        .serialize(value)
        .expect("in-memory encoding cannot fail")
}

/// Decode bytes that came from outside (a peer, an RPC client). Unlike
/// `bincode::deserialize`, bytes after the value are an error, so one value
/// has exactly one encoding.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, CodecError> {
    options().reject_trailing_bytes().deserialize(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_codec_matches_bincode_and_rejects_trailing_bytes() {
        let value = (7u64, vec![1u8, 2, 3], String::from("thunder"), Some(-5i32));
        let bytes = encode(&value);
        assert_eq!(bytes, bincode::serialize(&value).unwrap());
        assert_eq!(
            decode::<(u64, Vec<u8>, String, Option<i32>)>(&bytes).unwrap(),
            value
        );

        let mut longer = bytes.clone();
        longer.push(0);
        assert!(decode::<(u64, Vec<u8>, String, Option<i32>)>(&longer).is_err());
        assert!(decode::<(u64, Vec<u8>, String, Option<i32>)>(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn test_huge_claimed_lengths_do_not_allocate() {
        // A vector claiming u64::MAX elements, followed by nothing.
        let bytes = u64::MAX.to_le_bytes();
        assert!(decode::<Vec<u64>>(&bytes).is_err());
        assert!(decode::<Vec<Vec<u8>>>(&bytes).is_err());
        assert!(decode::<String>(&bytes).is_err());
    }
}
