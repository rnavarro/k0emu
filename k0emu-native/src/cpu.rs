//! The 78K/0 core.  Mirrors k0emu/processor.py instruction for instruction:
//! same operand fetch order, same cycle counts, same flag rules.  Anything
//! it cannot do exactly -- an access to a device (non-plain) address, an
//! opcode not ported yet, an odd sfrp/saddrp/addr16p -- returns `Exit::Py`
//! *before committing anything*: the instruction's writes are journaled and
//! rolled back, and Python executes that one instruction instead.

/// What the bus would do at an address, as seen by the core.
pub const KIND_DEVICE: u8 = 0; // anything not plain: Python must do it
pub const KIND_RAM: u8 = 1; // plain MemoryDevice, writable
pub const KIND_ROM: u8 = 2; // plain MemoryDevice, not writable: writes dropped
pub const KIND_READ: u8 = 3; // plain reads (plain_read device), writes -> Python
pub const KIND_INTC: u8 = 4; // the slice's interrupt controller register (off = register)

/// Journal buffer id for the interrupt controller's registers.
const INTC_BUF: u8 = 255;

pub const PSW_ADDRESS: u16 = 0xFF1E;
pub const SP_ADDRESS: u16 = 0xFF1C;
pub const REGISTERS_BASE: u16 = 0xFEF8;
pub const BRK_VECTOR_ADDRESS: u16 = 0x003E;

pub const CY: u8 = 0x01;
pub const ISP: u8 = 0x02;
pub const RBS0: u8 = 0x08;
pub const AC: u8 = 0x10;
pub const RBS1: u8 = 0x20;
pub const Z: u8 = 0x40;
pub const IE: u8 = 0x80;

pub const RUNNING: u32 = 0;
pub const HALTED: u32 = 1;

/// Register numbers as processor.py's Registers / RegisterPairs.
pub const X: u8 = 0;
pub const A: u8 = 1;
pub const C: u8 = 2;
pub const B: u8 = 3;
pub const E: u8 = 4;
pub const D: u8 = 5;
pub const L: u8 = 6;
pub const H: u8 = 7;
pub const AX: u8 = 0;
pub const BC: u8 = 1;
pub const DE: u8 = 2;
pub const HL: u8 = 3;

/// The instruction cannot be completed natively; nothing was committed.
#[derive(Debug)]
pub struct Py;

pub type R<T> = Result<T, Py>;

/// The bus's address map, per address.
pub struct Map<'a> {
    pub kind: &'a [u8],
    pub buf: &'a [u8],
    pub off: &'a [u32],
    pub hs: &'a [u8],
}

pub struct Cpu<'a> {
    pub map: Map<'a>,
    pub bufs: Vec<&'a mut [u8]>,
    pub pc: u16,
    pub inst: u64,
    pub delayed: bool,
    pub halt_pending: bool,
    pub run_state: u32,
    journal: Vec<(u8, u32, u8)>, // (buffer, offset, old value)
    /// The due-path slice, when in use (see dslice.rs).
    pub sl: Option<crate::dslice::Slice<'a>>,
    intc_dirty0: u32,
}

impl<'a> Cpu<'a> {
    pub fn new(map: Map<'a>, bufs: Vec<&'a mut [u8]>, sl: Option<crate::dslice::Slice<'a>>) -> Self {
        Cpu {
            map,
            bufs,
            pc: 0,
            inst: 0,
            delayed: false,
            halt_pending: false,
            run_state: RUNNING,
            journal: Vec::with_capacity(16),
            sl,
            intc_dirty0: 0,
        }
    }

    // -- memory -----------------------------------------------------------

    #[inline]
    fn plain_read(&mut self, a: u16) -> R<u8> {
        let i = a as usize;
        match self.map.kind[i] {
            KIND_DEVICE => self.to_python(i),
            KIND_INTC => self.intc_access(i, None).map_err(|e| self.note(i, e)),
            _ => {
                let b = self.map.buf[i] as usize;
                Ok(self.bufs[b][self.map.off[i] as usize])
            }
        }
    }

