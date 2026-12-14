// WASM Codegen — Generate WASM module from decoded ARM64 instructions
//
// Uses wasm-encoder to programmatically build a WASM module.
// ARM64 instructions → WASM instructions (static path).
// Unknown/system/atomic instructions → host bridge fallback call.
// Syscalls/external calls → host bridge callbacks.
//
// Important limitation: this is still a Phase-1 sequential translator. It
// maintains architectural state (registers/SP/PC/NZCV) and emits valid WASM,
// but it does not yet build a structured control-flow graph/looper, so a
// taken branch updates PC without redirecting the sequential WASM stream.
// That limitation is explicit here rather than hidden behind invalid code.

use crate::abi::AbiGlobals;
use crate::arm64_decoder::{DecodedInstruction, InstructionCategory, OperandInfo, ShiftKind};
use crate::macho_loader::MappedSegment;
use wasm_encoder::*;

const GLOBAL_SP: u32 = 31;
const GLOBAL_PC: u32 = 32;
const GLOBAL_NZCV: u32 = 33;
const PAGE_SIZE: u64 = 64 * 1024;
const STACK_PAGES: u64 = 16;

// Scratch locals in hades_main. Locals 0..6 are i64, 6..8 are i32.
const LOCAL_A: u32 = 0;
const LOCAL_B: u32 = 1;
const LOCAL_RESULT: u32 = 2;
const LOCAL_TMP: u32 = 3;
const LOCAL_ADDR: u32 = 4;
const LOCAL_WRITEBACK: u32 = 5;

pub struct WasmCodegen {
    module: Module,
    // Register-file layout descriptor; global indices are currently
    // hardcoded in the translators, this keeps the mapping in one place.
    #[allow(dead_code)]
    abi: AbiGlobals,
    /// Requested minimum memory size in pages (64KB each).
    memory_pages: u32,
    effective_memory_pages: u32,
    base_vaddr: u64,
    entry_point: u64,
    mapped_segments: Vec<MappedSegment>,
}

impl WasmCodegen {
    pub fn new(memory_pages: u32) -> Self {
        Self {
            module: Module::new(),
            abi: AbiGlobals::new(),
            memory_pages: memory_pages.max(1),
            effective_memory_pages: memory_pages.max(1),
            base_vaddr: 0,
            entry_point: 0,
            mapped_segments: Vec::new(),
        }
    }

    /// Build a module without an initial Mach-O image. Kept for callers that
    /// only have decoded instructions.
    pub fn build(self, instructions: &[DecodedInstruction], base_vaddr: u64) -> Vec<u8> {
        self.build_with_image(instructions, base_vaddr, base_vaddr, &[])
    }

    /// Build the complete WASM module, initializing linear memory from the
    /// Mach-O segments and PC from the real entry point.
    pub fn build_with_image(
        mut self,
        instructions: &[DecodedInstruction],
        base_vaddr: u64,
        entry_point: u64,
        mapped_segments: &[MappedSegment],
    ) -> Vec<u8> {
        self.base_vaddr = base_vaddr;
        self.entry_point = entry_point;
        self.mapped_segments = mapped_segments.to_vec();
        self.effective_memory_pages = self.required_memory_pages();

        self.add_type_section();
        self.add_import_section();
        self.add_function_section();
        self.add_memory_section();
        self.add_global_section();
        self.add_export_section();
        self.add_code_section(instructions);
        self.add_data_section();

        self.module.finish()
    }

    fn required_memory_pages(&self) -> u32 {
        let mapped_end = self
            .mapped_segments
            .iter()
            .filter_map(|segment| {
                let offset = segment.vaddr.checked_sub(self.base_vaddr)?;
                offset.checked_add(segment.bytes.len() as u64)
            })
            .max()
            .unwrap_or(0);
        let data_pages = mapped_end.div_ceil(PAGE_SIZE);
        let required = data_pages.saturating_add(STACK_PAGES);
        (self.memory_pages as u64)
            .max(required)
            .min(65_536) as u32
    }

    fn add_type_section(&mut self) {
        let mut types = TypeSection::new();

        // Type 0: main() -> void (entry point)
        types.ty().function([], []);

        // Type 1: host_bridge_call(id: i32, arg0: i64, arg1: i64) -> i64
        types.ty().function([ValType::I32, ValType::I64, ValType::I64], [ValType::I64]);

        // Type 2: host_mem_read(addr: i32, len: i32) -> i64
        types.ty().function([ValType::I32, ValType::I32], [ValType::I64]);

        // Type 3: host_mem_write(addr: i32, val: i64, len: i32) -> void
        types.ty().function([ValType::I32, ValType::I64, ValType::I32], []);

        // Type 4: host_syscall(nr: i32, args: i64) -> i64
        types.ty().function([ValType::I32, ValType::I64], [ValType::I64]);

        self.module.section(&types);
    }

    fn add_import_section(&mut self) {
        let mut imports = ImportSection::new();

        imports.import("hades", "host_call", EntityType::Function(1));
        imports.import("hades", "host_mem_read", EntityType::Function(2));
        imports.import("hades", "host_mem_write", EntityType::Function(3));
        imports.import("hades", "host_syscall", EntityType::Function(4));

        self.module.section(&imports);
    }

    fn add_function_section(&mut self) {
        let mut functions = FunctionSection::new();
        functions.function(0); // Type 0: () -> void
        self.module.section(&functions);
    }

    fn add_memory_section(&mut self) {
        let mut memories = MemorySection::new();
        memories.memory(MemoryType {
            minimum: self.effective_memory_pages as u64,
            maximum: Some(65_536),
            memory64: false,
            shared: false,
            page_size_log2: None,
        });
        self.module.section(&memories);
    }

    fn add_global_section(&mut self) {
        let mut globals = GlobalSection::new();

        // X0-X30, SP, PC (mutable i64), then NZCV (mutable i32).
        for _ in 0..33 {
            globals.global(
                GlobalType {
                    val_type: ValType::I64,
                    mutable: true,
                    shared: false,
                },
                &ConstExpr::i64_const(0),
            );
        }
        globals.global(
            GlobalType {
                val_type: ValType::I32,
                mutable: true,
                shared: false,
            },
            &ConstExpr::i32_const(0),
        );

        self.module.section(&globals);
    }

