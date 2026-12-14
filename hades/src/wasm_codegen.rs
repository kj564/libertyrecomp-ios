// WASM Codegen — Generate WASM module from decoded ARM64 instructions
//
// Uses wasm-encoder to programmatically build a WASM module.
// ARM64 instructions → WASM instructions (static path).
// Unknown instructions → fallback to interpreter (host bridge).
// Syscalls/external calls → host bridge callbacks.

use wasm_encoder::*;
use crate::arm64_decoder::{DecodedInstruction, InstructionCategory};
use crate::abi::AbiGlobals;

pub struct WasmCodegen {
    module: Module,
    // Register-file layout descriptor; global indices are currently
    // hardcoded in the translators, this keeps the mapping in one place.
    #[allow(dead_code)]
    abi: AbiGlobals,
    /// Memory size in pages (64KB each)
    memory_pages: u32,
}

impl WasmCodegen {
    pub fn new(memory_pages: u32) -> Self {
        Self {
            module: Module::new(),
            abi: AbiGlobals::new(),
            memory_pages,
        }
    }

    /// Build the complete WASM module
    pub fn build(mut self, instructions: &[DecodedInstruction], base_vaddr: u64) -> Vec<u8> {
        // 1. Type section — function signatures
        self.add_type_section();

        // 2. Import section — host bridge functions
        self.add_import_section();

        // 3. Function section — declare functions
        self.add_function_section();

        // 4. Memory section — linear memory
        self.add_memory_section();

        // 5. Global section — register file (X0-X30, SP, PC, NZCV)
        self.add_global_section();

        // 6. Export section — memory + main function
        self.add_export_section();

        // 7. Code section — translated instructions
        self.add_code_section(instructions, base_vaddr);

        // 8. Data section — initial memory layout (Mach-O segments)
        self.add_data_section();

        self.module.finish()
    }

    fn add_type_section(&mut self) {
        let mut types = TypeSection::new();

        // Type 0: main() -> void (entry point)
        types.ty().function([], []);

        // Type 1: host_bridge_call(id: i32, arg0: i64, arg1: i64) -> i64
        types.ty().function(
            [ValType::I32, ValType::I64, ValType::I64],
            [ValType::I64],
        );

        // Type 2: host_mem_read(addr: i32, len: i32) -> i64
        types.ty().function(
            [ValType::I32, ValType::I32],
            [ValType::I64],
        );

        // Type 3: host_mem_write(addr: i32, val: i64, len: i32) -> void
        types.ty().function(
            [ValType::I32, ValType::I64, ValType::I32],
            [],
        );

        // Type 4: host_syscall(nr: i32, args: i64) -> i64
        types.ty().function(
            [ValType::I32, ValType::I64],
            [ValType::I64],
        );

        self.module.section(&types);
    }

    fn add_import_section(&mut self) {
        let mut imports = ImportSection::new();

        // Host bridge: call external function (objc_msgSend, etc.)
        imports.import(
            "hades",
            "host_call",
            EntityType::Function(1), // Type index 1
        );

        // Host bridge: memory read
        imports.import(
            "hades",
            "host_mem_read",
            EntityType::Function(2),
        );

        // Host bridge: memory write
        imports.import(
            "hades",
            "host_mem_write",
            EntityType::Function(3),
        );

        // Host bridge: syscall
        imports.import(
            "hades",
            "host_syscall",
            EntityType::Function(4),
        );

        self.module.section(&imports);
    }

    fn add_function_section(&mut self) {
        let mut functions = FunctionSection::new();

        // Function 0: hades_main (entry point)
        functions.function(0); // Type 0: () -> void

        self.module.section(&functions);
    }

    fn add_memory_section(&mut self) {
        let mut memories = MemorySection::new();
        // Linear memory: initial pages, max pages (4GB = 65536 pages)
        memories.memory(MemoryType {
            minimum: self.memory_pages as u64,
            maximum: Some(65536),
            memory64: false,
            shared: false,
            page_size_log2: None,
        });
        self.module.section(&memories);
    }