    /// An access Python must make: note the address (and that it is a
    /// device's) for the exit statistics.
    #[cold]
    fn to_python<T>(&mut self, i: usize) -> R<T> {
        if let Some(s) = self.sl.as_mut() {
            s.c.py_cause = crate::dslice::PY_DEVICE;
            s.c.py_addr = i as i32;
        }
        Err(Py)
    }

    #[cold]
    fn note(&mut self, i: usize, e: Py) -> Py {
        if let Some(s) = self.sl.as_mut() {
            s.c.py_addr = i as i32;
        }
        e
    }

    /// A CPU access to an interrupt controller register, natively: Bus.read
    /// / Bus.write of a sync_on_access register in due-only mode, where only
    /// the native devices are brought up to date (see dslice.rs for when the
    /// Python devices may be left behind).
    fn intc_access(&mut self, i: usize, write: Option<u8>) -> R<u8> {
        let reg = self.map.off[i] as usize;
        let s = match self.sl.as_mut() {
            Some(s) => s,
            None => return Err(Py),
        };
        if !s.may_access(reg, write.is_some()) {
            return Err(Py);
        }
        if s.sync_natives().is_err() {
            return Err(Py);
        }
        let regs = match s.regs.as_deref_mut() {
            Some(r) => r,
            None => return Err(Py),
        };
        let old = regs[reg];
        if let Some(v) = write {
            self.journal.push((INTC_BUF, reg as u32, old));
            regs[reg] = v;
            s.c.intc_dirty = 1;
        }
        if s.reschedule_natives().is_err() {
            return Err(Py);
        }
        Ok(old)
    }

    #[inline]
    fn plain_write(&mut self, a: u16, v: u8) -> R<()> {
        let i = a as usize;
        match self.map.kind[i] {
            KIND_RAM => {
                let b = self.map.buf[i];
                let o = self.map.off[i];
                let old = self.bufs[b as usize][o as usize];
                self.journal.push((b, o, old));
                self.bufs[b as usize][o as usize] = v;
                Ok(())
            }
            KIND_ROM => Ok(()), // MemoryDevice(writable=False).write: no effect
            KIND_INTC => self.intc_access(i, Some(v)).map(|_| ()).map_err(|e| self.note(i, e)),
            _ => self.to_python(i),
        }
    }

    /// bus.read(address): no cycles.
    #[inline]
    pub fn read_memory(&mut self, a: u16) -> R<u8> {
        self.plain_read(a)
    }

    /// bus.write(address, value): no cycles.
    #[inline]
    pub fn write_memory(&mut self, a: u16, v: u8) -> R<()> {
        self.plain_write(a, v)
    }

    pub fn read_memory_word(&mut self, a: u16) -> R<u16> {
        let lo = self.read_memory(a)? as u16;
        let hi = self.read_memory(a.wrapping_add(1))? as u16;
        Ok((hi << 8) | lo)
    }

    /// _bus_read: 1 clock, +1 off the high-speed RAM, + the device's wait
    /// clocks (0 for plain memory).
    #[inline]
    pub fn bus_read(&mut self, a: u16) -> R<u8> {
        let v = self.plain_read(a)?;
        self.inst += if self.map.hs[a as usize] != 0 { 1 } else { 2 };
        Ok(v)
    }

    /// _bus_write: as _bus_read.
    #[inline]
    pub fn bus_write(&mut self, a: u16, v: u8) -> R<()> {
        self.plain_write(a, v)?;
        self.inst += if self.map.hs[a as usize] != 0 { 1 } else { 2 };
        Ok(())
    }

    /// Undo every write of the current instruction.
    pub fn rollback(&mut self) {
        while let Some((b, o, old)) = self.journal.pop() {
            if b == INTC_BUF {
                if let Some(regs) = self.sl.as_mut().and_then(|s| s.regs.as_deref_mut()) {
                    regs[o as usize] = old;
                }
            } else {
                self.bufs[b as usize][o as usize] = old;
            }
        }
        // A native device brought up to date by a rolled-back access stays
        // so (idempotent: Python's sync finds it current); the controller's
        // registers and dirty flag are restored.
        let d0 = self.intc_dirty0;
        if let Some(s) = self.sl.as_mut() {
            s.c.intc_dirty = d0;
        }
    }