    fn add_export_section(&mut self) {
        let mut exports = ExportSection::new();
        exports.export("memory", ExportKind::Memory, 0);
        // 4 imports precede the one local function.
        exports.export("hades_main", ExportKind::Func, 4);
        self.module.section(&exports);
    }

    fn add_code_section(&mut self, instructions: &[DecodedInstruction]) {
        let mut code = CodeSection::new();
        let mut func = Function::new([(6, ValType::I64), (2, ValType::I32)]);

        // Register values are Mach-O virtual addresses. Linear memory is
        // mapped at vaddr-base_vaddr, so SP starts at the virtual address
        // corresponding to the top of linear memory.
        let stack_top = self
            .base_vaddr
            .wrapping_add(self.effective_memory_pages as u64 * PAGE_SIZE);
        func.instruction(&Instruction::I64Const(stack_top as i64));
        func.instruction(&Instruction::GlobalSet(GLOBAL_SP));
        func.instruction(&Instruction::I64Const(self.entry_point as i64));
        func.instruction(&Instruction::GlobalSet(GLOBAL_PC));

        func.instruction(&Instruction::Block(BlockType::Empty));
        for insn in instructions {
            self.translate_instruction(&mut func, insn);
        }
        func.instruction(&Instruction::End); // block
        func.instruction(&Instruction::End); // function

        code.function(&func);
        self.module.section(&code);
    }

    fn add_data_section(&mut self) {
        let mut data = DataSection::new();
        let memory_bytes = self.effective_memory_pages as u64 * PAGE_SIZE;
        for segment in &self.mapped_segments {
            let Some(offset) = segment.vaddr.checked_sub(self.base_vaddr) else {
                continue;
            };
            let Some(end) = offset.checked_add(segment.bytes.len() as u64) else {
                continue;
            };
            if segment.bytes.is_empty() || end > memory_bytes || offset > u32::MAX as u64 {
                continue;
            }
            data.active(
                0,
                &ConstExpr::i32_const(offset as u32 as i32),
                segment.bytes.iter().copied(),
            );
        }
        self.module.section(&data);
    }

    fn translate_instruction(&self, func: &mut Function, insn: &DecodedInstruction) {
        match insn.category {
            InstructionCategory::Nop => {
                func.instruction(&Instruction::Nop);
            }
            InstructionCategory::Move => self.translate_move(func, insn),
            InstructionCategory::Arithmetic => self.translate_arithmetic(func, insn),
            InstructionCategory::Logical => self.translate_logical(func, insn),
            InstructionCategory::LoadStore => self.translate_load_store(func, insn),
            InstructionCategory::Branch => self.translate_branch(func, insn),
            InstructionCategory::Compare => self.translate_compare(func, insn),
            InstructionCategory::Shift => self.translate_shift(func, insn),
            InstructionCategory::Syscall => {
                let svc_num = insn.operands.first().and_then(|op| op.imm).unwrap_or(0);
                func.instruction(&Instruction::I32Const(svc_num as i32));
                func.instruction(&Instruction::I64Const(0));
                func.instruction(&Instruction::Call(3)); // host_syscall
                func.instruction(&Instruction::Drop);
            }
            InstructionCategory::ExternalCall
            | InstructionCategory::Unknown
            | InstructionCategory::Atomic
            | InstructionCategory::System
            | InstructionCategory::Extend
            | InstructionCategory::Convert => {
                self.emit_host_fallback(func, insn);
            }
        }

        // Branch translators set PC themselves (target or fallthrough).
        // Overwriting it here would erase every branch.
        if insn.category != InstructionCategory::Branch {
            func.instruction(&Instruction::I64Const(insn.addr.wrapping_add(4) as i64));
            func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
        }
    }

    fn emit_host_fallback(&self, func: &mut Function, insn: &DecodedInstruction) {
        // host_call(id: i32, arg0: i64, arg1: i64) -> i64. The result is
        // dropped to keep the WASM operand stack balanced.
        func.instruction(&Instruction::I32Const(insn.raw as i32));
        func.instruction(&Instruction::I64Const(insn.addr as i64));
        func.instruction(&Instruction::I64Const(0));
        func.instruction(&Instruction::Call(0));
        func.instruction(&Instruction::Drop);
    }

    fn translate_move(&self, func: &mut Function, insn: &DecodedInstruction) {
        let Some(dst) = insn.operands.first() else {
            return;
        };
        match insn.mnemonic.as_str() {
            "csel" | "csinc" | "csinv" | "csneg" => {
                let (Some(src_true), Some(src_false)) =
                    (insn.operands.get(1), insn.operands.get(2))
                else {
                    return;
                };
                push_operand_value(func, src_true);
                push_operand_value(func, src_false);
                match insn.mnemonic.as_str() {
                    "csinc" => {
                        func.instruction(&Instruction::I64Const(1));
                        func.instruction(&Instruction::I64Add);
                    }
                    "csinv" => {
                        func.instruction(&Instruction::I64Const(-1));
                        func.instruction(&Instruction::I64Xor);
                    }
                    "csneg" => {
                        func.instruction(&Instruction::I64Const(0));
                        func.instruction(&Instruction::I64Sub);
                    }
                    _ => {}
                }
                mask_width(func, insn.width);
                push_condition(func, insn.condition.unwrap_or(14));
                func.instruction(&Instruction::TypedSelect(ValType::I64));
                set_register_operand(func, dst);
            }
            "movk" => {
                let Some(imm) = insn.operands.get(1) else {
                    return;
                };
                let shift = imm.shift_amount;
                let field_mask = 0xffffu64 << shift;
                get_register_operand(func, dst);
                func.instruction(&Instruction::I64Const(!field_mask as i64));
                func.instruction(&Instruction::I64And);
                func.instruction(&Instruction::I64Const(
                    ((imm.imm.unwrap_or(0) as u64 & 0xffff) << shift) as i64,
                ));
                func.instruction(&Instruction::I64Or);
                set_register_operand(func, dst);
            }
            _ => {
                let Some(src) = insn.operands.get(1) else {
                    return;
                };
                push_operand_value(func, src);
                set_register_operand(func, dst);
            }
        }
    }

