// ARM64 Decoder — Pure Rust AArch64 instruction decoder
//
// Decodes 32-bit ARM64 instructions without external C++ dependencies.
// This is intentionally a focused decoder, not a complete AArch64 ISA
// implementation: it covers the integer/control-flow/load-store forms that
// dominate ordinary iOS application code and leaves SIMD/FP and rarer system
// instructions to the fallback path.
//
// Pure Rust = WASM compatible (no C++ headers needed).

#[derive(Clone, Debug)]
pub struct DecodedInstruction {
    pub raw: u32,
    pub addr: u64,
    pub mnemonic: String,
    pub operands: Vec<OperandInfo>,
    pub category: InstructionCategory,
    /// ARM64 condition code for B.cond/CSEL-family instructions.
    pub condition: Option<u8>,
    /// Destination/result width in bits (32 for W registers, 64 for X).
    pub width: u8,
    /// Whether the instruction updates NZCV.
    pub sets_flags: bool,
}

#[derive(Clone, Debug)]
pub struct OperandInfo {
    pub reg: Option<u8>,
    pub imm: Option<i64>,
    pub mem_base: Option<u8>,
    pub mem_offset: Option<i64>,
    pub kind: OperandKind,
    /// Register/result width for this operand.
    pub width: u8,
    /// Register 31 means SP (rather than XZR/WZR) for this operand.
    pub is_sp: bool,
    pub shift_kind: Option<ShiftKind>,
    pub shift_amount: u8,
    pub extend_kind: Option<ExtendKind>,
    /// Memory access size in bytes; zero for non-memory operands.
    pub access_bytes: u8,
    /// Sign-extend a loaded value to the destination width.
    pub sign_extend: bool,
    /// Pre/post-index addressing updates the base register.
    pub writeback: bool,
    pub post_index: bool,
}

impl OperandInfo {
    fn blank(kind: OperandKind) -> Self {
        Self {
            reg: None,
            imm: None,
            mem_base: None,
            mem_offset: None,
            kind,
            width: 64,
            is_sp: false,
            shift_kind: None,
            shift_amount: 0,
            extend_kind: None,
            access_bytes: 0,
            sign_extend: false,
            writeback: false,
            post_index: false,
        }
    }

    pub fn register(reg: u8, width: u8) -> Self {
        let mut operand = Self::blank(OperandKind::Register);
        operand.reg = Some(reg);
        operand.width = width;
        operand
    }

    pub fn register_sp(reg: u8, width: u8) -> Self {
        let mut operand = Self::register(reg, width);
        operand.is_sp = reg == 31;
        operand
    }

    pub fn immediate(value: i64) -> Self {
        let mut operand = Self::blank(OperandKind::Immediate);
        operand.imm = Some(value);
        operand
    }

    pub fn label(target: u64) -> Self {
        let mut operand = Self::blank(OperandKind::Label);
        operand.imm = Some(target as i64);
        operand
    }

