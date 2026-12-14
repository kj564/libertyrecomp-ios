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

pub mod apk;
pub mod dex;
pub mod macho_loader;
pub mod arm64_decoder;
pub mod wasm_codegen;
#[cfg(target_arch = "wasm32")]
pub mod host_bridge;
pub mod interpreter;
pub mod recompiler;
pub mod abi;

pub use macho_loader::MachOLoader;
pub use arm64_decoder::Arm64Decoder;
pub use wasm_codegen::WasmCodegen;
#[cfg(target_arch = "wasm32")]
pub use host_bridge::HostBridge;
pub use interpreter::FallbackInterpreter;
pub use recompiler::{HybridRecompiler, RecompileResult};

/// Log to the browser console on wasm32, stderr on host (tests/CLI).
#[cfg(target_arch = "wasm32")]
pub(crate) fn log_info(msg: &str) {
    web_sys::console::log_1(&msg.into());
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn log_info(msg: &str) {
    eprintln!("{}", msg);
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn log_warn(msg: &str) {
    web_sys::console::warn_1(&msg.into());
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn log_warn(msg: &str) {
    eprintln!("WARN: {}", msg);
}
