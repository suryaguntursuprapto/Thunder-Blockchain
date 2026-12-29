// ---------------------------------------------------------------------------
//  Thunder Blockchain — VM Opcodes
// ---------------------------------------------------------------------------
//  Defines the bytecode instruction set for the Thunder Virtual Machine.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use crate::Word;

/// The complete opcode set for the Thunder VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum OpCode {
    // ── Stack Operations ───────────────────────────────────────────────
    /// Push a 256-bit value onto the stack.
    Push = 0x01,
    /// Pop the top value from the stack.
    Pop = 0x02,
    /// Duplicate the top value.
    Dup = 0x03,
    /// Swap the top two values.
    Swap = 0x04,

    // ── Arithmetic ─────────────────────────────────────────────────────
    /// a + b (fails on overflow)
    Add = 0x10,
    /// a - b (fails below zero)
    Sub = 0x11,
    /// a * b (fails on overflow)
    Mul = 0x12,
    /// a / b
    Div = 0x13,
    /// a % b
    Mod = 0x14,

    // ── Comparison ─────────────────────────────────────────────────────
    /// a == b → push 1 or 0
    Eq = 0x20,
    /// a != b → push 1 or 0
    Neq = 0x21,
    /// a < b → push 1 or 0
    Lt = 0x22,
    /// a > b → push 1 or 0
    Gt = 0x23,
    /// a <= b → push 1 or 0
    Lte = 0x24,
    /// a >= b → push 1 or 0
    Gte = 0x25,

    // ── Logic ──────────────────────────────────────────────────────────
    /// Logical AND
    And = 0x30,
    /// Logical OR
    Or = 0x31,
    /// Logical NOT
    Not = 0x32,

    // ── Control Flow ───────────────────────────────────────────────────
    /// Unconditional jump to address.
    Jump = 0x40,
    /// Conditional jump (jump if top of stack is non-zero).
    JumpIf = 0x41,
    /// Call a function at address (push return address).
    Call = 0x42,
    /// Return from function call.
    Return = 0x43,
    /// Halt execution (success).
    Halt = 0x44,
    /// Revert execution (failure, with error message).
    Revert = 0x45,

    // ── Memory (Local variable array) ──────────────────────────────────
    /// Load local variable by index.
    LoadLocal = 0x50,
    /// Store value to local variable by index.
    StoreLocal = 0x51,

    // ── Memory (Linear Sandbox) ────────────────────────────────────────
    /// Load a 32-byte big-endian word from linear memory at offset.
    MLoad = 0x52,
    /// Store a 32-byte big-endian word into linear memory at offset.
    MStore = 0x53,

    // ── Contract Storage ───────────────────────────────────────────────
    /// Load from persistent contract storage (key → value).
    SLoad = 0x60,
    /// Store to persistent contract storage (key, value →).
    SStore = 0x61,

    // ── Blockchain Context ─────────────────────────────────────────────
    /// Push the caller's address onto the stack.
    Caller = 0x70,
    /// Push the balance of an address onto the stack.
    Balance = 0x71,
    /// Transfer coins from contract to an address.
    Transfer = 0x72,
    /// Push the current block timestamp.
    Timestamp = 0x73,
    /// Push the current block height.
    BlockHeight = 0x74,
    /// Push the contract's own address.
    SelfAddress = 0x75,
    /// Push the value (coins) sent with this transaction.
    CallValue = 0x76,

    // ── Data & Cryptography ────────────────────────────────────────────
    /// Push a byte array into linear memory, pushes offset + length.
    PushBytes = 0x80,
    /// SHA3-256 of the top word (its 32 big-endian bytes) → 256-bit hash.
    Hash = 0x81,
    /// SHA3-256 of a memory slice (ptr, len → 256-bit hash). The name is
    /// historical: the hash is SHA3-256, not Keccak-256.
    Keccak256 = 0x82,
    /// Verify a hybrid Ed25519 + ML-DSA-65 signature read from memory
    /// (msg_ptr, msg_len, pubkey_ptr, sig_ptr → 1/0).
    VerifySig = 0x83,

    // ── Events ─────────────────────────────────────────────────────────
    /// Emit a log event (topic_count on stack, then topics, then data).
    Log = 0x90,

    // ── Assertions ─────────────────────────────────────────────────────
    /// Require condition (revert if top of stack is 0).
    Require = 0xA0,

    // ── Storage layout ─────────────────────────────────────────────────
    // NOTE: new variants must be appended at the end so existing bincode-
    // serialized bytecode keeps decoding to the same opcodes.
    /// Pop (slot, key), push the storage key of `map[slot][key]`
    /// (domain-separated SHA3-256, see `vm::map_storage_key`).
    MapKey = 0xB0,
    /// (a + b) mod n, computed without overflow; fails if n is 0.
    AddMod = 0x15,
    /// (a * b) mod n, computed with a 512-bit product; fails if n is 0.
    MulMod = 0x16,
}

