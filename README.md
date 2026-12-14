# Hades — Mach-O ARM64 → WASM Static Recompiler

> Run .ipa files natively in the browser without sideloading.

**Live:** https://kj564.github.io/libertyrecomp-ios/

## What is Hades?

Hades is a **static recompiler** that converts Mach-O ARM64 binaries (iOS .ipa files) into WebAssembly modules that run natively in the browser.

### Architecture: Hybrid Pipeline (Opsi 10 + 3 + 2)

```
.ipa file (upload via web)
  ↓
┌─────────────────────────────────────────────────────┐
│ 1. Mach-O Loader (goblin)                           │
│    Parse header, segments, sections, symbols        │
│    Detect FairPlay encryption                       │
├─────────────────────────────────────────────────────┤
│ 2. ARM64 Decoder (bad64)                            │
│    Decode ~1500 ARM64 instructions                  │
│    Classify: static / dynamic / unknown             │
├─────────────────────────────────────────────────────┤
│ 3. Hybrid Recompiler (core engine)                  │
│    ┌─ Static path: ARM64 → WASM (wasm-encoder)     │
│    │   Handles: arithmetic, logical, move, branch,  │
│    │   load/store, shift, compare (50+ mnemonics)   │
│    │                                                │
│    ├─ Fallback path: Interpreter (Opsi 2)          │
│    │   Handles: unknown instructions (no crash)     │
│    │   Future: Unicorn WASM for full ARM64          │
│    │                                                │
│    └─ Host bridge: JavaScript callbacks             │
│        Handles: SVC syscalls, objc_msgSend,         │
│        external symbol calls, I/O                   │
├─────────────────────────────────────────────────────┤
│ 4. WASM Output                                      │
│    Execute generated WASM module in browser         │
│    with WebAssembly.instantiate()                   │
└─────────────────────────────────────────────────────┘
```

## Tech Stack (same as ArtCraft)

| Component | Crate | Purpose |
|---|---|---|
| Mach-O parser | `goblin` | Parse iOS binary format (header, segments, symbols) |
| ARM64 decoder | `bad64` | Disassemble AArch64 instructions |
| WASM codegen | `wasm-encoder` | Generate WebAssembly modules |
| Web framework | `eframe` + `egui` | Browser UI (same as KJ Surf) |
| Build tool | `trunk` | Rust → WASM → browser (same as ArtCraft) |

## ABI Simulation

ARM64 registers → WASM globals:
```
X0-X30  → WASM globals 0-30 (i64, mutable)
SP      → WASM global 31 (i64, mutable)
PC      → WASM global 32 (i64, mutable)
NZCV    → WASM global 33 (i32, mutable)
```

Memory mapping:
```
Mach-O __TEXT (64-bit vaddr) → WASM linear memory (32-bit offset)
Mach-O __DATA (64-bit vaddr) → WASM linear memory (32-bit offset)
```

## Host Bridge (JavaScript)

The WASM module imports these functions from the JavaScript host:

```javascript
// External function call (objc_msgSend, printf, etc.)
window.hades_host_call = (funcId, arg0, arg1) => { ... }

// Syscall handler (SVC #0)
window.hades_host_syscall = (nr, args) => { ... }

// Memory I/O (filesystem, devices)
window.hades_host_mem_read = (addr, len) => { ... }
window.hades_host_mem_write = (addr, val, len) => { ... }
```

## Phase 1 (Current)

- [x] Mach-O parser (goblin integration)
- [x] ARM64 decoder (bad64 integration, 50+ mnemonics)
- [x] WASM codegen (wasm-encoder, basic instruction translation)
- [x] ABI globals (X0-X30, SP, PC, NZCV)
- [x] Host bridge (JS import stubs)
- [x] Fallback interpreter (log + advance PC)
- [x] Web UI (egui: upload, recompile, report)
- [x] CI build (GitHub Actions → GitHub Pages)

## Phase 2 (Next)

- [ ] Control flow structuring (Relooper/Stackifier)
- [ ] Conditional branches (B.eq, B.ne, etc.)
- [ ] More ARM64 instructions (200+ mnemonics)
- [ ] ObjC runtime shim (objc_msgSend, selector lookup)
- [ ] File upload via web UI (drag & drop .ipa)
- [ ] WASM instantiation (run recompiled code)

## Phase 3 (Future)

- [ ] Full ARM64 instruction set (~1500 mnemonics)
- [ ] Unicorn WASM fallback interpreter
- [ ] iOS framework shims (UIKit → Canvas, Metal → WebGL)
- [ ] JIT cache + lazy recompilation (Rosetta 2 style)
- [ ] Multi-threading (SharedArrayBuffer + Web Workers)

## Usage

1. Open https://kj564.github.io/libertyrecomp-ios/
2. Upload a .ipa file (must be decrypted — no FairPlay DRM)
3. Click "Recompile" — Hades parses, decodes, and generates WASM
4. View analysis report (instruction coverage, segment info, symbol table)
5. Click "Run WASM" — execute recompiled binary in browser

## Test Binary

For Phase 1 testing, compile a simple C program to Mach-O ARM64:
```bash
zig cc -target aarch64-macos -o test_binary test.c
```

```c
// test.c
#include <stdio.h>
int main() {
    printf("Hello from Hades!\n");
    return 42;
}
```

## Build

```bash
cd hades
trunk serve    # dev server at http://localhost:8773
trunk build --release  # production build to dist/
```

## License

MIT

## Credits

- **goblin** — m4b/goblin (MIT)
- **bad64** — yrp604/bad64 (Apache-2.0)
- **wasm-encoder** — bytecodealliance/wasm-tools (Apache-2.0)
- **eframe/egui** — emilk/egui (MIT)
- **trunk** — trunk-rs/trunk (MIT/APACHE-2.0)