    fn add_global_section(&mut self) {
        let mut globals = GlobalSection::new();

        // X0-X30 (31 registers, mutable i64)
        for _ in 0..31 {
            globals.global(
                GlobalType { val_type: ValType::I64, mutable: true, shared: false },
                &ConstExpr::i64_const(0),
            );
        }

        // SP (stack pointer, mutable i64)
        globals.global(
            GlobalType { val_type: ValType::I64, mutable: true, shared: false },
            &ConstExpr::i64_const(0),
        );

        // PC (program counter, mutable i64)
        globals.global(
            GlobalType { val_type: ValType::I64, mutable: true, shared: false },
            &ConstExpr::i64_const(0),
        );

        // NZCV (condition flags, mutable i32)
        globals.global(
            GlobalType { val_type: ValType::I32, mutable: true, shared: false },
            &ConstExpr::i32_const(0),
        );

        self.module.section(&globals);
    }

    fn add_export_section(&mut self) {
        let mut exports = ExportSection::new();

        // Export memory
        exports.export("memory", ExportKind::Memory, 0);

        // Export main function
        exports.export("hades_main", ExportKind::Func, 4); // 4 imports + 0 local = index 4

        self.module.section(&exports);
    }

    fn add_code_section(&mut self, instructions: &[DecodedInstruction], base_vaddr: u64) {
        let mut code = CodeSection::new();

        // hades_main function body
        let mut func = Function::new([]);

        // Initialize SP to top of memory
        let mem_size = (self.memory_pages as i64) * 64 * 1024;
        func.instruction(&Instruction::I64Const(mem_size));
        func.instruction(&Instruction::GlobalSet(31)); // SP = top of memory

        // Initialize PC to entry point
        func.instruction(&Instruction::I64Const(base_vaddr as i64));
        func.instruction(&Instruction::GlobalSet(32)); // PC = entry

        // Main execution loop (state machine for control flow)
        // This is the Relooper/Stackifier approach mentioned in the strategy
        func.instruction(&Instruction::Block(BlockType::Empty));

        // Translate each instruction
        for insn in instructions {
            self.translate_instruction(&mut func, insn, base_vaddr);
        }

        func.instruction(&Instruction::End); // End block
        func.instruction(&Instruction::End); // End function

        code.function(&func);
        self.module.section(&code);
    }

    fn translate_instruction(&self, func: &mut Function, insn: &DecodedInstruction, base_vaddr: u64) {
        match insn.category {
            InstructionCategory::Nop => {
                // NOP = WASM nop
                func.instruction(&Instruction::Nop);
            }

            InstructionCategory::Move => {
                // MOV Xd, Xn → global.get Xn; global.set Xd
                if let (Some(dst), Some(src)) = (insn.operands.get(0).and_then(|o| o.reg), insn.operands.get(1).and_then(|o| o.reg)) {
                    func.instruction(&Instruction::GlobalGet(src as u32));
                    func.instruction(&Instruction::GlobalSet(dst as u32));
                }
                // MOV Xd, #imm → i64.const imm; global.set Xd
                else if let (Some(dst), Some(imm)) = (insn.operands.get(0).and_then(|o| o.reg), insn.operands.get(1).and_then(|o| o.imm)) {
                    func.instruction(&Instruction::I64Const(imm));
                    func.instruction(&Instruction::GlobalSet(dst as u32));
                }
            }

            InstructionCategory::Arithmetic => {
                self.translate_arithmetic(func, insn);
            }

            InstructionCategory::Logical => {
                self.translate_logical(func, insn);
            }

            InstructionCategory::LoadStore => {
                self.translate_load_store(func, insn, base_vaddr);
            }

            InstructionCategory::Branch => {
                // Branches need structured control flow.
                // For Phase 1: use state machine (set PC, loop back)
                self.translate_branch(func, insn, base_vaddr);
            }

            InstructionCategory::Compare => {
                self.translate_compare(func, insn);
            }

            InstructionCategory::Shift => {
                self.translate_shift(func, insn);
            }

            InstructionCategory::Syscall => {
                // SVC #0 → call host_syscall
                let svc_num = insn.operands.get(0).and_then(|o| o.imm).unwrap_or(0);
                func.instruction(&Instruction::I32Const(svc_num as i32));
                func.instruction(&Instruction::I64Const(0)); // args placeholder
                func.instruction(&Instruction::Call(3)); // host_syscall import (index 3)
            }

            InstructionCategory::ExternalCall => {
                // External call → host_call
                func.instruction(&Instruction::I32Const(0)); // function ID placeholder
                func.instruction(&Instruction::I64Const(0));
                func.instruction(&Instruction::I64Const(0));
                func.instruction(&Instruction::Call(0)); // host_call import (index 0)
            }

            InstructionCategory::Unknown => {
                // Unknown instruction → call host interpreter fallback
                func.instruction(&Instruction::I32Const(insn.raw as i32));
                func.instruction(&Instruction::I64Const(insn.addr as i64));
                func.instruction(&Instruction::Call(0)); // host_call (fallback)
            }

            _ => {
                // Other categories: mark as TODO
                func.instruction(&Instruction::Nop);
            }
        }

        // Update PC
        func.instruction(&Instruction::I64Const((insn.addr + 4) as i64));
        func.instruction(&Instruction::GlobalSet(32)); // PC += 4
    }