impl OpCode {
    /// Decode a single byte into an opcode.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::Push),
            0x02 => Some(Self::Pop),
            0x03 => Some(Self::Dup),
            0x04 => Some(Self::Swap),

            0x10 => Some(Self::Add),
            0x11 => Some(Self::Sub),
            0x12 => Some(Self::Mul),
            0x13 => Some(Self::Div),
            0x14 => Some(Self::Mod),
            0x15 => Some(Self::AddMod),
            0x16 => Some(Self::MulMod),

            0x20 => Some(Self::Eq),
            0x21 => Some(Self::Neq),
            0x22 => Some(Self::Lt),
            0x23 => Some(Self::Gt),
            0x24 => Some(Self::Lte),
            0x25 => Some(Self::Gte),

            0x30 => Some(Self::And),
            0x31 => Some(Self::Or),
            0x32 => Some(Self::Not),

            0x40 => Some(Self::Jump),
            0x41 => Some(Self::JumpIf),
            0x42 => Some(Self::Call),
            0x43 => Some(Self::Return),
            0x44 => Some(Self::Halt),
            0x45 => Some(Self::Revert),

            0x50 => Some(Self::LoadLocal),
            0x51 => Some(Self::StoreLocal),
            0x52 => Some(Self::MLoad),
            0x53 => Some(Self::MStore),

            0x60 => Some(Self::SLoad),
            0x61 => Some(Self::SStore),

            0x70 => Some(Self::Caller),
            0x71 => Some(Self::Balance),
            0x72 => Some(Self::Transfer),
            0x73 => Some(Self::Timestamp),
            0x74 => Some(Self::BlockHeight),
            0x75 => Some(Self::SelfAddress),
            0x76 => Some(Self::CallValue),

            0x80 => Some(Self::PushBytes),
            0x81 => Some(Self::Hash),
            0x82 => Some(Self::Keccak256),
            0x83 => Some(Self::VerifySig),

            0x90 => Some(Self::Log),

            0xA0 => Some(Self::Require),

            0xB0 => Some(Self::MapKey),

            _ => None,
        }
    }

    /// Encode the opcode to a single byte.
    pub fn to_byte(self) -> u8 {
        self as u8
    }
}

// ── Instruction ────────────────────────────────────────────────────────────

/// A decoded instruction: opcode + optional operand.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instruction {
    pub opcode: OpCode,
    /// Immediate operand (used by Push, Jump, Call, LoadLocal, StoreLocal, etc).
    #[serde(with = "word_bytes")]
    pub operand: Word,
    /// Byte data operand (used by PushBytes).
    pub data: Vec<u8>,
}

impl Instruction {
    pub fn new(opcode: OpCode) -> Self {
        Self::with_word(opcode, Word::ZERO)
    }

    /// An instruction with a small operand: a jump target, local slot or number.
    pub fn with_operand(opcode: OpCode, operand: u64) -> Self {
        Self::with_word(opcode, Word::from(operand))
    }

    /// An instruction with a full 256-bit operand.
    pub fn with_word(opcode: OpCode, operand: Word) -> Self {
        Self {
            opcode,
            operand,
            data: Vec::new(),
        }
    }

    pub fn with_data(opcode: OpCode, data: Vec<u8>) -> Self {
        Self {
            opcode,
            operand: Word::ZERO,
            data,
        }
    }
}

/// Operands are stored as 32 big-endian bytes, so bytecode does not depend
/// on how the integer library chooses to serialize itself.
mod word_bytes {
    use super::Word;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(word: &Word, s: S) -> Result<S::Ok, S::Error> {
        word.to_be_bytes::<32>().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Word, D::Error> {
        <[u8; 32]>::deserialize(d).map(Word::from_be_bytes)
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_opcode_roundtrip() {
        let opcodes = [
            OpCode::Push,
            OpCode::Add,
            OpCode::Eq,
            OpCode::Jump,
            OpCode::SLoad,
            OpCode::Caller,
            OpCode::Log,
            OpCode::Require,
            OpCode::MapKey,
            OpCode::AddMod,
            OpCode::MulMod,
        ];
        for op in opcodes {
            let byte = op.to_byte();
            let decoded = OpCode::from_byte(byte).unwrap();
            assert_eq!(op, decoded);
        }
    }

    #[test]
    fn test_invalid_opcode() {
        assert!(OpCode::from_byte(0xFF).is_none());
    }
}
