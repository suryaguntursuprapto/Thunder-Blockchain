// ---------------------------------------------------------------------------
//  Thunder Blockchain — Stack-Based Virtual Machine
// ---------------------------------------------------------------------------
//  Executes Thunder bytecode with gas metering, local variables, persistent
//  contract storage, and blockchain context access.
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;

use sha3::{Digest, Sha3_256};

pub type Address = [u8; 32];

use crate::gas::GasMeter;
use crate::opcode::{Instruction, OpCode};

/// Maximum operand stack depth.
pub const MAX_STACK_DEPTH: usize = 1024;
/// Maximum nested function calls.
pub const MAX_CALL_DEPTH: usize = 256;
/// Maximum number of local-variable slots across all call frames.
pub const MAX_LOCALS: usize = 65_536;
/// Maximum linear memory per execution (1 MiB).
pub const MAX_MEMORY_BYTES: usize = 1024 * 1024;
/// Extra gas per 32-byte word hashed (Keccak256, VerifySig message).
pub const HASH_GAS_PER_WORD: u64 = 6;
/// Extra gas per 32-byte word copied into memory (PushBytes).
pub const COPY_GAS_PER_WORD: u64 = 3;
/// Maximum topics per log entry.
pub const MAX_LOG_TOPICS: usize = 16;

/// The 64-bit account id the VM uses for a 32-byte address (`caller()`,
/// `self_address()`, `transfer()` targets). The chain state keeps an id →
/// address registry that rejects collisions, so an id always names exactly
/// one account.
pub fn address_id(address: &Address) -> u64 {
    u64::from_le_bytes(address[..8].try_into().unwrap())
}

/// A coin transfer requested by contract code; applied by the state layer
/// (which resolves `to_id` to a full address) only if execution succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmTransfer {
    pub to_id: u64,
    pub amount: u64,
}

/// Storage key of entry `key` in the map stored at state slot `slot`.
///
/// Hashing (slot, key) with a domain tag keeps maps from overlapping each
/// other and the plain state slots (the old `slot * 1_000_000 + key` layout
/// let e.g. key 1_000_000 of map 0 alias key 0 of map 1).
pub fn map_storage_key(slot: u64, key: u64) -> u64 {
    let mut hasher = Sha3_256::new();
    hasher.update(b"thunder-map-v1");
    hasher.update(slot.to_le_bytes());
    hasher.update(key.to_le_bytes());
    let hash = hasher.finalize();
    u64::from_le_bytes(hash[..8].try_into().unwrap())
}

// ── Execution Context ──────────────────────────────────────────────────────

/// Blockchain context injected into the VM at execution time.
#[derive(Debug, Clone)]
pub struct ExecutionContext {
    /// Address of the account that initiated the transaction.
    pub caller: Address,
    /// Address of the contract being executed.
    pub contract_address: Address,
    /// Value (coins) sent with this call.
    pub value: u64,
    /// Current block timestamp.
    pub timestamp: u64,
    /// Current block height.
    pub block_height: u64,
}

// ── Call Frame ─────────────────────────────────────────────────────────────

/// A single frame on the call stack (function invocation).
#[derive(Debug, Clone)]
struct CallFrame {
    /// Instruction pointer to return to after this frame completes.
    return_pc: usize,
    /// Base index in the local-variable store for this frame.
    locals_base: usize,
    /// Number of local variables allocated for this frame.
    locals_count: usize,
}

// ── Log Entry ──────────────────────────────────────────────────────────────

/// An emitted event/log.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub topics: Vec<u64>,
    pub data: u64,
}

// ── VM ─────────────────────────────────────────────────────────────────────