    fn translate_arithmetic(&self, func: &mut Function, insn: &DecodedInstruction) {
        match insn.mnemonic.as_str() {
            "add" | "adds" | "sub" | "subs" => {
                let (Some(dst), Some(a), Some(b)) = (
                    insn.operands.first(),
                    insn.operands.get(1),
                    insn.operands.get(2),
                ) else {
                    return;
                };
                let op = if insn.mnemonic.starts_with("sub") {
                    BinaryOp::Sub
                } else {
                    BinaryOp::Add
                };
                emit_binary(func, Some(dst), a, b, op, insn.width, insn.sets_flags);
            }
            "adc" | "adcs" | "sbc" | "sbcs" => {
                let (Some(dst), Some(a), Some(b)) = (
                    insn.operands.first(),
                    insn.operands.get(1),
                    insn.operands.get(2),
                ) else {
                    return;
                };
                emit_add_carry(
                    func,
                    dst,
                    a,
                    b,
                    insn.mnemonic.starts_with("sbc"),
                    insn.width,
                    insn.sets_flags,
                );
            }
            "ngc" => {
                let (Some(dst), Some(src)) = (insn.operands.first(), insn.operands.get(1)) else {
                    return;
                };
                let zero = OperandInfo::register(31, insn.width);
                emit_add_carry(func, dst, &zero, src, true, insn.width, true);
            }
            "neg" => {
                let (Some(dst), Some(src)) = (insn.operands.first(), insn.operands.get(1)) else {
                    return;
                };
                func.instruction(&Instruction::I64Const(0));
                push_operand_value(func, src);
                func.instruction(&Instruction::I64Sub);
                set_register_operand(func, dst);
            }
            "mul" | "mneg" | "madd" | "msub" | "smull" | "smnegl" | "smaddl" | "smsubl"
            | "umull" | "umnegl" | "umaddl" | "umsubl" => {
                let (Some(dst), Some(a), Some(b), Some(acc)) = (
                    insn.operands.first(),
                    insn.operands.get(1),
                    insn.operands.get(2),
                    insn.operands.get(3),
                ) else {
                    return;
                };
                let signed_long = insn.mnemonic.starts_with('s');
                let long = insn.mnemonic.ends_with('l');
                push_multiply_operand(func, a, signed_long && long);
                push_multiply_operand(func, b, signed_long && long);
                func.instruction(&Instruction::I64Mul);
                func.instruction(&Instruction::LocalSet(LOCAL_RESULT));
                get_register_operand(func, acc);
                func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
                if insn.mnemonic.contains("neg") || insn.mnemonic.contains("sub") {
                    func.instruction(&Instruction::I64Sub);
                } else {
                    func.instruction(&Instruction::I64Add);
                }
                set_register_operand(func, dst);
            }
            "udiv" | "sdiv" => {
                let (Some(dst), Some(a), Some(b)) = (
                    insn.operands.first(),
                    insn.operands.get(1),
                    insn.operands.get(2),
                ) else {
                    return;
                };
                push_operand_value(func, a);
                if insn.mnemonic == "sdiv" {
                    sign_extend_stack(func, insn.width);
                }
                func.instruction(&Instruction::LocalSet(LOCAL_A));
                push_operand_value(func, b);
                if insn.mnemonic == "sdiv" {
                    sign_extend_stack(func, insn.width);
                }
                func.instruction(&Instruction::LocalSet(LOCAL_B));
                // ARM division by zero returns zero; WASM traps.
                func.instruction(&Instruction::LocalGet(LOCAL_B));
                func.instruction(&Instruction::I64Eqz);
                func.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
                func.instruction(&Instruction::I64Const(0));
                func.instruction(&Instruction::Else);
                func.instruction(&Instruction::LocalGet(LOCAL_A));
                func.instruction(&Instruction::LocalGet(LOCAL_B));
                if insn.mnemonic == "sdiv" {
                    func.instruction(&Instruction::I64DivS);
                } else {
                    func.instruction(&Instruction::I64DivU);
                }
                func.instruction(&Instruction::End);
                set_register_operand(func, dst);
            }
            "clz" => {
                let (Some(dst), Some(src)) = (insn.operands.first(), insn.operands.get(1)) else {
                    return;
                };
                push_operand_value(func, src);
                func.instruction(&Instruction::I64Clz);
                if insn.width == 32 {
                    func.instruction(&Instruction::I64Const(32));
                    func.instruction(&Instruction::I64Sub);
                }
                set_register_operand(func, dst);
            }
            _ => self.emit_host_fallback(func, insn),
        }
    }

    fn translate_logical(&self, func: &mut Function, insn: &DecodedInstruction) {
        if insn.mnemonic == "mvn" {
            let (Some(dst), Some(src)) = (insn.operands.first(), insn.operands.get(1)) else {
                return;
            };
            push_operand_value(func, src);
            func.instruction(&Instruction::I64Const(-1));
            func.instruction(&Instruction::I64Xor);
            set_register_operand(func, dst);
            return;
        }
        let (Some(dst), Some(a), Some(b)) = (
            insn.operands.first(),
            insn.operands.get(1),
            insn.operands.get(2),
        ) else {
            return;
        };
        let invert_b = matches!(insn.mnemonic.as_str(), "bic" | "orn" | "eon" | "bics");
        let op = match insn.mnemonic.as_str() {
            "and" | "ands" | "bic" | "bics" => BinaryOp::And,
            "orr" | "orn" => BinaryOp::Or,
            "eor" | "eon" => BinaryOp::Xor,
            _ => {
                self.emit_host_fallback(func, insn);
                return;
            }
        };
        emit_binary_invert(
            func,
            Some(dst),
            a,
            b,
            op,
            insn.width,
            insn.sets_flags,
            invert_b,
        );
    }