    pub fn begin_instruction(&mut self) {
        self.journal.clear();
        if let Some(s) = self.sl.as_ref() {
            self.intc_dirty0 = s.c.intc_dirty;
        }
    }

    // -- instruction stream -------------------------------------------------

    #[inline]
    pub fn consume_byte(&mut self) -> R<u8> {
        self.inst += 1;
        let v = self.plain_read(self.pc)?;
        self.pc = self.pc.wrapping_add(1);
        Ok(v)
    }

    pub fn consume_word(&mut self) -> R<u16> {
        let lo = self.consume_byte()? as u16;
        let hi = self.consume_byte()? as u16;
        Ok(lo | (hi << 8))
    }

    pub fn consume_addr16(&mut self) -> R<u16> {
        self.consume_word()
    }

    pub fn consume_addr16p(&mut self) -> R<u16> {
        let a = self.consume_word()?;
        if a & 1 != 0 {
            return Err(Py); // Python raises
        }
        Ok(a)
    }

    pub fn check_hold(&mut self, a: u16) {
        if a == PSW_ADDRESS || (0xFFE0..=0xFFEA).contains(&a) {
            self.delayed = true;
        }
    }

    pub fn consume_sfr(&mut self) -> R<u16> {
        let a = 0xFF00 | self.consume_byte()? as u16;
        self.check_hold(a);
        Ok(a)
    }

    pub fn consume_sfrp(&mut self) -> R<u16> {
        let a = 0xFF00 | self.consume_byte()? as u16;
        if a & 1 != 0 {
            return Err(Py);
        }
        self.check_hold(a);
        self.check_hold(a.wrapping_add(1));
        Ok(a)
    }

    pub fn saddr(low: u8) -> u16 {
        let a = 0xFE00 + low as u16;
        if low < 0x20 {
            a + 0x100
        } else {
            a
        }
    }

    pub fn consume_saddr(&mut self) -> R<u16> {
        let a = Self::saddr(self.consume_byte()?);
        self.check_hold(a);
        Ok(a)
    }

    pub fn consume_saddrp(&mut self) -> R<u16> {
        let a = Self::saddr(self.consume_byte()?);
        if a & 1 != 0 {
            return Err(Py);
        }
        self.check_hold(a);
        self.check_hold(a.wrapping_add(1));
        Ok(a)
    }

    pub fn resolve_rel(pc: u16, displacement: u8) -> u16 {
        pc.wrapping_add(displacement as i8 as i16 as u16)
    }

    // -- PSW, SP, registers (plain memory, guaranteed by the caller) ---------

    #[inline]
    pub fn read_psw(&mut self) -> R<u8> {
        Ok(self.read_memory(PSW_ADDRESS)? & 0xFB)
    }

    #[inline]
    pub fn write_psw(&mut self, v: u8) -> R<()> {
        self.write_memory(PSW_ADDRESS, v & 0xFB)
    }

    pub fn read_sp(&mut self) -> R<u16> {
        let lo = self.read_memory(SP_ADDRESS)? as u16;
        let hi = self.read_memory(SP_ADDRESS + 1)? as u16;
        Ok(lo | (hi << 8))
    }

    pub fn write_sp(&mut self, v: u16) -> R<()> {
        self.write_memory(SP_ADDRESS, v as u8)?;
        self.write_memory(SP_ADDRESS + 1, (v >> 8) as u8)
    }

    #[inline]
    fn reg_address(&mut self, r: u8) -> R<u16> {
        let psw = self.read_psw()?;
        let rb = (((psw & RBS0) >> 3) + ((psw & RBS1) >> 4)) as u16;
        Ok(REGISTERS_BASE - rb * 8 + r as u16)
    }

    #[inline]
    pub fn reg(&mut self, r: u8) -> R<u8> {
        let a = self.reg_address(r)?;
        self.read_memory(a)
    }

    #[inline]
    pub fn set_reg(&mut self, r: u8, v: u8) -> R<()> {
        let a = self.reg_address(r)?;
        self.write_memory(a, v)
    }

