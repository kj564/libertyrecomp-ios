// ARM64 Decoder — Disassemble ARM64 instructions using bad64
//
// Decodes 32-bit ARM64 instructions into structured form.
// Each instruction is classified for the recompiler:
//   - Static: can be directly translated to WASM
//   - Dynamic: needs host bridge (syscall, external call)
//   - Unknown: needs fallback interpreter

use bad64::{Instruction, Operand};

#[derive(Clone, Debug)]
pub struct DecodedInstruction {
    pub raw: u32,
    pub addr: u64,
    pub mnemonic: String,
    pub operands: Vec<OperandInfo>,
    pub category: InstructionCategory,
}

#[derive(Clone, Debug)]
pub struct OperandInfo {
    pub reg: Option<u8>,      // Register number (0-30 for X0-X30, 31 for SP/XZR)
    pub imm: Option<i64>,    // Immediate value
    pub mem_base: Option<u8>, // Memory base register
    pub mem_offset: Option<i64>, // Memory offset
    pub kind: OperandKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OperandKind {
    Register,
    Immediate,
    Memory,
    Label,
    System,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InstructionCategory {
    // Static-recompilable
    Arithmetic,    // ADD, SUB, MUL, DIV
    Logical,       // AND, ORR, EOR, MVN
    Move,          // MOV, MOVZ, MOVK
    Compare,       // CMP, CMN, TST
    Branch,        // B, BL, B.cond, BR, BLR
    LoadStore,     // LDR, STR, LDP, STP
    Shift,         // LSL, LSR, ASR, ROR
    Extend,        // SXTB, SXTH, SXTW, UXTB
    Convert,       // SCVTF, FCVT, FMOV
    Nop,           // NOP

    // Dynamic (need host bridge)
    Syscall,       // SVC #0
    ExternalCall,  // BL to external symbol (objc_msgSend, etc.)
    Atomic,        // LDADD, STADD, CASP

    // Unknown (need fallback interpreter)
    Unknown,
}

pub struct Arm64Decoder {
    /// Set of instruction mnemonics that are supported for static recompilation
    supported_mnemonics: std::collections::HashSet<&'static str>,
}

impl Arm64Decoder {
    pub fn new() -> Self {
        let supported: &[&str] = &[
            // Arithmetic
            "add", "adds", "sub", "subs", "mul", "madd", "msub", "sdiv", "udiv",
            // Logical
            "and", "ands", "orr", "eor", "mvn", "bic",
            // Move
            "mov", "movz", "movk", "movn",
            // Compare
            "cmp", "cmn", "tst",
            // Branch
            "b", "bl", "br", "blr", "ret", "b.eq", "b.ne", "b.lt", "b.gt", "b.le", "b.ge",
            "b.cs", "b.cc", "b.mi", "b.pl", "b.vs", "b.vc", "b.hi", "b.ls",
            // Load/Store
            "ldr", "str", "ldp", "stp", "ldrb", "strb", "ldrh", "strh",
            "ldrsb", "ldrsh", "ldrsw", "ldur", "stur",
            // Shift
            "lsl", "lsr", "asr", "ror",
            // Extend
            "sxtb", "sxth", "sxtw", "sxtx", "uxtb", "uxth", "uxtw", "uxtx",
            // Convert (float)
            "scvtf", "ucvtf", "fcvt", "fmov", "fadd", "fsub", "fmul", "fdiv",
            // Misc
            "nop", "csel", "cset", "clz", "rbit",
            // Stack
            "stp", "ldp",
        ];

        Self {
            supported_mnemonics: supported.iter().copied().collect(),
        }
    }

    /// Decode a single ARM64 instruction (4 bytes)
    pub fn decode(&self, raw: u32, addr: u64) -> DecodedInstruction {
        let insn = bad64::decode(raw, addr);

        let mnemonic = format!("{}", insn.mnemonic).to_lowercase();
        let category = self.classify(&mnemonic, raw, addr);

        let operands: Vec<OperandInfo> = insn.operands.iter()
            .map(|op| self.convert_operand(op))
            .collect();

        DecodedInstruction {
            raw,
            addr,
            mnemonic,
            operands,
            category,
        }
    }

    /// Decode a stream of ARM64 instructions
    pub fn decode_stream(&self, code: &[u8], base_addr: u64) -> Vec<DecodedInstruction> {
        let mut instructions = Vec::new();
        let mut offset = 0u64;

        while offset + 4 <= code.len() as u64 {
            let raw = u32::from_le_bytes([
                code[offset as usize],
                code[(offset + 1) as usize],
                code[(offset + 2) as usize],
                code[(offset + 3) as usize],
            ]);

            instructions.push(self.decode(raw, base_addr + offset));
            offset += 4;
        }

        instructions
    }

    fn classify(&self, mnemonic: &str, raw: u32, _addr: u64) -> InstructionCategory {
        // SVC #0 = syscall
        if mnemonic == "svc" {
            return InstructionCategory::Syscall;
        }

        // Check if instruction is in supported set
        if self.supported_mnemonics.contains(mnemonic) {
            // Further classify
            match mnemonic {
                "add" | "adds" | "sub" | "subs" | "mul" | "madd" | "msub" | "sdiv" | "udiv" => {
                    InstructionCategory::Arithmetic
                }
                "and" | "ands" | "orr" | "eor" | "mvn" | "bic" => {
                    InstructionCategory::Logical
                }
                "mov" | "movz" | "movk" | "movn" => {
                    InstructionCategory::Move
                }
                "cmp" | "cmn" | "tst" => {
                    InstructionCategory::Compare
                }
                "b" | "bl" | "br" | "blr" | "ret" | "b.eq" | "b.ne" | "b.lt" | "b.gt"
                | "b.le" | "b.ge" | "b.cs" | "b.cc" | "b.mi" | "b.pl" | "b.vs"
                | "b.vc" | "b.hi" | "b.ls" => {
                    InstructionCategory::Branch
                }
                "ldr" | "str" | "ldp" | "stp" | "ldrb" | "strb" | "ldrh" | "strh"
                | "ldrsb" | "ldrsh" | "ldrsw" | "ldur" | "stur" => {
                    InstructionCategory::LoadStore
                }
                "lsl" | "lsr" | "asr" | "ror" => {
                    InstructionCategory::Shift
                }
                "sxtb" | "sxth" | "sxtw" | "sxtx" | "uxtb" | "uxth" | "uxtw" | "uxtx" => {
                    InstructionCategory::Extend
                }
                "scvtf" | "ucvtf" | "fcvt" | "fmov" | "fadd" | "fsub" | "fmul" | "fdiv" => {
                    InstructionCategory::Convert
                }
                "nop" => InstructionCategory::Nop,
                _ => InstructionCategory::Unknown,
            }
        } else {
            InstructionCategory::Unknown
        }
    }

    fn convert_operand(&self, op: &Operand) -> OperandInfo {
        let mut info = OperandInfo {
            reg: None,
            imm: None,
            mem_base: None,
            mem_offset: None,
            kind: OperandKind::Register,
        };

        match op {
            Operand::Reg { reg, .. } => {
                info.reg = Some(*reg as u8);
                info.kind = OperandKind::Register;
            }
            Operand::Imm { imm, .. } => {
                info.imm = Some(*imm);
                info.kind = OperandKind::Immediate;
            }
            Operand::MemReg { reg, .. } => {
                info.mem_base = Some(*reg as u8);
                info.kind = OperandKind::Memory;
            }
            Operand::MemOffset { reg, off, .. } => {
                info.mem_base = Some(*reg as u8);
                info.mem_offset = Some(*off);
                info.kind = OperandKind::Memory;
            }
            Operand::MemImm { imm, .. } => {
                info.imm = Some(*imm);
                info.kind = OperandKind::Memory;
            }
            _ => {
                info.kind = OperandKind::Unknown;
            }
        }

        info
    }

    /// Check if an instruction can be statically recompiled
    pub fn is_statically_recompilable(&self, insn: &DecodedInstruction) -> bool {
        !matches!(insn.category,
            InstructionCategory::Unknown |
            InstructionCategory::Syscall |
            InstructionCategory::ExternalCall
        )
    }

    /// Statistics: how many instructions are supported vs unknown
    pub fn analyze_coverage(&self, instructions: &[DecodedInstruction]) -> CoverageReport {
        let mut report = CoverageReport::default();
        for insn in instructions {
            match insn.category {
                InstructionCategory::Arithmetic => report.arithmetic += 1,
                InstructionCategory::Logical => report.logical += 1,
                InstructionCategory::Move => report.move_ += 1,
                InstructionCategory::Compare => report.compare += 1,
                InstructionCategory::Branch => report.branch += 1,
                InstructionCategory::LoadStore => report.load_store += 1,
                InstructionCategory::Shift => report.shift += 1,
                InstructionCategory::Extend => report.extend += 1,
                InstructionCategory::Convert => report.convert += 1,
                InstructionCategory::Nop => report.nop += 1,
                InstructionCategory::Syscall => report.syscall += 1,
                InstructionCategory::ExternalCall => report.external_call += 1,
                InstructionCategory::Atomic => report.atomic += 1,
                InstructionCategory::Unknown => report.unknown += 1,
            }
        }
        report.total = instructions.len();
        report
    }
}

#[derive(Default, Debug)]
pub struct CoverageReport {
    pub total: usize,
    pub arithmetic: usize,
    pub logical: usize,
    pub move_: usize,
    pub compare: usize,
    pub branch: usize,
    pub load_store: usize,
    pub shift: usize,
    pub extend: usize,
    pub convert: usize,
    pub nop: usize,
    pub syscall: usize,
    pub external_call: usize,
    pub atomic: usize,
    pub unknown: usize,
}

impl CoverageReport {
    pub fn coverage_percent(&self) -> f64 {
        if self.total == 0 { return 0.0; }
        let supported = self.total - self.unknown - self.syscall - self.external_call;
        (supported as f64 / self.total as f64) * 100.0
    }
}
