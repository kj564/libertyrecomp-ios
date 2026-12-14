// ABI — ARM64 Calling Convention Simulation
//
// iOS ARM64 ABI:
//   X0-X7  = argument registers (8 args)
//   X8     = indirect result location register
//   X9-X15 = temporary registers
//   X16-X17 = IP0/IP1 (intra-procedure call scratch)
//   X18    = platform register (reserved by Apple)
//   X19-X28 = callee-saved registers
//   X29    = frame pointer (FP)
//   X30    = link register (LR)
//   SP     = stack pointer
//   NZCV   = condition flags (Negative, Zero, Carry, oVerflow)
//
// WASM equivalent:
//   - Registers → WASM globals (i64)
//   - Stack → WASM linear memory
//   - NZCV → WASM globals (i32)
//   - PC → WASM global (i64)

use wasm_encoder::GlobalType;
use wasm_encoder::ValType;

pub const NUM_REGISTERS: usize = 31; // X0-X30
pub const SP_REGISTER: usize = 31;  // Stack pointer (separate)

pub struct AbiGlobals {
    pub registers: [(ValType, bool); NUM_REGISTERS + 2], // X0-X30 + SP + PC
    pub nzcv: (ValType, bool), // Condition flags
}

impl AbiGlobals {
    pub fn new() -> Self {
        let mut globals = [(ValType::I64, false); NUM_REGISTERS + 2];

        // X0-X30 (31 general purpose registers, mutable)
        for i in 0..NUM_REGISTERS {
            globals[i] = (ValType::I64, false);
        }

        // SP (stack pointer, mutable)
        globals[NUM_REGISTERS] = (ValType::I64, false);

        // PC (program counter, mutable — used for branch tracking)
        globals[NUM_REGISTERS + 1] = (ValType::I64, false);

        Self {
            registers: globals,
            nzcv: (ValType::I32, false), // NZCV as packed i32
        }
    }

    pub fn register_names() -> &'static [&'static str] {
        &[
            "x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7",
            "x8", "x9", "x10", "x11", "x12", "x13", "x14", "x15",
            "x16", "x17", "x18", "x19", "x20", "x21", "x22", "x23",
            "x24", "x25", "x26", "x27", "x28", "x29", "x30",
            "sp", "pc",
        ]
    }

    pub fn global_index(&self, name: &str) -> Option<usize> {
        Self::register_names().iter().position(|&n| n == name)
    }

    /// Map Mach-O virtual address to WASM linear memory offset.
    /// Mach-O uses 64-bit addresses; WASM MVP uses 32-bit (4GB max).
    /// We map segments sequentially starting at offset 0.
    pub fn map_vaddr_to_wasm(vaddr: u64, base_vaddr: u64) -> u32 {
        ((vaddr - base_vaddr) & 0xFFFFFFFF) as u32
    }
}

/// ARM64 condition flags (NZCV)
#[derive(Clone, Copy, Debug)]
pub struct NzcvFlags {
    pub n: bool, // Negative
    pub z: bool, // Zero
    pub c: bool, // Carry
    pub v: bool, // oVerflow
}

impl NzcvFlags {
    pub fn pack(self) -> i32 {
        let mut packed = 0i32;
        if self.n { packed |= 1 << 31; }
        if self.z { packed |= 1 << 30; }
        if self.c { packed |= 1 << 29; }
        if self.v { packed |= 1 << 28; }
        packed
    }

    pub fn unpack(packed: i32) -> Self {
        Self {
            n: (packed >> 31) & 1 == 1,
            z: (packed >> 30) & 1 == 1,
            c: (packed >> 29) & 1 == 1,
            v: (packed >> 28) & 1 == 1,
        }
    }
}
