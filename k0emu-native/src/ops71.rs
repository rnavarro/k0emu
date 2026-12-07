//! Prefix 0x71 opcode handlers, ported one for one from k0emu/processor.py
//! (_init_opcodes_prefix_0x71).  Same rules as ops.rs: Python's order of
//! fetches, reads and writes, and its cycle counts.

use crate::cpu::*;
use crate::ops::{bitop, BitOp};

/// The CY-destination operation of a column: x4/x5/x6/x7 and xc/xd/xe/xf.
fn cy_op(lo: u8) -> BitOp {
    match lo & 3 {
        0 => BitOp::Mov1,
        1 => BitOp::And1,
        2 => BitOp::Or1,
        _ => BitOp::Xor1,
    }
}

pub(crate) fn prefix_71(cpu: &mut Cpu) -> R<()> {
    let op2 = cpu.consume_byte()?;
    let lo = op2 & 0x0F;
    let bit = bit_of(op2);
    match op2 {
        // halt
        0x10 => {
            // Python's run loop rewinds pc by 2 without masking: let Python
            // do a halt whose rewind would wrap.
            if cpu.pc < 2 {
                return Err(Py);
            }
            cpu.inst += 1;
            cpu.halt_pending = true;
        }
        // mov1 saddr.bit,cy (01 11 .. 71)
        0x00..=0x7F if lo == 0x1 => {
            let address = cpu.consume_saddr()?;
            let src = cpu.read_psw()?;
            let dest = cpu.bus_read(address)?;
            let res = Cpu::op_mov1(src, 0, dest, bit);
            cpu.bus_write(address, res)?;
            cpu.inst += 1;
        }
        // mov1/and1/or1/xor1 cy,saddr.bit (x4 x5 x6 x7)
        0x00..=0x7F if (0x4..=0x7).contains(&lo) => {
            let address = cpu.consume_saddr()?;
            let src = cpu.bus_read(address)?;
            let dest = cpu.read_psw()?;
            let res = bitop(cy_op(lo), src, bit, dest, 0);
            cpu.write_psw(res)?;
            cpu.inst += 2;
        }
        // mov1 sfr.bit,cy (09 19 .. 79)
        0x00..=0x7F if lo == 0x9 => {
            let address = cpu.consume_sfr()?;
            let src = cpu.read_psw()?;
            let dest = cpu.bus_read(address)?;
            let res = Cpu::op_mov1(src, 0, dest, bit);
            cpu.bus_write(address, res)?;
            cpu.inst += 1;
        }
        // set1 sfr.bit (0a 1a .. 7a)
        0x00..=0x7F if lo == 0xA => {
            let address = cpu.consume_sfr()?;
            let v = cpu.bus_read(address)?;
            cpu.bus_write(address, v | (1 << bit))?;
            cpu.inst += 1;
        }
        // clr1 sfr.bit (0b 1b .. 7b)
        0x00..=0x7F if lo == 0xB => {
            let address = cpu.consume_sfr()?;
            let v = cpu.bus_read(address)?;
            cpu.bus_write(address, v & !(1 << bit))?;
            cpu.inst += 1;
        }
        // mov1/and1/or1/xor1 cy,sfr.bit (xc xd xe xf)
        0x00..=0x7F if lo >= 0xC => {
            let address = cpu.consume_sfr()?;
            let src = cpu.bus_read(address)?;
            let dest = cpu.read_psw()?;
            let res = bitop(cy_op(lo), src, bit, dest, 0);
            cpu.write_psw(res)?;
            cpu.inst += 2;
        }
        // mov1 [hl].bit,cy (81 91 .. f1)
        0x80..=0xFF if lo == 0x1 => {
            let address = cpu.rp(HL)?;
            let src = cpu.read_psw()?;
            let dest = cpu.bus_read(address)?;
            let res = Cpu::op_mov1(src, 0, dest, bit);
            cpu.bus_write(address, res)?;
            cpu.inst += 2;
        }
        // set1 [hl].bit (82 92 .. f2)
        0x80..=0xFF if lo == 0x2 => {
            let address = cpu.rp(HL)?;
            let v = cpu.bus_read(address)?;
            cpu.bus_write(address, v | (1 << bit))?;
            cpu.inst += 2;
        }
        // clr1 [hl].bit (83 93 .. f3)
        0x80..=0xFF if lo == 0x3 => {
            let address = cpu.rp(HL)?;
            let v = cpu.bus_read(address)?;
            cpu.bus_write(address, v & !(1 << bit))?;
            cpu.inst += 2;
        }
        // mov1/and1/or1/xor1 cy,[hl].bit (x4 x5 x6 x7)
        0x80..=0xFF if (0x4..=0x7).contains(&lo) => {
            let address = cpu.rp(HL)?;
            let src = cpu.bus_read(address)?;
            let dest = cpu.read_psw()?;
            let res = bitop(cy_op(lo), src, bit, dest, 0);
            cpu.write_psw(res)?;
            cpu.inst += 3;
        }
        // 00 (stop) and the rest: not implemented in Python (raises)
        _ => return Err(Py),
    }
    Ok(())
}
