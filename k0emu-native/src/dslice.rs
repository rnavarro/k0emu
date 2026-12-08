//! The due-path slice (docs/engine-slice.md): due points at which only
//! native devices and the lazy interrupt controller are due are handled here,
//! without returning to Python.
//!
//! Python's Bus (due-only mode) stays the scheduler of record.  At run entry
//! Python fills a `SliceC` with what the pass needs -- the native entries'
//! synced and due points, the earliest due of the Python devices, the
//! interrupt controller's registers and lazy state -- and reads it back at
//! every exit.  The pass is `Bus._tick_due_only` for that case: due entries
//! are caught up to the instruction's start, then the due entries and the
//! controller are ticked with the instruction's cycles in registration
//! order, and the due entries' next_due is re-read.
//!
//! A native entry is a device in another library (a board's), reached
//! through that library's device API (k0emu-engine's `export_device_api!`):
//! `k0e_dev_tick`, `k0e_dev_effects`, `k0e_dev_due`.

use std::ffi::c_void;

/// Absolute "never" (k0emu.bus._NEVER).
pub const NEVER: u64 = 1 << 62;

const EFFECT_INTERRUPT: i64 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Effect {
    pub kind: i64,
    pub a: i64,
    pub b: i64,
}

pub type TickFn = unsafe extern "C" fn(*mut c_void, i64, *const i64, usize, *mut usize) -> i32;
pub type EffectsFn = unsafe extern "C" fn(*mut c_void, *mut usize) -> *const Effect;
pub type DueFn = unsafe extern "C" fn(*mut c_void, *const i64, usize, *mut i64) -> i32;

/// One native device (cffi struct of the same layout).
#[repr(C)]
pub struct Entry {
    pub handle: *mut c_void,
    pub tick: Option<TickFn>,
    pub effects: Option<EffectsFn>,
    pub due: Option<DueFn>,
    /// Absolute cycle the device is current to (Bus._synced).
    pub synced: u64,
    /// Absolute cycle it is due (Bus._abs_due), NEVER for None.
    pub abs_due: u64,
    /// Registration order (Bus._order).
    pub order: u32,
    /// Interrupt controller source its interrupt 0 sets; -1: unconnected.
    pub source: i32,
    /// The fPRS ratio the device's tick and next_due read.
    pub ratio_num: i64,
    pub ratio_den: i64,
}

/// The slice's state for one run (cffi struct of the same layout).
#[repr(C)]
pub struct SliceC {
    /// Absolute cycle at which `owed` is 0 (Bus._elapsed).
    pub elapsed: u64,
    /// Earliest absolute due of the Python devices: a due point reaching it
    /// returns to Python.
    pub py_due: u64,
    /// The lazy interrupt controller's 12 registers; null without one.
    pub regs: *mut u8,
    pub intc_order: u32,
    /// Its `_dirty`.
    pub intc_dirty: u32,
    /// Its `_result`: source index, or -1 for None; and its priority.
    pub result: i32,
    pub result_high: u32,
    /// `bus.pending_interrupt`: source index or -1 (its priority is the
    /// state's pending_high).
    pub pending: i32,
    pub nsources: u32,
    /// Per source, in default priority order: IF register offset and bit.
    pub src_offset: *const u8,
    pub src_bit: *const u8,
    pub nentries: u32,
    pub entries: *mut Entry,
    /// Out: due passes handled natively.
    pub passes: u64,
    /// Out: the entry whose device call failed, for EXIT_DEVICE.
    pub failed: i32,
    /// Earliest absolute interrupt horizon of the lazily ticked Python
    /// devices: an IF access at or after it must flush them (Python).
    pub py_horizon: u64,
    /// Shadow check: an IF access that could be native exits instead, with
    /// `shadow_hit` set, for Python to verify the skip.
    pub shadow: u32,
    pub shadow_hit: u32,
    /// Out: controller register accesses handled natively.
    pub accesses: u64,
    /// Interrupt dispatch: 0 returns to Python (EXIT_DISPATCH), 1 natively.
    pub dispatch: u32,
    /// Dispatches made natively, as (source index, total cycles) pairs, for
    /// Python to count (`acknowledged`) and log (`dispatch_log`).
    pub log: *mut u64,
    pub log_cap: u32,
    pub log_len: u32,
    /// Per source: its vector address (plain-readable, checked by Python).
    pub src_vector: *const u16,
    /// Out, for an EXIT_PY: why (PY_*) and the address, or -1.
    pub py_cause: u32,
    pub py_addr: i32,
}

pub const PY_OTHER: u32 = 0; // an opcode not ported, or a non-memory reason
pub const PY_DEVICE: u32 = 1; // a Python device's address
pub const PY_HORIZON: u32 = 2; // an IF access past a Python device's horizon
pub const PY_MASK: u32 = 3; // an MK/PR write
pub const PY_SHADOW: u32 = 4; // the shadow check

