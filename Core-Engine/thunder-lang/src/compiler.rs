// ---------------------------------------------------------------------------
//  Thunder Blockchain — ThunderScript Compiler
// ---------------------------------------------------------------------------
//  Compiles a ThunderScript AST into Thunder VM bytecode.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, HashMap};

use thunder_vm::opcode::{Instruction, OpCode};
use thunder_vm::Word;

/// Bytes a word takes in memory: the stride of struct fields.
const WORD: u64 = thunder_vm::vm::WORD_BYTES as u64;

use crate::ast::*;

pub use thunder_vm::CompiledContract;

/// ThunderScript → Thunder VM bytecode compiler.
pub struct Compiler {
    instructions: Vec<Instruction>,
    function_table: BTreeMap<String, usize>,
    state_slots: BTreeMap<String, u64>,
    /// Local variable name → slot index (per function).
    locals: HashMap<String, usize>,
    next_local: usize,
    next_state_slot: u64,
    struct_defs: HashMap<String, StructDef>,
    variable_types: HashMap<String, String>,
    next_heap_ptr: u64,
    /// Every function: its number of parameters and whether it returns a value.
    signatures: HashMap<String, (usize, bool)>,
    /// `Call` instructions to point at their function once all are placed.
    calls: Vec<(usize, String)>,
}

impl Compiler {
    pub fn new() -> Self {
        Self {
            instructions: Vec::new(),
            function_table: BTreeMap::new(),
            state_slots: BTreeMap::new(),
            locals: HashMap::new(),
            next_local: 0,
            next_state_slot: 0,
            struct_defs: HashMap::new(),
            variable_types: HashMap::new(),
            next_heap_ptr: WORD, // the first word stays free: 0 is never a struct
            signatures: HashMap::new(),
            calls: Vec::new(),
        }
    }

    /// Compile a parsed ThunderScript program.
    pub fn compile(&mut self, program: &Program) -> Result<CompiledContract, CompileError> {
        let contract = &program.contract;

        // 1. Register structs.
        for sd in &contract.structs {
            self.struct_defs.insert(sd.name.clone(), sd.clone());
        }

        // 2. Register state variable storage slots.
        for sv in &contract.state_vars {
            self.state_slots
                .insert(sv.name.clone(), self.next_state_slot);
            self.next_state_slot += 1;
        }

        // 3. Know every function before compiling calls to it.
        for func in &contract.functions {
            let signature = (func.params.len(), func.return_type.is_some());
            if self
                .signatures
                .insert(func.name.clone(), signature)
                .is_some()
            {
                return Err(CompileError::General(format!(
                    "function {} is defined twice",
                    func.name
                )));
            }
        }

        // 4. Compile each function, then point every call at its function.
        for func in &contract.functions {
            self.compile_function(func)?;
        }
        for (at, name) in std::mem::take(&mut self.calls) {
            self.instructions[at].operand = Word::from(self.function_table[&name] as u64);
        }

        // 3. If no explicit Halt, add one.
        if self.instructions.is_empty()
            || !matches!(
                self.instructions.last().map(|i| i.opcode),
                Some(OpCode::Halt) | Some(OpCode::Return)
            )
        {
            self.emit(Instruction::new(OpCode::Halt));
        }

        Ok(CompiledContract {
            name: contract.name.clone(),
            instructions: self.instructions.clone(),
            function_table: self.function_table.clone(),
            state_slots: self.state_slots.clone(),
            function_params: self
                .signatures
                .iter()
                .map(|(name, (params, _))| (name.clone(), *params))
                .collect(),
        })
    }

    fn compile_function(&mut self, func: &Function) -> Result<(), CompileError> {
        // Reset locals for each function.
        self.locals.clear();
        self.next_local = 0;

        // Record the entry point.
        let entry = self.instructions.len();
        self.function_table.insert(func.name.clone(), entry);

        // Register parameters as local variables.
        for param in &func.params {
            let slot = self.alloc_local(&param.name);
            // Parameters are expected to be on the stack (pushed by caller).
            self.emit(Instruction::with_operand(OpCode::StoreLocal, slot as u64));
        }

        // Compile the function body.
        for stmt in &func.body {
            self.compile_statement(stmt)?;
        }

        // Falling off the end returns: 0 from a function with a result, so a
        // caller always finds the one value it expects.
        if !matches!(
            self.instructions.last().map(|i| i.opcode),
            Some(OpCode::Return) | Some(OpCode::Halt) | Some(OpCode::Revert)
        ) {
            if func.return_type.is_some() {
                self.emit(Instruction::with_operand(OpCode::Push, 0));
            }
            self.emit(Instruction::new(OpCode::Return));
        }

        Ok(())
    }