    pub fn memory(base: u8, offset: i64, access_bytes: u8) -> Self {
        let mut operand = Self::blank(OperandKind::Memory);
        operand.mem_base = Some(base);
        operand.mem_offset = Some(offset);
        operand.is_sp = base == 31;
        operand.access_bytes = access_bytes;
        operand
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftKind {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtendKind {
    Uxtb,
    Uxth,
    Uxtw,
    Uxtx,
    Sxtb,
    Sxth,
    Sxtw,
    Sxtx,
}

impl ExtendKind {
    fn from_option(option: u32) -> Self {
        match option & 0x7 {
            0 => Self::Uxtb,
            1 => Self::Uxth,
            2 => Self::Uxtw,
            3 => Self::Uxtx,
            4 => Self::Sxtb,
            5 => Self::Sxth,
            6 => Self::Sxtw,
            _ => Self::Sxtx,
        }
    }

    pub fn source_width(self) -> u8 {
        match self {
            Self::Uxtb | Self::Sxtb => 8,
            Self::Uxth | Self::Sxth => 16,
            Self::Uxtw | Self::Sxtw => 32,
            Self::Uxtx | Self::Sxtx => 64,
        }
    }

    pub fn is_signed(self) -> bool {
        matches!(self, Self::Sxtb | Self::Sxth | Self::Sxtw | Self::Sxtx)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OperandKind {
    Register,
    Immediate,
    Memory,
    Label,
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InstructionCategory {
    Arithmetic,
    Logical,
    Move,
    Compare,
    Branch,
    LoadStore,
    Shift,
    Extend,
    Convert,
    Nop,
    Syscall,
    ExternalCall,
    Atomic,
    System,
    Unknown,
}

pub struct Arm64Decoder;

impl Default for Arm64Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Arm64Decoder {
    pub fn new() -> Self {
        Self
    }

    pub fn decode(&self, raw: u32, addr: u64) -> DecodedInstruction {
        Self::decode_raw(raw, addr)
    }

    pub fn decode_stream(&self, code: &[u8], base_addr: u64) -> Vec<DecodedInstruction> {
        code.chunks_exact(4)
            .enumerate()
            .map(|(index, bytes)| {
                let raw = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                self.decode(raw, base_addr + (index as u64 * 4))
            })
            .collect()
    }

    // Used by disassembly/report rendering (kept for upcoming UI work).
    #[allow(dead_code)]
    fn reg_name(n: u8) -> &'static str {
        const NAMES: &[&str] = &[
            "x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8", "x9", "x10", "x11", "x12",
            "x13", "x14", "x15", "x16", "x17", "x18", "x19", "x20", "x21", "x22", "x23", "x24",
            "x25", "x26", "x27", "x28", "x29", "x30", "sp",
        ];
        NAMES.get(n as usize).unwrap_or(&"?")
    }

    fn decode_raw(raw: u32, addr: u64) -> DecodedInstruction {
        let make = |mnemonic: &str,
                    category: InstructionCategory,
                    operands: Vec<OperandInfo>| DecodedInstruction {
            raw,
            addr,
            mnemonic: mnemonic.to_string(),
            operands,
            category,
            condition: None,
            width: 64,
            sets_flags: false,
        };
        let make_width = |mnemonic: &str,
                          category: InstructionCategory,
                          operands: Vec<OperandInfo>,
                          width: u8,
                          sets_flags: bool| DecodedInstruction {
            raw,
            addr,
            mnemonic: mnemonic.to_string(),
            operands,
            category,
            condition: None,
            width,
            sets_flags,
        };

        let rd = (raw & 0x1f) as u8;
        let rn = ((raw >> 5) & 0x1f) as u8;
        let rm = ((raw >> 16) & 0x1f) as u8;
        let sf = raw >> 31 != 0;
        let width = if sf { 64 } else { 32 };

        // HINT space (NOP/YIELD/WFE/WFI/SEV/SEVL) and barriers. These have no
        // register/memory effect that the static recompiler needs to model.
        if raw & 0xffff_f01f == 0xd503_201f {
            let hint = (raw >> 5) & 0x7f;
            let mnemonic = match hint {
                0 => "nop",
                1 => "yield",
                2 => "wfe",
                3 => "wfi",
                4 => "sev",
                5 => "sevl",
                _ => "hint",
            };
            return make(mnemonic, InstructionCategory::Nop, vec![]);
        }
        match raw & 0xffff_f0ff {
            0xd503_30bf => return make("dmb", InstructionCategory::Nop, vec![]),
            0xd503_309f => return make("dsb", InstructionCategory::Nop, vec![]),
            0xd503_30df => return make("isb", InstructionCategory::Nop, vec![]),
            _ => {}
        }

        // Exception generation. SVC is routed to the host syscall bridge;
        // BRK/HLT are deliberately left to fallback handling.
        if raw & 0xffe0_001f == 0xd400_0001 {
            let imm = ((raw >> 5) & 0xffff) as i64;
            return make(
                "svc",
                InstructionCategory::Syscall,
                vec![OperandInfo::immediate(imm)],
            );
        }
        if raw & 0xffe0_001f == 0xd400_0002 {
            let imm = ((raw >> 5) & 0xffff) as i64;
            return make(
                "hvc",
                InstructionCategory::Syscall,
                vec![OperandInfo::immediate(imm)],
            );
        }
        if raw & 0xffe0_001f == 0xd400_0003 {
            let imm = ((raw >> 5) & 0xffff) as i64;
            return make(
                "smc",
                InstructionCategory::Syscall,
                vec![OperandInfo::immediate(imm)],
            );
        }
        if raw & 0xffe0_001f == 0xd420_0000 {
            let imm = ((raw >> 5) & 0xffff) as i64;
            return make(
                "brk",
                InstructionCategory::System,
                vec![OperandInfo::immediate(imm)],
            );
        }
        if raw & 0xffe0_001f == 0xd440_0000 {
            let imm = ((raw >> 5) & 0xffff) as i64;
            return make(
                "hlt",
                InstructionCategory::System,
                vec![OperandInfo::immediate(imm)],
            );
        }

        // MRS/MSR: TPIDR_EL0 and friends are common in real iOS code, but the
        // correct value is host state, so these go to fallback.
        if raw & 0xfff0_0000 == 0xd530_0000 {
            return make(
                "mrs",
                InstructionCategory::System,
                vec![OperandInfo::register(rd, 64), OperandInfo::immediate(raw as i64)],
            );
        }
        if raw & 0xfff0_0000 == 0xd510_0000 {
            return make(
                "msr",
                InstructionCategory::System,
                vec![OperandInfo::immediate(raw as i64), OperandInfo::register(rd, 64)],
            );
        }

        // Register branches.
        match raw & 0xffff_fc1f {
            0xd61f_0000 => {
                return make(
                    "br",
                    InstructionCategory::Branch,
                    vec![OperandInfo::register(rn, 64)],
                )
            }
            0xd63f_0000 => {
                return make(
                    "blr",
                    InstructionCategory::Branch,
                    vec![OperandInfo::register(rn, 64)],
                )
            }
            0xd65f_0000 => {
                return make(
                    "ret",
                    InstructionCategory::Branch,
                    vec![OperandInfo::register(rn, 64)],
                )
            }
            _ => {}
        }

        // B/BL (imm26).
        if raw & 0x7c00_0000 == 0x1400_0000 {
            let offset = sign_extend((raw & 0x03ff_ffff) as u64, 26) * 4;
            let target = addr.wrapping_add(offset as u64);
            let mnemonic = if raw & 0x8000_0000 != 0 { "bl" } else { "b" };
            return make(
                mnemonic,
                InstructionCategory::Branch,
                vec![OperandInfo::label(target)],
            );
        }

        // B.cond (imm19).
        if raw & 0xff00_0010 == 0x5400_0000 {
            let offset = sign_extend(((raw >> 5) & 0x7_ffff) as u64, 19) * 4;
            let target = addr.wrapping_add(offset as u64);
            let mut insn = make(
                "b.cond",
                InstructionCategory::Branch,
                vec![OperandInfo::label(target)],
            );
            insn.condition = Some((raw & 0xf) as u8);
            return insn;
        }

        // CBZ/CBNZ (imm19).
        if raw & 0x7e00_0000 == 0x3400_0000 {
            let offset = sign_extend(((raw >> 5) & 0x7_ffff) as u64, 19) * 4;
            let target = addr.wrapping_add(offset as u64);
            let mnemonic = if raw & 0x0100_0000 != 0 { "cbnz" } else { "cbz" };
            return make_width(
                mnemonic,
                InstructionCategory::Branch,
                vec![OperandInfo::register(rd, width), OperandInfo::label(target)],
                width,
                false,
            );
        }

        // TBZ/TBNZ (imm14).
        if raw & 0x7e00_0000 == 0x3600_0000 {
            let offset = sign_extend(((raw >> 5) & 0x3fff) as u64, 14) * 4;
            let target = addr.wrapping_add(offset as u64);
            let bit = (((raw >> 31) & 1) << 5) | ((raw >> 19) & 0x1f);
            let mnemonic = if raw & 0x0100_0000 != 0 { "tbnz" } else { "tbz" };
            return make(
                mnemonic,
                InstructionCategory::Branch,
                vec![
                    OperandInfo::register(rd, 64),
                    OperandInfo::immediate(bit as i64),
                    OperandInfo::label(target),
                ],
            );
        }

        // ADR/ADRP.
        if raw & 0x1f00_0000 == 0x1000_0000 {
            let immlo = ((raw >> 29) & 0x3) as u64;
            let immhi = ((raw >> 5) & 0x7_ffff) as u64;
            let imm = sign_extend((immhi << 2) | immlo, 21);
            let target = if raw & 0x8000_0000 != 0 {
                (addr & !0xfff).wrapping_add((imm << 12) as u64)
            } else {
                addr.wrapping_add(imm as u64)
            };
            let mnemonic = if raw & 0x8000_0000 != 0 { "adrp" } else { "adr" };
            return make(
                mnemonic,
                InstructionCategory::Move,
                vec![OperandInfo::register(rd, 64), OperandInfo::immediate(target as i64)],
            );
        }

        // ADD/SUB immediate, including ADDS/SUBS and CMP/CMN aliases. The
        // optional shift is imm12 << 12. Rd/Rn 31 means SP, except that a
        // flag-setting form with Rd=31 is CMP/CMN and writes no register.
        if raw & 0x1f80_0000 == 0x1100_0000 {
            let is_sub = raw & 0x4000_0000 != 0;
            let sets_flags = raw & 0x2000_0000 != 0;
            let mut imm = ((raw >> 10) & 0xfff) as i64;
            if raw & 0x0040_0000 != 0 {
                imm <<= 12;
            }
            if sets_flags && rd == 31 {
                return make_width(
                    if is_sub { "cmp" } else { "cmn" },
                    InstructionCategory::Compare,
                    vec![
                        OperandInfo::register_sp(rn, width),
                        OperandInfo::immediate(imm),
                    ],
                    width,
                    true,
                );
            }
            let mnemonic = match (is_sub, sets_flags) {
                (false, false) => "add",
                (false, true) => "adds",
                (true, false) => "sub",
                (true, true) => "subs",
            };
            return make_width(
                mnemonic,
                InstructionCategory::Arithmetic,
                vec![
                    OperandInfo::register_sp(rd, width),
                    OperandInfo::register_sp(rn, width),
                    OperandInfo::immediate(imm),
                ],
                width,
                sets_flags,
            );
        }

        // Logical immediate (AND/ORR/EOR/ANDS, TST alias), with the ARM
        // bitmask-immediate encoding fully decoded.
        if raw & 0x1f80_0000 == 0x1200_0000 {
            let opc = (raw >> 29) & 0x3;
            let n = (raw >> 22) & 1;
            let immr = (raw >> 16) & 0x3f;
            let imms = (raw >> 10) & 0x3f;
            if let Some(imm) = decode_bitmask_immediate(sf, n, immr, imms) {
                if opc == 3 && rd == 31 {
                    return make_width(
                        "tst",
                        InstructionCategory::Compare,
                        vec![
                            OperandInfo::register_sp(rn, width),
                            OperandInfo::immediate(imm as i64),
                        ],
                        width,
                        true,
                    );
                }
                let mnemonic = match opc {
                    0 => "and",
                    1 => "orr",
                    2 => "eor",
                    _ => "ands",
                };
                return make_width(
                    mnemonic,
                    InstructionCategory::Logical,
                    vec![
                        OperandInfo::register_sp(rd, width),
                        OperandInfo::register_sp(rn, width),
                        OperandInfo::immediate(imm as i64),
                    ],
                    width,
                    opc == 3,
                );
            }
        }

        // Move wide: MOVN/MOVZ/MOVK. MOVK keeps the other 16-bit fields, so
        // its operand records the field value and shift separately.
        if raw & 0x1f80_0000 == 0x1280_0000 {
            let opc = (raw >> 29) & 0x3;
            let hw = ((raw >> 21) & 0x3) as u8;
            if width == 32 && hw > 1 {
                return make("unknown", InstructionCategory::Unknown, vec![]);
            }
            let imm16 = ((raw >> 5) & 0xffff) as u64;
            let shift = hw * 16;
            let (mnemonic, value) = match opc {
                0 => {
                    let mask = if width == 64 { u64::MAX } else { 0xffff_ffff };
                    ("movn", !(imm16 << shift) & mask)
                }
                2 => ("movz", imm16 << shift),
                3 => ("movk", imm16),
                _ => return make("unknown", InstructionCategory::Unknown, vec![]),
            };
            let mut imm = OperandInfo::immediate(value as i64);
            imm.shift_kind = Some(ShiftKind::Lsl);
            imm.shift_amount = shift;
            return make_width(
                mnemonic,
                InstructionCategory::Move,
                vec![OperandInfo::register(rd, width), imm],
                width,
                false,
            );
        }

        // Bitfield: SBFM/BFM/UBFM. Aliases such as LSL/LSR/ASR/SXTW/UXTB are
        // intentionally kept in this canonical form for codegen.
        if raw & 0x1f80_0000 == 0x1300_0000 {
            let opc = (raw >> 29) & 0x3;
            let n = (raw >> 22) & 1;
            let immr = ((raw >> 16) & 0x3f) as u8;
            let imms = ((raw >> 10) & 0x3f) as u8;
            if opc != 3 && n == u32::from(sf) && immr < width && imms < width {
                let mnemonic = match opc {
                    0 => "sbfm",
                    1 => "bfm",
                    _ => "ubfm",
                };
                return make_width(
                    mnemonic,
                    InstructionCategory::Shift,
                    vec![
                        OperandInfo::register(rd, width),
                        OperandInfo::register(rn, width),
                        OperandInfo::immediate(immr as i64),
                        OperandInfo::immediate(imms as i64),
                    ],
                    width,
                    false,
                );
            }
        }

        // EXTR (ROR alias when Rn == Rm).
        if raw & 0x7f80_0000 == 0x1380_0000 && raw & 0x0020_0000 == 0 {
            let n = (raw >> 22) & 1;
            let imms = ((raw >> 10) & 0x3f) as u8;
            if n == u32::from(sf) && imms < width {
                return make_width(
                    if rn == rm { "ror" } else { "extr" },
                    InstructionCategory::Shift,
                    vec![
                        OperandInfo::register(rd, width),
                        OperandInfo::register(rn, width),
                        OperandInfo::register(rm, width),
                        OperandInfo::immediate(imms as i64),
                    ],
                    width,
                    false,
                );
            }
        }

        // Load/store pair: signed-offset, pre-index, and post-index forms.
        // imm7 is signed and scaled by the access size.
        let pair = match raw & 0xffc0_0000 {
            0xa940_0000 => Some(("ldp", 64, false, false)),
            0xa900_0000 => Some(("stp", 64, false, false)),
            0xa9c0_0000 => Some(("ldp", 64, true, false)),
            0xa980_0000 => Some(("stp", 64, true, false)),
            0xa8c0_0000 => Some(("ldp", 64, true, true)),
            0xa880_0000 => Some(("stp", 64, true, true)),
            0x2940_0000 => Some(("ldp", 32, false, false)),
            0x2900_0000 => Some(("stp", 32, false, false)),
            0x29c0_0000 => Some(("ldp", 32, true, false)),
            0x2980_0000 => Some(("stp", 32, true, false)),
            0x28c0_0000 => Some(("ldp", 32, true, true)),
            0x2880_0000 => Some(("stp", 32, true, true)),
            _ => None,
        };
        if let Some((mnemonic, pair_width, writeback, post_index)) = pair {
            let rt2 = ((raw >> 10) & 0x1f) as u8;
            let access_bytes = (pair_width / 8) as u8;
            let offset = sign_extend(((raw >> 15) & 0x7f) as u64, 7) * access_bytes as i64;
            let mut mem = OperandInfo::memory(rn, offset, access_bytes);
            mem.writeback = writeback;
            mem.post_index = post_index;
            return make_width(
                mnemonic,
                InstructionCategory::LoadStore,
                vec![
                    OperandInfo::register(rd, pair_width),
                    OperandInfo::register(rt2, pair_width),
                    mem,
                ],
                pair_width,
                false,
            );
        }

        // LDR literal (and PRFM literal).
        match raw & 0xff00_0000 {
            0x1800_0000 | 0x5800_0000 | 0x9800_0000 | 0xd800_0000 => {
                let offset = sign_extend(((raw >> 5) & 0x7_ffff) as u64, 19) * 4;
                let target = addr.wrapping_add(offset as u64);
                let (mnemonic, dest_width, access_bytes, sign_extend_load) =
                    match raw & 0xff00_0000 {
                        0x1800_0000 => ("ldr", 32, 4, false),
                        0x5800_0000 => ("ldr", 64, 8, false),
                        0x9800_0000 => ("ldrsw", 64, 4, true),
                        _ => ("prfm", 64, 8, false),
                    };
                let mut mem = OperandInfo::blank(OperandKind::Memory);
                mem.imm = Some(target as i64);
                mem.access_bytes = access_bytes;
                mem.sign_extend = sign_extend_load;
                return make_width(
                    mnemonic,
                    InstructionCategory::LoadStore,
                    vec![OperandInfo::register(rd, dest_width), mem],
                    dest_width,
                    false,
                );
            }
            _ => {}
        }

        // Exclusive/atomic forms are recognized but routed to fallback/host
        // handling; pretending a plain load/store is atomic would be wrong.
        if raw & 0x3f00_0000 == 0x0800_0000 {
            let mnemonic = if raw & 0x0040_0000 != 0 {
                if raw & 0x8000 != 0 { "ldaxr" } else { "ldxr" }
            } else if raw & 0x8000 != 0 {
                "stlxr"
            } else {
                "stxr"
            };
            return make(
                mnemonic,
                InstructionCategory::Atomic,
                vec![
                    OperandInfo::register(rd, 64),
                    OperandInfo::memory(rn, 0, 8),
                ],
            );
        }
        // LSE atomics share the load/store top bits but have bit21 set and a
        // non-register-offset low field.
        if raw & 0x3f20_0000 == 0x3820_0000 && (raw >> 10) & 0x3 != 0x2 {
            return make(
                "atomic",
                InstructionCategory::Atomic,
                vec![
                    OperandInfo::register(rd, 64),
                    OperandInfo::register(rm, 64),
                    OperandInfo::memory(rn, 0, 8),
                ],
            );
        }

        // Single-register load/store: unsigned immediate.
        if raw & 0x3f00_0000 == 0x3900_0000 {
            let size = raw >> 30;
            let opc = (raw >> 22) & 0x3;
            if let Some(spec) = load_store_spec(size, opc, false) {
                let offset = (((raw >> 10) & 0xfff) as i64) << size;
                let mut mem = OperandInfo::memory(rn, offset, spec.access_bytes);
                mem.sign_extend = spec.sign_extend;
                return make_width(
                    spec.mnemonic,
                    InstructionCategory::LoadStore,
                    vec![OperandInfo::register(rd, spec.register_width), mem],
                    spec.register_width,
                    false,
                );
            }
        }

        // Single-register load/store: unscaled, pre/post-index, register
        // offset. imm9 is signed; register offset carries extend/shift info.
        if raw & 0x3f00_0000 == 0x3800_0000 {
            let size = raw >> 30;
            let opc = (raw >> 22) & 0x3;
            let mode = (raw >> 10) & 0x3;
            if let Some(spec) = load_store_spec(size, opc, mode == 0x0) {
                let mut mem = if mode == 0x2 {
                    let option = (raw >> 13) & 0x7;
                    let scaled = raw & 0x1000 != 0;
                    let extend = ExtendKind::from_option(option);
                    let mut mem = OperandInfo::memory(rn, 0, spec.access_bytes);
                    mem.reg = Some(rm);
                    mem.width = extend.source_width();
                    mem.extend_kind = Some(extend);
                    mem.shift_kind = Some(ShiftKind::Lsl);
                    mem.shift_amount = if scaled { size as u8 } else { 0 };
                    mem
                } else {
                    let offset = sign_extend(((raw >> 12) & 0x1ff) as u64, 9);
                    let mut mem = OperandInfo::memory(rn, offset, spec.access_bytes);
                    mem.writeback = mode == 0x1 || mode == 0x3;
                    mem.post_index = mode == 0x1;
                    mem
                };
                mem.sign_extend = spec.sign_extend;
                return make_width(
                    spec.mnemonic,
                    InstructionCategory::LoadStore,
                    vec![OperandInfo::register(rd, spec.register_width), mem],
                    spec.register_width,
                    false,
                );
            }
        }

        // Logical shifted register: AND/BIC/ORR/ORN/EOR/EON/ANDS/BICS,
        // including MOV/MVN/TST aliases.
        if raw & 0x1f00_0000 == 0x0a00_0000 {
            let opc = (raw >> 29) & 0x3;
            let invert = raw & 0x0020_0000 != 0;
            let shift_kind = shift_kind((raw >> 22) & 0x3);
            let shift_amount = ((raw >> 10) & 0x3f) as u8;
            if shift_amount < width {
                let mut src2 = OperandInfo::register(rm, width);
                src2.shift_kind = Some(shift_kind);
                src2.shift_amount = shift_amount;
                if opc == 3 && rd == 31 {
                    return make_width(
                        "tst",
                        InstructionCategory::Compare,
                        vec![OperandInfo::register(rn, width), src2],
                        width,
                        true,
                    );
                }
                if opc == 1 && !invert && rn == 31 && shift_amount == 0 {
                    return make_width(
                        "mov",
                        InstructionCategory::Move,
                        vec![OperandInfo::register(rd, width), OperandInfo::register(rm, width)],
                        width,
                        false,
                    );
                }
                if opc == 1 && invert && rn == 31 && shift_amount == 0 {
                    return make_width(
                        "mvn",
                        InstructionCategory::Logical,
                        vec![OperandInfo::register(rd, width), OperandInfo::register(rm, width)],
                        width,
                        false,
                    );
                }
                let mnemonic = match (opc, invert) {
                    (0, false) => "and",
                    (0, true) => "bic",
                    (1, false) => "orr",
                    (1, true) => "orn",
                    (2, false) => "eor",
                    (2, true) => "eon",
                    (_, false) => "ands",
                    (_, true) => "bics",
                };
                return make_width(
                    mnemonic,
                    InstructionCategory::Logical,
                    vec![OperandInfo::register(rd, width), OperandInfo::register(rn, width), src2],
                    width,
                    opc == 3,
                );
            }
        }

        // ADD/SUB extended register. Rd/Rn 31 means SP; Rm is extended and
        // optionally shifted left by up to 4.
        if raw & 0x1fe0_0000 == 0x0b20_0000 {
            let is_sub = raw & 0x4000_0000 != 0;
            let sets_flags = raw & 0x2000_0000 != 0;
            let option = (raw >> 13) & 0x7;
            let shift_amount = ((raw >> 10) & 0x7) as u8;
            if shift_amount <= 4 {
                let extend = ExtendKind::from_option(option);
                let mut src2 = OperandInfo::register(rm, extend.source_width());
                src2.extend_kind = Some(extend);
                src2.shift_kind = Some(ShiftKind::Lsl);
                src2.shift_amount = shift_amount;
                if sets_flags && rd == 31 {
                    return make_width(
                        if is_sub { "cmp" } else { "cmn" },
                        InstructionCategory::Compare,
                        vec![OperandInfo::register_sp(rn, width), src2],
                        width,
                        true,
                    );
                }
                let mnemonic = match (is_sub, sets_flags) {
                    (false, false) => "add",
                    (false, true) => "adds",
                    (true, false) => "sub",
                    (true, true) => "subs",
                };
                return make_width(
                    mnemonic,
                    InstructionCategory::Arithmetic,
                    vec![
                        OperandInfo::register_sp(rd, width),
                        OperandInfo::register_sp(rn, width),
                        src2,
                    ],
                    width,
                    sets_flags,
                );
            }
        }

        // ADD/SUB shifted register, including CMP/CMN/NEG aliases.
        if raw & 0x1f20_0000 == 0x0b00_0000 {
            let is_sub = raw & 0x4000_0000 != 0;
            let sets_flags = raw & 0x2000_0000 != 0;
            let shift_kind = shift_kind((raw >> 22) & 0x3);
            let shift_amount = ((raw >> 10) & 0x3f) as u8;
            if shift_amount < width {
                let mut src2 = OperandInfo::register(rm, width);
                src2.shift_kind = Some(shift_kind);
                src2.shift_amount = shift_amount;
                if sets_flags && rd == 31 {
                    return make_width(
                        if is_sub { "cmp" } else { "cmn" },
                        InstructionCategory::Compare,
                        vec![OperandInfo::register(rn, width), src2],
                        width,
                        true,
                    );
                }
                if is_sub && !sets_flags && rn == 31 && shift_amount == 0 {
                    return make_width(
                        "neg",
                        InstructionCategory::Arithmetic,
                        vec![OperandInfo::register(rd, width), OperandInfo::register(rm, width)],
                        width,
                        false,
                    );
                }
                let mnemonic = match (is_sub, sets_flags) {
                    (false, false) => "add",
                    (false, true) => "adds",
                    (true, false) => "sub",
                    (true, true) => "subs",
                };
                return make_width(
                    mnemonic,
                    InstructionCategory::Arithmetic,
                    vec![OperandInfo::register(rd, width), OperandInfo::register(rn, width), src2],
                    width,
                    sets_flags,
                );
            }
        }

        // ADC/SBC (and ADCS/SBCS/NGC).
        if raw & 0x1fe0_0000 == 0x1a00_0000 {
            let is_sub = raw & 0x4000_0000 != 0;
            let sets_flags = raw & 0x2000_0000 != 0;
            if is_sub && sets_flags && rn == 31 {
                return make_width(
                    "ngc",
                    InstructionCategory::Arithmetic,
                    vec![OperandInfo::register(rd, width), OperandInfo::register(rm, width)],
                    width,
                    true,
                );
            }
            let mnemonic = match (is_sub, sets_flags) {
                (false, false) => "adc",
                (false, true) => "adcs",
                (true, false) => "sbc",
                (true, true) => "sbcs",
            };
            return make_width(
                mnemonic,
                InstructionCategory::Arithmetic,
                vec![
                    OperandInfo::register(rd, width),
                    OperandInfo::register(rn, width),
                    OperandInfo::register(rm, width),
                ],
                width,
                sets_flags,
            );
        }

        // Conditional select family.
        if raw & 0x1fe0_0000 == 0x1a80_0000 {
            let op = raw & 0x4000_0000 != 0;
            let op2 = (raw >> 10) & 0x3;
            let mnemonic = match (op, op2) {
                (false, 0) => "csel",
                (false, 1) => "csinc",
                (true, 0) => "csinv",
                (true, 1) => "csneg",
                _ => return make("unknown", InstructionCategory::Unknown, vec![]),
            };
            let mut insn = make_width(
                mnemonic,
                InstructionCategory::Move,
                vec![
                    OperandInfo::register(rd, width),
                    OperandInfo::register(rn, width),
                    OperandInfo::register(rm, width),
                ],
                width,
                false,
            );
            insn.condition = Some(((raw >> 12) & 0xf) as u8);
            return insn;
        }

        // Data-processing (2 source): UDIV/SDIV and register shifts.
        if raw & 0x7fe0_0000 == 0x1ac0_0000 {
            let opcode = (raw >> 10) & 0x3f;
            let (mnemonic, category) = match opcode {
                2 => ("udiv", InstructionCategory::Arithmetic),
                3 => ("sdiv", InstructionCategory::Arithmetic),
                8 => ("lslv", InstructionCategory::Shift),
                9 => ("lsrv", InstructionCategory::Shift),
                10 => ("asrv", InstructionCategory::Shift),
                11 => ("rorv", InstructionCategory::Shift),
                _ => return make("unknown", InstructionCategory::Unknown, vec![]),
            };
            return make_width(
                mnemonic,
                category,
                vec![
                    OperandInfo::register(rd, width),
                    OperandInfo::register(rn, width),
                    OperandInfo::register(rm, width),
                ],
                width,
                false,
            );
        }

        // Data-processing (3 source): MADD/MSUB and long multiply forms.
        if raw & 0x1f00_0000 == 0x1b00_0000 {
            let ra = ((raw >> 10) & 0x1f) as u8;
            let subtract = raw & 0x8000 != 0;
            let op = (raw >> 21) & 0x7;
            let (mnemonic, dest_width, src_width) = match op {
                0 => {
                    if ra == 31 {
                        (if subtract { "mneg" } else { "mul" }, width, width)
                    } else {
                        (if subtract { "msub" } else { "madd" }, width, width)
                    }
                }
                1 if sf => {
                    if ra == 31 {
                        (if subtract { "smnegl" } else { "smull" }, 64, 32)
                    } else {
                        (if subtract { "smsubl" } else { "smaddl" }, 64, 32)
                    }
                }
                2 if sf && !subtract && ra == 31 => ("smulh", 64, 64),
                5 if sf => {
                    if ra == 31 {
                        (if subtract { "umnegl" } else { "umull" }, 64, 32)
                    } else {
                        (if subtract { "umsubl" } else { "umaddl" }, 64, 32)
                    }
                }
                6 if sf && !subtract && ra == 31 => ("umulh", 64, 64),
                _ => return make("unknown", InstructionCategory::Unknown, vec![]),
            };
            return make_width(
                mnemonic,
                InstructionCategory::Arithmetic,
                vec![
                    OperandInfo::register(rd, dest_width),
                    OperandInfo::register(rn, src_width),
                    OperandInfo::register(rm, src_width),
                    OperandInfo::register(ra, dest_width),
                ],
                dest_width,
                false,
            );
        }

        // Data-processing (1 source) common integer forms.
        let dp1 = match raw & 0xffff_fc00 {
            0xdac0_0000 | 0x5ac0_0000 => Some("rbit"),
            0xdac0_0400 | 0x5ac0_0400 => Some("rev16"),
            0xdac0_0800 => Some("rev32"),
            0xdac0_0c00 | 0x5ac0_0800 => Some("rev"),
            0xdac0_1000 | 0x5ac0_1000 => Some("clz"),
            0xdac0_1400 | 0x5ac0_1400 => Some("cls"),
            _ => None,
        };
        if let Some(mnemonic) = dp1 {
            return make_width(
                mnemonic,
                InstructionCategory::Arithmetic,
                vec![OperandInfo::register(rd, width), OperandInfo::register(rn, width)],
                width,
                false,
            );
        }

        make("unknown", InstructionCategory::Unknown, vec![])
    }

    pub fn is_statically_recompilable(&self, insn: &DecodedInstruction) -> bool {
        !matches!(
            insn.category,
            InstructionCategory::Unknown
                | InstructionCategory::Syscall
                | InstructionCategory::ExternalCall
                | InstructionCategory::Atomic
                | InstructionCategory::System
        )
    }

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
                InstructionCategory::System => report.system += 1,
                InstructionCategory::Unknown => report.unknown += 1,
            }
        }
        report.total = instructions.len();
        report
    }
}

struct LoadStoreSpec {
    mnemonic: &'static str,
    register_width: u8,
    access_bytes: u8,
    sign_extend: bool,
}

fn load_store_spec(size: u32, opc: u32, unscaled: bool) -> Option<LoadStoreSpec> {
    let spec = match (size, opc) {
        (0, 0) => ("strb", 32, 1, false),
        (0, 1) => ("ldrb", 32, 1, false),
        (0, 2) => ("ldrsb", 64, 1, true),
        (0, 3) => ("ldrsb", 32, 1, true),
        (1, 0) => ("strh", 32, 2, false),
        (1, 1) => ("ldrh", 32, 2, false),
        (1, 2) => ("ldrsh", 64, 2, true),
        (1, 3) => ("ldrsh", 32, 2, true),
        (2, 0) => ("str", 32, 4, false),
        (2, 1) => ("ldr", 32, 4, false),
        (2, 2) => ("ldrsw", 64, 4, true),
        (3, 0) => ("str", 64, 8, false),
        (3, 1) => ("ldr", 64, 8, false),
        (3, 2) => ("prfm", 64, 8, false),
        _ => return None,
    };
    let mnemonic = if unscaled {
        match spec.0 {
            "strb" => "sturb",
            "ldrb" => "ldurb",
            "ldrsb" => "ldursb",
            "strh" => "sturh",
            "ldrh" => "ldurh",
            "ldrsh" => "ldursh",
            "str" => "stur",
            "ldr" => "ldur",
            "ldrsw" => "ldursw",
            "prfm" => "prfum",
            other => other,
        }
    } else {
        spec.0
    };
    Some(LoadStoreSpec {
        mnemonic,
        register_width: spec.1,
        access_bytes: spec.2,
        sign_extend: spec.3,
    })
}

fn shift_kind(value: u32) -> ShiftKind {
    match value & 0x3 {
        0 => ShiftKind::Lsl,
        1 => ShiftKind::Lsr,
        2 => ShiftKind::Asr,
        _ => ShiftKind::Ror,
    }
}

fn sign_extend(value: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    (((value << shift) as i64) >> shift) as i64
}

/// Decode an ARM64 logical bitmask immediate. Returns the value already
/// masked to the destination width.
fn decode_bitmask_immediate(sf: bool, n: u32, immr: u32, imms: u32) -> Option<u64> {
    if !sf && n != 0 {
        return None;
    }
    let combined = (n << 6) | ((!imms) & 0x3f);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros();
    if len < 1 {
        return None;
    }
    let levels = (1u32 << len) - 1;
    if imms & levels == levels {
        return None;
    }
    let s = imms & levels;
    let r = immr & levels;
    let element_size = 1u32 << len;
    let mut element = if s == 63 { u64::MAX } else { (1u64 << (s + 1)) - 1 };
    if element_size < 64 {
        let mask = (1u64 << element_size) - 1;
        element &= mask;
        element = ((element >> r) | (element << ((element_size - r) & (element_size - 1)))) & mask;
        let mut value = 0u64;
        let mut shift = 0;
        while shift < 64 {
            value |= element << shift;
            shift += element_size;
        }
        element = value;
    } else {
        element = element.rotate_right(r);
    }
    Some(if sf { element } else { element & 0xffff_ffff })
}

#[derive(Default, Clone, Debug)]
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
    pub system: usize,
    pub unknown: usize,
}

impl CoverageReport {
    pub fn supported(&self) -> usize {
        self.total
            .saturating_sub(self.unknown)
            .saturating_sub(self.syscall)
            .saturating_sub(self.external_call)
            .saturating_sub(self.atomic)
            .saturating_sub(self.system)
    }

