//! Phase 0 boundary spike: the cost of calls from PyPy (cffi, ABI mode)
//! into a Rust cdylib.

use std::slice;

#[no_mangle]
pub extern "C" fn k0n_noop() -> u32 {
    0
}

/// Sum of `len` bytes at `buf` (a call carrying a buffer).
///
/// # Safety
/// `buf` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn k0n_sum(buf: *const u8, len: usize) -> u32 {
    if buf.is_null() {
        return 0;
    }
    let data = slice::from_raw_parts(buf, len);
    data.iter().map(|&b| b as u32).sum()
}

/// Stand-in for run(): `steps` iterations of a small read-modify-write over
/// a shared 64 KiB buffer, returning the steps done.
///
/// # Safety
/// `mem` must point to 65536 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn k0n_run(mem: *mut u8, pc: u32, steps: u64) -> u64 {
    if mem.is_null() {
        return 0;
    }
    let m = slice::from_raw_parts_mut(mem, 0x10000);
    let mut pc = (pc & 0xFFFF) as usize;
    for _ in 0..steps {
        let v = m[pc].wrapping_add(1);
        m[pc] = v;
        pc = (pc + 1 + (v as usize & 3)) & 0xFFFF;
    }
    steps
}
