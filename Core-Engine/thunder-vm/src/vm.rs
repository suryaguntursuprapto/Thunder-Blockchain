// ---------------------------------------------------------------------------
//  Thunder Blockchain — Stack-Based Virtual Machine
// ---------------------------------------------------------------------------
//  Executes Thunder bytecode with gas metering, local variables, persistent
//  contract storage, and blockchain context access.
//
//  Every value is a 256-bit unsigned word. Arithmetic never wraps: a result
//  that does not fit fails the call. Words are stored in memory and in
//  contract storage as 32 big-endian bytes, so a hash or an address keeps its
//  byte order when it is written out.
// ---------------------------------------------------------------------------

use std::borrow::Cow;
use std::collections::BTreeMap;

use sha3::{Digest, Sha3_256};

use crate::gas::GasMeter;
use crate::opcode::{Instruction, OpCode};
use crate::Word;

pub type Address = [u8; 32];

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
/// Gas per 32-byte word linear memory grows by (MStore, PushBytes), and per
/// local-variable slot added: growing either costs the node memory.
pub const MEMORY_GAS_PER_WORD: u64 = 3;
/// Extra gas the first time an execution reads a storage slot or another
/// account's balance: it comes from the database. Later reads are warm.
pub const COLD_ACCESS_GAS: u64 = 2_000;
/// Gas for an SStore that gives a slot holding 0 another value: the slot
/// becomes a new entry of the state, kept by every node.
pub const SSTORE_NEW_GAS: u64 = 20_000;
/// Gas for an SStore that changes or clears a value.
pub const SSTORE_UPDATE_GAS: u64 = 5_000;
/// Gas for an SStore that writes the value the slot already holds.
pub const SSTORE_SAME_GAS: u64 = 100;
/// Maximum topics per log entry.
pub const MAX_LOG_TOPICS: usize = 16;
/// Most log entries one execution may emit. Logs are kept with the
/// transaction's outcome on every node, so they are bounded like state.
pub const MAX_LOGS: usize = 1_024;
/// Gas per topic of a log entry, on top of the `Log` opcode's base cost.
pub const LOG_TOPIC_GAS: u64 = 375;
/// Gas for the data word of a log entry: 8 per byte kept.
pub const LOG_DATA_GAS: u64 = 8 * WORD_BYTES as u64;
/// Bytes in a word.
pub const WORD_BYTES: usize = 32;

/// The word contract code sees for an address (`caller()`, `self_address()`,
/// `transfer()` targets): all 32 bytes, so every account has its own.
pub fn address_word(address: &Address) -> Word {
    Word::from_be_bytes(*address)
}

/// The address a word names.
pub fn address_of(word: Word) -> Address {
    word.to_be_bytes::<WORD_BYTES>()
}

/// A word as the 32 big-endian bytes stored in memory and storage.
pub fn word_bytes(word: Word) -> [u8; WORD_BYTES] {
    word.to_be_bytes::<WORD_BYTES>()
}

/// The contract-storage key of `key`.
pub fn storage_key(key: Word) -> Vec<u8> {
    word_bytes(key).to_vec()
}

/// A stored value as a word; nothing stored (or not a word) reads as 0.
pub fn storage_value(bytes: Option<&[u8]>) -> Word {
    bytes
        .and_then(|b| <[u8; WORD_BYTES]>::try_from(b).ok())
        .map_or(Word::ZERO, Word::from_be_bytes)
}

/// A coin transfer requested by contract code; applied by the state layer
/// only if execution succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmTransfer {
    pub to: Address,
    pub amount: u64,
}

/// Storage key of entry `key` in the map stored at state slot `slot`.
///
/// Hashing (slot, key) with a domain tag keeps maps from overlapping each
/// other and the plain state slots.
pub fn map_storage_key(slot: Word, key: Word) -> Word {
    let mut hasher = Sha3_256::new();
    hasher.update(b"thunder-map-v2");
    hasher.update(word_bytes(slot));
    hasher.update(word_bytes(key));
    Word::from_be_bytes::<WORD_BYTES>(hasher.finalize().into())
}

fn flag(condition: bool) -> Word {
    if condition {
        Word::from(1u64)
    } else {
        Word::ZERO
    }
}

fn sha3_word(bytes: &[u8]) -> Word {
    Word::from_be_bytes::<WORD_BYTES>(Sha3_256::digest(bytes).into())
}

