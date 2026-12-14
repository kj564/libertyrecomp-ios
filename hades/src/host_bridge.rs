// Host Bridge — JavaScript bridge for syscalls, ObjC, external calls
//
// When the recompiler encounters:
//   - SVC #0 (syscall) → host_syscall()
//   - BL to external symbol (objc_msgSend, etc.) → host_call()
//   - Unknown instruction → host_call() with raw instruction
//
// The JavaScript host handles these via WASM imports.

use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    /// Host bridge: call external function
    /// Called when recompiler hits BL to external symbol or unknown instruction
    #[wasm_bindgen(js_name = "hades_host_call", js_namespace = window)]
    fn hades_host_call(func_id: i32, arg0: i64, arg1: i64) -> i64;

    /// Host bridge: read from host memory (e.g., filesystem)
    #[wasm_bindgen(js_name = "hades_host_mem_read", js_namespace = window)]
    fn hades_host_mem_read(addr: i32, len: i32) -> i64;

    /// Host bridge: write to host memory (e.g., filesystem)
    #[wasm_bindgen(js_name = "hades_host_mem_write", js_namespace = window)]
    fn hades_host_mem_write(addr: i32, val: i64, len: i32);

    /// Host bridge: handle iOS syscall (SVC #0)
    #[wasm_bindgen(js_name = "hades_host_syscall", js_namespace = window)]
    fn hades_host_syscall(nr: i32, args: i64) -> i64;
}

pub struct HostBridge;

impl HostBridge {
    /// Call an external function (e.g., objc_msgSend, printf, malloc)
    pub fn call(func_id: i32, arg0: i64, arg1: i64) -> i64 {
        hades_host_call(func_id, arg0, arg1)
    }

    /// Handle a syscall (SVC #0)
    pub fn syscall(nr: i32, args: i64) -> i64 {
        hades_host_syscall(nr, args)
    }

    /// Read from host memory
    pub fn mem_read(addr: i32, len: i32) -> i64 {
        hades_host_mem_read(addr, len)
    }

    /// Write to host memory
    pub fn mem_write(addr: i32, val: i64, len: i32) {
        hades_host_mem_write(addr, val, len);
    }
}

/// Initialize the host bridge JavaScript side.
/// This function is called from Rust to set up the JS environment.
#[wasm_bindgen]
pub fn hades_init_host() -> bool {
    web_sys::console::log_1(&"Hades: Host bridge initialized".into());
    true
}
