// ---------------------------------------------------------------------------
//  Thunder Blockchain — Call data
// ---------------------------------------------------------------------------
//  The data of a contract call names the function, then gives its arguments:
//
//      name bytes (UTF-8, no 0 byte)  [ 0x00  arg1 arg2 ... ]
//
//  each argument a 32-byte big-endian word. A call without arguments is just
//  the name, as before arguments existed.
// ---------------------------------------------------------------------------

use crate::vm::WORD_BYTES;
use crate::Word;

/// The first topic of every event a ThunderScript contract emits: the first
/// 8 bytes of SHA3-256 of the event's name, as a number. `emit Transfer(a,
/// b, amount)` logs topics `[event_topic("Transfer"), a, b]` and data
/// `amount`.
pub fn event_topic(name: &str) -> Word {
    Word::from(event_id(name))
}

/// `event_topic` as the number it is.
pub fn event_id(name: &str) -> u64 {
    use sha3::{Digest, Sha3_256};
    let digest = Sha3_256::digest(name.as_bytes());
    u64::from_be_bytes(digest[..8].try_into().unwrap())
}

/// Most arguments one call may pass.
pub const MAX_CALL_ARGS: usize = 64;

/// The call data for `function(args...)`.
pub fn encode_call(function: &str, args: &[Word]) -> Vec<u8> {
    let mut data = function.as_bytes().to_vec();
    if !args.is_empty() {
        data.push(0);
        for arg in args {
            data.extend_from_slice(&arg.to_be_bytes::<WORD_BYTES>());
        }
    }
    data
}

/// The function a call names and its arguments.
pub fn decode_call(data: &[u8]) -> Result<(&str, Vec<Word>), String> {
    let (name, args) = match data.iter().position(|&b| b == 0) {
        Some(at) => (&data[..at], &data[at + 1..]),
        None => (data, &[][..]),
    };
    let name = std::str::from_utf8(name).map_err(|_| "call data is not a valid function name")?;
    if args.len() % WORD_BYTES != 0 {
        return Err("call arguments must be whole 32-byte words".into());
    }
    if args.len() / WORD_BYTES > MAX_CALL_ARGS {
        return Err(format!("a call passes at most {MAX_CALL_ARGS} arguments"));
    }
    let args = args
        .as_chunks::<WORD_BYTES>()
        .0
        .iter()
        .map(|word| Word::from_be_slice(word))
        .collect();
    Ok((name, args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_calls_round_trip() {
        let args = [Word::from(9u64), Word::MAX];
        let data = encode_call("sub2", &args);
        assert_eq!(data.len(), 4 + 1 + 64);
        assert_eq!(decode_call(&data).unwrap(), ("sub2", args.to_vec()));
        // Without arguments the data is the bare name.
        assert_eq!(encode_call("get", &[]), b"get");
        assert_eq!(decode_call(b"get").unwrap(), ("get", vec![]));
    }

    #[test]
    fn test_malformed_call_data_is_refused() {
        assert!(decode_call(b"f\0abc").is_err());
        assert!(decode_call(&[0xff, 0xfe]).is_err());
        let too_many = encode_call("f", &vec![Word::ZERO; MAX_CALL_ARGS + 1]);
        assert!(decode_call(&too_many).is_err());
    }
}