    // ── Statements ─────────────────────────────────────────────────────

    fn compile_statement(&mut self, stmt: &Statement) -> Result<(), CompileError> {
        match stmt {
            Statement::Let { name, value } => {
                if let Expression::StructInit {
                    name: struct_name, ..
                } = value
                {
                    self.variable_types
                        .insert(name.clone(), struct_name.clone());
                }
                self.compile_expression(value)?;
                let slot = self.alloc_local(name);
                self.emit(Instruction::with_operand(OpCode::StoreLocal, slot as u64));
            }
            Statement::Assign { target, value } => match target {
                AssignTarget::Variable(name) => {
                    self.compile_expression(value)?;
                    let slot = self.resolve_local(name)?;
                    self.emit(Instruction::with_operand(OpCode::StoreLocal, slot as u64));
                }
                AssignTarget::StateField(field) => {
                    let slot = self.resolve_state_slot(field)?;
                    self.emit(Instruction::with_operand(OpCode::Push, slot));
                    self.compile_expression(value)?;
                    self.emit(Instruction::new(OpCode::SStore));
                }
                AssignTarget::StateMapEntry(field, key) => {
                    // Storage key = map_storage_key(state_slot, key)
                    let slot = self.resolve_state_slot(field)?;
                    self.emit(Instruction::with_operand(OpCode::Push, slot));
                    self.compile_expression(key)?;
                    self.emit(Instruction::new(OpCode::MapKey)); // storage key on stack
                    self.compile_expression(value)?;
                    self.emit(Instruction::new(OpCode::SStore));
                }
            },
            Statement::If {
                condition,
                body,
                else_body,
            } => {
                // Jump to the else branch when the condition is false.
                self.compile_expression(condition)?;
                self.emit(Instruction::new(OpCode::Not));

                let jump_to_else = self.instructions.len();
                self.emit(Instruction::with_operand(OpCode::JumpIf, 0)); // placeholder

                // Then body.
                for s in body {
                    self.compile_statement(s)?;
                }

                if !else_body.is_empty() {
                    // Jump over else body.
                    let jump_over_else = self.instructions.len();
                    self.emit(Instruction::with_operand(OpCode::Jump, 0)); // placeholder

                    // Patch jump-to-else.
                    let else_start = self.instructions.len();
                    self.instructions[jump_to_else].operand = Word::from(else_start as u64);

                    for s in else_body {
                        self.compile_statement(s)?;
                    }

                    // Patch jump-over-else.
                    let after_else = self.instructions.len();
                    self.instructions[jump_over_else].operand = Word::from(after_else as u64);
                } else {
                    // Patch jump-to-else to skip the body.
                    let after_if = self.instructions.len();
                    self.instructions[jump_to_else].operand = Word::from(after_if as u64);
                }
            }
            Statement::While { condition, body } => {
                let loop_start = self.instructions.len();
                self.compile_expression(condition)?;

                // NOT condition → JumpIf to after loop.
                self.emit(Instruction::new(OpCode::Not));
                let jump_exit = self.instructions.len();
                self.emit(Instruction::with_operand(OpCode::JumpIf, 0)); // placeholder

                for s in body {
                    self.compile_statement(s)?;
                }

                // Jump back to loop start.
                self.emit(Instruction::with_operand(OpCode::Jump, loop_start as u64));

                // Patch exit jump.
                let after_loop = self.instructions.len();
                self.instructions[jump_exit].operand = Word::from(after_loop as u64);
            }
            Statement::Return { value } => {
                if let Some(expr) = value {
                    self.compile_expression(expr)?;
                }
                self.emit(Instruction::new(OpCode::Return));
            }
            Statement::Require {
                condition,
                message: _,
            } => {
                self.compile_expression(condition)?;
                self.emit(Instruction::new(OpCode::Require));
            }
            Statement::Emit { event_name, args } => {
                // Push data (last arg or 0).
                if let Some(last) = args.last() {
                    self.compile_expression(last)?;
                } else {
                    self.emit(Instruction::with_operand(OpCode::Push, 0));
                }

                // Topics: the event's id, then every argument but the last.
                let topic_args = if args.len() > 1 {
                    &args[..args.len() - 1]
                } else {
                    &[]
                };
                if 1 + topic_args.len() > thunder_vm::vm::MAX_LOG_TOPICS {
                    return Err(CompileError::General(format!(
                        "event '{event_name}' has {} arguments; at most {} are allowed",
                        args.len(),
                        thunder_vm::vm::MAX_LOG_TOPICS
                    )));
                }
                self.emit(Instruction::with_operand(
                    OpCode::Push,
                    thunder_vm::abi::event_id(event_name),
                ));
                for arg in topic_args {
                    self.compile_expression(arg)?;
                }

                // Push topic count.
                self.emit(Instruction::with_operand(
                    OpCode::Push,
                    1 + topic_args.len() as u64,
                ));
                self.emit(Instruction::new(OpCode::Log));
            }
            Statement::Expression(expr) => {
                // A call to a function without a result leaves nothing.
                if let Expression::FunctionCall { name, args } = expr {
                    if self.signatures.get(name).is_some_and(|(_, value)| !value) {
                        return self.compile_call(name, args);
                    }
                }
                self.compile_expression(expr)?;
                // Discard the result.
                self.emit(Instruction::new(OpCode::Pop));
            }
        }
        Ok(())
    }

