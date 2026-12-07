//! Opcode handlers, ported one for one from k0emu/processor.py.  Each keeps
//! the Python handler's order of fetches, reads and writes and its cycle
//! count.  An opcode with no arm returns `Py` before any effect, and Python
//! executes it.

use crate::cpu::*;

pub fn execute(cpu: &mut Cpu) -> R<()> {
    let op = cpu.consume_byte()?;
    match op {
        // nop
        0x00 => {
            cpu.inst += 1;
        }
        // movw rp,#word  (10 12 14 16)
        0x10 | 0x12 | 0x14 | 0x16 => {
            let rp = regpair_of(op);
            let v = cpu.consume_word()?;
            cpu.set_rp(rp, v)?;
            cpu.inst += 3;
        }
        // ror a,1
        0x24 => {
            let v = cpu.reg(A)?;
            let bit0 = v & 1;
            let mut rotated = v >> 1;
            let mut psw = cpu.read_psw()?;
            if bit0 != 0 {
                rotated |= 0x80;
                psw |= CY;
            } else {
                psw &= !CY;
            }
            cpu.write_psw(psw)?;
            cpu.set_reg(A, rotated)?;
            cpu.inst += 1;
        }
        // xch a,r (30 32..37)
        0x30 | 0x32..=0x37 => {
            let other = reg_of(op);
            let a = cpu.reg(A)?;
            let o = cpu.reg(other)?;
            cpu.set_reg(A, o)?;
            cpu.set_reg(other, a)?;
            cpu.inst += 1;
        }
        0x31 => return prefix_31(cpu),
        // cmp a,#byte
        0x4D => {
            let a = cpu.reg(A)?;
            let b = cpu.consume_byte()?;
            cpu.op_sub(a, b)?;
            cpu.inst += 2;
        }
        // mov a,[de]
        0x85 => {
            let address = cpu.rp(DE)?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 2;
        }
        // mov a,!addr16
        0x8E => {
            let address = cpu.consume_addr16()?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 4;
        }
        // call !addr16
        0x9A => {
            let address = cpu.consume_addr16()?;
            let pc = cpu.pc;
            cpu.push_word(pc)?;
            cpu.pc = address;
            cpu.inst += 2;
        }
        // br !addr16
        0x9B => {
            let address = cpu.consume_addr16()?;
            cpu.pc = address;
            cpu.inst += 3;
        }
        // mov !addr16,a
        0x9E => {
            let address = cpu.consume_addr16()?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 4;
        }
        // mov r,#byte
        0xA0..=0xA7 => {
            let r = reg_of(op);
            let imm = cpu.consume_byte()?;
            cpu.set_reg(r, imm)?;
            cpu.inst += 2;
        }
        // bz $rel
        0xAD => {
            let disp = cpu.consume_byte()?;
            if cpu.read_psw()? & Z != 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 4;
        }
        // ret
        0xAF => {
            cpu.pc = cpu.pop_word()?;
            cpu.inst += 3;
        }
        // pop rp
        0xB0 | 0xB2 | 0xB4 | 0xB6 => {
            let rp = regpair_of(op);
            let v = cpu.pop_word()?;
            cpu.set_rp(rp, v)?;
            cpu.inst += 1;
        }
        // push rp
        0xB1 | 0xB3 | 0xB5 | 0xB7 => {
            let rp = regpair_of(op);
            let v = cpu.rp(rp)?;
            cpu.push_word(v)?;
            cpu.inst += 1;
        }
        // bnz $rel
        0xBD => {
            let disp = cpu.consume_byte()?;
            if cpu.read_psw()? & Z == 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 4;
        }
        // br $rel
        0xFA => {
            let disp = cpu.consume_byte()?;
            cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            cpu.inst += 4;
        }
        _ => return Err(Py),
    }
    Ok(())
}

fn prefix_31(cpu: &mut Cpu) -> R<()> {
    let op2 = cpu.consume_byte()?;
    match op2 {
        // bf a.bit,$rel (0f 1f .. 7f)
        0x0F | 0x1F | 0x2F | 0x3F | 0x4F | 0x5F | 0x6F | 0x7F => {
            let bit = bit_of(op2);
            let disp = cpu.consume_byte()?;
            let v = cpu.reg(A)?;
            cpu.op_bf(v, bit, disp);
            cpu.inst += 5;
        }
        _ => return Err(Py),
    }
    Ok(())
}