/// Borrowed views of a SliceC's arrays for the duration of one run.
pub struct Slice<'a> {
    pub c: &'a mut SliceC,
    pub regs: Option<&'a mut [u8]>,
    pub offsets: &'a [u8],
    pub bits: &'a [u8],
    pub entries: &'a mut [Entry],
    pub pending_high: bool,
    /// The run's owed count, kept here while an instruction executes (a
    /// native controller access flushes it, setting `flushed`).
    pub owed: u64,
    pub flushed: bool,
}

pub struct DeviceFailed;

const MAX_PASS: usize = 16;

impl<'a> Slice<'a> {
    /// Whether a CPU access to controller register `reg` may be native.
    /// MK/PR writes change which requests are dispatchable, which Python
    /// devices' next_due reads: Python reschedules them.  An IF access must
    /// flush the Python devices once one of them may have raised a request.
    pub fn may_access(&mut self, reg: usize, write: bool) -> bool {
        if reg >= 12 || self.regs.is_none() {
            self.c.py_cause = PY_OTHER;
            return false;
        }
        if write && reg >= 4 {
            self.c.py_cause = PY_MASK;
            return false;
        }
        if reg < 4 {
            if self.c.elapsed + self.owed >= self.c.py_horizon {
                self.c.py_cause = PY_HORIZON;
                return false;
            }
            if self.c.shadow != 0 {
                self.c.shadow_hit = 1;
                self.c.py_cause = PY_SHADOW;
                return false;
            }
        }
        true
    }

    /// Bus._sync_for_access for the native devices: each is ticked up to
    /// now; elapsed becomes now and owed 0.
    pub fn sync_natives(&mut self) -> Result<(), DeviceFailed> {
        let now = self.c.elapsed + self.owed;
        for i in 0..self.entries.len() {
            let prior = now - self.entries[i].synced.min(now);
            if prior != 0 {
                self.tick_entry(i, prior)?;
                self.entries[i].synced = now;
            }
        }
        self.c.elapsed = now;
        self.owed = 0;
        self.flushed = true;
        Ok(())
    }

    /// Bus.reschedule for the native devices.
    pub fn reschedule_natives(&mut self) -> Result<(), DeviceFailed> {
        for i in 0..self.entries.len() {
            let synced = self.entries[i].synced;
            self.reread_due(i, synced)?;
        }
        self.c.accesses += 1;
        Ok(())
    }

    /// Whether the pending interrupt can be dispatched natively now.
    pub fn may_dispatch(&self) -> bool {
        self.c.dispatch != 0 && self.c.pending >= 0 && self.regs.is_some()
            && self.c.log_len < self.c.log_cap
    }

    /// bus.acknowledge_interrupt(pending): the controller's
    /// acknowledge_interrupt (counted and logged), then no interrupt pending.
    /// Returns (vector index, high priority).
    pub fn acknowledge(&mut self, total: u64) -> (usize, bool) {
        let s = self.c.pending as usize;
        let high = self.pending_high;
        unsafe {
            let at = self.c.log.add(2 * self.c.log_len as usize);
            *at = s as u64;
            *at.add(1) = total;
        }
        self.c.log_len += 1;
        if let Some(regs) = self.regs.as_deref_mut() {
            regs[self.offsets[s] as usize] &= !self.bits[s];
        }
        self.c.intc_dirty = 1;
        self.c.pending = -1;
        self.pending_high = false;
        (s, high)
    }

    pub fn vector(&self, source: usize) -> u16 {
        unsafe { *self.c.src_vector.add(source) }
    }

    pub fn pending(&self) -> bool {
        self.c.pending >= 0
    }

    /// The controller's lazy_next_due() is 0: it would post on a tick.
    fn intc_due(&self) -> bool {
        self.regs.is_some() && self.c.pending < 0 && (self.c.intc_dirty != 0 || self.c.result >= 0)
    }

    /// Bus._due for the current elapsed/owed: the owed count at which the
    /// next due point is.
    pub fn due_rel(&self, owed: u64) -> u64 {
        let mut d = self.c.py_due;
        for e in self.entries.iter() {
            d = d.min(e.abs_due);
        }
        if self.intc_due() {
            d = d.min(self.c.elapsed + owed);
        }
        d.saturating_sub(self.c.elapsed)
    }

    fn set_request(&mut self, source: i32) {
        if let Some(regs) = self.regs.as_deref_mut() {
            let s = source as usize;
            regs[self.offsets[s] as usize] |= self.bits[s];
            self.c.intc_dirty = 1;
        }
    }

    fn dispatchable(&self, source: i32) -> bool {
        match (&self.regs, source) {
            (Some(regs), s) if s >= 0 => {
                let s = s as usize;
                regs[self.offsets[s] as usize + 4] & self.bits[s] == 0
            }
            _ => true,
        }
    }