/// The Thunder Virtual Machine.
pub struct ThunderVm {
    /// The program (list of instructions).
    program: Vec<Instruction>,
    /// Instruction pointer.
    pc: usize,
    /// Operand stack.
    stack: Vec<u64>,
    /// Local variables (flat array, partitioned by call frames).
    locals: Vec<u64>,
    /// Call stack.
    call_stack: Vec<CallFrame>,
    /// Gas meter.
    gas: GasMeter,
    /// Blockchain context.
    ctx: ExecutionContext,
    /// Persistent contract storage (key → value).
    pub storage: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Emitted logs.
    pub logs: Vec<LogEntry>,
    /// Linear sandbox memory mapped for the current execution.
    pub memory: Vec<u8>,
    /// Whether execution has halted.
    halted: bool,
    /// Whether execution reverted.
    reverted: bool,
    /// Revert reason (if any).
    pub revert_reason: Option<String>,
    /// Return value (top of stack upon Halt).
    pub return_value: Option<u64>,
    /// Balances of accounts (simplified — in production this is in WorldState).
    /// Balances known to this execution, by account id (the contract's own
    /// balance plus anything it transferred out during this run).
    pub balances: BTreeMap<u64, u64>,
    /// Transfers requested by the contract, in order.
    pub transfers: Vec<VmTransfer>,
}

impl ThunderVm {
    /// Create a new VM loaded with a program.
    pub fn new(
        program: Vec<Instruction>,
        ctx: ExecutionContext,
        gas_limit: u64,
        base_fee: u64,
        storage: BTreeMap<Vec<u8>, Vec<u8>>,
    ) -> Self {
        let mut balances = BTreeMap::new();
        balances.insert(address_id(&ctx.contract_address), 0);

        Self {
            program,
            pc: 0,
            stack: Vec::with_capacity(1024),
            locals: vec![0u64; 256],
            call_stack: Vec::new(),
            gas: GasMeter::new(gas_limit, base_fee),
            ctx,
            storage,
            logs: Vec::new(),
            halted: false,
            reverted: false,
            revert_reason: None,
            return_value: None,
            balances,
            transfers: Vec::new(),
            memory: Vec::new(),
        }
    }

    /// Set the instruction pointer (for entering a specific function).
    /// Set the contract's spendable balance (call value already included).
    pub fn set_contract_balance(&mut self, balance: u64) {
        self.balances
            .insert(address_id(&self.ctx.contract_address), balance);
    }

    pub fn set_pc(&mut self, pc: usize) {
        self.pc = pc;
    }

    /// Run the VM until it halts, reverts, or runs out of gas.
    pub fn execute(&mut self) -> Result<VmResult, VmError> {
        while !self.halted && !self.reverted && self.pc < self.program.len() {
            self.step()?;
        }

        Ok(VmResult {
            gas_used: self.gas.used(),
            return_value: self.return_value,
            reverted: self.reverted,
            revert_reason: self.revert_reason.clone(),
            logs: self.logs.clone(),
            storage: self.storage.clone(),
            transfers: self.transfers.clone(),
        })
    }