    pub fn coverage_percent(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.supported() as f64 / self.total as f64) * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(raw: u32) -> DecodedInstruction {
        Arm64Decoder::new().decode(raw, 0x1_0000_4000)
    }

    #[test]
    fn decodes_stack_pair_pre_and_post_index() {
        // stp x20, x19, [sp, #-0x20]!
        let stp = decode(0xa9be_4ff4);
        assert_eq!(stp.mnemonic, "stp");
        assert_eq!(stp.operands[2].mem_base, Some(31));
        assert_eq!(stp.operands[2].mem_offset, Some(-0x20));
        assert!(stp.operands[2].writeback);
        assert!(!stp.operands[2].post_index);

        // ldp x20, x19, [sp], #0x20
        let ldp = decode(0xa8c2_4ff4);
        assert_eq!(ldp.mnemonic, "ldp");
        assert_eq!(ldp.operands[2].mem_offset, Some(0x20));
        assert!(ldp.operands[2].writeback);
        assert!(ldp.operands[2].post_index);
    }

    #[test]
    fn decodes_conditional_branch_and_compare_aliases() {
        // b.lt 0x100004038 from 0x10000401c
        let branch = Arm64Decoder::new().decode(0x5400_00eb, 0x1_0000_401c);
        assert_eq!(branch.mnemonic, "b.cond");
        assert_eq!(branch.condition, Some(11));
        assert_eq!(branch.operands[0].imm, Some(0x1_0000_4038));

        // cmp x1, #1 (not sub xzr, x1, #1)
        let cmp = decode(0xf100_043f);
        assert_eq!(cmp.mnemonic, "cmp");
        assert_eq!(cmp.category, InstructionCategory::Compare);
        assert!(cmp.sets_flags);

        // subs x20, x0, #2
        let subs = decode(0xf100_0814);
        assert_eq!(subs.mnemonic, "subs");
        assert!(subs.sets_flags);
    }