    fn translate_compare(&self, func: &mut Function, insn: &DecodedInstruction) {
        let (Some(a), Some(b)) = (insn.operands.first(), insn.operands.get(1)) else {
            return;
        };
        let op = match insn.mnemonic.as_str() {
            "cmp" => BinaryOp::Sub,
            "cmn" => BinaryOp::Add,
            "tst" => BinaryOp::And,
            _ => {
                self.emit_host_fallback(func, insn);
                return;
            }
        };
        emit_binary(func, None, a, b, op, insn.width, true);
    }

    fn translate_shift(&self, func: &mut Function, insn: &DecodedInstruction) {
        match insn.mnemonic.as_str() {
            "ubfm" | "sbfm" | "bfm" => self.translate_bitfield(func, insn),
            "extr" | "ror" => {
                let (Some(dst), Some(a), Some(b), Some(amount)) = (
                    insn.operands.first(),
                    insn.operands.get(1),
                    insn.operands.get(2),
                    insn.operands.get(3).and_then(|op| op.imm),
                ) else {
                    return;
                };
                let amount = amount as u32 % insn.width as u32;
                if amount == 0 {
                    push_operand_value(func, a);
                } else {
                    push_operand_value(func, a);
                    func.instruction(&Instruction::I64Const((insn.width as u32 - amount) as i64));
                    func.instruction(&Instruction::I64Shl);
                    push_operand_value(func, b);
                    func.instruction(&Instruction::I64Const(amount as i64));
                    func.instruction(&Instruction::I64ShrU);
                    func.instruction(&Instruction::I64Or);
                }
                set_register_operand(func, dst);
            }
            "lslv" | "lsrv" | "asrv" | "rorv" => {
                let (Some(dst), Some(src), Some(amount_reg)) = (
                    insn.operands.first(),
                    insn.operands.get(1),
                    insn.operands.get(2),
                ) else {
                    return;
                };
                push_operand_value(func, src);
                if insn.mnemonic == "asrv" {
                    sign_extend_stack(func, insn.width);
                }
                push_operand_value(func, amount_reg);
                func.instruction(&Instruction::I64Const((insn.width - 1) as i64));
                func.instruction(&Instruction::I64And);
                match insn.mnemonic.as_str() {
                    "lslv" => func.instruction(&Instruction::I64Shl),
                    "lsrv" => func.instruction(&Instruction::I64ShrU),
                    "asrv" => func.instruction(&Instruction::I64ShrS),
                    _ => func.instruction(&Instruction::I64Rotr),
                };
                set_register_operand(func, dst);
            }
            _ => self.emit_host_fallback(func, insn),
        }
    }

    fn translate_bitfield(&self, func: &mut Function, insn: &DecodedInstruction) {
        let (Some(dst), Some(src), Some(immr), Some(imms)) = (
            insn.operands.first(),
            insn.operands.get(1),
            insn.operands.get(2).and_then(|op| op.imm),
            insn.operands.get(3).and_then(|op| op.imm),
        ) else {
            return;
        };
        let width = insn.width as i64;
        push_operand_value(func, src);
        func.instruction(&Instruction::LocalSet(LOCAL_A));

        match insn.mnemonic.as_str() {
            "ubfm" => {
                if imms < immr {
                    // LSL/BFI form: low imms+1 bits shifted to width-immr.
                    func.instruction(&Instruction::LocalGet(LOCAL_A));
                    func.instruction(&Instruction::I64Const(mask_bits(imms + 1) as i64));
                    func.instruction(&Instruction::I64And);
                    func.instruction(&Instruction::I64Const(width - immr));
                    func.instruction(&Instruction::I64Shl);
                } else {
                    func.instruction(&Instruction::LocalGet(LOCAL_A));
                    func.instruction(&Instruction::I64Const(immr));
                    func.instruction(&Instruction::I64ShrU);
                    func.instruction(&Instruction::I64Const(mask_bits(imms - immr + 1) as i64));
                    func.instruction(&Instruction::I64And);
                }
            }
            "sbfm" => {
                if imms < immr {
                    func.instruction(&Instruction::LocalGet(LOCAL_A));
                    func.instruction(&Instruction::I64Const(mask_bits(imms + 1) as i64));
                    func.instruction(&Instruction::I64And);
                    sign_extend_stack(func, (imms + 1) as u8);
                    func.instruction(&Instruction::I64Const(width - immr));
                    func.instruction(&Instruction::I64Shl);
                } else {
                    func.instruction(&Instruction::LocalGet(LOCAL_A));
                    func.instruction(&Instruction::I64Const(immr));
                    func.instruction(&Instruction::I64ShrU);
                    func.instruction(&Instruction::I64Const(mask_bits(imms - immr + 1) as i64));
                    func.instruction(&Instruction::I64And);
                    sign_extend_stack(func, (imms - immr + 1) as u8);
                }
            }
            "bfm" => {
                // Insert into the old destination value.
                get_register_operand(func, dst);
                func.instruction(&Instruction::LocalSet(LOCAL_B));
                if imms < immr {
                    let shift = width - immr;
                    let field_mask = mask_bits(imms + 1) << shift;
                    func.instruction(&Instruction::LocalGet(LOCAL_B));
                    func.instruction(&Instruction::I64Const(!field_mask as i64));
                    func.instruction(&Instruction::I64And);
                    func.instruction(&Instruction::LocalGet(LOCAL_A));
                    func.instruction(&Instruction::I64Const(mask_bits(imms + 1) as i64));
                    func.instruction(&Instruction::I64And);
                    func.instruction(&Instruction::I64Const(shift));
                    func.instruction(&Instruction::I64Shl);
                    func.instruction(&Instruction::I64Or);
                } else {
                    let field_width = imms - immr + 1;
                    let field_mask = mask_bits(field_width);
                    func.instruction(&Instruction::LocalGet(LOCAL_B));
                    func.instruction(&Instruction::I64Const(!field_mask as i64));
                    func.instruction(&Instruction::I64And);
                    func.instruction(&Instruction::LocalGet(LOCAL_A));
                    func.instruction(&Instruction::I64Const(immr));
                    func.instruction(&Instruction::I64ShrU);
                    func.instruction(&Instruction::I64Const(field_mask as i64));
                    func.instruction(&Instruction::I64And);
                    func.instruction(&Instruction::I64Or);
                }
            }
            _ => return,
        }
        set_register_operand(func, dst);
    }