    // ── Expressions ────────────────────────────────────────────────────

    fn compile_expression(&mut self, expr: &Expression) -> Result<(), CompileError> {
        match expr {
            Expression::IntLiteral(val) => {
                self.emit(Instruction::with_word(OpCode::Push, *val));
            }
            Expression::BoolLiteral(val) => {
                self.emit(Instruction::with_operand(
                    OpCode::Push,
                    if *val { 1 } else { 0 },
                ));
            }
            Expression::StringLiteral(val) => {
                // A string is its whole SHA-256 hash, as one word.
                use sha2::{Digest, Sha256};
                let hash: [u8; 32] = Sha256::digest(val.as_bytes()).into();
                self.emit(Instruction::with_word(
                    OpCode::Push,
                    Word::from_be_bytes(hash),
                ));
            }
            Expression::Variable(name) => {
                let slot = self.resolve_local(name)?;
                self.emit(Instruction::with_operand(OpCode::LoadLocal, slot as u64));
            }
            Expression::StateAccess(field) => {
                let slot = self.resolve_state_slot(field)?;
                self.emit(Instruction::with_operand(OpCode::Push, slot));
                self.emit(Instruction::new(OpCode::SLoad));
            }
            Expression::StateMapAccess(field, key) => {
                let slot = self.resolve_state_slot(field)?;
                self.emit(Instruction::with_operand(OpCode::Push, slot));
                self.compile_expression(key)?;
                self.emit(Instruction::new(OpCode::MapKey));
                self.emit(Instruction::new(OpCode::SLoad));
            }
            Expression::BinaryOp { left, op, right } => {
                self.compile_expression(left)?;
                self.compile_expression(right)?;
                let opcode = match op {
                    BinaryOperator::Add => OpCode::Add,
                    BinaryOperator::Sub => OpCode::Sub,
                    BinaryOperator::Mul => OpCode::Mul,
                    BinaryOperator::Div => OpCode::Div,
                    BinaryOperator::Mod => OpCode::Mod,
                    BinaryOperator::Eq => OpCode::Eq,
                    BinaryOperator::Neq => OpCode::Neq,
                    BinaryOperator::Lt => OpCode::Lt,
                    BinaryOperator::Gt => OpCode::Gt,
                    BinaryOperator::Lte => OpCode::Lte,
                    BinaryOperator::Gte => OpCode::Gte,
                    BinaryOperator::And => OpCode::And,
                    BinaryOperator::Or => OpCode::Or,
                };
                self.emit(Instruction::new(opcode));
            }
            Expression::UnaryOp { op, operand } => {
                self.compile_expression(operand)?;
                match op {
                    UnaryOperator::Not => {
                        self.emit(Instruction::new(OpCode::Not));
                    }
                    UnaryOperator::Negate => {
                        // 0 - operand
                        self.emit(Instruction::with_operand(OpCode::Push, 0));
                        self.emit(Instruction::new(OpCode::Swap));
                        self.emit(Instruction::new(OpCode::Sub));
                    }
                }
            }
            Expression::FunctionCall { name, args } => {
                // A function of the contract hides a built-in of that name.
                if let Some(&(_, value)) = self.signatures.get(name) {
                    if !value {
                        return Err(CompileError::General(format!(
                            "{name} returns nothing, so it has no value to use"
                        )));
                    }
                    return self.compile_call(name, args);
                }
                // Built-in functions.
                match name.as_str() {
                    "caller" => {
                        self.emit(Instruction::new(OpCode::Caller));
                    }
                    "balance" => {
                        if let Some(arg) = args.first() {
                            self.compile_expression(arg)?;
                        }
                        self.emit(Instruction::new(OpCode::Balance));
                    }
                    "timestamp" => {
                        self.emit(Instruction::new(OpCode::Timestamp));
                    }
                    "block_height" => {
                        self.emit(Instruction::new(OpCode::BlockHeight));
                    }
                    "self_address" => {
                        self.emit(Instruction::new(OpCode::SelfAddress));
                    }
                    "value" => {
                        self.emit(Instruction::new(OpCode::CallValue));
                    }
                    "transfer" => {
                        if args.len() == 2 {
                            self.compile_expression(&args[0])?;
                            self.compile_expression(&args[1])?;
                            self.emit(Instruction::new(OpCode::Transfer));
                        } else {
                            return Err(CompileError::InvalidBuiltinCall);
                        }
                    }
                    "addmod" | "mulmod" => {
                        let [a, b, n] = args.as_slice() else {
                            return Err(CompileError::InvalidBuiltinCall);
                        };
                        for arg in [a, b, n] {
                            self.compile_expression(arg)?;
                        }
                        self.emit(Instruction::new(if name == "addmod" {
                            OpCode::AddMod
                        } else {
                            OpCode::MulMod
                        }));
                    }
                    "hash" => {
                        if let Some(arg) = args.first() {
                            self.compile_expression(arg)?;
                        }
                        self.emit(Instruction::new(OpCode::Hash));
                    }
                    _ => self.compile_call(name, args)?,
                }
            }
            Expression::StructInit { name: _, fields } => {
                let base_ptr = self.next_heap_ptr;
                self.next_heap_ptr += (fields.len() as u64) * WORD;
                // MStore takes the value from the top, the address under it.
                for (i, (_, expr)) in fields.iter().enumerate() {
                    self.emit(Instruction::with_operand(
                        OpCode::Push,
                        base_ptr + (i as u64) * WORD,
                    ));
                    self.compile_expression(expr)?;
                    self.emit(Instruction::new(OpCode::MStore));
                }
                self.emit(Instruction::with_operand(OpCode::Push, base_ptr));
            }
            Expression::StructFieldAccess { target, field } => {
                self.compile_expression(target)?;

                // Hack: If target is a variable, find its struct type and the field offset.
                let offset = if let Expression::Variable(var_name) = &**target {
                    if let Some(struct_name) = self.variable_types.get(var_name) {
                        if let Some(struct_def) = self.struct_defs.get(struct_name) {
                            if let Some(idx) =
                                struct_def.fields.iter().position(|p| &p.name == field)
                            {
                                (idx as u64) * WORD
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                } else {
                    0
                };

                if offset > 0 {
                    self.emit(Instruction::with_operand(OpCode::Push, offset));
                    self.emit(Instruction::new(OpCode::Add));
                }

                self.emit(Instruction::new(OpCode::MLoad));
            }
        }
        Ok(())
    }

    // ── Helpers ────────────────────────────────────────────────────────

    /// Call a function of this contract. The first argument ends on top of
    /// the stack, where the callee's first parameter is taken from.
    fn compile_call(&mut self, name: &str, args: &[Expression]) -> Result<(), CompileError> {
        let (params, _) = *self
            .signatures
            .get(name)
            .ok_or_else(|| CompileError::General(format!("undefined function: {name}")))?;
        if args.len() != params {
            return Err(CompileError::General(format!(
                "{name} takes {params} arguments, not {}",
                args.len()
            )));
        }
        for arg in args.iter().rev() {
            self.compile_expression(arg)?;
        }
        self.calls.push((self.instructions.len(), name.to_string()));
        self.emit(Instruction::with_operand(OpCode::Call, 0));
        Ok(())
    }

    fn emit(&mut self, instr: Instruction) {
        self.instructions.push(instr);
    }

    fn alloc_local(&mut self, name: &str) -> usize {
        let slot = self.next_local;
        self.locals.insert(name.to_string(), slot);
        self.next_local += 1;
        slot
    }

    fn resolve_local(&self, name: &str) -> Result<usize, CompileError> {
        self.locals
            .get(name)
            .copied()
            .ok_or_else(|| CompileError::UndefinedVariable(name.to_string()))
    }

    fn resolve_state_slot(&self, name: &str) -> Result<u64, CompileError> {
        self.state_slots
            .get(name)
            .copied()
            .ok_or_else(|| CompileError::UndefinedStateVar(name.to_string()))
    }
}

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

// ── Errors ─────────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error("undefined variable: {0}")]
    UndefinedVariable(String),

    #[error("undefined state variable: {0}")]
    UndefinedStateVar(String),

    #[error("invalid builtin call")]
    InvalidBuiltinCall,

    #[error("compilation error: {0}")]
    General(String),
}

// ── Public compile function ────────────────────────────────────────────────

/// Convenience function: compile ThunderScript source → bytecode.
pub fn compile_source(source: &str) -> Result<CompiledContract, String> {
    let mut lexer = crate::lexer::Lexer::new(source);
    let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
    let mut parser = crate::parser::Parser::new(tokens);
    let program = parser.parse().map_err(|e| e.to_string())?;
    let mut compiler = Compiler::new();
    compiler.compile(&program).map_err(|e| e.to_string())
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const SEEDS: [&str; 4] = [
        include_str!("../../../examples/token.ths"),
        include_str!("../../contracts/staking-pool/StakingPool.ths"),
        include_str!("../../contracts/genesis/genesiscontract.ths"),
        include_str!("../../thunder-sdk/example/Counter.ths"),
    ];

    /// A seed contract changed at random: bytes flipped, or whole tokens
    /// dropped, repeated or taken from another seed.
    fn mutated_source(rng: &mut thunder_vm::fuzzing::Rng) -> String {
        let seed = SEEDS[rng.below(SEEDS.len())];
        if rng.chance(2) {
            let mut bytes = seed.as_bytes().to_vec();
            rng.mutate(&mut bytes);
            return String::from_utf8_lossy(&bytes).into_owned();
        }
        let mut tokens: Vec<&str> = seed
            .split_inclusive(|c: char| !c.is_alphanumeric())
            .collect();
        for _ in 0..1 + rng.below(6) {
            let i = rng.below(tokens.len());
            match rng.below(3) {
                0 => {
                    tokens.remove(i);
                }
                1 => tokens.insert(i, tokens[i]),
                _ => {
                    let other: Vec<&str> = SEEDS[rng.below(SEEDS.len())]
                        .split_inclusive(|c: char| !c.is_alphanumeric())
                        .collect();
                    tokens.insert(i, other[rng.below(other.len())]);
                }
            }
            if tokens.is_empty() {
                break;
            }
        }
        tokens.concat()
    }

    /// Run `function` of `source` with nothing on the stack.
    fn run_function(source: &str, function: &str) -> Result<Option<Word>, String> {
        let compiled = compile_source(source)?;
        let ctx = thunder_vm::ExecutionContext {
            caller: [1; 32],
            contract_address: [2; 32],
            value: 0,
            timestamp: 1,
            block_height: 1,
        };
        let mut vm =
            thunder_vm::ThunderVm::new(compiled.instructions, ctx, 1_000_000, 1, BTreeMap::new());
        vm.set_pc(compiled.function_table[function]);
        let result = vm.execute().map_err(|e| e.to_string())?;
        if result.reverted {
            return Err("reverted".into());
        }
        Ok(result.return_value)
    }

    #[test]
    fn test_events_log_their_id_then_their_arguments() {
        let source = "contract T { fn t() { emit Transfer(7, 8, 100); emit Ping(); } }";
        let compiled = compile_source(source).unwrap();
        let ctx = thunder_vm::ExecutionContext {
            caller: [1; 32],
            contract_address: [2; 32],
            value: 0,
            timestamp: 1,
            block_height: 1,
        };
        let mut vm =
            thunder_vm::ThunderVm::new(compiled.instructions, ctx, 1_000_000, 1, BTreeMap::new());
        vm.set_pc(compiled.function_table["t"]);
        let logs = vm.execute().unwrap().logs;
        let topic = thunder_vm::abi::event_topic;
        assert_eq!(logs.len(), 2);
        assert_eq!(
            logs[0].topics,
            vec![topic("Transfer"), Word::from(7), Word::from(8)]
        );
        assert_eq!(logs[0].data, Word::from(100));
        assert_eq!(logs[1].topics, vec![topic("Ping")]);
        assert_eq!(logs[1].data, Word::ZERO);
        assert_ne!(topic("Transfer"), topic("Ping"));

        let too_many = format!(
            "contract T {{ fn t() {{ emit E({}); }} }}",
            ["1"; 17].join(", ")
        );
        assert!(compile_source(&too_many)
            .unwrap_err()
            .contains("at most 16"));
    }

    #[test]
    fn test_programs_compute_what_they_say() {
        let cases = [
            ("fn t() -> u256 { if (1 == 1) { return 1; } return 2; }", 1),
            ("fn t() -> u256 { if (1 == 2) { return 1; } return 2; }", 2),
            (
                "fn t() -> u256 { let x = 0; if (3 > 2) { x = 1; } else { x = 2; } return x; }",
                1,
            ),
            (
                "fn t() -> u256 { let x = 0; if (3 < 2) { x = 1; } else { x = 2; } return x; }",
                2,
            ),
            // Calls go to the function named, not the first one.
            (
                "fn a() -> u256 { return 99; } fn t() -> u256 { return h(); } \
                 fn h() -> u256 { return 7; }",
                7,
            ),
            // Arguments arrive in order.
            (
                "fn t() -> u256 { return sub2(9, 4); } \
                 fn sub2(a: u256, b: u256) -> u256 { return a - b; }",
                5,
            ),
            // A call to a function without a result, as a statement.
            (
                "state x: u256; fn t() -> u256 { setx(5); return self.x; } \
                 fn setx(v: u256) { self.x = v; }",
                5,
            ),
            // Recursion, and a branch inside it.
            (
                "fn t() -> u256 { return fact(5); } \
                 fn fact(n: u256) -> u256 { if (n == 0) { return 1; } return n * fact(n - 1); }",
                120,
            ),
            // A function of the contract hides the built-in of that name.
            (
                "fn t() -> u256 { return hash(3); } fn hash(x: u256) -> u256 { return x + 1; }",
                4,
            ),
            // Falling off the end of a function with a result gives 0.
            (
                "fn t() -> u256 { return 1 + f(); } fn f() -> u256 { let x = 1; }",
                1,
            ),
            (
                "fn t() -> u256 { let i = 0; let s = 0; \
                 while (i < 4) { i = i + 1; s = s + i; } return s; }",
                10,
            ),
        ];
        for (body, expected) in cases {
            let source = format!("contract C {{ {body} }}");
            assert_eq!(
                run_function(&source, "t"),
                Ok(Some(Word::from(expected))),
                "{body}"
            );
        }
    }

    #[test]
    fn test_bad_calls_do_not_compile() {
        let cases = [
            ("fn t() -> u256 { return nope(); }", "undefined function"),
            (
                "fn t() -> u256 { return f(1); } fn f(a: u256, b: u256) -> u256 { return a; }",
                "takes 2 arguments",
            ),
            (
                "fn t() -> u256 { return f(); } fn f() { let x = 1; }",
                "returns nothing",
            ),
            ("fn f() { } fn f() { }", "defined twice"),
        ];
        for (body, expected) in cases {
            let error = compile_source(&format!("contract C {{ {body} }}")).unwrap_err();
            assert!(error.contains(expected), "{body}: {error}");
        }
    }

    #[test]
    fn test_function_parameters_are_recorded() {
        let compiled = compile_source(
            "contract C { fn a() { } fn b(x: u256, y: u256) -> u256 { return x; } }",
        )
        .unwrap();
        assert_eq!(compiled.function_params["a"], 0);
        assert_eq!(compiled.function_params["b"], 2);
    }

    /// Changed sources never crash the compiler (the RPC compiles what
    /// clients send), compile the same way twice, and what compiles runs
    /// in the VM without crashing.
    #[test]
    fn fuzz_compiler_with_mutated_sources() {
        for seed in SEEDS {
            compile_source(seed).expect("seed contracts compile");
        }
        thunder_vm::fuzzing::run("compiler", 1_500, |rng| {
            let source = mutated_source(rng);
            let Ok(compiled) = compile_source(&source) else {
                return;
            };
            let again = compile_source(&source).unwrap();
            assert_eq!(
                format!("{:?}", compiled.instructions),
                format!("{:?}", again.instructions)
            );
            for &entry in compiled.function_table.values() {
                let ctx = thunder_vm::ExecutionContext {
                    caller: [1; 32],
                    contract_address: [2; 32],
                    value: rng.interesting_u64(),
                    timestamp: 1_700_000_000,
                    block_height: 5,
                };
                let mut vm = thunder_vm::ThunderVm::new(
                    compiled.instructions.clone(),
                    ctx,
                    1_000_000,
                    1,
                    Default::default(),
                );
                vm.set_pc(entry);
                let _ = vm.execute();
            }
        });
    }

    /// Run `function` of `source` and return what it leaves on the stack.
    fn call(source: &str, function: &str) -> Result<Option<Word>, String> {
        let compiled = compile_source(source)?;
        let ctx = thunder_vm::ExecutionContext {
            caller: [0xAB; 32],
            contract_address: [2; 32],
            value: 0,
            timestamp: 1_700_000_000,
            block_height: 5,
        };
        let mut vm = thunder_vm::ThunderVm::new(
            compiled.instructions,
            ctx,
            1_000_000,
            1,
            Default::default(),
        );
        vm.set_pc(compiled.function_table[function]);
        let result = vm.execute().map_err(|e| e.to_string())?;
        if result.reverted {
            return Err("reverted".into());
        }
        Ok(result.return_value)
    }

    #[test]
    fn test_literals_and_arithmetic_are_256_bit() {
        let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
        let src = format!(
            "contract C {{
                fn top() -> u256 {{ return {max}; }}
                fn hex() -> u256 {{ return 0xFFFF_FFFF_FFFF_FFFF_FFFF; }}
                fn big() -> u256 {{ return 340282366920938463463374607431768211456 * 2; }}
                fn wraps() -> u256 {{ return {max} + 1; }}
                fn below_zero() -> u256 {{ return 1 - 2; }}
                fn mm() -> u256 {{ return mulmod({max}, {max}, 7); }}
                fn am() -> u256 {{ return addmod({max}, 5, {max}); }}
                fn me() -> address {{ return caller(); }}
            }}"
        );
        assert_eq!(call(&src, "top").unwrap(), Some(Word::MAX));
        assert_eq!(
            call(&src, "hex").unwrap(),
            Some((Word::from(1u64) << 80) - Word::from(1u64))
        );
        assert_eq!(call(&src, "big").unwrap(), Some(Word::from(1u64) << 129));
        assert!(call(&src, "wraps").is_err(), "overflow must fail the call");
        assert!(
            call(&src, "below_zero").is_err(),
            "underflow must fail the call"
        );
        assert_eq!(call(&src, "mm").unwrap(), Some(Word::from(1u64)));
        assert_eq!(call(&src, "am").unwrap(), Some(Word::from(5u64)));
        assert_eq!(
            call(&src, "me").unwrap().map(thunder_vm::address_of),
            Some([0xAB; 32])
        );
    }

