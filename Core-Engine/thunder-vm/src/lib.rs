// ---------------------------------------------------------------------------
//  Thunder Blockchain — Virtual Machine Library
// ---------------------------------------------------------------------------

pub mod abi;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzzing;
pub mod gas;
pub mod opcode;
pub mod vm;

pub use opcode::{Instruction, OpCode};
pub use vm::{
    address_of, address_word, map_storage_key, storage_key, storage_value, word_bytes, EmptyHost,
    ExecutionContext, Host, ThunderVm, VmError, VmTransfer,
};

/// The 256-bit word ThunderVM computes with: stack values, locals, operands,
/// storage keys and values, hashes and addresses.
pub type Word = ruint::aliases::U256;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Compiler output: a list of instructions plus metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledContract {
    /// The contract name.
    pub name: String,
    /// The compiled bytecode (list of instructions).
    pub instructions: Vec<Instruction>,
    /// Function name → instruction index (entry point).
    pub function_table: BTreeMap<String, usize>,
    /// State variable name → storage slot index (the slot's storage key is
    /// the index as a word).
    pub state_slots: BTreeMap<String, u64>,
    /// Function name → number of parameters, which a call must pass.
    pub function_params: BTreeMap<String, usize>,
}