    fn translate_load_store(&self, func: &mut Function, insn: &DecodedInstruction) {
        if matches!(insn.mnemonic.as_str(), "prfm" | "prfum") {
            func.instruction(&Instruction::Nop);
            return;
        }
        if matches!(insn.mnemonic.as_str(), "ldp" | "stp") {
            self.translate_load_store_pair(func, insn);
            return;
        }

        let (Some(data), Some(mem)) = (insn.operands.first(), insn.operands.get(1)) else {
            return;
        };
        let is_load = insn.mnemonic.starts_with("ldr") || insn.mnemonic.starts_with("ldur");
        self.emit_effective_address(func, mem);

        if is_load {
            self.push_wasm_address(func, 0);
            emit_load(func, mem.access_bytes, mem.sign_extend);
            set_register_operand(func, data);
        } else {
            self.push_wasm_address(func, 0);
            get_register_operand(func, data);
            emit_store(func, mem.access_bytes);
        }
        self.emit_writeback(func, mem);
    }

    fn translate_load_store_pair(&self, func: &mut Function, insn: &DecodedInstruction) {
        let (Some(first), Some(second), Some(mem)) = (
            insn.operands.first(),
            insn.operands.get(1),
            insn.operands.get(2),
        ) else {
            return;
        };
        self.emit_effective_address(func, mem);
        if insn.mnemonic == "ldp" {
            self.push_wasm_address(func, 0);
            emit_load(func, mem.access_bytes, false);
            set_register_operand(func, first);
            self.push_wasm_address(func, mem.access_bytes as i64);
            emit_load(func, mem.access_bytes, false);
            set_register_operand(func, second);
        } else {
            self.push_wasm_address(func, 0);
            get_register_operand(func, first);
            emit_store(func, mem.access_bytes);
            self.push_wasm_address(func, mem.access_bytes as i64);
            get_register_operand(func, second);
            emit_store(func, mem.access_bytes);
        }
        self.emit_writeback(func, mem);
    }

    /// Compute effective address into LOCAL_ADDR and the writeback value into
    /// LOCAL_WRITEBACK. Literal loads carry the absolute target in mem.imm.
    fn emit_effective_address(&self, func: &mut Function, mem: &OperandInfo) {
        if let Some(target) = mem.imm {
            func.instruction(&Instruction::I64Const(target));
            func.instruction(&Instruction::LocalSet(LOCAL_ADDR));
            func.instruction(&Instruction::I64Const(target));
            func.instruction(&Instruction::LocalSet(LOCAL_WRITEBACK));
            return;
        }
        let Some(base) = mem.mem_base else {
            func.instruction(&Instruction::I64Const(0));
            func.instruction(&Instruction::LocalSet(LOCAL_ADDR));
            func.instruction(&Instruction::I64Const(0));
            func.instruction(&Instruction::LocalSet(LOCAL_WRITEBACK));
            return;
        };
        get_register_raw(func, base, 64, mem.is_sp);
        func.instruction(&Instruction::LocalSet(LOCAL_TMP));

        if let Some(index) = mem.reg {
            let mut index_operand = OperandInfo::register(index, mem.width);
            index_operand.extend_kind = mem.extend_kind;
            index_operand.shift_kind = mem.shift_kind;
            index_operand.shift_amount = mem.shift_amount;
            func.instruction(&Instruction::LocalGet(LOCAL_TMP));
            push_operand_value(func, &index_operand);
            func.instruction(&Instruction::I64Add);
            func.instruction(&Instruction::LocalTee(LOCAL_ADDR));
            func.instruction(&Instruction::LocalSet(LOCAL_WRITEBACK));
            return;
        }

        let offset = mem.mem_offset.unwrap_or(0);
        if mem.post_index {
            func.instruction(&Instruction::LocalGet(LOCAL_TMP));
            func.instruction(&Instruction::LocalSet(LOCAL_ADDR));
            func.instruction(&Instruction::LocalGet(LOCAL_TMP));
            func.instruction(&Instruction::I64Const(offset));
            func.instruction(&Instruction::I64Add);
            func.instruction(&Instruction::LocalSet(LOCAL_WRITEBACK));
        } else {
            func.instruction(&Instruction::LocalGet(LOCAL_TMP));
            func.instruction(&Instruction::I64Const(offset));
            func.instruction(&Instruction::I64Add);
            func.instruction(&Instruction::LocalTee(LOCAL_ADDR));
            func.instruction(&Instruction::LocalSet(LOCAL_WRITEBACK));
        }
    }

    fn push_wasm_address(&self, func: &mut Function, extra_offset: i64) {
        func.instruction(&Instruction::LocalGet(LOCAL_ADDR));
        if extra_offset != 0 {
            func.instruction(&Instruction::I64Const(extra_offset));
            func.instruction(&Instruction::I64Add);
        }
        func.instruction(&Instruction::I64Const(self.base_vaddr as i64));
        func.instruction(&Instruction::I64Sub);
        func.instruction(&Instruction::I32WrapI64);
    }

    fn emit_writeback(&self, func: &mut Function, mem: &OperandInfo) {
        if mem.writeback {
            if let Some(base) = mem.mem_base {
                func.instruction(&Instruction::LocalGet(LOCAL_WRITEBACK));
                set_register_raw(func, base, 64, mem.is_sp);
            }
        }
    }

