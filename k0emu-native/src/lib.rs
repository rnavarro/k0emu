//! k0emu native core: a 78K/0 CPU in Rust, driven from Python (PyPy, cffi in
//! ABI mode).  Python keeps the devices; this crate runs instructions until
//! it must hand control back (see `run`).
//!
//! The only `unsafe` code is in this file: turning the raw pointers Python
//! passes into slices for the duration of one call.  Every export catches
//! panics and reports them as `EXIT_ERROR`; none unwinds into Python.

mod cpu;
mod ops;
mod ops61;
mod ops71;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;

use cpu::{Cpu, Map, CY, HALTED, IE, ISP, RUNNING};

/// run() stopped because a limit was reached: max_steps, until_cycle, or an
/// instruction left pc in the stop set.
pub const EXIT_LIMIT: u32 = 0;
/// The next instruction must run in Python (device access, or an opcode not
/// ported); it has not started.
pub const EXIT_PY: u32 = 1;
/// An instruction ran natively and reached the bus's due point: Python ticks
/// the bus with `last_cycles` and finishes the instruction (halt rewind,
/// interrupt check).  It is not counted in `done`.
pub const EXIT_DUE: u32 = 2;
/// An instruction ran natively (its cycles owed), and an interrupt is to be
/// dispatched after it: Python dispatches it.  Not counted in `done`.
pub const EXIT_DISPATCH: u32 = 3;
/// A panic was caught.  The state is unspecified.
pub const EXIT_ERROR: u32 = 9;

const NONE: u64 = u64::MAX;

/// CPU and run state, shared with Python (cffi struct of the same layout).
#[repr(C)]
pub struct State {
    pub pc: u32,
    pub inst_cycles: u32,
    pub run_state: u32,
    pub interrupt_delayed: u32,
    pub halt_rewind_pending: u32,
    pub pending: u32,
    pub pending_high: u32,
    pub exit_reason: u32,
    pub total_cycles: u64,
    pub owed: u64,
    pub due: u64,
    pub until_cycle: u64,
    pub max_steps: u64,
    pub done: u64,
    pub last_cycles: u64,
}

/// The address map and buffers, shared with Python.
#[repr(C)]
pub struct MapC {
    pub kind: *const u8,
    pub buf: *const u8,
    pub off: *const u32,
    pub hs: *const u8,
    pub bufs: *const *mut u8,
    pub lens: *const u64,
    pub nbufs: u32,
    pub trace: *mut u8,
    pub stop: *const u8,
}

const SPACE: usize = 0x10000;

#[no_mangle]
pub extern "C" fn k0n_version() -> u32 {
    1
}

/// Run instructions until a limit or until Python must take over; see the
/// EXIT_* codes.  `st.done` counts instructions completed natively.
///
/// # Safety
/// `st` and `map` must be valid; every pointer in `map` must point to the
/// number of bytes its field documents, and the buffers must stay alive and
/// unresized for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn k0n_run(st: *mut State, map: *const MapC) -> u32 {
    if st.is_null() || map.is_null() {
        return EXIT_ERROR;
    }
    let st = &mut *st;
    let m = &*map;
    let kind = slice::from_raw_parts(m.kind, SPACE);
    let buf = slice::from_raw_parts(m.buf, SPACE);
    let off = slice::from_raw_parts(m.off, SPACE);
    let hs = slice::from_raw_parts(m.hs, SPACE);
    let n = m.nbufs as usize;
    let ptrs = slice::from_raw_parts(m.bufs, n);
    let lens = slice::from_raw_parts(m.lens, n);
    let mut bufs: Vec<&mut [u8]> = Vec::with_capacity(n);
    for i in 0..n {
        bufs.push(slice::from_raw_parts_mut(ptrs[i], lens[i] as usize));
    }
    let trace = if m.trace.is_null() {
        None
    } else {
        Some(slice::from_raw_parts_mut(m.trace, SPACE))
    };
    let stop = if m.stop.is_null() {
        None
    } else {
        Some(slice::from_raw_parts(m.stop, SPACE))
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let cpu = Cpu::new(Map { kind, buf, off, hs }, bufs);
        run(st, cpu, trace, stop)
    }));
    match result {
        Ok(reason) => reason,
        Err(_) => {
            st.exit_reason = EXIT_ERROR;
            EXIT_ERROR
        }
    }
}

fn run(st: &mut State, mut cpu: Cpu, mut trace: Option<&mut [u8]>, stop: Option<&[u8]>) -> u32 {
    cpu.pc = st.pc as u16;
    cpu.inst = st.inst_cycles as u64;
    cpu.run_state = st.run_state;
    cpu.delayed = st.interrupt_delayed != 0;
    cpu.halt_pending = st.halt_rewind_pending != 0;
    let pending = st.pending != 0;
    let pending_high = st.pending_high != 0;
    let mut total = st.total_cycles;
    let mut owed = st.owed;
    let due = st.due;
    let mut done: u64 = 0;
    let reason;

    loop {
        if done >= st.max_steps {
            reason = EXIT_LIMIT;
            break;
        }
        if st.until_cycle != NONE && total >= st.until_cycle {
            reason = EXIT_LIMIT;
            break;
        }
        // Instruction start: what step() sets before fetching.
        let pc0 = cpu.pc;
        let saved = (cpu.inst, cpu.run_state, cpu.delayed, cpu.halt_pending);
        if let Some(t) = trace.as_deref_mut() {
            t[pc0 as usize] = 1;
        }
        cpu.begin_instruction();
        cpu.run_state = RUNNING;
        cpu.inst = 0;
        if ops::execute(&mut cpu).is_err() {
            cpu.rollback();
            cpu.pc = pc0;
            cpu.inst = saved.0;
            cpu.run_state = saved.1;
            cpu.delayed = saved.2;
            cpu.halt_pending = saved.3;
            reason = EXIT_PY;
            break;
        }
        let c = cpu.inst;
        total += c;
        if owed + c >= due {
            st.last_cycles = c;
            reason = EXIT_DUE;
            break;
        }
        owed += c;
        if cpu.halt_pending {
            cpu.halt_pending = false;
            if !pending {
                cpu.pc = cpu.pc.wrapping_sub(2);
                cpu.run_state = HALTED;
            }
        }
        if cpu.delayed {
            cpu.delayed = false;
        } else if pending {
            // read_psw() cannot fail: PSW is plain memory (checked by Python)
            let psw = cpu.read_psw().unwrap_or(0);
            if psw & IE != 0 && (psw & ISP != 0 || pending_high) {
                reason = EXIT_DISPATCH;
                break;
            }
        }
        done += 1;
        if let Some(s) = stop {
            if s[cpu.pc as usize] != 0 {
                reason = EXIT_LIMIT;
                break;
            }
        }
    }

    let _ = CY;
    st.pc = cpu.pc as u32;
    st.inst_cycles = cpu.inst as u32;
    st.run_state = cpu.run_state;
    st.interrupt_delayed = cpu.delayed as u32;
    st.halt_rewind_pending = cpu.halt_pending as u32;
    st.total_cycles = total;
    st.owed = owed;
    st.done = done;
    st.exit_reason = reason;
    reason
}