    fn translate_arithmetic(&self, func: &mut Function, insn: &DecodedInstruction) {
        let dst = insn.operands.get(0).and_then(|o| o.reg);
        let src1 = insn.operands.get(1).and_then(|o| o.reg);
        let src2_reg = insn.operands.get(2).and_then(|o| o.reg);
        let src2_imm = insn.operands.get(2).and_then(|o| o.imm);

        if dst.is_none() || src1.is_none() { return; }

        // Load src1
        func.instruction(&Instruction::GlobalGet(src1.unwrap() as u32));

        // Load src2
        if let Some(reg) = src2_reg {
            func.instruction(&Instruction::GlobalGet(reg as u32));
        } else if let Some(imm) = src2_imm {
            func.instruction(&Instruction::I64Const(imm));
        } else {
            return;
        }

        // Operation
        match insn.mnemonic.as_str() {
            "add" | "adds" => func.instruction(&Instruction::I64Add),
            "sub" | "subs" => func.instruction(&Instruction::I64Sub),
            "mul" => func.instruction(&Instruction::I64Mul),
            "sdiv" => func.instruction(&Instruction::I64DivS),
            "udiv" => func.instruction(&Instruction::I64DivU),
            _ => func.instruction(&Instruction::Nop),
        };

        // Store result
        func.instruction(&Instruction::GlobalSet(dst.unwrap() as u32));
    }

    fn translate_logical(&self, func: &mut Function, insn: &DecodedInstruction) {
        let dst = insn.operands.get(0).and_then(|o| o.reg);
        let src1 = insn.operands.get(1).and_then(|o| o.reg);
        let src2_reg = insn.operands.get(2).and_then(|o| o.reg);
        let src2_imm = insn.operands.get(2).and_then(|o| o.imm);

        if dst.is_none() || src1.is_none() { return; }

        func.instruction(&Instruction::GlobalGet(src1.unwrap() as u32));

        if let Some(reg) = src2_reg {
            func.instruction(&Instruction::GlobalGet(reg as u32));
        } else if let Some(imm) = src2_imm {
            func.instruction(&Instruction::I64Const(imm));
        } else { return; }

        match insn.mnemonic.as_str() {
            "and" | "ands" => func.instruction(&Instruction::I64And),
            "orr" => func.instruction(&Instruction::I64Or),
            "eor" => func.instruction(&Instruction::I64Xor),
            _ => func.instruction(&Instruction::Nop),
        };

        func.instruction(&Instruction::GlobalSet(dst.unwrap() as u32));
    }

    fn translate_load_store(&self, func: &mut Function, insn: &DecodedInstruction, base_vaddr: u64) {
        let data_reg = insn.operands.get(0).and_then(|o| o.reg);
        let addr_reg = insn.operands.get(1).and_then(|o| o.mem_base);
        let offset = insn.operands.get(1).and_then(|o| o.mem_offset).unwrap_or(0);

        if data_reg.is_none() || addr_reg.is_none() { return; }

        // Calculate WASM memory address: (reg_value - base_vaddr + offset)
        func.instruction(&Instruction::GlobalGet(addr_reg.unwrap() as u32));
        func.instruction(&Instruction::I64Const(base_vaddr as i64));
        func.instruction(&Instruction::I64Sub);
        func.instruction(&Instruction::I64Const(offset));
        func.instruction(&Instruction::I64Add);
        func.instruction(&Instruction::I32WrapI64);

        match insn.mnemonic.as_str() {
            "ldr" => {
                func.instruction(&Instruction::I64Load(MemArg { offset: 0, align: 3, memory_index: 0 }));
                func.instruction(&Instruction::GlobalSet(data_reg.unwrap() as u32));
            }
            "str" => {
                func.instruction(&Instruction::GlobalGet(data_reg.unwrap() as u32));
                func.instruction(&Instruction::I64Store(MemArg { offset: 0, align: 3, memory_index: 0 }));
            }
            "ldrb" => {
                func.instruction(&Instruction::I32Load8U(MemArg { offset: 0, align: 0, memory_index: 0 }));
                func.instruction(&Instruction::I64ExtendI32U);
                func.instruction(&Instruction::GlobalSet(data_reg.unwrap() as u32));
            }
            "strb" => {
                func.instruction(&Instruction::GlobalGet(data_reg.unwrap() as u32));
                func.instruction(&Instruction::I32WrapI64);
                func.instruction(&Instruction::I32Store8(MemArg { offset: 0, align: 0, memory_index: 0 }));
            }
            _ => { func.instruction(&Instruction::Nop); }
        }
    }

