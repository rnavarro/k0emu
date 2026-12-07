//! Prefix 0x61 opcode handlers, ported one for one from k0emu/processor.py
//! (_init_opcodes_prefix_0x61).  Same rules as ops.rs: Python's order of
//! fetches, reads and writes, and its cycle counts.

use crate::cpu::*;
use crate::ops::{alu, alu_row, bitop, Alu, BitOp};

pub(crate) fn prefix_61(cpu: &mut Cpu) -> R<()> {
    let op2 = cpu.consume_byte()?;
    let lo = op2 & 0x0F;
    match op2 {
        // <alu> r,a (00..07 add, 10..17 sub, .., 70..77 xor)
        0x00..=0x7F if lo < 8 => {
            let k = alu_row(op2 >> 4);
            let r = reg_of(op2);
            let (a, b) = match k {
                // sub subc cmp: r - a
                Alu::Sub | Alu::Subc | Alu::Cmp => {
                    let a = cpu.reg(r)?;
                    let b = cpu.reg(A)?;
                    (a, b)
                }
                // add addc and or xor: a (op) r
                _ => {
                    let a = cpu.reg(A)?;
                    let b = cpu.reg(r)?;
                    (a, b)
                }
            };
            let res = alu(cpu, k, a, b)?;
            if k != Alu::Cmp {
                cpu.set_reg(r, res)?;
            }
            cpu.inst += 2;
        }
        // <alu> a,r (08 0a..0f, 18 1a..1f, .., 78 7a..7f); x9 not implemented
        0x00..=0x7F if lo != 9 => {
            let k = alu_row(op2 >> 4);
            let r = reg_of(op2);
            let a = cpu.reg(A)?;
            let b = cpu.reg(r)?;
            let res = alu(cpu, k, a, b)?;
            if k != Alu::Cmp {
                cpu.set_reg(A, res)?;
            }
            cpu.inst += 2;
        }
        // adjba
        0x80 => {
            let mut psw = cpu.read_psw()?;
            let mut cy = (psw & CY != 0) as u8;
            let mut ac = (psw & AC != 0) as u8;
            let mut a = cpu.reg(A)?;
            let a_low = a & 0x0F;
            let a_high = a >> 4;
            if ac == 0 {
                if a_low <= 9 {
                    if a_high <= 9 && cy == 0 {
                        cy = 0;
                        ac = 0;
                    }
                    if a_high >= 10 || cy == 1 {
                        a = a.wrapping_add(0b0110_0000);
                        cy = 1;
                        ac = 0;
                    }
                } else {
                    if a_high < 9 && cy == 0 {
                        a = a.wrapping_add(0b0000_0110);
                        cy = 0;
                        ac = 1;
                    }
                    if a_high >= 9 || cy == 1 {
                        a = a.wrapping_add(0b0110_0110);
                        cy = 1;
                        ac = 1;
                    }
                }
            } else {
                if a_high <= 9 && cy == 0 {
                    a = a.wrapping_add(0b0000_0110);
                    cy = 0;
                    ac = 0;
                }
                if a_high >= 10 || cy == 1 {
                    a = a.wrapping_add(0b0110_0110);
                    cy = 1;
                    ac = 0;
                }
            }
            psw &= !(AC | CY | Z);
            if cy != 0 {
                psw |= CY;
            }
            if ac != 0 {
                psw |= AC;
            }
            if a == 0 {
                psw |= Z;
            }
            cpu.write_psw(psw)?;
            cpu.set_reg(A, a)?;
            cpu.inst += 2;
        }
        // adjbs
        0x90 => {
            let mut psw = cpu.read_psw()?;
            let mut cy = (psw & CY != 0) as u8;
            let mut ac = (psw & AC != 0) as u8;
            let mut a = cpu.reg(A)?;
            if ac == 0 {
                if cy == 0 {
                    cy = 0;
                    ac = 0;
                } else {
                    a = a.wrapping_sub(0b0110_0000);
                    cy = 1;
                    ac = 0;
                }
            } else if cy == 0 {
                a = a.wrapping_sub(0b0000_0110);
                cy = 0;
                ac = 0;
            } else {
                a = a.wrapping_sub(0b0110_0110);
                cy = 1;
                ac = 0;
            }
            psw &= !(AC | CY | Z);
            if cy != 0 {
                psw |= CY;
            }
            if ac != 0 {
                psw |= AC;
            }
            if a == 0 {
                psw |= Z;
            }
            cpu.write_psw(psw)?;
            cpu.set_reg(A, a)?;
            cpu.inst += 2;
        }
        // sel rb0..rb3
        0xD0 | 0xD8 | 0xF0 | 0xF8 => {
            let bank = match op2 {
                0xD0 => 0,
                0xD8 => 1,
                0xF0 => 2,
                _ => 3,
            };
            cpu.write_rb(bank)?;
            cpu.inst += 2;
        }
        // mov1 a.bit,cy (89 99 .. f9)
        0x89 | 0x99 | 0xA9 | 0xB9 | 0xC9 | 0xD9 | 0xE9 | 0xF9 => {
            let bit = bit_of(op2);
            let src = cpu.read_psw()?;
            let dest = cpu.reg(A)?;
            let res = Cpu::op_mov1(src, 0, dest, bit);
            cpu.set_reg(A, res)?;
            cpu.inst += 2;
        }
        // set1 a.bit (8a 9a .. fa)
        0x8A | 0x9A | 0xAA | 0xBA | 0xCA | 0xDA | 0xEA | 0xFA => {
            let a = cpu.reg(A)?;
            let bit = bit_of(op2);
            cpu.set_reg(A, a | (1 << bit))?;
            cpu.inst += 2;
        }
        // clr1 a.bit (8b 9b .. fb)
        0x8B | 0x9B | 0xAB | 0xBB | 0xCB | 0xDB | 0xEB | 0xFB => {
            let a = cpu.reg(A)?;
            let bit = bit_of(op2);
            cpu.set_reg(A, a & !(1 << bit))?;
            cpu.inst += 2;
        }
        // mov1/and1/or1/xor1 cy,a.bit (8c..8f 9c..9f .. fc..ff)
        0x8C..=0xFF if lo >= 0xC => {
            let k = match lo {
                0xC => BitOp::Mov1,
                0xD => BitOp::And1,
                0xE => BitOp::Or1,
                _ => BitOp::Xor1,
            };
            let bit = bit_of(op2);
            let src = cpu.reg(A)?;
            let dest = cpu.read_psw()?;
            let res = bitop(k, src, bit, dest, 0);
            cpu.write_psw(res)?;
            cpu.inst += 2;
        }
        _ => return Err(Py),
    }
    Ok(())
}