    /// Execute a single instruction.
    fn step(&mut self) -> Result<(), VmError> {
        if self.pc >= self.program.len() {
            self.halted = true;
            return Ok(());
        }

        // Hard resource limits: bytecode is attacker-controlled, so without
        // these a single contract could exhaust the node's memory.
        if self.stack.len() > MAX_STACK_DEPTH {
            return Err(VmError::LimitExceeded("stack depth"));
        }

        // Copy only the fixed-size parts: cloning `data` on every step would let
        // a cheap loop over a large instruction burn CPU for almost no gas.
        let Instruction {
            opcode, operand, ..
        } = self.program[self.pc];
        self.gas
            .consume_opcode(opcode)
            .map_err(|e| VmError::OutOfGas(e.to_string()))?;

        match opcode {
            // ── Stack ──────────────────────────────────────────────────
            OpCode::Push => {
                self.stack.push(operand);
            }
            OpCode::Pop => {
                self.pop()?;
            }
            OpCode::Dup => {
                let val = *self.stack.last().ok_or(VmError::StackUnderflow)?;
                self.stack.push(val);
            }
            OpCode::Swap => {
                let len = self.stack.len();
                if len < 2 {
                    return Err(VmError::StackUnderflow);
                }
                self.stack.swap(len - 1, len - 2);
            }

            // ── Arithmetic ─────────────────────────────────────────────
            OpCode::Add => self.binary_op(|a, b| a.wrapping_add(b))?,
            OpCode::Sub => self.binary_op(|a, b| a.wrapping_sub(b))?,
            OpCode::Mul => self.binary_op(|a, b| a.wrapping_mul(b))?,
            OpCode::Div => {
                let b = self.pop()?;
                let a = self.pop()?;
                if b == 0 {
                    return Err(VmError::DivisionByZero);
                }
                self.stack.push(a / b);
            }
            OpCode::Mod => {
                let b = self.pop()?;
                let a = self.pop()?;
                if b == 0 {
                    return Err(VmError::DivisionByZero);
                }
                self.stack.push(a % b);
            }

            // ── Comparison ─────────────────────────────────────────────
            OpCode::Eq => self.binary_op(|a, b| if a == b { 1 } else { 0 })?,
            OpCode::Neq => self.binary_op(|a, b| if a != b { 1 } else { 0 })?,
            OpCode::Lt => self.binary_op(|a, b| if a < b { 1 } else { 0 })?,
            OpCode::Gt => self.binary_op(|a, b| if a > b { 1 } else { 0 })?,
            OpCode::Lte => self.binary_op(|a, b| if a <= b { 1 } else { 0 })?,
            OpCode::Gte => self.binary_op(|a, b| if a >= b { 1 } else { 0 })?,

            // ── Logic ──────────────────────────────────────────────────
            OpCode::And => self.binary_op(|a, b| if a != 0 && b != 0 { 1 } else { 0 })?,
            OpCode::Or => self.binary_op(|a, b| if a != 0 || b != 0 { 1 } else { 0 })?,
            OpCode::Not => {
                let a = self.pop()?;
                self.stack.push(if a == 0 { 1 } else { 0 });
            }

            // ── Control Flow ───────────────────────────────────────────
            OpCode::Jump => {
                self.pc = operand as usize;
                return Ok(()); // Skip pc increment.
            }
            OpCode::JumpIf => {
                let cond = self.pop()?;
                if cond != 0 {
                    self.pc = operand as usize;
                    return Ok(());
                }
            }
            OpCode::Call => {
                if self.call_stack.len() >= MAX_CALL_DEPTH {
                    return Err(VmError::LimitExceeded("call depth"));
                }
                if self.locals.len() + 16 > MAX_LOCALS {
                    return Err(VmError::LimitExceeded("local variables"));
                }
                let frame = CallFrame {
                    return_pc: self.pc + 1,
                    locals_base: self.locals.len(),
                    locals_count: 16, // default local var slots per function
                };
                self.locals
                    .resize(frame.locals_base + frame.locals_count, 0);
                self.call_stack.push(frame);
                self.pc = operand as usize;
                return Ok(());
            }
            OpCode::Return => {
                if let Some(frame) = self.call_stack.pop() {
                    self.locals.truncate(frame.locals_base);
                    self.pc = frame.return_pc;
                    return Ok(());
                } else {
                    self.halted = true;
                    self.return_value = self.stack.last().copied();
                    return Ok(());
                }
            }
            OpCode::Halt => {
                self.halted = true;
                self.return_value = self.stack.last().copied();
                return Ok(());
            }
            OpCode::Revert => {
                self.reverted = true;
                self.revert_reason = Some("execution reverted".to_string());
                return Ok(());
            }

            // ── Local Variables ────────────────────────────────────────
            OpCode::LoadLocal => {
                let idx = operand as usize;
                let base = self.call_stack.last().map(|f| f.locals_base).unwrap_or(0);
                let val = base
                    .checked_add(idx)
                    .and_then(|slot| self.locals.get(slot))
                    .copied()
                    .unwrap_or(0);
                self.stack.push(val);
            }
            OpCode::StoreLocal => {
                let idx = operand as usize;
                let base = self.call_stack.last().map(|f| f.locals_base).unwrap_or(0);
                let val = self.pop()?;
                let slot = base
                    .checked_add(idx)
                    .filter(|s| *s < MAX_LOCALS)
                    .ok_or(VmError::LimitExceeded("local variables"))?;
                if slot >= self.locals.len() {
                    self.locals.resize(slot + 1, 0);
                }
                let idx = slot - base;
                self.locals[base + idx] = val;
            }

            // ── Contract Storage ───────────────────────────────────────
            OpCode::SLoad => {
                let key = self.pop()?;
                let key_bytes = key.to_le_bytes().to_vec();
                let val = self
                    .storage
                    .get(&key_bytes)
                    .and_then(|v| {
                        if v.len() >= 8 {
                            Some(u64::from_le_bytes(v[..8].try_into().unwrap()))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                self.stack.push(val);
            }
            OpCode::SStore => {
                let val = self.pop()?;
                let key = self.pop()?;
                let key_bytes = key.to_le_bytes().to_vec();
                let val_bytes = val.to_le_bytes().to_vec();
                self.storage.insert(key_bytes, val_bytes);
            }
            // ── Linear Memory ──────────────────────────────────────────
            OpCode::MLoad => {
                let ptr = self.pop()? as usize;
                let bytes = self.read_mem(ptr, 8)?;
                let val = u64::from_le_bytes(bytes.try_into().unwrap());
                self.stack.push(val);
            }
            OpCode::MStore => {
                let val = self.pop()?;
                let ptr = usize::try_from(self.pop()?).map_err(|_| VmError::MemoryOutOfBounds)?;
                let end = ptr
                    .checked_add(8)
                    .filter(|e| *e <= MAX_MEMORY_BYTES)
                    .ok_or(VmError::LimitExceeded("memory"))?;
                if end > self.memory.len() {
                    self.memory.resize(end, 0);
                }
                self.memory[ptr..end].copy_from_slice(&val.to_le_bytes());
            }

            // ── Blockchain Context ─────────────────────────────────────
            OpCode::Caller => {
                // 64-bit account id (unique on-chain, see `address_id`).
                self.stack.push(address_id(&self.ctx.caller));
            }
            OpCode::Balance => {
                let id = self.pop()?;
                let balance = self.balances.get(&id).copied().unwrap_or(0);
                self.stack.push(balance);
            }
            OpCode::Transfer => {
                let amount = self.pop()?;
                let to_id = self.pop()?;
                let self_id = address_id(&self.ctx.contract_address);

                let contract_bal = self.balances.get(&self_id).copied().unwrap_or(0);
                if contract_bal < amount {
                    return Err(VmError::InsufficientBalance);
                }
                if to_id != self_id && amount > 0 {
                    self.balances.insert(self_id, contract_bal - amount);
                    let target = self.balances.entry(to_id).or_insert(0);
                    *target = target.saturating_add(amount);
                    self.transfers.push(VmTransfer { to_id, amount });
                }
                self.stack.push(1); // success
            }
            OpCode::Timestamp => {
                self.stack.push(self.ctx.timestamp);
            }
            OpCode::BlockHeight => {
                self.stack.push(self.ctx.block_height);
            }
            OpCode::SelfAddress => {
                self.stack.push(address_id(&self.ctx.contract_address));
            }
            OpCode::CallValue => {
                self.stack.push(self.ctx.value);
            }

            // ── Data & Cryptography ────────────────────────────────────
            OpCode::PushBytes => {
                let data_len = self.program[self.pc].data.len();
                if self.memory.len() + data_len > MAX_MEMORY_BYTES {
                    return Err(VmError::LimitExceeded("memory"));
                }
                self.charge_words(data_len, COPY_GAS_PER_WORD)?;
                let offset = self.memory.len() as u64;
                let length = data_len as u64;
                self.memory.extend_from_slice(&self.program[self.pc].data);
                self.stack.push(length);
                self.stack.push(offset);
            }
            OpCode::Hash => {
                let val = self.pop()?;
                let mut hasher = Sha3_256::new();
                hasher.update(val.to_le_bytes());
                let hash = hasher.finalize();
                let hash_val = u64::from_le_bytes(hash[..8].try_into().unwrap());
                self.stack.push(hash_val);
            }
            OpCode::Keccak256 => {
                // Uses SHA3-256 for post-quantum Grover-resistant hashing.
                let len = self.pop()? as usize;
                let ptr = self.pop()? as usize;
                self.charge_words(len, HASH_GAS_PER_WORD)?;
                let bytes = self.read_mem(ptr, len)?;
                let mut hasher = Sha3_256::new();
                hasher.update(bytes);
                let hash = hasher.finalize();
                let hash_val = u64::from_le_bytes(hash[..8].try_into().unwrap());
                self.stack.push(hash_val);
            }
            OpCode::VerifySig => {
                let sig_ptr = self.pop()? as usize;
                let pubkey_ptr = self.pop()? as usize;
                let msg_len = self.pop()? as usize;
                self.charge_words(msg_len, HASH_GAS_PER_WORD)?;
                let msg_ptr = self.pop()? as usize;

                use ed25519_dalek::{Signature as EdSig, VerifyingKey};
                use fips204::ml_dsa_65;
                use fips204::traits::{SerDes, Verifier as PqVerifier};

                const HYBRID_PK_LEN: usize = 32 + ml_dsa_65::PK_LEN;
                const HYBRID_SIG_LEN: usize = 64 + ml_dsa_65::SIG_LEN;

                let msg = self.read_mem(msg_ptr, msg_len)?;
                let pubkey_bytes = self.read_mem(pubkey_ptr, HYBRID_PK_LEN)?;
                let sig_bytes = self.read_mem(sig_ptr, HYBRID_SIG_LEN)?;

                let ed_pk_arr: [u8; 32] = pubkey_bytes[..32].try_into().unwrap();
                let pq_pk_arr: [u8; ml_dsa_65::PK_LEN] = pubkey_bytes[32..].try_into().unwrap();
                let ed_sig_arr: [u8; 64] = sig_bytes[..64].try_into().unwrap();
                let pq_sig_arr: [u8; ml_dsa_65::SIG_LEN] = sig_bytes[64..].try_into().unwrap();

                let ed_ok = VerifyingKey::from_bytes(&ed_pk_arr)
                    .map(|pk| {
                        pk.verify_strict(msg, &EdSig::from_bytes(&ed_sig_arr))
                            .is_ok()
                    })
                    .unwrap_or(false);

                let pq_ok = ml_dsa_65::PublicKey::try_from_bytes(pq_pk_arr)
                    .map(|pk| pk.verify(msg, &pq_sig_arr, b""))
                    .unwrap_or(false);

                self.stack.push(if ed_ok && pq_ok { 1 } else { 0 });
            }

            // ── Events ─────────────────────────────────────────────────
            OpCode::Log => {
                let topic_count = self.pop()? as usize;
                if topic_count > MAX_LOG_TOPICS {
                    return Err(VmError::LimitExceeded("log topics"));
                }
                let mut topics = Vec::with_capacity(topic_count);
                for _ in 0..topic_count {
                    topics.push(self.pop()?);
                }
                let data = self.pop()?;
                self.logs.push(LogEntry { topics, data });
            }

            // ── Assertions ─────────────────────────────────────────────
            OpCode::MapKey => {
                let key = self.pop()?;
                let slot = self.pop()?;
                self.stack.push(map_storage_key(slot, key));
            }

            OpCode::Require => {
                let condition = self.pop()?;
                if condition == 0 {
                    self.reverted = true;
                    self.revert_reason = Some("require failed".to_string());
                    return Ok(());
                }
            }
        }

        self.pc += 1;
        Ok(())
    }

    // ── Helpers ────────────────────────────────────────────────────────

    /// Charge gas proportional to the bytes an opcode processes.
    fn charge_words(&mut self, bytes: usize, gas_per_word: u64) -> Result<(), VmError> {
        self.gas
            .consume((bytes as u64).div_ceil(32).saturating_mul(gas_per_word))
            .map_err(|e| VmError::OutOfGas(e.to_string()))
    }

    fn pop(&mut self) -> Result<u64, VmError> {
        self.stack.pop().ok_or(VmError::StackUnderflow)
    }

    fn read_mem(&self, ptr: usize, len: usize) -> Result<&[u8], VmError> {
        let end = ptr.checked_add(len).ok_or(VmError::MemoryOutOfBounds)?;
        if end > self.memory.len() {
            return Err(VmError::MemoryOutOfBounds);
        }
        Ok(&self.memory[ptr..end])
    }

    fn binary_op<F>(&mut self, f: F) -> Result<(), VmError>
    where
        F: FnOnce(u64, u64) -> u64,
    {
        let b = self.pop()?;
        let a = self.pop()?;
        self.stack.push(f(a, b));
        Ok(())
    }
}

// ── Result & Error Types ───────────────────────────────────────────────────

/// The result of VM execution.
#[derive(Debug, Clone)]
pub struct VmResult {
    pub gas_used: u64,
    pub return_value: Option<u64>,
    pub reverted: bool,
    pub revert_reason: Option<String>,
    pub logs: Vec<LogEntry>,
    pub storage: BTreeMap<Vec<u8>, Vec<u8>>,
    pub transfers: Vec<VmTransfer>,
}

/// VM runtime errors.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    #[error("stack underflow")]
    StackUnderflow,

    #[error("division by zero")]
    DivisionByZero,

    #[error("out of gas: {0}")]
    OutOfGas(String),

    #[error("insufficient balance for transfer")]
    InsufficientBalance,

    #[error("invalid instruction at pc={0}")]
    InvalidInstruction(usize),

    #[error("index out of bounds in linear memory mapping")]
    MemoryOutOfBounds,

    #[error("failure to parse signature cryptography payload")]
    InvalidSignature,

    #[error("VM resource limit exceeded: {0}")]
    LimitExceeded(&'static str),
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Random programs never panic, stay within their gas, cannot move more
    /// than the contract holds, and give the same result every time.
    #[test]
    fn fuzz_random_programs() {
        const GAS: u64 = 2_000_000;
        crate::fuzzing::run("vm", 5_000, |rng| {
            let program = rng.program(48);
            let balance = rng.interesting_u64();
            let execute = || {
                let mut vm =
                    ThunderVm::new(program.clone(), default_ctx(), GAS, 1, BTreeMap::new());
                vm.set_contract_balance(balance);
                vm.execute()
            };
            let first = execute();
            if let Ok(result) = &first {
                assert!(result.gas_used <= GAS, "used {} gas", result.gas_used);
                let moved = result
                    .transfers
                    .iter()
                    .try_fold(0u64, |sum, t| sum.checked_add(t.amount));
                assert!(
                    moved.is_some_and(|m| m <= balance),
                    "moved more than {balance}"
                );
            }
            assert_eq!(
                format!("{first:?}"),
                format!("{:?}", execute()),
                "not deterministic"
            );
        });
    }

    fn run(program: Vec<Instruction>) -> Result<VmResult, VmError> {
        ThunderVm::new(program, default_ctx(), 10_000_000, 1, BTreeMap::new()).execute()
    }

    #[test]
    fn test_mstore_huge_pointer_is_rejected_without_allocating() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 1u64 << 40), // ptr = 1 TiB
            Instruction::with_operand(OpCode::Push, 7),
            Instruction::new(OpCode::MStore),
        ];
        assert!(matches!(
            run(program),
            Err(VmError::LimitExceeded("memory"))
        ));

        let overflow = vec![
            Instruction::with_operand(OpCode::Push, u64::MAX),
            Instruction::with_operand(OpCode::Push, 7),
            Instruction::new(OpCode::MStore),
        ];
        assert!(run(overflow).is_err());
    }

