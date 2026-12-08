//! Opcode handlers, ported one for one from k0emu/processor.py.  Each keeps
//! the Python handler's order of fetches, reads and writes and its cycle
//! count.  An opcode with no arm returns `Py` before any effect, and Python
//! executes it.

use crate::cpu::*;
use crate::ops61::prefix_61;
use crate::ops71::prefix_71;

/// The eight 8-bit ALU operations, in the row order the opcode tables use
/// (add sub addc subc cmp and or xor).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Alu {
    Add,
    Sub,
    Addc,
    Subc,
    Cmp,
    And,
    Or,
    Xor,
}

/// The operation of table row `row` (the opcode's high nibble, mod 8).
pub(crate) fn alu_row(row: u8) -> Alu {
    match row & 7 {
        0 => Alu::Add,
        1 => Alu::Sub,
        2 => Alu::Addc,
        3 => Alu::Subc,
        4 => Alu::Cmp,
        5 => Alu::And,
        6 => Alu::Or,
        _ => Alu::Xor,
    }
}

/// processor.py _operation_<k>(a, b).  cmp is _operation_sub (the caller
/// discards the result).
pub(crate) fn alu(cpu: &mut Cpu, k: Alu, a: u8, b: u8) -> R<u8> {
    match k {
        Alu::Add => cpu.op_add(a, b),
        Alu::Sub | Alu::Cmp => cpu.op_sub(a, b),
        Alu::Addc => cpu.op_addc(a, b),
        Alu::Subc => cpu.op_subc(a, b),
        Alu::And => cpu.op_and(a, b),
        Alu::Or => cpu.op_or(a, b),
        Alu::Xor => cpu.op_xor(a, b),
    }
}

/// The 1-bit operations on CY and a memory/register bit.
#[derive(Clone, Copy)]
pub(crate) enum BitOp {
    Mov1,
    And1,
    Or1,
    Xor1,
}

pub(crate) fn bitop(k: BitOp, src: u8, sb: u8, dest: u8, db: u8) -> u8 {
    match k {
        BitOp::Mov1 => Cpu::op_mov1(src, sb, dest, db),
        BitOp::And1 => Cpu::op_and1(src, sb, dest, db),
        BitOp::Or1 => Cpu::op_or1(src, sb, dest, db),
        BitOp::Xor1 => Cpu::op_xor1(src, sb, dest, db),
    }
}