    pub fn rp(&mut self, p: u8) -> R<u16> {
        let a = self.reg_address(p << 1)?;
        let lo = self.read_memory(a)? as u16;
        let hi = self.read_memory(a + 1)? as u16;
        Ok(lo | (hi << 8))
    }

    pub fn set_rp(&mut self, p: u8, v: u16) -> R<()> {
        let a = self.reg_address(p << 1)?;
        self.write_memory(a, v as u8)?;
        self.write_memory(a + 1, (v >> 8) as u8)
    }

    /// write_rb: select register bank 0..3 (two PSW writes, as Python).
    pub fn write_rb(&mut self, value: u8) -> R<()> {
        let rbs0 = (value & 1) << 3;
        let rbs1 = (value & 2) << 4;
        let psw = self.read_psw()? & !(RBS0 | RBS1);
        self.write_psw(psw)?;
        let psw = self.read_psw()? | (rbs0 | rbs1);
        self.write_psw(psw)
    }

    pub fn update_psw_z(&mut self, value: u8) -> R<()> {
        let psw = self.read_psw()? & !Z;
        self.write_psw(psw)?;
        if value == 0 {
            let psw = self.read_psw()? | Z;
            self.write_psw(psw)?;
        }
        Ok(())
    }

    // -- stack ----------------------------------------------------------------

    pub fn push(&mut self, v: u8) -> R<()> {
        let sp = self.read_sp()?.wrapping_sub(1);
        self.write_sp(sp)?;
        self.inst += 1;
        self.write_memory(sp, v)
    }

    pub fn pop(&mut self) -> R<u8> {
        let sp = self.read_sp()?;
        self.inst += 1;
        let v = self.read_memory(sp)?;
        self.write_sp(sp.wrapping_add(1))?;
        Ok(v)
    }

    pub fn push_word(&mut self, v: u16) -> R<()> {
        self.push((v >> 8) as u8)?;
        self.push(v as u8)
    }

    pub fn pop_word(&mut self) -> R<u16> {
        let lo = self.pop()? as u16;
        let hi = self.pop()? as u16;
        Ok((hi << 8) + lo)
    }

    // -- ALU (processor.py _operation_*) --------------------------------------