    #[test]
    fn test_hashing_and_copying_cost_scales_with_size() {
        let hash_gas = |len: usize| {
            let mut push = Instruction::new(OpCode::PushBytes);
            push.data = vec![0u8; len];
            let program = vec![
                push,
                // PushBytes leaves (length, offset); Keccak256 pops len, then ptr.
                Instruction::new(OpCode::Swap),
                Instruction::new(OpCode::Keccak256),
            ];
            run(program).unwrap().gas_used
        };
        let extra = hash_gas(32 * 1000) - hash_gas(0);
        assert_eq!(extra, 1000 * (HASH_GAS_PER_WORD + COPY_GAS_PER_WORD));
    }

    #[test]
    fn test_mload_overflowing_pointer_is_rejected() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, u64::MAX),
            Instruction::new(OpCode::MLoad),
        ];
        assert!(matches!(run(program), Err(VmError::MemoryOutOfBounds)));
    }

    #[test]
    fn test_huge_local_index_is_rejected() {
        let store = vec![
            Instruction::with_operand(OpCode::Push, 1),
            Instruction::with_operand(OpCode::StoreLocal, 1u64 << 40),
        ];
        assert!(matches!(
            run(store),
            Err(VmError::LimitExceeded("local variables"))
        ));

        let load = vec![Instruction::with_operand(OpCode::LoadLocal, u64::MAX)];
        assert!(run(load).is_ok());
    }

    #[test]
    fn test_unbounded_recursion_hits_call_depth_limit() {
        // pc 0: Call 0 -> infinite recursion
        let program = vec![Instruction::with_operand(OpCode::Call, 0)];
        assert!(matches!(
            run(program),
            Err(VmError::LimitExceeded("call depth"))
        ));
    }

    #[test]
    fn test_unbounded_push_hits_stack_limit() {
        // pc 0: Push 1, pc 1: Jump 0 -> grows the stack forever
        let program = vec![
            Instruction::with_operand(OpCode::Push, 1),
            Instruction::with_operand(OpCode::Jump, 0),
        ];
        assert!(matches!(
            run(program),
            Err(VmError::LimitExceeded("stack depth"))
        ));
    }

    #[test]
    fn test_log_with_huge_topic_count_is_rejected() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, u64::MAX),
            Instruction::new(OpCode::Log),
        ];
        assert!(matches!(
            run(program),
            Err(VmError::LimitExceeded("log topics"))
        ));
    }

    fn default_ctx() -> ExecutionContext {
        ExecutionContext {
            caller: [1u8; 32],
            contract_address: [2u8; 32],
            value: 0,
            timestamp: 1000,
            block_height: 42,
        }
    }

    #[test]
    fn test_add() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 10),
            Instruction::with_operand(OpCode::Push, 20),
            Instruction::new(OpCode::Add),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(30));
        assert!(!result.reverted);
    }

    #[test]
    fn test_sub_mul() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 50),
            Instruction::with_operand(OpCode::Push, 30),
            Instruction::new(OpCode::Sub),
            Instruction::with_operand(OpCode::Push, 3),
            Instruction::new(OpCode::Mul),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(60)); // (50-30) * 3
    }

    #[test]
    fn test_division_by_zero() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 10),
            Instruction::with_operand(OpCode::Push, 0),
            Instruction::new(OpCode::Div),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute();
        assert!(result.is_err());
    }

    #[test]
    fn test_comparison() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 10),
            Instruction::with_operand(OpCode::Push, 20),
            Instruction::new(OpCode::Lt),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(1)); // 10 < 20 = true
    }

    #[test]
    fn test_conditional_jump() {
        // If 1 (true), jump to instruction 3 (Push 100), skip Push 999.
        let program = vec![
            Instruction::with_operand(OpCode::Push, 1),   // 0
            Instruction::with_operand(OpCode::JumpIf, 3), // 1
            Instruction::with_operand(OpCode::Push, 999), // 2 (skipped)
            Instruction::with_operand(OpCode::Push, 100), // 3
            Instruction::new(OpCode::Halt),               // 4
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(100));
    }

    #[test]
    fn test_local_variables() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 42),
            Instruction::with_operand(OpCode::StoreLocal, 0),
            Instruction::with_operand(OpCode::Push, 0), // clear stack
            Instruction::new(OpCode::Pop),
            Instruction::with_operand(OpCode::LoadLocal, 0),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(42));
    }

    #[test]
    fn test_storage() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 1),   // key
            Instruction::with_operand(OpCode::Push, 999), // value
            Instruction::new(OpCode::SStore),
            Instruction::with_operand(OpCode::Push, 1), // key
            Instruction::new(OpCode::SLoad),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(999));
    }

    #[test]
    fn test_require_pass() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 1), // true
            Instruction::new(OpCode::Require),
            Instruction::with_operand(OpCode::Push, 42),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(42));
        assert!(!result.reverted);
    }

    #[test]
    fn test_require_fail() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 0), // false
            Instruction::new(OpCode::Require),
            Instruction::with_operand(OpCode::Push, 42),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert!(result.reverted);
        assert!(result.revert_reason.is_some());
    }

    #[test]
    fn test_out_of_gas() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 1),
            Instruction::with_operand(OpCode::Push, 2),
            Instruction::new(OpCode::Add),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 3, 10, BTreeMap::new()); // very low gas
        let result = vm.execute();
        assert!(result.is_err());
    }

    #[test]
    fn test_blockchain_context() {
        let program = vec![
            Instruction::new(OpCode::Timestamp),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 10, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.return_value, Some(1000));
    }

    #[test]
    fn test_log_event() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 42),   // data
            Instruction::with_operand(OpCode::Push, 1001), // topic
            Instruction::with_operand(OpCode::Push, 1),    // topic_count
            Instruction::new(OpCode::Log),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 1, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.logs.len(), 1);
        assert_eq!(result.logs[0].topics, vec![1001]);
        assert_eq!(result.logs[0].data, 42);
    }
}