pub fn execute(cpu: &mut Cpu) -> R<()> {
    let op = cpu.consume_byte()?;
    match op {
        // nop
        0x00 => {
            cpu.inst += 1;
        }
        // not1 cy
        0x01 => {
            let carry = cpu.read_psw()? & CY;
            if carry != 0 {
                let psw = cpu.read_psw()? & !CY;
                cpu.write_psw(psw)?;
            } else {
                let psw = cpu.read_psw()? | CY;
                cpu.write_psw(psw)?;
            }
            cpu.inst += 1;
        }
        // movw ax,!addr16p
        0x02 => {
            let address = cpu.consume_addr16p()?;
            let lo = cpu.bus_read(address)?;
            cpu.set_reg(X, lo)?;
            let hi = cpu.bus_read(address.wrapping_add(1))?;
            cpu.set_reg(A, hi)?;
            cpu.inst += 5;
        }
        // movw !addr16p,ax
        0x03 => {
            let address = cpu.consume_addr16p()?;
            let lo = cpu.reg(X)?;
            cpu.bus_write(address, lo)?;
            let hi = cpu.reg(A)?;
            cpu.bus_write(address.wrapping_add(1), hi)?;
            cpu.inst += 5;
        }
        // dbnz saddr,$rel
        0x04 => {
            let value_address = cpu.consume_saddr()?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(value_address)?.wrapping_sub(1);
            cpu.bus_write(value_address, v)?;
            if v != 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 3;
        }
        // xch a,[de]
        0x05 => {
            let a = cpu.reg(A)?;
            let address = cpu.rp(DE)?;
            let other = cpu.bus_read(address)?;
            cpu.set_reg(A, other)?;
            cpu.bus_write(address, a)?;
            cpu.inst += 1;
        }
        // xch a,[hl]
        0x07 => {
            let a = cpu.reg(A)?;
            let address = cpu.rp(HL)?;
            let other = cpu.bus_read(address)?;
            cpu.set_reg(A, other)?;
            cpu.bus_write(address, a)?;
            cpu.inst += 1;
        }
        // <alu> a,!addr16 (08 18 28 38 48 58 78; 68 below)
        0x08 | 0x18 | 0x28 | 0x38 | 0x48 | 0x58 | 0x78 => {
            let k = alu_row(op >> 4);
            let a = cpu.reg(A)?;
            let address = cpu.consume_addr16()?;
            let b = cpu.bus_read(address)?;
            let r = alu(cpu, k, a, b)?;
            if k != Alu::Cmp {
                cpu.set_reg(A, r)?;
            }
            cpu.inst += 4;
        }
        // or a,!addr16: the address is fetched before A is read
        0x68 => {
            let address = cpu.consume_addr16()?;
            let a = cpu.reg(A)?;
            let b = cpu.bus_read(address)?;
            let r = cpu.op_or(a, b)?;
            cpu.set_reg(A, r)?;
            cpu.inst += 4;
        }
        // <alu> a,[hl+byte] (09 19 .. 79)
        0x09 | 0x19 | 0x29 | 0x39 | 0x49 | 0x59 | 0x69 | 0x79 => {
            let k = alu_row(op >> 4);
            let a = cpu.reg(A)?;
            let imm = cpu.consume_byte()?;
            let address = cpu.based_hl_imm(imm)?;
            let b = cpu.bus_read(address)?;
            let r = alu(cpu, k, a, b)?;
            if k != Alu::Cmp {
                cpu.set_reg(A, r)?;
            }
            cpu.inst += 5;
        }
        // set1 saddr.bit (0a 1a .. 7a; ei = set1 psw.7)
        0x0A | 0x1A | 0x2A | 0x3A | 0x4A | 0x5A | 0x6A | 0x7A => {
            let bit = bit_of(op);
            let address = cpu.consume_saddr()?;
            let v = cpu.bus_read(address)?;
            cpu.bus_write(address, v | (1 << bit))?;
        }
        // clr1 saddr.bit (0b 1b .. 7b; di = clr1 psw.7)
        0x0B | 0x1B | 0x2B | 0x3B | 0x4B | 0x5B | 0x6B | 0x7B => {
            let bit = bit_of(op);
            let address = cpu.consume_saddr()?;
            let v = cpu.bus_read(address)?;
            cpu.bus_write(address, v & !(1 << bit))?;
        }
        // callf !0800h-0fffh (0c 1c .. 7c)
        0x0C | 0x1C | 0x2C | 0x3C | 0x4C | 0x5C | 0x6C | 0x7C => {
            let base = 0x0800u16 + (((op >> 4) as u16) << 8);
            let offset = cpu.consume_byte()?;
            let pc = cpu.pc;
            cpu.push_word(pc)?;
            cpu.pc = base + offset as u16;
            cpu.inst += 1;
        }
        // <alu> a,#byte (0d 1d .. 7d)
        0x0D | 0x1D | 0x2D | 0x3D | 0x4D | 0x5D | 0x6D | 0x7D => {
            let k = alu_row(op >> 4);
            let a = cpu.reg(A)?;
            let b = cpu.consume_byte()?;
            let r = alu(cpu, k, a, b)?;
            if k != Alu::Cmp {
                cpu.set_reg(A, r)?;
            }
            cpu.inst += 2;
        }
        // <alu> a,saddr (0e 1e .. 7e)
        0x0E | 0x1E | 0x2E | 0x3E | 0x4E | 0x5E | 0x6E | 0x7E => {
            let k = alu_row(op >> 4);
            let a = cpu.reg(A)?;
            let address = cpu.consume_saddr()?;
            let b = cpu.bus_read(address)?;
            let r = alu(cpu, k, a, b)?;
            if k != Alu::Cmp {
                cpu.set_reg(A, r)?;
            }
            cpu.inst += 1;
        }
        // <alu> a,[hl] (0f 1f .. 7f)
        0x0F | 0x1F | 0x2F | 0x3F | 0x4F | 0x5F | 0x6F | 0x7F => {
            let k = alu_row(op >> 4);
            let a = cpu.reg(A)?;
            let address = cpu.rp(HL)?;
            let b = cpu.bus_read(address)?;
            let r = alu(cpu, k, a, b)?;
            if k != Alu::Cmp {
                cpu.set_reg(A, r)?;
            }
            cpu.inst += 2;
        }
        // movw rp,#word  (10 12 14 16)
        0x10 | 0x12 | 0x14 | 0x16 => {
            let rp = regpair_of(op);
            let v = cpu.consume_word()?;
            cpu.set_rp(rp, v)?;
            cpu.inst += 3;
        }
        // mov saddr,#byte (mov psw,#byte)
        0x11 => {
            let address = cpu.consume_saddr()?;
            let v = cpu.consume_byte()?;
            cpu.bus_write(address, v)?;
            cpu.inst += 2;
        }
        // mov sfr,#byte
        0x13 => {
            let address = cpu.consume_sfr()?;
            let v = cpu.consume_byte()?;
            cpu.bus_write(address, v)?;
            cpu.inst += 2;
        }
        // set1 cy
        0x20 => {
            let psw = cpu.read_psw()? | CY;
            cpu.write_psw(psw)?;
            cpu.inst += 1;
        }
        // clr1 cy
        0x21 => {
            let psw = cpu.read_psw()? & !CY;
            cpu.write_psw(psw)?;
            cpu.inst += 1;
        }
        // push psw
        0x22 => {
            let psw = cpu.read_psw()?;
            cpu.push(psw)?;
            cpu.delayed = true;
        }
        // pop psw
        0x23 => {
            let v = cpu.pop()?;
            cpu.write_psw(v)?;
            cpu.delayed = true;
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
        // rorc a,1
        0x25 => {
            let v = cpu.reg(A)?;
            let bit0 = v & 1;
            let mut rotated = v >> 1;
            let mut psw = cpu.read_psw()?;
            if psw & CY != 0 {
                rotated |= 0x80;
            }
            if bit0 != 0 {
                psw |= CY;
            } else {
                psw &= !CY;
            }
            cpu.write_psw(psw)?;
            cpu.set_reg(A, rotated)?;
            cpu.inst += 1;
        }
        // rol a,1
        0x26 => {
            let mut rotated = (cpu.reg(A)? as u16) << 1;
            let mut psw = cpu.read_psw()?;
            if rotated & 0x100 != 0 {
                rotated |= 1;
                psw |= CY;
            } else {
                psw &= !CY;
            }
            cpu.write_psw(psw)?;
            cpu.set_reg(A, rotated as u8)?;
            cpu.inst += 1;
        }
        // rolc a,1
        0x27 => {
            let mut rotated = (cpu.reg(A)? as u16) << 1;
            let mut psw = cpu.read_psw()?;
            if psw & CY != 0 {
                rotated |= 1;
            }
            if rotated & 0x100 != 0 {
                psw |= CY;
            } else {
                psw &= !CY;
            }
            cpu.write_psw(psw)?;
            cpu.set_reg(A, rotated as u8)?;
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
        // inc r (40..47)
        0x40..=0x47 => {
            let r = reg_of(op);
            let v = cpu.reg(r)?;
            let res = cpu.op_inc(v)?;
            cpu.set_reg(r, res)?;
            cpu.inst += 1;
        }
        // dec r (50..57)
        0x50..=0x57 => {
            let r = reg_of(op);
            let v = cpu.reg(r)?;
            let res = cpu.op_dec(v)?;
            cpu.set_reg(r, res)?;
            cpu.inst += 1;
        }
        // mov a,r (60 62..67)
        0x60 | 0x62..=0x67 => {
            let r = reg_of(op);
            let v = cpu.reg(r)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 1;
        }
        0x61 => return prefix_61(cpu),
        // mov r,a (70 72..77)
        0x70 | 0x72..=0x77 => {
            let r = reg_of(op);
            let v = cpu.reg(A)?;
            cpu.set_reg(r, v)?;
            cpu.inst += 1;
        }
        0x71 => return prefix_71(cpu),
        // incw rp (80 82 84 86)
        0x80 | 0x82 | 0x84 | 0x86 => {
            let rp = regpair_of(op);
            let v = cpu.rp(rp)?;
            cpu.set_rp(rp, v.wrapping_add(1))?;
            cpu.inst += 3;
        }
        // inc saddr
        0x81 => {
            let address = cpu.consume_saddr()?;
            let v = cpu.bus_read(address)?;
            let r = cpu.op_inc(v)?;
            cpu.bus_write(address, r)?;
        }
        // xch a,saddr
        0x83 => {
            let address = cpu.consume_saddr()?;
            let a = cpu.reg(A)?;
            let other = cpu.bus_read(address)?;
            cpu.set_reg(A, other)?;
            cpu.bus_write(address, a)?;
        }
        // mov a,[de]
        0x85 => {
            let address = cpu.rp(DE)?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 2;
        }
        // mov a,[hl]
        0x87 => {
            let address = cpu.rp(HL)?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 2;
        }
        // <alu> saddr,#byte (88 98 a8 b8 c8 d8 e8 f8)
        0x88 | 0x98 | 0xA8 | 0xB8 | 0xC8 | 0xD8 | 0xE8 | 0xF8 => {
            let k = alu_row(op >> 4);
            let address = cpu.consume_saddr()?;
            let a = cpu.bus_read(address)?;
            let b = cpu.consume_byte()?;
            let r = alu(cpu, k, a, b)?;
            // cmp writes the operand back unchanged (the hardware's RMW cycle)
            let out = if k == Alu::Cmp { a } else { r };
            cpu.bus_write(address, out)?;
            cpu.inst += 1;
        }
        // movw ax,saddrp
        0x89 => {
            let address = cpu.consume_saddrp()?;
            let lo = cpu.bus_read(address)?;
            cpu.set_reg(X, lo)?;
            let hi = cpu.bus_read(address.wrapping_add(1))?;
            cpu.set_reg(A, hi)?;
            cpu.inst += 2;
        }
        // dbnz c,$rel / dbnz b,$rel
        0x8A | 0x8B => {
            let r = if op == 0x8A { C } else { B };
            let disp = cpu.consume_byte()?;
            let v = cpu.reg(r)?.wrapping_sub(1);
            cpu.set_reg(r, v)?;
            if v != 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 4;
        }
        // bt saddr.bit,$rel (8c 9c .. fc)
        0x8C | 0x9C | 0xAC | 0xBC | 0xCC | 0xDC | 0xEC | 0xFC => {
            let bit = bit_of(op);
            let address = cpu.consume_saddr()?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            cpu.op_bt(v, bit, disp);
            cpu.inst += 4;
        }
        // bc $rel
        0x8D => {
            let disp = cpu.consume_byte()?;
            if cpu.read_psw()? & CY != 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 4;
        }
        // mov a,!addr16
        0x8E => {
            let address = cpu.consume_addr16()?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 4;
        }
        // reti / retb
        0x8F | 0x9F => {
            cpu.pc = cpu.pop_word()?;
            let v = cpu.pop()?;
            cpu.write_psw(v)?;
            cpu.delayed = true;
            cpu.inst += 2;
        }
        // decw rp (90 92 94 96)
        0x90 | 0x92 | 0x94 | 0x96 => {
            let rp = regpair_of(op);
            let v = cpu.rp(rp)?;
            cpu.set_rp(rp, v.wrapping_sub(1))?;
            cpu.inst += 3;
        }
        // dec saddr
        0x91 => {
            let address = cpu.consume_saddr()?;
            let v = cpu.bus_read(address)?;
            let r = cpu.op_dec(v)?;
            cpu.bus_write(address, r)?;
        }
        // xch a,sfr
        0x93 => {
            let address = cpu.consume_sfr()?;
            let a = cpu.reg(A)?;
            let other = cpu.bus_read(address)?;
            cpu.set_reg(A, other)?;
            cpu.bus_write(address, a)?;
        }
        // mov [de],a
        0x95 => {
            let address = cpu.rp(DE)?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 2;
        }
        // mov [hl],a
        0x97 => {
            let address = cpu.rp(HL)?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 2;
        }
        // movw saddrp,ax
        0x99 => {
            let address = cpu.consume_saddrp()?;
            let lo = cpu.reg(X)?;
            cpu.bus_write(address, lo)?;
            let hi = cpu.reg(A)?;
            cpu.bus_write(address.wrapping_add(1), hi)?;
            cpu.inst += 2;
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
        // bnc $rel
        0x9D => {
            let disp = cpu.consume_byte()?;
            if cpu.read_psw()? & CY == 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 4;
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
        // movw ax,sfrp
        0xA9 => {
            let address = cpu.consume_sfrp()?;
            let lo = cpu.bus_read(address)?;
            cpu.set_reg(X, lo)?;
            let hi = cpu.bus_read(address.wrapping_add(1))?;
            cpu.set_reg(A, hi)?;
            cpu.inst += 2;
        }
        // mov a,[hl+c]
        0xAA => {
            let address = cpu.based_hl_c()?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 4;
        }
        // mov a,[hl+b]
        0xAB => {
            let address = cpu.based_hl_b()?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 4;
        }
        // bz $rel
        0xAD => {
            let disp = cpu.consume_byte()?;
            if cpu.read_psw()? & Z != 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 4;
        }
        // mov a,[hl+byte]
        0xAE => {
            let imm = cpu.consume_byte()?;
            let address = cpu.based_hl_imm(imm)?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 5;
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
        // movw sfrp,ax
        0xB9 => {
            let address = cpu.consume_sfrp()?;
            let lo = cpu.reg(X)?;
            cpu.bus_write(address, lo)?;
            let hi = cpu.reg(A)?;
            cpu.bus_write(address.wrapping_add(1), hi)?;
            cpu.inst += 2;
        }
        // mov [hl+c],a
        0xBA => {
            let address = cpu.based_hl_c()?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 4;
        }
        // mov [hl+b],a
        0xBB => {
            let address = cpu.based_hl_b()?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 4;
        }
        // bnz $rel
        0xBD => {
            let disp = cpu.consume_byte()?;
            if cpu.read_psw()? & Z == 0 {
                cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            }
            cpu.inst += 4;
        }
        // mov [hl+byte],a
        0xBE => {
            let imm = cpu.consume_byte()?;
            let address = cpu.based_hl_imm(imm)?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 5;
        }
        // brk
        0xBF => {
            let psw = cpu.read_psw()?;
            cpu.push(psw)?;
            let pc = cpu.pc;
            cpu.push_word(pc)?;
            cpu.write_psw(psw & !IE)?;
            cpu.inst += 1; // bus: read vector low
            let low = cpu.read_memory(BRK_VECTOR_ADDRESS)? as u16;
            cpu.inst += 1; // bus: read vector high
            let high = cpu.read_memory(BRK_VECTOR_ADDRESS + 1)? as u16;
            cpu.pc = (high << 8) + low;
        }
        // movw ax,rp (c2 c4 c6)
        0xC2 | 0xC4 | 0xC6 => {
            let rp = regpair_of(op);
            let v = cpu.rp(rp)?;
            cpu.set_rp(AX, v)?;
            cpu.inst += 3;
        }
        // addw ax,#word
        0xCA => {
            let ax = cpu.rp(AX)?;
            let other = cpu.consume_word()?;
            let r = cpu.op_addw(ax, other)?;
            cpu.set_rp(AX, r)?;
            cpu.inst += 3;
        }
        // xch a,!addr16
        0xCE => {
            let address = cpu.consume_addr16()?;
            let a = cpu.reg(A)?;
            let other = cpu.bus_read(address)?;
            cpu.set_reg(A, other)?;
            cpu.bus_write(address, a)?;
            cpu.inst += 3;
        }
        // movw rp,ax (d2 d4 d6)
        0xD2 | 0xD4 | 0xD6 => {
            let rp = regpair_of(op);
            let v = cpu.rp(AX)?;
            cpu.set_rp(rp, v)?;
            cpu.inst += 3;
        }
        // subw ax,#word
        0xDA => {
            let ax = cpu.rp(AX)?;
            let other = cpu.consume_word()?;
            let r = cpu.op_subw(ax, other)?;
            cpu.set_rp(AX, r)?;
            cpu.inst += 3;
        }
        // xch a,[hl+byte]
        0xDE => {
            let imm = cpu.consume_byte()?;
            let address = cpu.based_hl_imm(imm)?;
            let other = cpu.bus_read(address)?;
            let a = cpu.reg(A)?;
            cpu.set_reg(A, other)?;
            cpu.bus_write(address, a)?;
            cpu.inst += 4;
        }
        // xchw ax,rp (e2 e4 e6)
        0xE2 | 0xE4 | 0xE6 => {
            let ax = cpu.rp(AX)?;
            let other_rp = regpair_of(op);
            let other = cpu.rp(other_rp)?;
            cpu.set_rp(AX, other)?;
            cpu.set_rp(other_rp, ax)?;
            cpu.inst += 3;
        }
        // cmpw ax,#word
        0xEA => {
            let ax = cpu.rp(AX)?;
            let other = cpu.consume_word()?;
            cpu.op_subw(ax, other)?;
            cpu.inst += 3;
        }
        // movw saddrp,#word (movw sp,#word)
        0xEE => {
            let address = cpu.consume_saddrp()?;
            let lo = cpu.consume_byte()?;
            cpu.bus_write(address, lo)?;
            let hi = cpu.consume_byte()?;
            cpu.bus_write(address.wrapping_add(1), hi)?;
            cpu.inst += 2;
        }
        // mov a,saddr (mov a,psw)
        0xF0 => {
            let address = cpu.consume_saddr()?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 1;
        }
        // mov saddr,a (mov psw,a)
        0xF2 => {
            let address = cpu.consume_saddr()?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 1;
        }
        // mov a,sfr
        0xF4 => {
            let address = cpu.consume_sfr()?;
            let v = cpu.bus_read(address)?;
            cpu.set_reg(A, v)?;
            cpu.inst += 1;
        }
        // mov sfr,a
        0xF6 => {
            let address = cpu.consume_sfr()?;
            let v = cpu.reg(A)?;
            cpu.bus_write(address, v)?;
            cpu.inst += 1;
        }
        // br $rel
        0xFA => {
            let disp = cpu.consume_byte()?;
            cpu.pc = Cpu::resolve_rel(cpu.pc, disp);
            cpu.inst += 4;
        }
        // movw sfrp,#word
        0xFE => {
            let address = cpu.consume_sfrp()?;
            let lo = cpu.consume_byte()?;
            cpu.bus_write(address, lo)?;
            let hi = cpu.consume_byte()?;
            cpu.bus_write(address.wrapping_add(1), hi)?;
            cpu.inst += 2;
        }
        // callt [0040h..007eh] (c1 c3 .. ff)
        op if op >= 0xC1 && op & 1 != 0 => {
            let offset = ((op & 0b0011_1110) >> 1) as u16;
            let vector_address = 0x40 + offset * 2;
            cpu.inst += 1; // bus: read vector low
            let low = cpu.read_memory(vector_address)? as u16;
            cpu.inst += 1; // bus: read vector high
            let high = cpu.read_memory(vector_address + 1)? as u16;
            let pc = cpu.pc;
            cpu.push_word(pc)?;
            cpu.pc = (high << 8) + low;
            cpu.inst += 1;
        }
        // 06 15 17 c0 d0 e0: not implemented in Python (raises)
        _ => return Err(Py),
    }
    Ok(())
}

fn prefix_31(cpu: &mut Cpu) -> R<()> {
    let op2 = cpu.consume_byte()?;
    match op2 {
        // btclr saddr.bit,$rel (01 11 .. 71)
        0x01 | 0x11 | 0x21 | 0x31 | 0x41 | 0x51 | 0x61 | 0x71 => {
            let bit = bit_of(op2);
            let address = cpu.consume_saddr()?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            let r = cpu.op_btclr(v, bit, disp);
            cpu.bus_write(address, r)?;
            cpu.inst += 4;
        }
        // bf saddr.bit,$rel (03 13 .. 73)
        0x03 | 0x13 | 0x23 | 0x33 | 0x43 | 0x53 | 0x63 | 0x73 => {
            let bit = bit_of(op2);
            let address = cpu.consume_saddr()?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            cpu.op_bf(v, bit, disp);
            cpu.inst += 5;
        }
        // btclr sfr.bit,$rel (05 15 .. 75)
        0x05 | 0x15 | 0x25 | 0x35 | 0x45 | 0x55 | 0x65 | 0x75 => {
            let bit = bit_of(op2);
            let address = cpu.consume_sfr()?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            let r = cpu.op_btclr(v, bit, disp);
            cpu.bus_write(address, r)?;
            cpu.inst += 4;
        }
        // bt sfr.bit,$rel (06 16 .. 76)
        0x06 | 0x16 | 0x26 | 0x36 | 0x46 | 0x56 | 0x66 | 0x76 => {
            let bit = bit_of(op2);
            let address = cpu.consume_sfr()?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            cpu.op_bt(v, bit, disp);
            cpu.inst += 5;
        }
        // bf sfr.bit,$rel (07 17 .. 77)
        0x07 | 0x17 | 0x27 | 0x37 | 0x47 | 0x57 | 0x67 | 0x77 => {
            let bit = bit_of(op2);
            let address = cpu.consume_sfr()?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            cpu.op_bf(v, bit, disp);
            cpu.inst += 5;
        }
        // <alu> a,[hl+c] / a,[hl+b] (0a 0b 1a 1b .. 7a 7b)
        0x0A | 0x0B | 0x1A | 0x1B | 0x2A | 0x2B | 0x3A | 0x3B | 0x4A | 0x4B | 0x5A | 0x5B
        | 0x6A | 0x6B | 0x7A | 0x7B => {
            let k = alu_row(op2 >> 4);
            let use_c = op2 & 1 == 0;
            let r = match k {
                // add sub addc subc cmp: A is read first
                Alu::Add | Alu::Sub | Alu::Addc | Alu::Subc | Alu::Cmp => {
                    let a = cpu.reg(A)?;
                    let address = if use_c { cpu.based_hl_c()? } else { cpu.based_hl_b()? };
                    let b = cpu.bus_read(address)?;
                    alu(cpu, k, a, b)?
                }
                // and or xor: the operand is read first
                Alu::And | Alu::Or | Alu::Xor => {
                    let address = if use_c { cpu.based_hl_c()? } else { cpu.based_hl_b()? };
                    let b = cpu.bus_read(address)?;
                    let a = cpu.reg(A)?;
                    alu(cpu, k, a, b)?
                }
            };
            if k != Alu::Cmp {
                cpu.set_reg(A, r)?;
            }
            cpu.inst += 5;
        }
        // btclr a.bit,$rel (0d 1d .. 7d)
        0x0D | 0x1D | 0x2D | 0x3D | 0x4D | 0x5D | 0x6D | 0x7D => {
            let bit = bit_of(op2);
            let disp = cpu.consume_byte()?;
            let v = cpu.reg(A)?;
            let r = cpu.op_btclr(v, bit, disp);
            cpu.set_reg(A, r)?;
            cpu.inst += 5;
        }
        // bt a.bit,$rel (0e 1e .. 7e)
        0x0E | 0x1E | 0x2E | 0x3E | 0x4E | 0x5E | 0x6E | 0x7E => {
            let bit = bit_of(op2);
            let disp = cpu.consume_byte()?;
            let v = cpu.reg(A)?;
            cpu.op_bt(v, bit, disp);
            cpu.inst += 5;
        }
        // bf a.bit,$rel (0f 1f .. 7f)
        0x0F | 0x1F | 0x2F | 0x3F | 0x4F | 0x5F | 0x6F | 0x7F => {
            let bit = bit_of(op2);
            let disp = cpu.consume_byte()?;
            let v = cpu.reg(A)?;
            cpu.op_bf(v, bit, disp);
            cpu.inst += 5;
        }
        // rol4 [hl] / ror4 [hl]
        0x80 | 0x90 => {
            let address = cpu.rp(HL)?;
            if address & 0xFF00 == 0xFF00 {
                return Err(Py); // Python raises
            }
            let a = cpu.reg(A)?;
            let a_low = a & 0x0F;
            let a_high = a >> 4;
            let dest = cpu.bus_read(address)?;
            let dest_low = dest & 0x0F;
            let dest_high = dest >> 4;
            let (new_a, new_dest) = if op2 == 0x80 {
                ((a_high << 4) | dest_high, (dest_low << 4) | a_low)
            } else {
                ((a_high << 4) | dest_low, (a_low << 4) | dest_high)
            };
            cpu.set_reg(A, new_a)?;
            cpu.bus_write(address, new_dest)?;
            cpu.inst += 6;
        }
        // divuw c
        0x82 => {
            let ax = cpu.rp(AX)?;
            let c = cpu.reg(C)?;
            let (quotient, remainder) = if c == 0 {
                (0xFFFF, (ax & 0xFF) as u8)
            } else {
                (ax / c as u16, (ax % c as u16) as u8)
            };
            cpu.set_rp(AX, quotient)?;
            cpu.set_reg(C, remainder)?;
            cpu.inst += 23;
        }
        // btclr [hl].bit,$rel (85 95 .. f5)
        0x85 | 0x95 | 0xA5 | 0xB5 | 0xC5 | 0xD5 | 0xE5 | 0xF5 => {
            let bit = bit_of(op2);
            let address = cpu.rp(HL)?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            let r = cpu.op_btclr(v, bit, disp);
            cpu.bus_write(address, r)?;
            cpu.inst += 5;
        }
        // bt [hl].bit,$rel (86 96 .. f6)
        0x86 | 0x96 | 0xA6 | 0xB6 | 0xC6 | 0xD6 | 0xE6 | 0xF6 => {
            let bit = bit_of(op2);
            let address = cpu.rp(HL)?;
            let disp = cpu.consume_byte()?;
            let v = cpu.bus_read(address)?;
            cpu.op_bt(v, bit, disp);
            cpu.inst += 6;
        }
        // bf [hl].bit,$rel (87 97 .. f7)
        0x87 | 0x97 | 0xA7 | 0xB7 | 0xC7 | 0xD7 | 0xE7 | 0xF7 => {
            let bit = bit_of(op2);
            let disp = cpu.consume_byte()?;
            let address = cpu.rp(HL)?;
            let v = cpu.bus_read(address)?;
            cpu.op_bf(v, bit, disp);
            cpu.inst += 6;
        }
        // mulu x
        0x88 => {
            let a = cpu.reg(A)? as u16;
            let x = cpu.reg(X)? as u16;
            cpu.set_rp(AX, a * x)?;
            cpu.inst += 14;
        }
        // xch a,[hl+c] / xch a,[hl+b]
        0x8A | 0x8B => {
            let address = if op2 == 0x8A { cpu.based_hl_c()? } else { cpu.based_hl_b()? };
            let other = cpu.bus_read(address)?;
            let a = cpu.reg(A)?;
            cpu.set_reg(A, other)?;
            cpu.bus_write(address, a)?;
            cpu.inst += 4;
        }
        // br ax
        0x98 => {
            cpu.pc = cpu.rp(AX)?;
            cpu.inst += 6;
        }
        _ => return Err(Py),
    }
    Ok(())
}
