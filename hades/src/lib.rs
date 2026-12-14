// Hades — Core Library
// Mach-O ARM64 → WASM Static Recompiler with Hybrid Fallback
//
// Arsitektur: Opsi 10 (Thin Recompiler) + Opsi 3 (Hybrid) + Opsi 2 (Fallback Interpreter)
//
// Pipeline:
// .ipa → unzip → Mach-O binary → parse (goblin) → decode ARM64 (bad64) →
//   → recompile ke WASM (wasm-encoder) [static path]
//   → fallback interpreter [untuk instruksi langka]
//   → host bridge [untuk syscall, ObjC, external calls]
//   → execute WASM di browser

pub mod macho_loader;
pub mod arm64_decoder;
pub mod wasm_codegen;
pub mod host_bridge;
pub mod interpreter;
pub mod recompiler;
pub mod abi;

pub use macho_loader::MachOLoader;
pub use arm64_decoder::Arm64Decoder;
pub use wasm_codegen::WasmCodegen;
pub use host_bridge::HostBridge;
pub use interpreter::FallbackInterpreter;
pub use recompiler::{HybridRecompiler, RecompileResult};