    pub fn op_add(&mut self, a: u8, b: u8) -> R<u8> {
        let mut psw = self.read_psw()? & !(Z | AC | CY);
        if (a & 0x0F) + (b & 0x0F) > 0x0F {
            psw |= AC;
        }
        let sum = a as u16 + b as u16;
        if sum > 0xFF {
            psw |= CY;
        }
        let r = sum as u8;
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_addc(&mut self, a: u8, b: u8) -> R<u8> {
        let mut psw = self.read_psw()?;
        let carry = psw & CY;
        psw &= !(Z | AC | CY);
        if (a & 0x0F) + (b & 0x0F) + carry > 0x0F {
            psw |= AC;
        }
        let sum = a as u16 + b as u16 + carry as u16;
        if sum > 0xFF {
            psw |= CY;
        }
        let r = sum as u8;
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_sub(&mut self, a: u8, b: u8) -> R<u8> {
        let mut psw = self.read_psw()? & !(Z | AC | CY);
        if ((a & 0x0F) as i16 - (b & 0x0F) as i16) & 0x10 != 0 {
            psw |= AC;
        }
        let d = a as i16 - b as i16;
        if d < 0 {
            psw |= CY;
        }
        let r = d as u8;
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_subc(&mut self, a: u8, b: u8) -> R<u8> {
        let mut psw = self.read_psw()?;
        let carry = (psw & CY) as i16;
        psw &= !(Z | AC | CY);
        if ((a & 0x0F) as i16 - (b & 0x0F) as i16 - carry) & 0x10 != 0 {
            psw |= AC;
        }
        let d = a as i16 - b as i16 - carry;
        if d < 0 {
            psw |= CY;
        }
        let r = d as u8;
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_addw(&mut self, a: u16, b: u16) -> R<u16> {
        let mut psw = self.read_psw()? & !(Z | AC | CY);
        let sum = a as u32 + b as u32;
        if sum > 0xFFFF {
            psw |= CY;
        }
        let r = sum as u16;
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_subw(&mut self, a: u16, b: u16) -> R<u16> {
        let mut psw = self.read_psw()? & !(Z | AC | CY);
        let d = a as i32 - b as i32;
        if d < 0 {
            psw |= CY;
        }
        let r = d as u16;
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_inc(&mut self, v: u8) -> R<u8> {
        let mut psw = self.read_psw()? & !(Z | AC);
        if v & 0x0F == 0x0F {
            psw |= AC;
        }
        let r = v.wrapping_add(1);
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_dec(&mut self, v: u8) -> R<u8> {
        let mut psw = self.read_psw()? & !(Z | AC);
        if v & 0x0F == 0 {
            psw |= AC;
        }
        let r = v.wrapping_sub(1);
        if r == 0 {
            psw |= Z;
        }
        self.write_psw(psw)?;
        Ok(r)
    }

    pub fn op_or(&mut self, a: u8, b: u8) -> R<u8> {
        let r = a | b;
        self.update_psw_z(r)?;
        Ok(r)
    }

    pub fn op_and(&mut self, a: u8, b: u8) -> R<u8> {
        let r = a & b;
        self.update_psw_z(r)?;
        Ok(r)
    }

    pub fn op_xor(&mut self, a: u8, b: u8) -> R<u8> {
        let r = a ^ b;
        self.update_psw_z(r)?;
        Ok(r)
    }

    pub fn op_bt(&mut self, value: u8, bit: u8, disp: u8) {
        if value & (1 << bit) != 0 {
            self.pc = Self::resolve_rel(self.pc, disp);
        }
    }

    pub fn op_bf(&mut self, value: u8, bit: u8, disp: u8) {
        if value & (1 << bit) == 0 {
            self.pc = Self::resolve_rel(self.pc, disp);
        }
    }

    pub fn op_btclr(&mut self, value: u8, bit: u8, disp: u8) -> u8 {
        if value & (1 << bit) != 0 {
            self.pc = Self::resolve_rel(self.pc, disp);
        }
        value & !(1 << bit)
    }

    pub fn op_xor1(src: u8, sb: u8, dest: u8, db: u8) -> u8 {
        let s = src & (1 << sb) != 0;
        let d = dest & (1 << db) != 0;
        if s == d {
            dest & !(1 << db)
        } else {
            dest | (1 << db)
        }
    }

    pub fn op_or1(src: u8, sb: u8, dest: u8, db: u8) -> u8 {
        if src & (1 << sb) != 0 || dest & (1 << db) != 0 {
            dest | (1 << db)
        } else {
            dest
        }
    }

    pub fn op_and1(src: u8, sb: u8, dest: u8, db: u8) -> u8 {
        if src & (1 << sb) != 0 && dest & (1 << db) != 0 {
            dest | (1 << db)
        } else {
            dest & !(1 << db)
        }
    }

    pub fn op_mov1(src: u8, sb: u8, dest: u8, db: u8) -> u8 {
        if src & (1 << sb) != 0 {
            dest | (1 << db)
        } else {
            dest & !(1 << db)
        }
    }

    pub fn based_hl_imm(&mut self, imm: u8) -> R<u16> {
        Ok(self.rp(HL)?.wrapping_add(imm as u16))
    }

    pub fn based_hl_b(&mut self) -> R<u16> {
        let hl = self.rp(HL)?;
        let b = self.reg(B)?;
        Ok(hl.wrapping_add(b as u16))
    }

    pub fn based_hl_c(&mut self) -> R<u16> {
        let hl = self.rp(HL)?;
        let c = self.reg(C)?;
        Ok(hl.wrapping_add(c as u16))
    }
}

/// processor.py _reg / _regpair / _bit.
#[inline]
pub fn reg_of(op: u8) -> u8 {
    op & 0b111
}
#[inline]
pub fn regpair_of(op: u8) -> u8 {
    (op >> 1) & 0b11
}
#[inline]
pub fn bit_of(op: u8) -> u8 {
    (op & 0b0111_0000) >> 4
}