/// A word used as an index or length; one too large for the machine
/// saturates, so it fails the bounds checks that follow.
fn index(word: Word) -> usize {
    usize::try_from(word).unwrap_or(usize::MAX)
}

// ── Host ───────────────────────────────────────────────────────────────────

/// What a contract may read of the chain while it runs. Reads are charged
/// as cold the first time (`COLD_ACCESS_GAS`), so they may go to disk.
pub trait Host {
    /// The value stored at `key` in `contract`'s storage; 0 if none.
    fn storage(&self, contract: &Address, key: &[u8; WORD_BYTES]) -> Word;
    /// The coin balance of `account` before this execution.
    fn balance(&self, account: &Address) -> u64;
}

/// A chain with nothing on it: every slot and balance is 0.
pub struct EmptyHost;

impl Host for EmptyHost {
    fn storage(&self, _: &Address, _: &[u8; WORD_BYTES]) -> Word {
        Word::ZERO
    }
    fn balance(&self, _: &Address) -> u64 {
        0
    }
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

/// An emitted event/log. Topics are in the order the code pushed them; code
/// compiled from ThunderScript puts the event's id (`abi::event_topic`)
/// first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub topics: Vec<Word>,
    pub data: Word,
}

// ── VM ─────────────────────────────────────────────────────────────────────

/// The Thunder Virtual Machine.
pub struct ThunderVm<'a> {
    /// The program (list of instructions), borrowed when it is cached.
    program: Cow<'a, [Instruction]>,
    /// The chain the contract reads from.
    host: &'a dyn Host,
    /// Values given to `new`, read before the host.
    initial: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Slots read from the host during this execution, so later reads are
    /// warm.
    loaded: BTreeMap<[u8; WORD_BYTES], Word>,
    /// Instruction pointer.
    pc: usize,
    /// Operand stack.
    stack: Vec<Word>,
    /// Local variables (flat array, partitioned by call frames).
    locals: Vec<Word>,
    /// Call stack.
    call_stack: Vec<CallFrame>,
    /// Gas meter.
    gas: GasMeter,
    /// Blockchain context.
    ctx: ExecutionContext,
    /// Slots written by this execution (32-byte key → 32-byte value; a
    /// value of 0 clears the slot).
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
    pub return_value: Option<Word>,
    /// Balances this execution has seen, as they are after its transfers.
    pub balances: BTreeMap<Address, u64>,
    /// Transfers requested by the contract, in order.
    pub transfers: Vec<VmTransfer>,
}