    fn translate_branch(&self, func: &mut Function, insn: &DecodedInstruction, _base_vaddr: u64) {
        // Phase 1: state machine approach
        // Set PC to target, the main loop will pick up from there
        match insn.mnemonic.as_str() {
            "ret" => {
                // Return: set PC to LR (X30)
                func.instruction(&Instruction::GlobalGet(30)); // X30 = LR
                func.instruction(&Instruction::GlobalSet(32)); // PC = LR
            }
            "b" | "bl" => {
                // Unconditional branch: set PC to target
                if let Some(target) = insn.operands.get(0).and_then(|o| o.imm) {
                    func.instruction(&Instruction::I64Const(target));
                    func.instruction(&Instruction::GlobalSet(32)); // PC = target
                }
            }
            _ => {
                // Conditional branch: check NZCV, set PC
                // For Phase 1: skip condition check, just advance PC
                func.instruction(&Instruction::Nop);
            }
        }
    }

    fn translate_compare(&self, func: &mut Function, insn: &DecodedInstruction) {
        let src1 = insn.operands.get(0).and_then(|o| o.reg);
        let src2_reg = insn.operands.get(1).and_then(|o| o.reg);
        let src2_imm = insn.operands.get(1).and_then(|o| o.imm);

        if src1.is_none() { return; }

        func.instruction(&Instruction::GlobalGet(src1.unwrap() as u32));

        if let Some(reg) = src2_reg {
            func.instruction(&Instruction::GlobalGet(reg as u32));
        } else if let Some(imm) = src2_imm {
            func.instruction(&Instruction::I64Const(imm));
        } else { return; }

        match insn.mnemonic.as_str() {
            "cmp" => {
                // CMP Xn, Xm = SUBS XZR, Xn, Xm (sets flags)
                func.instruction(&Instruction::I64Sub);
                // Update NZCV (simplified: just store result as i32)
                func.instruction(&Instruction::I32WrapI64);
                func.instruction(&Instruction::GlobalSet(33)); // NZCV
            }
            "tst" => {
                func.instruction(&Instruction::I64And);
                func.instruction(&Instruction::I32WrapI64);
                func.instruction(&Instruction::GlobalSet(33));
            }
            _ => { func.instruction(&Instruction::Nop); }
        }
    }

    fn translate_shift(&self, func: &mut Function, insn: &DecodedInstruction) {
        let dst = insn.operands.get(0).and_then(|o| o.reg);
        let src = insn.operands.get(1).and_then(|o| o.reg);
        let shift_reg = insn.operands.get(2).and_then(|o| o.reg);
        let shift_imm = insn.operands.get(2).and_then(|o| o.imm);

        if dst.is_none() || src.is_none() { return; }

        func.instruction(&Instruction::GlobalGet(src.unwrap() as u32));

        if let Some(reg) = shift_reg {
            func.instruction(&Instruction::GlobalGet(reg as u32));
            func.instruction(&Instruction::I32WrapI64);
        } else if let Some(imm) = shift_imm {
            func.instruction(&Instruction::I32Const(imm as i32));
        } else { return; }

        match insn.mnemonic.as_str() {
            "lsl" => func.instruction(&Instruction::I64Shl),
            "lsr" => func.instruction(&Instruction::I64ShrU),
            "asr" => func.instruction(&Instruction::I64ShrS),
            _ => func.instruction(&Instruction::Nop),
        };

        func.instruction(&Instruction::GlobalSet(dst.unwrap() as u32));
    }

    fn add_data_section(&mut self) {
        let data = DataSection::new();

        // Data segment 0: initialize memory with Mach-O segments
        // For Phase 1: empty data section
        // Real implementation: copy __TEXT and __DATA sections from Mach-O

        self.module.section(&data);
    }
}
