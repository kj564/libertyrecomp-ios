// Fallback Interpreter — For ARM64 instructions not yet supported by static recompiler
//
// When the recompiler encounters an Unknown instruction, instead of crashing,
// it delegates to this interpreter. The interpreter executes the instruction
// using a simple switch-case, then returns control to the WASM code path.
//
// This is the Opsi 2 (Unicorn/Mini-Interpreter) component of the hybrid pipeline.

use crate::arm64_decoder::DecodedInstruction;

pub struct FallbackInterpreter {
    /// Statistics: how many instructions were handled by fallback
    pub fallback_count: u64,
    /// Set of unique mnemonics that triggered fallback (for debugging)
    pub fallback_mnemonics: std::collections::HashSet<String>,
}

impl FallbackInterpreter {
    pub fn new() -> Self {
        Self {
            fallback_count: 0,
            fallback_mnemonics: std::collections::HashSet::new(),
        }
    }

    /// Execute an unknown ARM64 instruction via interpretation.
    /// Returns the new PC value (usually addr + 4).
    pub fn execute(&mut self, insn: &DecodedInstruction, _registers: &mut [i64; 31], _sp: &mut i64, pc: &mut i64) -> i64 {
        self.fallback_count += 1;
        self.fallback_mnemonics.insert(insn.mnemonic.clone());

        // For Phase 1: log and advance PC
        // In production: full ARM64 interpretation here
        //
        // The actual interpretation can be done in two ways:
        // 1. Pure Rust interpretation (this function, extended)
        // 2. Delegate to Unicorn WASM (load instruction into Unicorn, execute)

        crate::log_warn(
            &format!(
                "Hades Fallback: 0x{:08x} at 0x{:016x} ({})",
                insn.raw, insn.addr, insn.mnemonic
            )
        );

        // Advance PC by 4 (standard ARM64 instruction size)
        *pc = (insn.addr + 4) as i64;
        *pc
    }

    /// Check if the fallback interpreter/host bridge should handle this
    /// instruction instead of the static translator.
    pub fn should_fallback(&self, insn: &DecodedInstruction) -> bool {
        matches!(
            insn.category,
            crate::arm64_decoder::InstructionCategory::Unknown
                | crate::arm64_decoder::InstructionCategory::Atomic
                | crate::arm64_decoder::InstructionCategory::System
        )
    }

    /// Get a report of which instructions triggered fallback
    pub fn report(&self) -> String {
        let mnemonics: Vec<String> = self.fallback_mnemonics.iter().cloned().collect();
        format!(
            "Fallback Interpreter Report:\n  Total fallbacks: {}\n  Unique mnemonics: {}\n  Mnemonics: {}",
            self.fallback_count,
            self.fallback_mnemonics.len(),
            mnemonics.join(", ")
        )
    }
}