    fn translate_branch(&self, func: &mut Function, insn: &DecodedInstruction) {
        let fallthrough = insn.addr.wrapping_add(4);
        match insn.mnemonic.as_str() {
            "ret" | "br" => {
                if let Some(target) = insn.operands.first() {
                    get_register_operand(func, target);
                    func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
                }
            }
            "blr" => {
                if let Some(target) = insn.operands.first() {
                    get_register_operand(func, target);
                    func.instruction(&Instruction::LocalSet(LOCAL_TMP));
                    func.instruction(&Instruction::I64Const(fallthrough as i64));
                    func.instruction(&Instruction::GlobalSet(30));
                    func.instruction(&Instruction::LocalGet(LOCAL_TMP));
                    func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
                }
            }
            "b" | "bl" => {
                if insn.mnemonic == "bl" {
                    func.instruction(&Instruction::I64Const(fallthrough as i64));
                    func.instruction(&Instruction::GlobalSet(30));
                }
                if let Some(target) = insn.operands.first().and_then(|op| op.imm) {
                    func.instruction(&Instruction::I64Const(target));
                    func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
                }
            }
            "b.cond" => {
                if let Some(target) = insn.operands.first().and_then(|op| op.imm) {
                    func.instruction(&Instruction::I64Const(target));
                    func.instruction(&Instruction::I64Const(fallthrough as i64));
                    push_condition(func, insn.condition.unwrap_or(14));
                    func.instruction(&Instruction::TypedSelect(ValType::I64));
                    func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
                }
            }
            "cbz" | "cbnz" => {
                let (Some(reg), Some(target)) = (
                    insn.operands.first(),
                    insn.operands.get(1).and_then(|op| op.imm),
                ) else {
                    return;
                };
                func.instruction(&Instruction::I64Const(target));
                func.instruction(&Instruction::I64Const(fallthrough as i64));
                get_register_operand(func, reg);
                if insn.mnemonic == "cbz" {
                    func.instruction(&Instruction::I64Eqz);
                } else {
                    func.instruction(&Instruction::I64Const(0));
                    func.instruction(&Instruction::I64Ne);
                }
                func.instruction(&Instruction::TypedSelect(ValType::I64));
                func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
            }
            "tbz" | "tbnz" => {
                let (Some(reg), Some(bit), Some(target)) = (
                    insn.operands.first(),
                    insn.operands.get(1).and_then(|op| op.imm),
                    insn.operands.get(2).and_then(|op| op.imm),
                ) else {
                    return;
                };
                func.instruction(&Instruction::I64Const(target));
                func.instruction(&Instruction::I64Const(fallthrough as i64));
                get_register_operand(func, reg);
                func.instruction(&Instruction::I64Const(bit));
                func.instruction(&Instruction::I64ShrU);
                func.instruction(&Instruction::I64Const(1));
                func.instruction(&Instruction::I64And);
                if insn.mnemonic == "tbz" {
                    func.instruction(&Instruction::I64Eqz);
                } else {
                    func.instruction(&Instruction::I64Const(0));
                    func.instruction(&Instruction::I64Ne);
                }
                func.instruction(&Instruction::TypedSelect(ValType::I64));
                func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
            }
            _ => {
                func.instruction(&Instruction::I64Const(fallthrough as i64));
                func.instruction(&Instruction::GlobalSet(GLOBAL_PC));
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinaryOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

fn emit_binary(
    func: &mut Function,
    dst: Option<&OperandInfo>,
    a: &OperandInfo,
    b: &OperandInfo,
    op: BinaryOp,
    width: u8,
    sets_flags: bool,
) {
    emit_binary_invert(func, dst, a, b, op, width, sets_flags, false);
}

fn emit_binary_invert(
    func: &mut Function,
    dst: Option<&OperandInfo>,
    a: &OperandInfo,
    b: &OperandInfo,
    op: BinaryOp,
    width: u8,
    sets_flags: bool,
    invert_b: bool,
) {
    push_operand_value(func, a);
    mask_width(func, width);
    func.instruction(&Instruction::LocalSet(LOCAL_A));
    push_operand_value(func, b);
    if invert_b {
        func.instruction(&Instruction::I64Const(-1));
        func.instruction(&Instruction::I64Xor);
    }
    mask_width(func, width);
    func.instruction(&Instruction::LocalSet(LOCAL_B));

    func.instruction(&Instruction::LocalGet(LOCAL_A));
    func.instruction(&Instruction::LocalGet(LOCAL_B));
    match op {
        BinaryOp::Add => func.instruction(&Instruction::I64Add),
        BinaryOp::Sub => func.instruction(&Instruction::I64Sub),
        BinaryOp::And => func.instruction(&Instruction::I64And),
        BinaryOp::Or => func.instruction(&Instruction::I64Or),
        BinaryOp::Xor => func.instruction(&Instruction::I64Xor),
    };
    mask_width(func, width);
    func.instruction(&Instruction::LocalSet(LOCAL_RESULT));

    if let Some(dst) = dst {
        func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
        set_register_operand(func, dst);
    }
    if sets_flags {
        emit_nzcv(func, width, op);
    }
}

fn emit_add_carry(
    func: &mut Function,
    dst: &OperandInfo,
    a: &OperandInfo,
    b: &OperandInfo,
    subtract: bool,
    width: u8,
    sets_flags: bool,
) {
    push_operand_value(func, a);
    mask_width(func, width);
    func.instruction(&Instruction::LocalSet(LOCAL_A));
    push_operand_value(func, b);
    mask_width(func, width);
    func.instruction(&Instruction::LocalSet(LOCAL_B));

    // Carry flag is NZCV bit 29.
    func.instruction(&Instruction::GlobalGet(GLOBAL_NZCV));
    func.instruction(&Instruction::I32Const(29));
    func.instruction(&Instruction::I32ShrU);
    func.instruction(&Instruction::I32Const(1));
    func.instruction(&Instruction::I32And);
    func.instruction(&Instruction::I64ExtendI32U);
    func.instruction(&Instruction::LocalSet(LOCAL_TMP));

    func.instruction(&Instruction::LocalGet(LOCAL_A));
    func.instruction(&Instruction::LocalGet(LOCAL_B));
    if subtract {
        func.instruction(&Instruction::I64Sub);
        func.instruction(&Instruction::I64Const(1));
        func.instruction(&Instruction::LocalGet(LOCAL_TMP));
        func.instruction(&Instruction::I64Sub);
        func.instruction(&Instruction::I64Sub);
    } else {
        func.instruction(&Instruction::I64Add);
        func.instruction(&Instruction::LocalGet(LOCAL_TMP));
        func.instruction(&Instruction::I64Add);
    }
    mask_width(func, width);
    func.instruction(&Instruction::LocalSet(LOCAL_RESULT));
    func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
    set_register_operand(func, dst);
    if sets_flags {
        emit_nzcv(
            func,
            width,
            if subtract { BinaryOp::Sub } else { BinaryOp::Add },
        );
    }
}

/// Emit NZCV from LOCAL_A, LOCAL_B, LOCAL_RESULT (all masked to width).
fn emit_nzcv(func: &mut Function, width: u8, op: BinaryOp) {
    let sign_bit = 1u64 << (width - 1);

    // N
    func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
    func.instruction(&Instruction::I64Const(sign_bit as i64));
    func.instruction(&Instruction::I64And);
    func.instruction(&Instruction::I64Const(0));
    func.instruction(&Instruction::I64Ne);
    func.instruction(&Instruction::I32Const(31));
    func.instruction(&Instruction::I32Shl);

    // Z
    func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
    func.instruction(&Instruction::I64Eqz);
    func.instruction(&Instruction::I32Const(30));
    func.instruction(&Instruction::I32Shl);
    func.instruction(&Instruction::I32Or);

    // C
    match op {
        BinaryOp::Add => {
            if width == 64 {
                func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
                func.instruction(&Instruction::LocalGet(LOCAL_A));
                func.instruction(&Instruction::I64LtU);
            } else {
                func.instruction(&Instruction::LocalGet(LOCAL_A));
                func.instruction(&Instruction::LocalGet(LOCAL_B));
                func.instruction(&Instruction::I64Add);
                func.instruction(&Instruction::I64Const(32));
                func.instruction(&Instruction::I64ShrU);
                func.instruction(&Instruction::I64Const(0));
                func.instruction(&Instruction::I64Ne);
            }
        }
        BinaryOp::Sub => {
            func.instruction(&Instruction::LocalGet(LOCAL_A));
            func.instruction(&Instruction::LocalGet(LOCAL_B));
            func.instruction(&Instruction::I64GeU);
        }
        _ => {
            func.instruction(&Instruction::I32Const(0));
        }
    }
    func.instruction(&Instruction::I32Const(29));
    func.instruction(&Instruction::I32Shl);
    func.instruction(&Instruction::I32Or);

    // V
    match op {
        BinaryOp::Add => {
            // ((a ^ result) & (b ^ result) & sign) != 0
            func.instruction(&Instruction::LocalGet(LOCAL_A));
            func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
            func.instruction(&Instruction::I64Xor);
            func.instruction(&Instruction::LocalGet(LOCAL_B));
            func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
            func.instruction(&Instruction::I64Xor);
            func.instruction(&Instruction::I64And);
            func.instruction(&Instruction::I64Const(sign_bit as i64));
            func.instruction(&Instruction::I64And);
            func.instruction(&Instruction::I64Const(0));
            func.instruction(&Instruction::I64Ne);
        }
        BinaryOp::Sub => {
            // ((a ^ b) & (a ^ result) & sign) != 0
            func.instruction(&Instruction::LocalGet(LOCAL_A));
            func.instruction(&Instruction::LocalGet(LOCAL_B));
            func.instruction(&Instruction::I64Xor);
            func.instruction(&Instruction::LocalGet(LOCAL_A));
            func.instruction(&Instruction::LocalGet(LOCAL_RESULT));
            func.instruction(&Instruction::I64Xor);
            func.instruction(&Instruction::I64And);
            func.instruction(&Instruction::I64Const(sign_bit as i64));
            func.instruction(&Instruction::I64And);
            func.instruction(&Instruction::I64Const(0));
            func.instruction(&Instruction::I64Ne);
        }
        _ => {
            func.instruction(&Instruction::I32Const(0));
        }
    }
    func.instruction(&Instruction::I32Const(28));
    func.instruction(&Instruction::I32Shl);
    func.instruction(&Instruction::I32Or);
    func.instruction(&Instruction::GlobalSet(GLOBAL_NZCV));
}

fn push_flag(func: &mut Function, bit: i32) {
    func.instruction(&Instruction::GlobalGet(GLOBAL_NZCV));
    func.instruction(&Instruction::I32Const(bit));
    func.instruction(&Instruction::I32ShrU);
    func.instruction(&Instruction::I32Const(1));
    func.instruction(&Instruction::I32And);
}

/// Push an i32 0/1 for an ARM64 condition code.
fn push_condition(func: &mut Function, condition: u8) {
    match condition & 0xf {
        0 => push_flag(func, 30), // EQ: Z
        1 => {
            push_flag(func, 30);
            func.instruction(&Instruction::I32Eqz);
        } // NE
        2 => push_flag(func, 29), // CS/HS: C
        3 => {
            push_flag(func, 29);
            func.instruction(&Instruction::I32Eqz);
        } // CC/LO
        4 => push_flag(func, 31), // MI: N
        5 => {
            push_flag(func, 31);
            func.instruction(&Instruction::I32Eqz);
        } // PL
        6 => push_flag(func, 28), // VS: V
        7 => {
            push_flag(func, 28);
            func.instruction(&Instruction::I32Eqz);
        } // VC
        8 => {
            // HI: C && !Z
            push_flag(func, 29);
            push_flag(func, 30);
            func.instruction(&Instruction::I32Eqz);
            func.instruction(&Instruction::I32And);
        }
        9 => {
            // LS: !C || Z
            push_flag(func, 29);
            func.instruction(&Instruction::I32Eqz);
            push_flag(func, 30);
            func.instruction(&Instruction::I32Or);
        }
        10 => {
            // GE: N == V
            push_flag(func, 31);
            push_flag(func, 28);
            func.instruction(&Instruction::I32Xor);
            func.instruction(&Instruction::I32Eqz);
        }
        11 => {
            // LT: N != V
            push_flag(func, 31);
            push_flag(func, 28);
            func.instruction(&Instruction::I32Xor);
        }
        12 => {
            // GT: !Z && N == V
            push_flag(func, 30);
            func.instruction(&Instruction::I32Eqz);
            push_flag(func, 31);
            push_flag(func, 28);
            func.instruction(&Instruction::I32Xor);
            func.instruction(&Instruction::I32Eqz);
            func.instruction(&Instruction::I32And);
        }
        13 => {
            // LE: Z || N != V
            push_flag(func, 30);
            push_flag(func, 31);
            push_flag(func, 28);
            func.instruction(&Instruction::I32Xor);
            func.instruction(&Instruction::I32Or);
        }
        14 => {
            func.instruction(&Instruction::I32Const(1));
        } // AL
        _ => {
            func.instruction(&Instruction::I32Const(0));
        } // NV
    }
}

fn push_operand_value(func: &mut Function, operand: &OperandInfo) {
    if operand.reg.is_some() {
        get_register_operand(func, operand);
        if let Some(extend) = operand.extend_kind {
            if extend.is_signed() {
                sign_extend_stack(func, extend.source_width());
            } else {
                mask_width(func, extend.source_width());
            }
        }
        if let Some(shift) = operand.shift_kind {
            if operand.shift_amount > 0 {
                func.instruction(&Instruction::I64Const(operand.shift_amount as i64));
                match shift {
                    ShiftKind::Lsl => func.instruction(&Instruction::I64Shl),
                    ShiftKind::Lsr => func.instruction(&Instruction::I64ShrU),
                    ShiftKind::Asr => func.instruction(&Instruction::I64ShrS),
                    ShiftKind::Ror => func.instruction(&Instruction::I64Rotr),
                };
            }
        }
    } else {
        func.instruction(&Instruction::I64Const(operand.imm.unwrap_or(0)));
    }
}

fn push_multiply_operand(func: &mut Function, operand: &OperandInfo, sign_extend: bool) {
    get_register_operand(func, operand);
    if sign_extend {
        sign_extend_stack(func, operand.width);
    }
}

fn get_register_operand(func: &mut Function, operand: &OperandInfo) {
    let reg = operand.reg.unwrap_or(31);
    get_register_raw(func, reg, operand.width, operand.is_sp);
}

fn get_register_raw(func: &mut Function, reg: u8, width: u8, is_sp: bool) {
    if reg == 31 && !is_sp {
        func.instruction(&Instruction::I64Const(0));
    } else {
        func.instruction(&Instruction::GlobalGet(reg as u32));
    }
    mask_width(func, width);
}

fn set_register_operand(func: &mut Function, operand: &OperandInfo) {
    let reg = operand.reg.unwrap_or(31);
    set_register_raw(func, reg, operand.width, operand.is_sp);
}

fn set_register_raw(func: &mut Function, reg: u8, width: u8, is_sp: bool) {
    if reg == 31 && !is_sp {
        func.instruction(&Instruction::Drop);
    } else {
        mask_width(func, width);
        func.instruction(&Instruction::GlobalSet(reg as u32));
    }
}

fn mask_width(func: &mut Function, width: u8) {
    if width < 64 {
        func.instruction(&Instruction::I64Const(mask_bits(width as i64) as i64));
        func.instruction(&Instruction::I64And);
    }
}

fn mask_bits(bits: i64) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else if bits <= 0 {
        0
    } else {
        (1u64 << bits) - 1
    }
}

fn sign_extend_stack(func: &mut Function, width: u8) {
    if width < 64 {
        let shift = (64 - width) as i64;
        func.instruction(&Instruction::I64Const(shift));
        func.instruction(&Instruction::I64Shl);
        func.instruction(&Instruction::I64Const(shift));
        func.instruction(&Instruction::I64ShrS);
    }
}

fn mem_arg(access_bytes: u8) -> MemArg {
    let align = match access_bytes {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    };
    MemArg {
        offset: 0,
        align,
        memory_index: 0,
    }
}

fn emit_load(func: &mut Function, access_bytes: u8, sign_extend: bool) {
    let arg = mem_arg(access_bytes);
    match (access_bytes, sign_extend) {
        (1, true) => func.instruction(&Instruction::I64Load8S(arg)),
        (1, false) => func.instruction(&Instruction::I64Load8U(arg)),
        (2, true) => func.instruction(&Instruction::I64Load16S(arg)),
        (2, false) => func.instruction(&Instruction::I64Load16U(arg)),
        (4, true) => func.instruction(&Instruction::I64Load32S(arg)),
        (4, false) => func.instruction(&Instruction::I64Load32U(arg)),
        _ => func.instruction(&Instruction::I64Load(arg)),
    };
}

fn emit_store(func: &mut Function, access_bytes: u8) {
    let arg = mem_arg(access_bytes);
    match access_bytes {
        1 => func.instruction(&Instruction::I64Store8(arg)),
        2 => func.instruction(&Instruction::I64Store16(arg)),
        4 => func.instruction(&Instruction::I64Store32(arg)),
        _ => func.instruction(&Instruction::I64Store(arg)),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arm64_decoder::Arm64Decoder;

    #[test]
    fn builds_module_with_data_and_fallback_calls() {
        let decoder = Arm64Decoder::new();
        let raws = [
            0xa9be_4ff4, // stp x20, x19, [sp, #-0x20]!
            0x9000_0029, // adrp x9, page
            0xf940_012a, // ldr x10, [x9]
            0x9a8b_c14a, // csel x10, x10, x11, gt
            0xd400_0001, // svc #0
            0xffff_ffff, // unknown -> host fallback
            0xa8c2_4ff4, // ldp x20, x19, [sp], #0x20
            0xd65f_03c0, // ret
        ];
        let instructions = raws
            .iter()
            .enumerate()
            .map(|(index, raw)| decoder.decode(*raw, 0x1_0000_4000 + index as u64 * 4))
            .collect::<Vec<_>>();
        let segments = vec![MappedSegment {
            name: "__DATA".into(),
            vaddr: 0x1_0000_8000,
            bytes: b"hades-data".to_vec(),
        }];
        let wasm = WasmCodegen::new(1).build_with_image(
            &instructions,
            0x1_0000_0000,
            0x1_0000_4000,
            &segments,
        );
        assert_eq!(&wasm[..4], b"\0asm");
        assert!(wasm.windows(10).any(|window| window == b"hades-data"));
        assert!(wasm.windows(10).any(|window| window == b"hades_main"));
        assert!(wasm.windows(9).any(|window| window == b"host_call"));
    }
}