    #[test]
    fn decodes_adr_adrp_and_literal_load() {
        // adrp x9, 0x100008000 at 0x1000040ac
        let adrp = Arm64Decoder::new().decode(0x9000_0029, 0x1_0000_40ac);
        assert_eq!(adrp.mnemonic, "adrp");
        assert_eq!(adrp.operands[1].imm, Some(0x1_0000_8000));

        // adr x9, #16204 at 0x1000040bc
        let adr = Arm64Decoder::new().decode(0x1001_fa69, 0x1_0000_40bc);
        assert_eq!(adr.mnemonic, "adr");
        assert_eq!(adr.operands[1].imm, Some(0x1_0000_8008));

        // ldr x0, 0x100008000 at 0x100004110
        let ldr = Arm64Decoder::new().decode(0x5801_f780, 0x1_0000_4110);
        assert_eq!(ldr.mnemonic, "ldr");
        assert_eq!(ldr.operands[1].imm, Some(0x1_0000_8000));
        assert_eq!(ldr.operands[1].access_bytes, 8);
    }

    #[test]
    fn decodes_bitmask_immediate_and_tst() {
        // tst x0, #0x8000000000000000
        let tst = decode(0xf241_001f);
        assert_eq!(tst.mnemonic, "tst");
        assert_eq!(tst.operands[1].imm, Some(i64::MIN));

        // and x0, x1, #0xff
        let and = decode(0x9240_1c20);
        assert_eq!(and.mnemonic, "and");
        assert_eq!(and.operands[2].imm, Some(0xff));
    }