    #[test]
    fn test_number_literals_out_of_range_are_rejected() {
        let too_big =
            "115792089237316195423570985008687907853269984665640564039457584007913129639936";
        for literal in [
            too_big,
            "0x",
            "0x1_0000_0000_0000_0000_0000_0000_0000_0000_0000_0000_0000_0000_0000_0000_0000_0000",
        ] {
            let src = format!("contract C {{ fn f() -> u256 {{ return {literal}; }} }}");
            assert!(compile_source(&src).is_err(), "{literal} compiled");
        }
    }

    #[test]
    fn test_struct_fields_hold_words() {
        let src = "contract C {
            struct Pair { a: u256; b: u256; }
            fn second() -> u256 {
                let p = Pair { a: 7, b: 0xFFFF_FFFF_FFFF_FFFF_FFFF };
                return p.b;
            }
            fn first() -> u256 {
                let p = Pair { a: 7, b: 9 };
                return p.a;
            }
        }";
        assert_eq!(
            call(src, "second").unwrap(),
            Some((Word::from(1u64) << 80) - Word::from(1u64))
        );
        assert_eq!(call(src, "first").unwrap(), Some(Word::from(7u64)));
    }

    #[test]
    fn test_compile_empty_contract() {
        let src = "contract Empty { }";
        let compiled = compile_source(src).unwrap();
        assert_eq!(compiled.name, "Empty");
        // Should have at least a Halt instruction.
        assert!(!compiled.instructions.is_empty());
    }

    #[test]
    fn test_compile_simple_function() {
        let src = r#"
contract Math {
    fn add(a: u64, b: u64) -> u64 {
        return a + b;
    }
}
        "#;
        let compiled = compile_source(src).unwrap();
        assert!(compiled.function_table.contains_key("add"));
        // The instructions should contain Push, LoadLocal, Add, Return, etc.
        assert!(compiled.instructions.len() > 3);
    }

    #[test]
    fn test_compile_state_access() {
        let src = r#"
contract Counter {
    state count: u64;

    fn increment() {
        self.count = self.count + 1;
    }
}
        "#;
        let compiled = compile_source(src).unwrap();
        assert!(compiled.state_slots.contains_key("count"));
        let has_sstore = compiled
            .instructions
            .iter()
            .any(|i| i.opcode == OpCode::SStore);
        assert!(has_sstore, "should contain SStore for self.count = ...");
    }

    #[test]
    fn test_compile_if_else() {
        let src = r#"
contract C {
    fn check(x: u64) -> u64 {
        if (x > 10) {
            return 1;
        } else {
            return 0;
        }
    }
}
        "#;
        let compiled = compile_source(src).unwrap();
        let has_jump = compiled
            .instructions
            .iter()
            .any(|i| matches!(i.opcode, OpCode::Jump | OpCode::JumpIf));
        assert!(has_jump, "should contain jump instructions for if/else");
    }

    #[test]
    fn test_compile_while_loop() {
        let src = r#"
contract C {
    fn count_to(n: u64) -> u64 {
        let i = 0;
        while (i < n) {
            i = i + 1;
        }
        return i;
    }
}
        "#;
        let compiled = compile_source(src).unwrap();
        let jumps: Vec<_> = compiled
            .instructions
            .iter()
            .filter(|i| matches!(i.opcode, OpCode::Jump | OpCode::JumpIf))
            .collect();
        assert!(jumps.len() >= 2, "while loop needs at least 2 jumps");
    }

    #[test]
    fn test_compile_require() {
        let src = r#"
contract C {
    fn safe(x: u64) {
        require(x > 0, "must be positive");
    }
}
        "#;
        let compiled = compile_source(src).unwrap();
        let has_require = compiled
            .instructions
            .iter()
            .any(|i| i.opcode == OpCode::Require);
        assert!(has_require);
    }

    #[test]
    fn test_compile_emit() {
        let src = r#"
contract C {
    fn fire() {
        emit Transfer(1, 2, 100);
    }
}
        "#;
        let compiled = compile_source(src).unwrap();
        let has_log = compiled
            .instructions
            .iter()
            .any(|i| i.opcode == OpCode::Log);
        assert!(has_log);
    }

    #[test]
    fn test_compile_builtin_caller() {
        let src = r#"
contract C {
    fn who() -> u64 {
        return caller();
    }
}
        "#;
        let compiled = compile_source(src).unwrap();
        let has_caller = compiled
            .instructions
            .iter()
            .any(|i| i.opcode == OpCode::Caller);
        assert!(has_caller);
    }
}