impl<'a> ThunderVm<'a> {
    /// Create a new VM loaded with a program. `storage` holds slot values
    /// the contract starts with; the rest it reads from the host
    /// (`with_host`), by default an empty chain.
    pub fn new(
        program: impl Into<Cow<'a, [Instruction]>>,
        ctx: ExecutionContext,
        gas_limit: u64,
        base_fee: u64,
        storage: BTreeMap<Vec<u8>, Vec<u8>>,
    ) -> Self {
        let mut balances = BTreeMap::new();
        balances.insert(ctx.contract_address, 0);

        Self {
            program: program.into(),
            host: &EmptyHost,
            initial: storage,
            loaded: BTreeMap::new(),
            pc: 0,
            stack: Vec::with_capacity(1024),
            locals: vec![Word::ZERO; 256],
            call_stack: Vec::new(),
            gas: GasMeter::new(gas_limit, base_fee),
            ctx,
            storage: BTreeMap::new(),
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

    /// Read storage and balances from `host`.
    pub fn with_host(mut self, host: &'a dyn Host) -> Self {
        self.host = host;
        self
    }

    /// Put `args` where a function's parameters are taken from: the first
    /// argument on top of the stack.
    pub fn set_args(&mut self, args: &[Word]) {
        self.stack.extend(args.iter().rev());
    }

    /// Set the contract's spendable balance (call value already included).
    pub fn set_contract_balance(&mut self, balance: u64) {
        self.balances.insert(self.ctx.contract_address, balance);
    }

    /// Set the instruction pointer (for entering a specific function).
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
            OpCode::Add => self.checked_op(Word::checked_add)?,
            OpCode::Sub => self.checked_op(Word::checked_sub)?,
            OpCode::Mul => self.checked_op(Word::checked_mul)?,
            OpCode::Div => self.checked_op(Word::checked_div).map_err(division)?,
            OpCode::Mod => self.checked_op(Word::checked_rem).map_err(division)?,
            OpCode::AddMod | OpCode::MulMod => {
                let n = self.pop()?;
                let b = self.pop()?;
                let a = self.pop()?;
                if n.is_zero() {
                    return Err(VmError::DivisionByZero);
                }
                self.stack.push(if opcode == OpCode::AddMod {
                    a.add_mod(b, n)
                } else {
                    a.mul_mod(b, n)
                });
            }

            // ── Comparison ─────────────────────────────────────────────
            OpCode::Eq => self.binary_op(|a, b| flag(a == b))?,
            OpCode::Neq => self.binary_op(|a, b| flag(a != b))?,
            OpCode::Lt => self.binary_op(|a, b| flag(a < b))?,
            OpCode::Gt => self.binary_op(|a, b| flag(a > b))?,
            OpCode::Lte => self.binary_op(|a, b| flag(a <= b))?,
            OpCode::Gte => self.binary_op(|a, b| flag(a >= b))?,

            // ── Logic ──────────────────────────────────────────────────
            OpCode::And => self.binary_op(|a, b| flag(!a.is_zero() && !b.is_zero()))?,
            OpCode::Or => self.binary_op(|a, b| flag(!a.is_zero() || !b.is_zero()))?,
            OpCode::Not => {
                let a = self.pop()?;
                self.stack.push(flag(a.is_zero()));
            }

            // ── Control Flow ───────────────────────────────────────────
            // A target past the end of the program ends execution.
            OpCode::Jump => {
                self.pc = index(operand);
                return Ok(()); // Skip pc increment.
            }
            OpCode::JumpIf => {
                let cond = self.pop()?;
                if !cond.is_zero() {
                    self.pc = index(operand);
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
                self.charge(16 * MEMORY_GAS_PER_WORD)?;
                let frame = CallFrame {
                    return_pc: self.pc + 1,
                    locals_base: self.locals.len(),
                    locals_count: 16, // default local var slots per function
                };
                self.locals
                    .resize(frame.locals_base + frame.locals_count, Word::ZERO);
                self.call_stack.push(frame);
                self.pc = index(operand);
                return Ok(());
            }
            OpCode::Return => {
                if let Some(frame) = self.call_stack.pop() {
                    self.locals.truncate(frame.locals_base);
                    self.pc = frame.return_pc;
                } else {
                    self.halted = true;
                    self.return_value = self.stack.last().copied();
                }
                return Ok(());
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
                let base = self.call_stack.last().map(|f| f.locals_base).unwrap_or(0);
                let val = base
                    .checked_add(index(operand))
                    .and_then(|slot| self.locals.get(slot))
                    .copied()
                    .unwrap_or(Word::ZERO);
                self.stack.push(val);
            }
            OpCode::StoreLocal => {
                let base = self.call_stack.last().map(|f| f.locals_base).unwrap_or(0);
                let val = self.pop()?;
                let slot = base
                    .checked_add(index(operand))
                    .filter(|s| *s < MAX_LOCALS)
                    .ok_or(VmError::LimitExceeded("local variables"))?;
                if slot >= self.locals.len() {
                    let added = (slot + 1 - self.locals.len()) as u64;
                    self.charge(added.saturating_mul(MEMORY_GAS_PER_WORD))?;
                    self.locals.resize(slot + 1, Word::ZERO);
                }
                self.locals[slot] = val;
            }

            // ── Contract Storage ───────────────────────────────────────
            OpCode::SLoad => {
                let key = self.pop()?;
                let val = self.load(key)?;
                self.stack.push(val);
            }
            OpCode::SStore => {
                let val = self.pop()?;
                let key = self.pop()?;
                let current = self.load(key)?;
                let cost = if val == current {
                    SSTORE_SAME_GAS
                } else if current.is_zero() {
                    SSTORE_NEW_GAS
                } else {
                    SSTORE_UPDATE_GAS
                };
                self.charge(cost)?;
                self.storage
                    .insert(storage_key(key), word_bytes(val).to_vec());
            }

            // ── Linear Memory ──────────────────────────────────────────
            OpCode::MLoad => {
                let ptr = index(self.pop()?);
                let bytes = self.read_mem(ptr, WORD_BYTES)?;
                let val = Word::from_be_bytes::<WORD_BYTES>(bytes.try_into().unwrap());
                self.stack.push(val);
            }
            OpCode::MStore => {
                let val = self.pop()?;
                let ptr = usize::try_from(self.pop()?).map_err(|_| VmError::MemoryOutOfBounds)?;
                let end = ptr
                    .checked_add(WORD_BYTES)
                    .filter(|e| *e <= MAX_MEMORY_BYTES)
                    .ok_or(VmError::LimitExceeded("memory"))?;
                if end > self.memory.len() {
                    self.charge_words(end - self.memory.len(), MEMORY_GAS_PER_WORD)?;
                    self.memory.resize(end, 0);
                }
                self.memory[ptr..end].copy_from_slice(&word_bytes(val));
            }

            // ── Blockchain Context ─────────────────────────────────────
            OpCode::Caller => {
                self.stack.push(address_word(&self.ctx.caller));
            }
            OpCode::Balance => {
                let account = address_of(self.pop()?);
                let balance = self.balance_of(&account)?;
                self.stack.push(Word::from(balance));
            }
            OpCode::Transfer => {
                let amount = self.pop()?;
                let to = address_of(self.pop()?);
                let me = self.ctx.contract_address;

                let contract_bal = self.balances.get(&me).copied().unwrap_or(0);
                // Coin balances are 64-bit; a larger amount cannot be covered.
                let amount = u64::try_from(amount)
                    .ok()
                    .filter(|a| *a <= contract_bal)
                    .ok_or(VmError::InsufficientBalance)?;
                if to != me && amount > 0 {
                    let target = self.balance_of(&to)?;
                    self.balances.insert(me, contract_bal - amount);
                    self.balances.insert(to, target.saturating_add(amount));
                    self.transfers.push(VmTransfer { to, amount });
                }
                self.stack.push(flag(true));
            }
            OpCode::Timestamp => {
                self.stack.push(Word::from(self.ctx.timestamp));
            }
            OpCode::BlockHeight => {
                self.stack.push(Word::from(self.ctx.block_height));
            }
            OpCode::SelfAddress => {
                self.stack.push(address_word(&self.ctx.contract_address));
            }
            OpCode::CallValue => {
                self.stack.push(Word::from(self.ctx.value));
            }

            // ── Data & Cryptography ────────────────────────────────────
            OpCode::PushBytes => {
                let data_len = self.program[self.pc].data.len();
                if self.memory.len() + data_len > MAX_MEMORY_BYTES {
                    return Err(VmError::LimitExceeded("memory"));
                }
                self.charge_words(data_len, COPY_GAS_PER_WORD + MEMORY_GAS_PER_WORD)?;
                let offset = self.memory.len();
                self.memory.extend_from_slice(&self.program[self.pc].data);
                self.stack.push(Word::from(data_len as u64));
                self.stack.push(Word::from(offset as u64));
            }
            OpCode::Hash => {
                let val = self.pop()?;
                self.stack.push(sha3_word(&word_bytes(val)));
            }
            OpCode::Keccak256 => {
                let len = index(self.pop()?);
                let ptr = index(self.pop()?);
                self.charge_words(len, HASH_GAS_PER_WORD)?;
                let hash = sha3_word(self.read_mem(ptr, len)?);
                self.stack.push(hash);
            }
            OpCode::VerifySig => {
                let sig_ptr = index(self.pop()?);
                let pubkey_ptr = index(self.pop()?);
                let msg_len = index(self.pop()?);
                self.charge_words(msg_len, HASH_GAS_PER_WORD)?;
                let msg_ptr = index(self.pop()?);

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

                self.stack.push(flag(ed_ok && pq_ok));
            }

            // ── Events ─────────────────────────────────────────────────
            OpCode::Log => {
                let topic_count = index(self.pop()?);
                if topic_count > MAX_LOG_TOPICS {
                    return Err(VmError::LimitExceeded("log topics"));
                }
                if self.logs.len() >= MAX_LOGS {
                    return Err(VmError::LimitExceeded("logs"));
                }
                self.charge(topic_count as u64 * LOG_TOPIC_GAS + LOG_DATA_GAS)?;
                let mut topics = Vec::with_capacity(topic_count);
                for _ in 0..topic_count {
                    topics.push(self.pop()?);
                }
                // Popped last first: put them back in the order pushed.
                topics.reverse();
                let data = self.pop()?;
                self.logs.push(LogEntry { topics, data });
            }

            // ── Storage layout ─────────────────────────────────────────
            OpCode::MapKey => {
                let key = self.pop()?;
                let slot = self.pop()?;
                self.stack.push(map_storage_key(slot, key));
            }

            // ── Assertions ─────────────────────────────────────────────
            OpCode::Require => {
                let condition = self.pop()?;
                if condition.is_zero() {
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

    fn charge(&mut self, gas: u64) -> Result<(), VmError> {
        self.gas
            .consume(gas)
            .map_err(|e| VmError::OutOfGas(e.to_string()))
    }

    /// The value of storage slot `key`: written by this execution, read
    /// before (warm), or read now from the host (cold).
    fn load(&mut self, key: Word) -> Result<Word, VmError> {
        let bytes = word_bytes(key);
        if let Some(value) = self.storage.get(bytes.as_slice()) {
            return Ok(storage_value(Some(value)));
        }
        if let Some(value) = self.loaded.get(&bytes) {
            return Ok(*value);
        }
        self.charge(COLD_ACCESS_GAS)?;
        let value = match self.initial.get(bytes.as_slice()) {
            Some(value) => storage_value(Some(value)),
            None => self.host.storage(&self.ctx.contract_address, &bytes),
        };
        self.loaded.insert(bytes, value);
        Ok(value)
    }

    /// The balance of `account` as this execution sees it.
    fn balance_of(&mut self, account: &Address) -> Result<u64, VmError> {
        if let Some(balance) = self.balances.get(account) {
            return Ok(*balance);
        }
        self.charge(COLD_ACCESS_GAS)?;
        let balance = self.host.balance(account);
        self.balances.insert(*account, balance);
        Ok(balance)
    }

    /// Charge gas proportional to the bytes an opcode processes.
    fn charge_words(&mut self, bytes: usize, gas_per_word: u64) -> Result<(), VmError> {
        self.gas
            .consume((bytes as u64).div_ceil(32).saturating_mul(gas_per_word))
            .map_err(|e| VmError::OutOfGas(e.to_string()))
    }

    fn pop(&mut self) -> Result<Word, VmError> {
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
        F: FnOnce(Word, Word) -> Word,
    {
        let b = self.pop()?;
        let a = self.pop()?;
        self.stack.push(f(a, b));
        Ok(())
    }

    /// `a op b`, failing with `Overflow` when the result does not fit (or,
    /// for division, when `b` is 0: see `division`).
    fn checked_op<F>(&mut self, f: F) -> Result<(), VmError>
    where
        F: FnOnce(Word, Word) -> Option<Word>,
    {
        let b = self.pop()?;
        let a = self.pop()?;
        self.stack.push(f(a, b).ok_or(VmError::Overflow)?);
        Ok(())
    }
}

/// Division and remainder only fail when dividing by zero.
fn division(e: VmError) -> VmError {
    match e {
        VmError::Overflow => VmError::DivisionByZero,
        other => other,
    }
}

// ── Result & Error Types ───────────────────────────────────────────────────

/// The result of VM execution.
#[derive(Debug, Clone)]
pub struct VmResult {
    pub gas_used: u64,
    pub return_value: Option<Word>,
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

    #[error("arithmetic overflow: the result does not fit in 256 bits or is below zero")]
    Overflow,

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

    fn w(v: u64) -> Word {
        Word::from(v)
    }

    fn push(v: Word) -> Instruction {
        Instruction::with_word(OpCode::Push, v)
    }

    /// The value a program leaves on top of the stack.
    fn result_of(mut program: Vec<Instruction>) -> Result<Option<Word>, VmError> {
        program.push(Instruction::new(OpCode::Halt));
        run(program).map(|r| r.return_value)
    }

    #[test]
    fn test_words_are_256_bits() {
        // 2^255 + 2^255 - 1 = 2^256 - 1: the top of the range is reachable.
        let half = w(1) << 255;
        assert_eq!(
            result_of(vec![
                push(half),
                push(half - w(1)),
                Instruction::new(OpCode::Add)
            ])
            .unwrap(),
            Some(Word::MAX)
        );
        // 2^128 * 2^127 = 2^255: a product a 64-bit or 128-bit VM cannot hold.
        assert_eq!(
            result_of(vec![
                push(w(1) << 128),
                push(w(1) << 127),
                Instruction::new(OpCode::Mul)
            ])
            .unwrap(),
            Some(half)
        );
    }

    #[test]
    fn test_arithmetic_fails_instead_of_wrapping() {
        let cases = [
            (Word::MAX, w(1), OpCode::Add),
            (w(0), w(1), OpCode::Sub),
            (w(1) << 128, w(1) << 128, OpCode::Mul),
        ];
        for (a, b, op) in cases {
            let program = vec![push(a), push(b), Instruction::new(op)];
            assert!(
                matches!(result_of(program), Err(VmError::Overflow)),
                "{op:?} wrapped"
            );
        }
        for op in [OpCode::Div, OpCode::Mod, OpCode::AddMod, OpCode::MulMod] {
            let program = vec![push(w(5)), push(w(3)), push(w(0)), Instruction::new(op)];
            assert!(matches!(result_of(program), Err(VmError::DivisionByZero)));
        }
    }

    #[test]
    fn test_addmod_and_mulmod_keep_the_full_intermediate() {
        // (2^256 - 1)^2 overflows 256 bits; mod 7 it is 1 (2^256 = 2 mod 7).
        let mulmod = vec![
            push(Word::MAX),
            push(Word::MAX),
            push(w(7)),
            Instruction::new(OpCode::MulMod),
        ];
        assert_eq!(result_of(mulmod).unwrap(), Some(w(1)));
        // (2^256 - 1) + 5 overflows; mod 2^256 - 1 it is 5.
        let addmod = vec![
            push(Word::MAX),
            push(w(5)),
            push(Word::MAX),
            Instruction::new(OpCode::AddMod),
        ];
        assert_eq!(result_of(addmod).unwrap(), Some(w(5)));
    }

    #[test]
    fn test_hashes_keep_all_256_bits() {
        let mut data = Instruction::new(OpCode::PushBytes);
        data.data = b"thunder".to_vec();
        let hashed = result_of(vec![
            data,
            Instruction::new(OpCode::Swap),
            Instruction::new(OpCode::Keccak256),
        ])
        .unwrap()
        .unwrap();
        let expected: [u8; 32] = Sha3_256::digest(b"thunder").into();
        assert_eq!(word_bytes(hashed), expected);

        let word_hash = result_of(vec![push(w(9)), Instruction::new(OpCode::Hash)])
            .unwrap()
            .unwrap();
        let expected: [u8; 32] = Sha3_256::digest(word_bytes(w(9))).into();
        assert_eq!(word_bytes(word_hash), expected);
    }

    #[test]
    fn test_contracts_see_full_addresses() {
        let caller = result_of(vec![Instruction::new(OpCode::Caller)])
            .unwrap()
            .unwrap();
        assert_eq!(address_of(caller), default_ctx().caller);

        // Two addresses sharing their first 8 bytes are different accounts.
        let mut to = [7u8; 32];
        to[31] = 1;
        let program = vec![
            push(address_word(&to)),
            push(w(40)),
            Instruction::new(OpCode::Transfer),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 1, BTreeMap::new());
        vm.set_contract_balance(100);
        let result = vm.execute().unwrap();
        assert_eq!(result.transfers, vec![VmTransfer { to, amount: 40 }]);

        // An amount no 64-bit balance can cover is refused, not truncated.
        let program = vec![
            push(address_word(&to)),
            push((w(1) << 64) + w(40)),
            Instruction::new(OpCode::Transfer),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 1, BTreeMap::new());
        vm.set_contract_balance(100);
        assert!(matches!(vm.execute(), Err(VmError::InsufficientBalance)));
    }

    #[test]
    fn test_memory_and_storage_hold_whole_words() {
        let big = Word::MAX - w(12345);
        let memory = vec![
            push(w(64)),
            push(big),
            Instruction::new(OpCode::MStore),
            push(w(64)),
            Instruction::new(OpCode::MLoad),
        ];
        assert_eq!(result_of(memory).unwrap(), Some(big));

        let key = Word::MAX;
        let program = vec![
            push(key),
            push(big),
            Instruction::new(OpCode::SStore),
            push(key),
            Instruction::new(OpCode::SLoad),
            Instruction::new(OpCode::Halt),
        ];
        let result = run(program).unwrap();
        assert_eq!(result.return_value, Some(big));
        assert_eq!(result.storage[&storage_key(key)], word_bytes(big).to_vec());
    }

    #[test]
    fn test_pointers_beyond_the_machine_are_rejected() {
        // (ptr, len): a pointer past any memory, with a small length.
        for op in [OpCode::MLoad, OpCode::Keccak256] {
            let program = vec![push(Word::MAX), push(w(32)), Instruction::new(op)];
            assert!(matches!(
                result_of(program),
                Err(VmError::MemoryOutOfBounds)
            ));
        }
        // A huge length is charged before it is read: it runs out of gas.
        let hash_all = vec![
            push(w(0)),
            push(Word::MAX),
            Instruction::new(OpCode::Keccak256),
        ];
        assert!(matches!(result_of(hash_all), Err(VmError::OutOfGas(_))));
        let store = vec![
            push(Word::MAX),
            push(w(1)),
            Instruction::new(OpCode::MStore),
        ];
        assert!(result_of(store).is_err());
        let jump = vec![Instruction::with_word(OpCode::Jump, Word::MAX)];
        assert_eq!(run(jump).unwrap().return_value, None);
    }

    #[test]
    fn test_bytecode_keeps_256_bit_operands() {
        let program = vec![push(Word::MAX - w(1)), Instruction::new(OpCode::Halt)];
        let bytes = bincode::serialize(&program).unwrap();
        let back: Vec<Instruction> = bincode::deserialize(&bytes).unwrap();
        assert_eq!(back[0].operand, Word::MAX - w(1));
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
        assert_eq!(
            extra,
            1000 * (HASH_GAS_PER_WORD + COPY_GAS_PER_WORD + MEMORY_GAS_PER_WORD)
        );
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

    /// A chain holding slot 5 = 50 in the default contract and 70 coins in
    /// account [9; 32].
    struct TestHost;

    impl Host for TestHost {
        fn storage(&self, contract: &Address, key: &[u8; WORD_BYTES]) -> Word {
            if *contract == default_ctx().contract_address && *key == word_bytes(w(5)) {
                w(50)
            } else {
                Word::ZERO
            }
        }
        fn balance(&self, account: &Address) -> u64 {
            if *account == [9; 32] {
                70
            } else {
                0
            }
        }
    }

    fn run_on_host(program: Vec<Instruction>) -> VmResult {
        let mut program = program;
        program.push(Instruction::new(OpCode::Halt));
        ThunderVm::new(program, default_ctx(), 10_000_000, 1, BTreeMap::new())
            .with_host(&TestHost)
            .execute()
            .unwrap()
    }

    #[test]
    fn test_storage_is_read_from_the_host_cold_then_warm() {
        let sload = |key| vec![push(w(key)), Instruction::new(OpCode::SLoad)];
        let once = run_on_host(sload(5));
        assert_eq!(once.return_value, Some(w(50)));
        let twice = run_on_host([sload(5), vec![Instruction::new(OpCode::Pop)], sload(5)].concat());
        assert_eq!(twice.return_value, Some(w(50)));
        // The second read of the slot is warm.
        let warm = twice.gas_used - once.gas_used;
        assert_eq!(warm, 2 + 2 + 100, "pop, push, warm sload");
        assert_eq!(once.gas_used, 2 + 100 + COLD_ACCESS_GAS);
        // Reading leaves nothing to write.
        assert!(once.storage.is_empty());
    }

    #[test]
    fn test_sstore_is_charged_by_what_it_changes() {
        let store = |key, value| {
            vec![
                push(w(key)),
                push(w(value)),
                Instruction::new(OpCode::SStore),
            ]
        };
        let gas = |key, value| run_on_host(store(key, value)).gas_used - 4 - COLD_ACCESS_GAS;
        assert_eq!(gas(1, 7), SSTORE_NEW_GAS, "0 -> 7 makes a new entry");
        assert_eq!(gas(5, 7), SSTORE_UPDATE_GAS, "50 -> 7");
        assert_eq!(gas(5, 0), SSTORE_UPDATE_GAS, "50 -> 0 clears it");
        assert_eq!(gas(5, 50), SSTORE_SAME_GAS, "50 -> 50");
        let cleared = run_on_host(store(5, 0));
        assert_eq!(
            cleared.storage[&storage_key(w(5))],
            word_bytes(Word::ZERO).to_vec()
        );
    }

    #[test]
    fn test_balances_of_other_accounts_come_from_the_host() {
        let other = address_word(&[9; 32]);
        let read = run_on_host(vec![push(other), Instruction::new(OpCode::Balance)]);
        assert_eq!(read.return_value, Some(w(70)));
        // A transfer to it adds to what it held.
        let program = vec![
            push(other),
            push(w(30)),
            Instruction::new(OpCode::Transfer),
            Instruction::new(OpCode::Pop),
            push(other),
            Instruction::new(OpCode::Balance),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 1_000_000, 1, BTreeMap::new())
            .with_host(&TestHost);
        vm.set_contract_balance(100);
        assert_eq!(vm.execute().unwrap().return_value, Some(w(100)));
    }

    #[test]
    fn test_memory_and_locals_are_charged_as_they_grow() {
        let top = (MAX_MEMORY_BYTES - WORD_BYTES) as u64;
        let grow = run(vec![
            push(w(top)),
            push(w(1)),
            Instruction::new(OpCode::MStore),
        ]);
        let words = (MAX_MEMORY_BYTES / WORD_BYTES) as u64;
        assert_eq!(
            grow.unwrap().gas_used,
            2 + 2 + 3 + words * MEMORY_GAS_PER_WORD
        );
        let locals = run(vec![
            push(w(1)),
            Instruction::with_operand(OpCode::StoreLocal, 1_255),
        ]);
        // 256 slots exist from the start.
        assert_eq!(
            locals.unwrap().gas_used,
            2 + 3 + 1_000 * MEMORY_GAS_PER_WORD
        );
    }

    #[test]
    fn test_arguments_arrive_first_on_top() {
        let program = vec![
            Instruction::new(OpCode::Sub),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 1_000, 1, BTreeMap::new());
        vm.set_args(&[w(3), w(10)]);
        // Sub pops b (top) = first argument, then a.
        assert_eq!(vm.execute().unwrap().return_value, Some(w(7)));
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
        assert_eq!(result.return_value, Some(w(30)));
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
        assert_eq!(result.return_value, Some(w(60))); // (50-30) * 3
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
        assert_eq!(result.return_value, Some(w(1))); // 10 < 20 = true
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
        assert_eq!(result.return_value, Some(w(100)));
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
        assert_eq!(result.return_value, Some(w(42)));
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
        assert_eq!(result.return_value, Some(w(999)));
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
        assert_eq!(result.return_value, Some(w(42)));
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
        assert_eq!(result.return_value, Some(w(1000)));
    }

    #[test]
    fn test_log_event() {
        let program = vec![
            Instruction::with_operand(OpCode::Push, 42),   // data
            Instruction::with_operand(OpCode::Push, 1001), // first topic
            Instruction::with_operand(OpCode::Push, 1002), // second topic
            Instruction::with_operand(OpCode::Push, 2),    // topic_count
            Instruction::new(OpCode::Log),
            Instruction::new(OpCode::Halt),
        ];
        let mut vm = ThunderVm::new(program, default_ctx(), 100_000, 1, BTreeMap::new());
        let result = vm.execute().unwrap();
        assert_eq!(result.logs.len(), 1);
        assert_eq!(
            result.logs[0].topics,
            vec![w(1001), w(1002)],
            "in the order pushed"
        );
        assert_eq!(result.logs[0].data, w(42));
        let log_gas = crate::gas::gas_cost(OpCode::Log);
        assert_eq!(
            result.gas_used,
            4 * crate::gas::gas_cost(OpCode::Push)
                + log_gas
                + 2 * LOG_TOPIC_GAS
                + LOG_DATA_GAS
                + crate::gas::gas_cost(OpCode::Halt)
        );
    }

    #[test]
    fn test_logs_are_bounded() {
        let mut program = Vec::new();
        for _ in 0..=MAX_LOGS {
            program.push(Instruction::with_operand(OpCode::Push, 0));
            program.push(Instruction::with_operand(OpCode::Push, 0));
            program.push(Instruction::new(OpCode::Log));
        }
        assert!(matches!(run(program), Err(VmError::LimitExceeded("logs"))));
    }
}