    #[test]
    fn decodes_move_wide_forms() {
        // mov x9, #-1 is MOVN, not MOVZ #0.
        let movn = decode(0x9280_0009);
        assert_eq!(movn.mnemonic, "movn");
        assert_eq!(movn.operands[1].imm, Some(-1));

        // movk x0, #0x1234, lsl #16
        let movk = decode(0xf2a2_4680);
        assert_eq!(movk.mnemonic, "movk");
        assert_eq!(movk.operands[1].imm, Some(0x1234));
        assert_eq!(movk.operands[1].shift_amount, 16);
    }

    #[test]
    fn decodes_common_load_store_forms() {
        // ldrsw x9, [x0], #4
        let ldrsw = decode(0xb880_4409);
        assert_eq!(ldrsw.mnemonic, "ldrsw");
        assert_eq!(ldrsw.operands[1].mem_offset, Some(4));
        assert!(ldrsw.operands[1].writeback);
        assert!(ldrsw.operands[1].post_index);
        assert_eq!(ldrsw.operands[1].access_bytes, 4);
        assert!(ldrsw.operands[1].sign_extend);

        // str w10, [x9, x8, lsl #2]
        let str_reg = decode(0xb828_792a);
        assert_eq!(str_reg.mnemonic, "str");
        assert_eq!(str_reg.operands[1].mem_base, Some(9));
        assert_eq!(str_reg.operands[1].reg, Some(8));
        assert_eq!(str_reg.operands[1].shift_amount, 2);

        // ldrb w0, [x1, #4]
        let ldrb = decode(0x3940_1020);
        assert_eq!(ldrb.mnemonic, "ldrb");
        assert_eq!(ldrb.operands[1].mem_offset, Some(4));

        // ldur x0, [x1, #-8]
        let ldur = decode(0xf85f_8020);
        assert_eq!(ldur.mnemonic, "ldur");
        assert_eq!(ldur.operands[1].mem_offset, Some(-8));
    }

