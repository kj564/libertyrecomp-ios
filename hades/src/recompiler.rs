// Hybrid Recompiler — Core engine combining static recompilation + fallback
//
// This is the main orchestrator that ties together:
//   1. Mach-O Loader (parse .ipa binary)
//   2. ARM64 Decoder (decode instructions)
//   3. WASM Codegen (static recompilation of supported instructions)
//   4. Fallback Interpreter (handle unsupported instructions)
//   5. Host Bridge (syscall, ObjC, external calls)
//
// Pipeline:
//   .ipa → MachOLoader → Arm64Decoder → HybridRecompiler → WasmCodegen + FallbackInterpreter
//   Output: WASM module ready to execute in browser

use crate::macho_loader::MachOLoader;
use crate::arm64_decoder::{Arm64Decoder, CoverageReport};
use crate::wasm_codegen::WasmCodegen;
use crate::interpreter::FallbackInterpreter;

pub struct HybridRecompiler {
    pub loader: MachOLoader,
    pub decoder: Arm64Decoder,
    pub fallback: FallbackInterpreter,
    pub coverage: Option<CoverageReport>,
}

pub struct RecompileResult {
    pub wasm_bytes: Vec<u8>,
    pub coverage: CoverageReport,
    pub fallback_report: String,
    pub function_count: usize,
    pub instruction_count: usize,
}

impl HybridRecompiler {
    /// Create a new recompiler from raw Mach-O binary data
    pub fn from_binary(data: &[u8]) -> Result<Self, String> {
        let loader = MachOLoader::from_bytes(data)?;

        // Check for FairPlay encryption
        if loader.is_encrypted() {
            return Err(
                "Binary is encrypted (FairPlay DRM). \
                 Only decrypted binaries can be recompiled. \
                 Use a binary built with Xcode or a decrypted IPA."
                    .into(),
            );
        }

        Ok(Self {
            loader,
            decoder: Arm64Decoder::new(),
            fallback: FallbackInterpreter::new(),
            coverage: None,
        })
    }

    /// Run the full recompilation pipeline
    pub fn recompile(&mut self, memory_pages: u32) -> Result<RecompileResult, String> {
        // 1. Get __TEXT,__text section (executable code)
        let text_section = self.loader.get_text_section()
            .ok_or("No __TEXT,__text section found")?;

        let text_bytes = self.loader.get_section_bytes(text_section)
            .ok_or("Failed to read __text section bytes")?;

        let base_vaddr = self.loader.base_vaddr;

        // 2. Decode all ARM64 instructions
        let instructions = self.decoder.decode_stream(&text_bytes, text_section.addr);

        let instruction_count = instructions.len();

        // 3. Analyze coverage (how many instructions we can statically recompile)
        let coverage = self.decoder.analyze_coverage(&instructions);
        self.coverage = Some(coverage.clone());

        crate::log_info(
            &format!(
                "Hades: Decoded {} instructions. Coverage: {:.1}% ({} supported, {} unknown, {} syscall, {} external, {} atomic, {} system)",
                instruction_count,
                coverage.coverage_percent(),
                coverage.supported(),
                coverage.unknown,
                coverage.syscall,
                coverage.external_call,
                coverage.atomic,
                coverage.system
            )
        );

        // 4. Count fallback instances (for statistics)
        self.fallback.fallback_count = 0;
        self.fallback.fallback_mnemonics.clear();
        for insn in &instructions {
            if self.fallback.should_fallback(insn) {
                self.fallback.fallback_count += 1;
                self.fallback.fallback_mnemonics.insert(insn.mnemonic.clone());
            }
        }

        // 5. Generate WASM module with the Mach-O image mapped into linear
        // memory and PC initialized to the real entry point.
        let mapped_segments = self.loader.mapped_segments();
        let codegen = WasmCodegen::new(memory_pages);
        let wasm_bytes = codegen.build_with_image(
            &instructions,
            base_vaddr,
            self.loader.entry_point,
            &mapped_segments,
        );

        // 6. Get function count
        let functions = self.loader.get_functions();
        let function_count = functions.len();

        crate::log_info(
            &format!(
                "Hades: Generated WASM module ({} bytes, {} functions, {} fallback mnemonics)",
                wasm_bytes.len(),
                function_count,
                self.fallback.fallback_mnemonics.len()
            )
        );

        Ok(RecompileResult {
            wasm_bytes,
            coverage,
            fallback_report: self.fallback.report(),
            function_count,
            instruction_count,
        })
    }

    /// Get a human-readable analysis report
    pub fn analysis_report(&self) -> String {
        let mut report = String::new();

        report.push_str("═══ Hades Recompiler Analysis ═══\n\n");

        // Binary info
        report.push_str(&format!("Base vaddr: 0x{:016x}\n", self.loader.base_vaddr));
        report.push_str(&format!("Entry point: 0x{:016x}\n", self.loader.entry_point));
        report.push_str(&format!("Segments: {}\n", self.loader.segments.len()));
        report.push_str(&format!("Sections: {}\n", self.loader.sections.len()));
        report.push_str(&format!("Symbols: {}\n", self.loader.symbols.len()));
        report.push_str(&format!("Functions: {}\n", self.loader.get_functions().len()));
        report.push_str(&format!("Encrypted (cryptid): {}\n", self.loader.cryptid));
        report.push_str(&format!("Dylibs ({}): {}\n\n", self.loader.libs.len(), self.loader.libs.join(", ")));

        // Segment info
        report.push_str("Segments:\n");
        for seg in &self.loader.segments {
            report.push_str(&format!(
                "  {:16} vmaddr=0x{:016x} vmsize=0x{:x} fileoff=0x{:x} filesize=0x{:x}\n",
                seg.name, seg.vmaddr, seg.vmsize, seg.fileoff, seg.filesize
            ));
        }

        // Section info
        report.push_str("\nSections:\n");
        for sect in &self.loader.sections {
            report.push_str(&format!(
                "  {}.{} addr=0x{:016x} size=0x{:x} kind={:?}\n",
                sect.segname, sect.sectname, sect.addr, sect.size, sect.kind
            ));
        }

        // Coverage report
        if let Some(cov) = &self.coverage {
            report.push_str(&format!("\nInstruction Coverage: {:.1}%\n", cov.coverage_percent()));
            report.push_str(&format!("  Total instructions: {}\n", cov.total));
            report.push_str(&format!("  Arithmetic: {}\n", cov.arithmetic));
            report.push_str(&format!("  Logical: {}\n", cov.logical));
            report.push_str(&format!("  Move: {}\n", cov.move_));
            report.push_str(&format!("  Compare: {}\n", cov.compare));
            report.push_str(&format!("  Branch: {}\n", cov.branch));
            report.push_str(&format!("  Load/Store: {}\n", cov.load_store));
            report.push_str(&format!("  Shift: {}\n", cov.shift));
            report.push_str(&format!("  Convert: {}\n", cov.convert));
            report.push_str(&format!("  NOP: {}\n", cov.nop));
            report.push_str(&format!("  Syscall: {}\n", cov.syscall));
            report.push_str(&format!("  External call: {}\n", cov.external_call));
            report.push_str(&format!("  Atomic (fallback): {}\n", cov.atomic));
            report.push_str(&format!("  System (fallback): {}\n", cov.system));
            report.push_str(&format!("  Unknown (fallback): {}\n", cov.unknown));
        }

        // Fallback report
        report.push_str(&format!("\n{}\n", self.fallback.report()));

        report
    }
}
