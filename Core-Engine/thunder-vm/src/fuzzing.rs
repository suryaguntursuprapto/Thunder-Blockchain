// ---------------------------------------------------------------------------
//  Thunder Blockchain — Randomised testing helpers
// ---------------------------------------------------------------------------
//  Deterministic random inputs for the fuzz tests of this workspace. They run
//  on stable Rust as ordinary tests; `THUNDER_FUZZ_ITERS` makes them longer.
//  Only built for tests and with the `fuzzing` feature.
// ---------------------------------------------------------------------------

use crate::{Instruction, OpCode, Word};

/// SplitMix64: tiny, fast and good enough to drive input generation.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n`; 0 when `n` is 0.
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_u64() as u8).collect()
    }

    /// A number that is often an edge case: small, a power of two, near the
    /// top of the range, or anything.
    pub fn interesting_u64(&mut self) -> u64 {
        match self.below(6) {
            0 => self.below(8) as u64,
            1 => 1u64 << self.below(64),
            2 => u64::MAX - self.below(4) as u64,
            3 => (1u64 << self.below(64)).wrapping_sub(1),
            _ => self.next_u64(),
        }
    }

    /// A word that is often an edge case: a small or 64-bit edge case, a
    /// power of two anywhere in the 256 bits, near the top, or anything.
    pub fn interesting_word(&mut self) -> Word {
        match self.below(5) {
            0 => Word::from(self.interesting_u64()),
            1 => Word::from(1u64) << self.below(256),
            2 => Word::MAX - Word::from(self.below(4) as u64),
            3 => (Word::from(1u64) << self.below(256)) - Word::from(1u64),
            _ => {
                let limbs = [0; 4].map(|_: u64| self.next_u64());
                Word::from_limbs(limbs)
            }
        }
    }

    /// Change `data` in place the way fuzzers do: flip bits, overwrite with
    /// edge-case numbers, cut, duplicate or insert runs of bytes.
    pub fn mutate(&mut self, data: &mut Vec<u8>) {
        for _ in 0..1 + self.below(4) {
            let len = data.len();
            match self.below(7) {
                0 if len > 0 => {
                    let i = self.below(len);
                    data[i] ^= 1 << self.below(8);
                }
                1 if len > 0 => {
                    let i = self.below(len);
                    data[i] = self.next_u64() as u8;
                }
                2 if len >= 8 => {
                    // Length prefixes and integers are 8-byte little endian.
                    let i = self.below(len - 7);
                    data[i..i + 8].copy_from_slice(&self.interesting_u64().to_le_bytes());
                }
                3 if len > 0 => data.truncate(self.below(len)),
                4 if len > 0 => {
                    let start = self.below(len);
                    let end = (start + 1 + self.below(64)).min(len);
                    let run = data[start..end].to_vec();
                    let at = self.below(len);
                    data.splice(at..at, run);
                }
                5 => {
                    let at = self.below(len + 1);
                    let size = 1 + self.below(16);
                    let extra = self.bytes(size);
                    data.splice(at..at, extra);
                }
                _ if len > 1 => {
                    let i = self.below(len);
                    let j = self.below(len);
                    data.swap(i, j);
                }
                _ => data.push(self.next_u64() as u8),
            }
        }
    }

    /// A random program. Operands favour valid jump targets, local slots and
    /// edge-case numbers so execution reaches deep into the interpreter.
    pub fn program(&mut self, max_len: usize) -> Vec<Instruction> {
        let len = 1 + self.below(max_len.max(1));
        let prelude = self.below(6);
        (0..len)
            .map(|i| {
                // Pushes keep the stack fed; otherwise most programs would
                // stop at their first instruction with a stack underflow.
                let opcode = if i < prelude || self.chance(3) {
                    OpCode::Push
                } else {
                    loop {
                        if let Some(op) = OpCode::from_byte(self.next_u64() as u8) {
                            break op;
                        }
                    }
                };
                let operand = match if i < prelude { 1 } else { self.below(4) } {
                    0 => Word::from(self.below(len + 2) as u64),
                    1 => Word::from(self.below(300) as u64),
                    _ => self.interesting_word(),
                };
                let data = if opcode == OpCode::PushBytes || self.chance(16) {
                    let size = if self.chance(2) { 32 } else { self.below(80) };
                    self.bytes(size)
                } else {
                    Vec::new()
                };
                Instruction {
                    opcode,
                    operand,
                    data,
                }
            })
            .collect()
    }
}

/// How many cases a fuzz test runs: `default`, or `THUNDER_FUZZ_ITERS`.
pub fn iterations(default: usize) -> usize {
    std::env::var("THUNDER_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Seed of a fuzz run: random, or `THUNDER_FUZZ_SEED` to replay a failure.
pub fn seed() -> u64 {
    std::env::var("THUNDER_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0)
        })
}

/// Run `case` with a fresh generator per iteration; on a panic, report the
/// seed and iteration needed to replay it.
pub fn run(name: &str, default_iterations: usize, mut case: impl FnMut(&mut Rng)) {
    let seed = seed();
    for i in 0..iterations(default_iterations) {
        let case_seed = seed.wrapping_add(i as u64);
        let mut rng = Rng::new(case_seed);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| case(&mut rng)));
        if let Err(panic) = result {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            panic!(
                "{name}: case {i} panicked: {message}\n\
                 replay with THUNDER_FUZZ_SEED={case_seed} THUNDER_FUZZ_ITERS=1"
            );
        }
    }
}