    #[test]
    fn decodes_csel_mul_and_register_branches() {
        // csel x10, x10, x11, gt
        let csel = decode(0x9a8b_c14a);
        assert_eq!(csel.mnemonic, "csel");
        assert_eq!(csel.condition, Some(12));

        // mul w10, w8, w8
        let mul = decode(0x1b08_7d0a);
        assert_eq!(mul.mnemonic, "mul");
        assert_eq!(mul.width, 32);
        assert_eq!(mul.operands[3].reg, Some(31));

        assert_eq!(decode(0xd61f_0200).mnemonic, "br");
        assert_eq!(decode(0xd63f_0200).mnemonic, "blr");
        assert_eq!(decode(0xd65f_03c0).mnemonic, "ret");
    }

    #[test]
    fn decodes_cbz_tbz_and_shifted_immediate() {
        assert_eq!(decode(0xb400_0040).mnemonic, "cbz");
        let tbnz = decode(0xb7ff_f9a0);
        assert_eq!(tbnz.mnemonic, "tbnz");
        assert_eq!(tbnz.operands[1].imm, Some(63));

        // add x0, sp, #1, lsl #12
        let add = decode(0x9140_07e0);
        assert_eq!(add.mnemonic, "add");
        assert!(add.operands[1].is_sp);
        assert_eq!(add.operands[2].imm, Some(0x1000));
    }
}