    fn tick_entry(&mut self, i: usize, cycles: u64) -> Result<(), DeviceFailed> {
        let (handle, tick, effects, source, inp) = {
            let e = &self.entries[i];
            (e.handle, e.tick, e.effects, e.source, [e.ratio_num, e.ratio_den])
        };
        let (tick, effects) = match (tick, effects) {
            (Some(t), Some(f)) => (t, f),
            _ => return self.fail(i),
        };
        let mut n: usize = 0;
        if unsafe { tick(handle, cycles as i64, inp.as_ptr(), inp.len(), &mut n) } != 0 {
            return self.fail(i);
        }
        if n == 0 {
            return Ok(());
        }
        let mut len: usize = 0;
        let p = unsafe { effects(handle, &mut len) };
        if p.is_null() {
            return self.fail(i);
        }
        let fx: Vec<Effect> = unsafe { std::slice::from_raw_parts(p, len) }.to_vec();
        for f in fx {
            // Only interrupt 0 is wired; anything else (a report for
            // Python) cannot be applied in a native pass.
            if f.kind != EFFECT_INTERRUPT || f.a != 0 || source < 0 {
                return self.fail(i);
            }
            self.set_request(source);
        }
        Ok(())
    }

    fn reread_due(&mut self, i: usize, end: u64) -> Result<(), DeviceFailed> {
        let (handle, due, source, num, den) = {
            let e = &self.entries[i];
            (e.handle, e.due, e.source, e.ratio_num, e.ratio_den)
        };
        let due = match due {
            Some(d) => d,
            None => return self.fail(i),
        };
        let inp = [num, den, self.dispatchable(source) as i64];
        let mut out: i64 = -1;
        if unsafe { due(handle, inp.as_ptr(), inp.len(), &mut out) } != 0 {
            return self.fail(i);
        }
        self.entries[i].abs_due = if out < 0 { NEVER } else { end.saturating_add(out as u64).min(NEVER) };
        Ok(())
    }

    fn fail(&mut self, i: usize) -> Result<(), DeviceFailed> {
        self.c.failed = i as i32;
        Err(DeviceFailed)
    }

    /// The interrupt controller's tick (InterruptControllerDevice.tick).
    fn intc_tick(&mut self) {
        if self.c.pending >= 0 {
            return;
        }
        if self.c.intc_dirty == 0 {
            self.c.pending = self.c.result;
            self.pending_high = self.c.result_high != 0;
            return;
        }
        let regs = match self.regs.as_deref() {
            Some(r) => r,
            None => return,
        };
        let mut best: i32 = -1;
        let mut high = false;
        for s in 0..self.offsets.len() {
            let o = self.offsets[s] as usize;
            let b = self.bits[s];
            if regs[o] & b == 0 || regs[o + 4] & b != 0 {
                continue;
            }
            if regs[o + 8] & b == 0 {
                best = s as i32;
                high = true;
                break;
            }
            if best < 0 {
                best = s as i32;
            }
        }
        self.c.intc_dirty = 0;
        self.c.result = best;
        self.c.result_high = high as u32;
        self.c.pending = best;
        self.pending_high = high;
    }

    /// True if the due point at `end` is a Python one (a Python device is
    /// due): the pass must run in Python.
    pub fn python_due(&self, end: u64) -> bool {
        self.c.py_due <= end
    }

    /// Bus._tick_due_only for a due point at which no Python device is due.
    /// `now` is the instruction's start, `end` = now + cycles.  On return
    /// elapsed is `end` (owed is 0).
    pub fn pass(&mut self, now: u64, end: u64) -> Result<(), DeviceFailed> {
        let cycles = end - now;
        let mut due = [0usize; MAX_PASS];
        let mut ndue = 0;
        for (i, e) in self.entries.iter().enumerate() {
            if e.abs_due <= end {
                if ndue == MAX_PASS {
                    return self.fail(i);
                }
                due[ndue] = i;
                ndue += 1;
            }
        }
        for &i in &due[..ndue] {
            let prior = now - self.entries[i].synced.min(now);
            if prior != 0 {
                self.tick_entry(i, prior)?;
            }
            self.entries[i].synced = now;
        }
        // The pass: the due entries and the controller, in registration
        // order.  (No eager devices: the native core is not used with any.)
        let mut order = [(0u32, usize::MAX); MAX_PASS + 1];
        let mut n = 0;
        for &i in &due[..ndue] {
            order[n] = (self.entries[i].order, i);
            n += 1;
        }
        if self.regs.is_some() {
            order[n] = (self.c.intc_order, usize::MAX);
            n += 1;
        }
        order[..n].sort_unstable();
        self.c.elapsed = end;
        for &(_, i) in &order[..n] {
            if i == usize::MAX {
                self.intc_tick();
            } else {
                self.tick_entry(i, cycles)?;
                self.entries[i].synced = end;
            }
        }
        for &i in &due[..ndue] {
            self.reread_due(i, end)?;
        }
        self.c.passes += 1;
        Ok(())
    }
}
