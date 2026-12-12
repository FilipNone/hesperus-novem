// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The AArch64 instruction decoder and executor.
//!
//! Encodings were checked against a reference disassembler, so the field
//! positions below are the architectural ones.

use crate::bus::{AccessSize, Bus};

use super::{Aarch64, Trap};

const SP: u32 = 31;

fn bits(value: u64, bits: u32) -> u64 {
    if bits >= 64 {
        value
    } else {
        value & ((1u64 << bits) - 1)
    }
}

pub(super) fn sign_extend(value: u64, width: u32) -> u64 {
    if width >= 64 {
        return value;
    }
    let shift = 64 - width;
    (((value << shift) as i64) >> shift) as u64
}

fn ones(width: u32) -> u64 {
    bits(u64::MAX, width)
}

fn ror(value: u64, amount: u32, width: u32) -> u64 {
    let amount = amount % width;
    if amount == 0 {
        return bits(value, width);
    }
    bits((value >> amount) | (value << (width - amount)), width)
}

fn shift_reg(value: u64, shift_type: u32, amount: u32, sf: bool) -> u64 {
    let width = if sf { 64 } else { 32 };
    let v = bits(value, width);
    let amount = amount % width;
    match shift_type {
        0 => bits(v << amount, width),
        1 => v >> amount,
        2 => bits((sign_extend(v, width) as i64 >> amount) as u64, width),
        _ => ror(v, amount, width),
    }
}

fn extend_reg(value: u64, option: u32, shift: u32, sf: bool) -> u64 {
    let extended = match option {
        0 => value & 0xFF,
        1 => value & 0xFFFF,
        2 => value & 0xFFFF_FFFF,
        3 => value,
        4 => sign_extend(value & 0xFF, 8),
        5 => sign_extend(value & 0xFFFF, 16),
        6 => sign_extend(value & 0xFFFF_FFFF, 32),
        7 => value,
        _ => 0,
    };
    let shifted = extended.wrapping_shl(shift);
    if sf { shifted } else { shifted & 0xFFFF_FFFF }
}

/// Adds with carry, returning the result and the NZCV flags.
fn add_with_carry(a: u64, b: u64, carry: u64, width: u32) -> (u64, bool, bool, bool, bool) {
    let mask = ones(width);
    let a = a & mask;
    let b = b & mask;
    let sum = u128::from(a) + u128::from(b) + u128::from(carry);
    let result = (sum as u64) & mask;
    let carry_out = (sum >> width) & 1 == 1;
    let n = result >> (width - 1) == 1;
    let z = result == 0;
    let signed = i128::from(sign_extend(a, width) as i64)
        + i128::from(sign_extend(b, width) as i64)
        + i128::from(carry);
    let v = signed != i128::from(sign_extend(result, width) as i64);
    (result, n, z, carry_out, v)
}

fn sub_with_carry(a: u64, b: u64, width: u32) -> (u64, bool, bool, bool, bool) {
    add_with_carry(a, !b, 1, width)
}

/// The CRC32/CRC32C instructions continue from the seed without inverting it
/// before or after, unlike the usual software CRC.
fn crc32(poly: u32, seed: u32, value: u64, bytes: usize) -> u32 {
    let mut acc = seed;
    for i in 0..bytes {
        acc ^= ((value >> (8 * i)) & 0xFF) as u32;
        for _ in 0..8 {
            acc = if acc & 1 != 0 {
                (acc >> 1) ^ poly
            } else {
                acc >> 1
            };
        }
    }
    acc
}

fn rbit(value: u64, width: u32) -> u64 {
    let mut out = 0u64;
    for i in 0..width {
        if value & (1 << i) != 0 {
            out |= 1 << (width - 1 - i);
        }
    }
    out
}

fn rev16(value: u64, width: u32) -> u64 {
    let mut out = 0u64;
    for half in 0..(width / 16) {
        let part = ((value >> (half * 16)) & 0xFFFF) as u16;
        out |= u64::from(part.swap_bytes()) << (half * 16);
    }
    bits(out, width)
}

pub(super) fn decode_bit_masks(n: u32, imms: u32, immr: u32) -> Option<(u64, u64)> {
    // The element size comes from the highest set bit of N:NOT(imms).
    let selector = (n << 6) | (!imms & 0x3F);
    if selector == 0 {
        return None;
    }
    let len = 31 - selector.leading_zeros();
    let levels = ones(len);
    let s = imms & (levels as u32);
    let r = immr & (levels as u32);
    let diff = s.wrapping_sub(r) & (levels as u32);
    let welem = ones(s + 1);
    let telem = ones(diff + 1);
    let element = 1u32 << len;
    let replicate = |value: u64| {
        let rotated = ror(value, r, element);
        let mut out = 0u64;
        let mut shift = 0;
        while shift < 64 {
            out |= rotated << shift;
            shift += element;
        }
        out
    };
    Some((replicate(welem), replicate(telem)))
}

impl Aarch64 {
    pub(crate) fn execute(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        match (insn >> 25) & 0xF {
            0b1000 | 0b1001 => self.data_processing_imm(bus, insn, pc),
            0b1010 | 0b1011 => self.branch_system(bus, insn, pc),
            0b0100 | 0b0110 | 0b1100 | 0b1110 => self.load_store(bus, insn, pc),
            0b0101 | 0b1101 => self.data_processing_reg(bus, insn, pc),
            0b0111 | 0b1111 => self.simd_fp(bus, insn, pc),
            0b0010 => Err(Trap::unimplemented(pc, insn, "SVE instruction")),
            _ => {
                self.undefined_count += 1;
                Err(Trap::undefined())
            }
        }
    }

    fn data_processing_imm(&mut self, _bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        match (insn >> 23) & 0x7 {
            0b000 | 0b001 => {
                let op = insn >> 31;
                let immlo = (insn >> 29) & 3;
                let immhi = (insn >> 5) & 0x7_FFFF;
                let imm = sign_extend((u64::from(immhi) << 2) | u64::from(immlo), 21);
                // ADRP adds a page offset to the page of the instruction.
                let (base, offset) = if op == 1 {
                    (pc & !0xFFF, imm.wrapping_shl(12))
                } else {
                    (pc, imm)
                };
                self.wr(insn & 0x1F, base.wrapping_add(offset));
                Ok(())
            }
            0b010 => {
                let sf = insn >> 31 == 1;
                let op = (insn >> 30) & 1;
                let set_flags = (insn >> 29) & 1 == 1;
                let shift = (insn >> 22) & 1;
                let imm12 = u64::from((insn >> 10) & 0xFFF);
                let rn = (insn >> 5) & 0x1F;
                let rd = insn & 0x1F;
                let imm = if shift == 1 { imm12 << 12 } else { imm12 };
                let base = if rn == SP { self.sp() } else { self.rd(rn) };
                let width = if sf { 64 } else { 32 };
                let (result, n, z, c, v) = if op == 1 {
                    sub_with_carry(base, imm, width)
                } else {
                    add_with_carry(base, imm, 0, width)
                };
                if set_flags {
                    self.set_flags(n, z, c, v);
                    self.wr_sf(rd, result, sf);
                } else if rd == SP {
                    self.set_sp(result);
                } else {
                    self.wr_sf(rd, result, sf);
                }
                Ok(())
            }
            0b011 => Err(Trap::unimplemented(pc, insn, "add/subtract with tags")),
            0b100 => {
                let sf = insn >> 31 == 1;
                let opc = (insn >> 29) & 3;
                let n = (insn >> 22) & 1;
                let immr = (insn >> 16) & 0x3F;
                let imms = (insn >> 10) & 0x3F;
                let rn = (insn >> 5) & 0x1F;
                let rd = insn & 0x1F;
                let Some((wmask, _)) = decode_bit_masks(n, imms, immr) else {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                };
                let imm = if sf { wmask } else { wmask & 0xFFFF_FFFF };
                let base = self.rd(rn);
                let width = if sf { 64 } else { 32 };
                let result = match opc {
                    0b00 => base & imm,
                    0b01 => base | imm,
                    0b10 => base ^ imm,
                    _ => base & imm,
                };
                let result = bits(result, width);
                if opc == 0b11 {
                    self.set_flags(result >> (width - 1) == 1, result == 0, self.c, self.v);
                    self.wr_sf(rd, result, sf);
                } else if rd == SP {
                    // AND/ORR/EOR with Rd = 31 write the stack pointer.
                    self.set_sp(result);
                } else {
                    self.wr_sf(rd, result, sf);
                }
                Ok(())
            }
            0b101 => {
                let sf = insn >> 31 == 1;
                let opc = (insn >> 29) & 3;
                let hw = (insn >> 21) & 3;
                let imm16 = u64::from((insn >> 5) & 0xFFFF);
                let rd = insn & 0x1F;
                let shift = hw * 16;
                if !sf && hw > 1 {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
                let value = match opc {
                    0b00 => !(imm16 << shift),
                    0b10 => imm16 << shift,
                    0b11 => {
                        let old = self.rd(rd);
                        let mask = !(0xFFFFu64 << shift);
                        (old & mask) | (imm16 << shift)
                    }
                    _ => {
                        self.undefined_count += 1;
                        return Err(Trap::undefined());
                    }
                };
                self.wr_sf(rd, value, sf);
                Ok(())
            }
            0b110 => {
                let sf = insn >> 31 == 1;
                let opc = (insn >> 29) & 3;
                let n = (insn >> 22) & 1;
                let immr = (insn >> 16) & 0x3F;
                let imms = (insn >> 10) & 0x3F;
                let rn = (insn >> 5) & 0x1F;
                let rd = insn & 0x1F;
                // N has to match sf, and a 32-bit form takes 5-bit fields.
                if n != u32::from(sf) || (!sf && (immr >= 32 || imms >= 32)) {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
                let width = if sf { 64 } else { 32 };
                let src = bits(self.rd(rn), width);
                let field_len = if imms >= immr {
                    imms - immr + 1
                } else {
                    imms + 1
                };
                // Extracting (imms >= immr) takes the field down to bit zero;
                // inserting (imms < immr) rotates both the source and the mask.
                let (mask, field) = if imms >= immr {
                    let mask = bits(ones(field_len), width);
                    (mask, (src >> immr) & mask)
                } else {
                    let mask = bits(ror(ones(field_len), immr, width), width);
                    (mask, ror(src, immr, width) & mask)
                };
                let result = match opc {
                    0b00 => {
                        let sign_bit = 63 - mask.leading_zeros();
                        bits(sign_extend(field, sign_bit + 1), width)
                    }
                    0b01 => {
                        let dst = bits(self.rd(rd), width);
                        (dst & !mask) | field
                    }
                    0b10 => field,
                    _ => {
                        self.undefined_count += 1;
                        return Err(Trap::undefined());
                    }
                };
                self.wr_sf(rd, bits(result, width), sf);
                Ok(())
            }
            _ => {
                let sf = insn >> 31 == 1;
                let op21 = (insn >> 29) & 3;
                let n = (insn >> 22) & 1;
                let rm = (insn >> 16) & 0x1F;
                let imms = (insn >> 10) & 0x3F;
                let rn = (insn >> 5) & 0x1F;
                let rd = insn & 0x1F;
                let o0 = (insn >> 21) & 1;
                if op21 != 0 || o0 != 0 || n != u32::from(sf) || (!sf && imms >= 32) {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
                let width = if sf { 64 } else { 32 };
                let hi = bits(self.rd(rn), width);
                let lo = bits(self.rd(rm), width);
                let result = if imms == 0 {
                    lo
                } else {
                    bits((lo >> imms) | (hi << (width - imms)), width)
                };
                self.wr_sf(rd, result, sf);
                Ok(())
            }
        }
    }

    fn branch_system(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let top = insn >> 26;
        let bit25 = (insn >> 25) & 1;
        let bit24 = (insn >> 24) & 1;
        match top {
            0b000101 | 0b100101 => {
                let imm = sign_extend(u64::from(insn & 0x03FF_FFFF), 26) << 2;
                if top == 0b100101 {
                    self.wr(30, pc.wrapping_add(4));
                }
                self.pc = pc.wrapping_add(imm);
                Ok(())
            }
            0b010101 => {
                if bit24 == 1 {
                    return Err(Trap::unimplemented(pc, insn, "BC.cond"));
                }
                if (insn >> 4) & 1 == 1 {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
                let imm19 = (insn >> 5) & 0x7_FFFF;
                let offset = sign_extend(u64::from(imm19), 19) << 2;
                if self.condition_holds(insn & 0xF) {
                    self.pc = pc.wrapping_add(offset);
                }
                Ok(())
            }
            0b001101 | 0b101101 => {
                let rt = insn & 0x1F;
                if bit25 == 0 {
                    let sf = top == 0b101101;
                    let imm19 = (insn >> 5) & 0x7_FFFF;
                    let offset = sign_extend(u64::from(imm19), 19) << 2;
                    let value = bits(self.rd(rt), if sf { 64 } else { 32 });
                    let taken = (value == 0) != (bit24 == 1);
                    if taken {
                        self.pc = pc.wrapping_add(offset);
                    }
                } else {
                    let b5 = (insn >> 31) & 1;
                    let b40 = (insn >> 19) & 0x1F;
                    let imm14 = (insn >> 5) & 0x3FFF;
                    let offset = sign_extend(u64::from(imm14), 14) << 2;
                    let index = (b5 << 5) | b40;
                    let bit_set = (self.rd(rt) >> index) & 1 == 1;
                    if bit_set == (bit24 == 1) {
                        self.pc = pc.wrapping_add(offset);
                    }
                }
                Ok(())
            }
            0b110101 => {
                if bit25 == 1 {
                    self.branch_to_register(insn, pc)
                } else if bit24 == 0 {
                    self.exception_generation(bus, insn, pc)
                } else {
                    self.system_instruction(bus, insn, pc)
                }
            }
            _ => {
                self.undefined_count += 1;
                Err(Trap::undefined())
            }
        }
    }

    fn branch_to_register(&mut self, insn: u32, pc: u64) -> Result<(), Trap> {
        let opc = (insn >> 21) & 0xF;
        let op2 = (insn >> 16) & 0x1F;
        let op3 = (insn >> 10) & 0x3F;
        let rn = (insn >> 5) & 0x1F;
        let op4 = insn & 0x1F;
        if op2 != 0b1_1111 || op3 != 0 || op4 != 0 {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        match opc {
            0b0000 => {
                self.pc = self.rd(rn);
                Ok(())
            }
            0b0001 => {
                // BLR X30 branches to the old link register.
                let target = self.rd(rn);
                self.wr(30, pc.wrapping_add(4));
                self.pc = target;
                Ok(())
            }
            0b0010 => {
                self.pc = self.rd(rn);
                Ok(())
            }
            0b0100 => self.eret(),
            _ => Err(Trap::unimplemented(pc, insn, "branch with pointer auth")),
        }
    }

    fn exception_generation(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let opc = (insn >> 21) & 0x7;
        let imm16 = u64::from((insn >> 5) & 0xFFFF);
        let op2 = insn & 0x1F;
        match (opc, op2) {
            (0b000, 0b00001) => {
                if self.trace_svc {
                    crate::diag::trace(format_args!(
                        "cpu{} svc #{imm16:#x} at {pc:#x} x16={:#x} lr={:#x} x0={:#x} x1={:#x} x2={:#x} x3={:#x} t={}",
                        self.config.affinity,
                        self.x[16],
                        self.x[30],
                        self.x[0],
                        self.x[1],
                        self.x[2],
                        self.x[3],
                        self.now
                    ));
                }
                Err(Trap::Sync {
                    esr: (0x15 << 26) | imm16,
                    far: None,
                })
            }
            // HVC and SMC don't exist at EL0.
            (0b000, 0b00010 | 0b00011) if self.el == 0 => {
                self.undefined_count += 1;
                Err(Trap::undefined())
            }
            // With EL3 firmware loaded (loader1 on the camera), SMC goes to
            // it. SCR_EL3.SMD makes SMC undefined below EL3.
            (0b000, 0b00011) if self.vbar[3] != 0 && self.el < 3 => {
                if self.scr & (1 << 7) != 0 {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
                Err(Trap::Sync {
                    esr: (0x17 << 26) | imm16,
                    far: None,
                })
            }
            (0b000, 0b00010) | (0b000, 0b00011) => self.psci_call(bus, pc),
            (0b001, 0b00000) => Err(Trap::Sync {
                esr: (0x3C << 26) | imm16,
                far: None,
            }),
            (0b010, 0b00000) => Err(Trap::Sync { esr: 0, far: None }),
            _ => {
                self.undefined_count += 1;
                Err(Trap::undefined())
            }
        }
    }

    /// The secure monitor: PSCI over SMC/HVC, as the camera's EL3 firmware
    /// provides it.
    fn psci_call(&mut self, _bus: &mut Bus, _pc: u64) -> Result<(), Trap> {
        let function = self.x[0] as u32;
        let not_supported = u64::MAX;
        let result = match function {
            0x8400_0000 => 0x0001_0001,
            0x8400_0001 | 0x8400_0002 | 0x8400_000C | 0x8400_000D | 0x8400_000F => 0,
            0x8400_0003 | 0x8400_0004 => not_supported,
            0x8400_0008 => {
                return Err(Trap::Halt("PSCI SYSTEM_OFF".to_owned()));
            }
            0x8400_0009 => {
                return Err(Trap::Halt("PSCI SYSTEM_RESET".to_owned()));
            }
            0x8400_000A => match self.x[1] as u32 {
                0x8400_0001 | 0x8400_0002 | 0x8400_0008 | 0x8400_0009 | 0x8400_000C => 0,
                _ => not_supported,
            },
            0x8400_0010 | 0x8400_0011 => 0,
            _ => not_supported,
        };
        self.x[0] = result;
        Ok(())
    }

    fn system_instruction(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let l = (insn >> 21) & 1;
        let op0 = (insn >> 19) & 3;
        let op1 = (insn >> 16) & 7;
        let crn = (insn >> 12) & 0xF;
        let crm = (insn >> 8) & 0xF;
        let op2 = (insn >> 5) & 7;
        let rt = insn & 0x1F;

        match op0 {
            0 => {
                if rt != SP {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
                match crn {
                    2 if op1 == 3 => match (crm, op2) {
                        (0, 2) => {
                            self.wfe = true;
                            self.effects += 1;
                            self.poll_due = true;
                            Ok(())
                        }
                        (0, 0) | (0, 1) | (0, 4) | (0, 5) | (0, 6) => Ok(()),
                        (0, 3) => {
                            self.wfi = true;
                            self.effects += 1;
                            self.poll_due = true;
                            Ok(())
                        }
                        // Every other hint, pointer authentication and BTI
                        // included, is a NOP on an ARMv8.0 core.
                        _ => Ok(()),
                    },
                    3 if op1 == 3 => match op2 {
                        2 => {
                            self.exclusive = None;
                            Ok(())
                        }
                        4..=6 => Ok(()),
                        _ => {
                            self.undefined_count += 1;
                            Err(Trap::undefined())
                        }
                    },
                    4 => {
                        let imm = (crm & 0xF) as u8;
                        match (op1, op2) {
                            (0, 5) => {
                                self.sp_sel = imm & 1 != 0;
                                Ok(())
                            }
                            (3, 6) => {
                                self.daif |= imm & 0xF;
                                Ok(())
                            }
                            (3, 7) => {
                                self.daif &= !(imm & 0xF);
                                Ok(())
                            }
                            (3, 1) => {
                                self.ssbs = imm & 1 != 0;
                                Ok(())
                            }
                            (3, 2) => {
                                self.dit = imm & 1 != 0;
                                Ok(())
                            }
                            (3, 4) => {
                                self.tco = imm & 1 != 0;
                                Ok(())
                            }
                            (0, 3) => {
                                self.uao = imm & 1 != 0;
                                Ok(())
                            }
                            (0, 4) => {
                                self.pan = imm & 1 != 0;
                                Ok(())
                            }
                            _ => {
                                self.undefined_count += 1;
                                Err(Trap::undefined())
                            }
                        }
                    }
                    _ => {
                        self.undefined_count += 1;
                        Err(Trap::undefined())
                    }
                }
            }
            1 => match crn {
                8 => {
                    self.effects += 1;
                    let value = self.rd(rt);
                    if self.trace_tlbi {
                        crate::diag::trace(format_args!(
                            "tlbi crm={crm} op2={op2} value={value:#x} at pc={:#x}",
                            self.pc
                        ));
                    }
                    match op2 {
                        2 => self.tlb.invalidate_asid(self.asid_field(value >> 48)),
                        1 | 3 | 5 => self.tlb.invalidate_operand(value),
                        _ => self.tlb.invalidate_all(),
                    }
                    Ok(())
                }
                7 => match (op1, crm, op2) {
                    (3, 4, 1) => {
                        let addr = self.rd(rt);
                        let el = self.el;
                        self.dc_zva(bus, addr, el)
                    }
                    (3, _, _) | (0, _, _) => Ok(()),
                    _ => Err(Trap::unimplemented(pc, insn, "cache maintenance")),
                },
                _ => Err(Trap::unimplemented(pc, insn, "SYS/SYSL")),
            },
            _ => {
                if l == 1 {
                    let value = self.read_sysreg(bus, op0, op1, crn, crm, op2)?;
                    self.wr(rt, value);
                } else {
                    let value = if rt == SP { 0 } else { self.rd(rt) };
                    self.write_sysreg(bus, op0, op1, crn, crm, op2, value)?;
                }
                Ok(())
            }
        }
    }

    fn load_store(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        if insn >> 31 == 0 && (insn >> 24) & 0x3E == 0b001100 {
            return self.simd_structure(bus, insn, pc);
        }
        if (insn >> 24) & 0x3F == 0b001000 {
            return self.load_store_exclusive(bus, insn, pc);
        }
        match (insn >> 27) & 7 {
            0b011 if (insn >> 24) & 3 == 0 => self.load_literal(bus, insn, pc),
            0b101 => self.load_store_pair(bus, insn, pc),
            0b111 => self.load_store_register(bus, insn, pc),
            _ => {
                self.undefined_count += 1;
                Err(Trap::undefined())
            }
        }
    }

    fn load_store_exclusive(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let size = (insn >> 30) & 3;
        let o2 = (insn >> 23) & 1;
        let l = (insn >> 22) & 1;
        let o1 = (insn >> 21) & 1;
        let rs = (insn >> 16) & 0x1F;
        let o0 = (insn >> 15) & 1;
        let rt2 = (insn >> 10) & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rt = insn & 0x1F;

        if o2 == 1 && o1 == 1 {
            return Err(Trap::unimplemented(pc, insn, "compare and swap"));
        }
        if o2 == 1 && o1 == 0 && o0 == 0 {
            return Err(Trap::unimplemented(pc, insn, "load/store release"));
        }
        let access = match size {
            0 => AccessSize::Byte,
            1 => AccessSize::Half,
            2 => AccessSize::Word,
            _ => AccessSize::Double,
        };
        let addr = if rn == SP { self.sp() } else { self.rd(rn) };
        let el = self.el;

        if o2 == 1 {
            // LDAR/STLR: plain accesses with acquire/release ordering.
            if l == 1 {
                let value = self.read_mem(bus, addr, access, el)?;
                self.wr_sf(rt, value, size == 3);
            } else {
                let value = self.rd(rt);
                self.write_mem(bus, addr, access, value, el)?;
            }
            return Ok(());
        }

        if l == 1 {
            if o1 == 1 {
                if size < 2 {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
                let first = self.read_mem(bus, addr, access, el)?;
                let second =
                    self.read_mem(bus, addr.wrapping_add(access.bytes() as u64), access, el)?;
                self.exclusive = Some(super::Exclusive { addr, size: access });
                self.wr_sf(rt, first, size == 3);
                self.wr_sf(rt2, second, size == 3);
            } else {
                let value = self.read_mem(bus, addr, access, el)?;
                self.exclusive = Some(super::Exclusive { addr, size: access });
                self.wr_sf(rt, value, size == 3);
            }
            return Ok(());
        }

        let ok = self
            .exclusive
            .is_some_and(|e| e.addr == addr && e.size == access);
        self.exclusive = None;
        if ok {
            if o1 == 1 {
                let first = self.rd(rt);
                let second = self.rd(rt2);
                self.write_mem(bus, addr, access, first, el)?;
                self.write_mem(
                    bus,
                    addr.wrapping_add(access.bytes() as u64),
                    access,
                    second,
                    el,
                )?;
            } else {
                let value = self.rd(rt);
                self.write_mem(bus, addr, access, value, el)?;
            }
            self.wr(rs, 0);
        } else {
            self.wr(rs, 1);
        }
        Ok(())
    }

    fn load_literal(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let opc = (insn >> 30) & 3;
        let v = (insn >> 26) & 1;
        let imm19 = (insn >> 5) & 0x7_FFFF;
        let rt = insn & 0x1F;
        let addr = pc.wrapping_add(sign_extend(u64::from(imm19), 19) << 2);
        let el = self.el;
        if v == 1 {
            let bytes = match opc {
                0b00 => 4,
                0b01 => 8,
                0b10 => 16,
                _ => {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
            };
            let value = self.read_bytes(bus, addr, bytes, el)?;
            self.simd[rt as usize] = value;
            return Ok(());
        }
        match opc {
            0b00 => {
                let value = self.read_mem(bus, addr, AccessSize::Word, el)?;
                self.wr(rt, value & 0xFFFF_FFFF);
            }
            0b01 => {
                let value = self.read_mem(bus, addr, AccessSize::Double, el)?;
                self.wr(rt, value);
            }
            0b10 => {
                let value = self.read_mem(bus, addr, AccessSize::Word, el)?;
                self.wr(rt, sign_extend(value, 32));
            }
            _ => {}
        }
        Ok(())
    }

    fn load_store_pair(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let opc = (insn >> 30) & 3;
        let v = (insn >> 26) & 1;
        let mode = (insn >> 23) & 7;
        let l = (insn >> 22) & 1;
        let imm7 = (insn >> 15) & 0x7F;
        let rt2 = (insn >> 10) & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rt = insn & 0x1F;
        let el = self.el;

        if mode > 0b011 {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        let (bytes, signed) = if v == 1 {
            match opc {
                0b00 => (4usize, false),
                0b01 => (8, false),
                0b10 => (16, false),
                _ => return Err(Trap::unimplemented(pc, insn, "SIMD load/store pair")),
            }
        } else {
            match opc {
                0b00 => (4, false),
                0b01 => (4, true),
                0b10 => (8, false),
                _ => return Err(Trap::unimplemented(pc, insn, "SIMD load/store pair")),
            }
        };
        let offset = sign_extend(u64::from(imm7), 7).wrapping_mul(bytes as u64);
        let base = if rn == SP { self.sp() } else { self.rd(rn) };
        // Post-indexed pairs access the base address and only then update it.
        let addr = if mode == 0b001 {
            base
        } else {
            base.wrapping_add(offset)
        };
        let second = addr.wrapping_add(bytes as u64);

        if v == 1 {
            if l == 1 {
                let first_value = self.read_bytes(bus, addr, bytes, el)?;
                let second_value = self.read_bytes(bus, second, bytes, el)?;
                self.simd[rt as usize] = first_value;
                self.simd[rt2 as usize] = second_value;
            } else {
                let first_value = self.simd[rt as usize];
                let second_value = self.simd[rt2 as usize];
                self.write_bytes(bus, addr, bytes, first_value, el)?;
                self.write_bytes(bus, second, bytes, second_value, el)?;
            }
        } else {
            let access = if bytes == 8 {
                AccessSize::Double
            } else {
                AccessSize::Word
            };
            if l == 1 {
                let first_value = self.read_mem(bus, addr, access, el)?;
                let second_value = self.read_mem(bus, second, access, el)?;
                if signed {
                    self.wr(rt, sign_extend(first_value, 32));
                    self.wr(rt2, sign_extend(second_value, 32));
                } else {
                    self.wr_sf(rt, first_value, bytes == 8);
                    self.wr_sf(rt2, second_value, bytes == 8);
                }
            } else {
                let first_value = self.rd(rt);
                let second_value = self.rd(rt2);
                self.write_mem(bus, addr, access, first_value, el)?;
                self.write_mem(bus, second, access, second_value, el)?;
            }
        }

        if mode == 0b001 || mode == 0b011 {
            let updated = base.wrapping_add(offset);
            if rn == SP {
                self.set_sp(updated);
            } else {
                self.wr(rn, updated);
            }
        }
        Ok(())
    }

    fn load_store_register(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let size = (insn >> 30) & 3;
        let v = (insn >> 26) & 1;
        let mode = (insn >> 24) & 3;
        let opc = (insn >> 22) & 3;
        let bit21 = (insn >> 21) & 1;
        let rn = (insn >> 5) & 0x1F;
        let rt = insn & 0x1F;
        let base = if rn == SP { self.sp() } else { self.rd(rn) };

        // The address scales with the access size, which for SIMD is not the
        // size field: `str q0` encodes size 0 but moves 16 bytes.
        let access_bytes: u64 = if v == 1 {
            match (size, opc) {
                (0, 0b00 | 0b01) => 1,
                (0, 0b10 | 0b11) => 16,
                (1, 0b00 | 0b01) => 2,
                (2, 0b00 | 0b01) => 4,
                (3, 0b00 | 0b01) => 8,
                _ => {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
            }
        } else {
            1u64 << size
        };
        let scale = access_bytes.trailing_zeros();

        let mut unprivileged = false;
        let (addr, writeback) = match mode {
            0b01 => {
                let imm12 = u64::from((insn >> 10) & 0xFFF);
                (base.wrapping_add(imm12 << scale), None)
            }
            0b00 => {
                if bit21 == 1 {
                    let rm = (insn >> 16) & 0x1F;
                    let option = (insn >> 13) & 7;
                    let shift = if (insn >> 12) & 1 == 1 { scale } else { 0 };
                    let index = match option {
                        0b010 => (self.rd(rm) & 0xFFFF_FFFF) << shift,
                        0b011 => self.rd(rm) << shift,
                        0b110 => (sign_extend(self.rd(rm) & 0xFFFF_FFFF, 32)) << shift,
                        0b111 => self.rd(rm) << shift,
                        _ => {
                            self.undefined_count += 1;
                            return Err(Trap::undefined());
                        }
                    };
                    (base.wrapping_add(index), None)
                } else {
                    let offset = sign_extend(u64::from((insn >> 12) & 0x1FF), 9);
                    let sub = (insn >> 10) & 3;
                    match sub {
                        0b00 => (base.wrapping_add(offset), None),
                        0b01 => (base, Some(base.wrapping_add(offset))),
                        0b10 => {
                            unprivileged = true;
                            (base.wrapping_add(offset), None)
                        }
                        _ => {
                            let updated = base.wrapping_add(offset);
                            (updated, Some(updated))
                        }
                    }
                }
            }
            _ => return Err(Trap::unimplemented(pc, insn, "atomic load/store")),
        };

        let el = if unprivileged { 0 } else { self.el };

        if v == 1 {
            let (bytes, load) = match (size, opc) {
                (0, 0b00) => (1usize, false),
                (0, 0b01) => (1, true),
                (0, 0b10) => (16, false),
                (0, 0b11) => (16, true),
                (1, 0b00) => (2, false),
                (1, 0b01) => (2, true),
                (2, 0b00) => (4, false),
                (2, 0b01) => (4, true),
                (3, 0b00) => (8, false),
                (3, 0b01) => (8, true),
                _ => {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
            };
            if load {
                let value = self.read_bytes(bus, addr, bytes, el)?;
                self.simd[rt as usize] = value;
            } else {
                let value = self.simd[rt as usize];
                self.write_bytes(bus, addr, bytes, value, el)?;
            }
        } else {
            let access = match size {
                0 => AccessSize::Byte,
                1 => AccessSize::Half,
                2 => AccessSize::Word,
                _ => AccessSize::Double,
            };
            let width = access.bytes() as u32 * 8;
            match (size, opc) {
                (_, 0b00) => {
                    let value = self.rd(rt);
                    self.write_mem(bus, addr, access, value, el)?;
                }
                (_, 0b01) => {
                    let value = self.read_mem(bus, addr, access, el)?;
                    self.wr_sf(rt, value, size == 3);
                }
                (0..=2, 0b10) => {
                    let value = self.read_mem(bus, addr, access, el)?;
                    self.wr(rt, sign_extend(value, width));
                }
                (3, 0b10) => {}
                (0 | 1, 0b11) => {
                    let value = self.read_mem(bus, addr, access, el)?;
                    self.wr(rt, sign_extend(value, width) & 0xFFFF_FFFF);
                }
                _ => {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
            }
        }

        if let Some(updated) = writeback {
            if rn == SP {
                self.set_sp(updated);
            } else {
                self.wr(rn, updated);
            }
        }
        Ok(())
    }

    fn data_processing_reg(&mut self, _bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        let op = (insn >> 21) & 0xFF;
        match op {
            // The low three bits carry the shift type and the negation flag.
            0x50..=0x57 => self.logical_shifted(insn),
            0x58 | 0x5a | 0x5c => self.add_sub_shifted(insn),
            0x59 => self.add_sub_extended(insn),
            0xd0 => self.add_sub_carry(insn),
            0xd2 => self.conditional_compare(insn),
            0xd4 => self.conditional_select(insn),
            0xd6 => {
                if (insn >> 30) & 1 == 1 {
                    self.data_processing_one_source(insn, pc)
                } else {
                    self.data_processing_two_source(insn, pc)
                }
            }
            0xd8..=0xdf => self.data_processing_three_source(insn, pc),
            _ => {
                self.undefined_count += 1;
                Err(Trap::undefined())
            }
        }
    }

    fn logical_shifted(&mut self, insn: u32) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let opc = (insn >> 29) & 3;
        let shift = (insn >> 22) & 3;
        let n = (insn >> 21) & 1;
        let rm = (insn >> 16) & 0x1F;
        let imm6 = (insn >> 10) & 0x3F;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        if !sf && imm6 >= 32 {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        let width = if sf { 64 } else { 32 };
        let operand = shift_reg(self.rd(rm), shift, imm6, sf);
        let base = bits(self.rd(rn), width);
        let operand = if n == 1 { !operand } else { operand };
        let result = bits(
            match opc {
                0b00 | 0b11 => base & operand,
                0b01 => base | operand,
                _ => base ^ operand,
            },
            width,
        );
        if opc == 0b11 {
            self.set_flags(result >> (width - 1) == 1, result == 0, self.c, self.v);
        }
        self.wr_sf(rd, result, sf);
        Ok(())
    }

    fn add_sub_shifted(&mut self, insn: u32) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let op = (insn >> 30) & 1;
        let set_flags = (insn >> 29) & 1 == 1;
        let shift = (insn >> 22) & 3;
        let rm = (insn >> 16) & 0x1F;
        let imm6 = (insn >> 10) & 0x3F;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        if !sf && imm6 >= 32 {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        let width = if sf { 64 } else { 32 };
        let operand = shift_reg(self.rd(rm), shift, imm6, sf);
        let base = self.rd(rn);
        let (result, n, z, c, v) = if op == 1 {
            sub_with_carry(base, operand, width)
        } else {
            add_with_carry(base, operand, 0, width)
        };
        if set_flags {
            self.set_flags(n, z, c, v);
        }
        self.wr_sf(rd, result, sf);
        Ok(())
    }

    fn add_sub_extended(&mut self, insn: u32) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let op = (insn >> 30) & 1;
        let set_flags = (insn >> 29) & 1 == 1;
        let rm = (insn >> 16) & 0x1F;
        let option = (insn >> 13) & 7;
        let imm3 = (insn >> 10) & 7;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        if imm3 > 4 {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        let width = if sf { 64 } else { 32 };
        let base = if rn == SP { self.sp() } else { self.rd(rn) };
        let operand = extend_reg(self.rd(rm), option, imm3, sf);
        let (result, n, z, c, v) = if op == 1 {
            sub_with_carry(base, operand, width)
        } else {
            add_with_carry(base, operand, 0, width)
        };
        if set_flags {
            self.set_flags(n, z, c, v);
            self.wr_sf(rd, result, sf);
        } else if rd == SP {
            self.set_sp(result);
        } else {
            self.wr_sf(rd, result, sf);
        }
        Ok(())
    }

    fn add_sub_carry(&mut self, insn: u32) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let op = (insn >> 30) & 1;
        let set_flags = (insn >> 29) & 1 == 1;
        let rm = (insn >> 16) & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        let width = if sf { 64 } else { 32 };
        let carry = u64::from(self.c);
        let (result, n, z, c, v) = if op == 1 {
            add_with_carry(self.rd(rn), !self.rd(rm), carry, width)
        } else {
            add_with_carry(self.rd(rn), self.rd(rm), carry, width)
        };
        if set_flags {
            self.set_flags(n, z, c, v);
        }
        self.wr_sf(rd, result, sf);
        Ok(())
    }

    fn conditional_compare(&mut self, insn: u32) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let op = (insn >> 30) & 1;
        let operand_field = (insn >> 16) & 0x1F;
        let cond = (insn >> 12) & 0xF;
        let immediate = (insn >> 11) & 1 == 1;
        let rn = (insn >> 5) & 0x1F;
        let nzcv = insn & 0xF;
        let width = if sf { 64 } else { 32 };
        if self.condition_holds(cond) {
            let operand = if immediate {
                u64::from(operand_field)
            } else {
                self.rd(operand_field)
            };
            let (_, n, z, c, v) = if op == 1 {
                sub_with_carry(self.rd(rn), operand, width)
            } else {
                add_with_carry(self.rd(rn), operand, 0, width)
            };
            self.set_flags(n, z, c, v);
        } else {
            self.set_flags(nzcv & 8 != 0, nzcv & 4 != 0, nzcv & 2 != 0, nzcv & 1 != 0);
        }
        Ok(())
    }

    fn conditional_select(&mut self, insn: u32) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let op = (insn >> 30) & 1;
        let rm = (insn >> 16) & 0x1F;
        let cond = (insn >> 12) & 0xF;
        let op2 = (insn >> 10) & 3;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        let result = if self.condition_holds(cond) {
            self.rd(rn)
        } else {
            let b = self.rd(rm);
            match (op, op2) {
                (0, 0b00) => b,
                (0, 0b01) => b.wrapping_add(1),
                (1, 0b00) => !b,
                (1, 0b01) => (!b).wrapping_add(1),
                _ => {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
            }
        };
        self.wr_sf(rd, result, sf);
        Ok(())
    }

    fn data_processing_two_source(&mut self, insn: u32, pc: u64) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let rm = (insn >> 16) & 0x1F;
        let opcode = (insn >> 10) & 0x3F;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        let width = if sf { 64 } else { 32 };
        let a = bits(self.rd(rn), width);
        let b = bits(self.rd(rm), width);
        let result = match opcode {
            0b000010 => a.checked_div(b).unwrap_or(0),
            0b000011 => {
                let sa = sign_extend(a, width) as i64;
                let sb = sign_extend(b, width) as i64;
                // Division by zero gives zero; the most negative value
                // divided by -1 wraps.
                let quotient = if sb == 0 { 0 } else { sa.wrapping_div(sb) };
                bits(quotient as u64, width)
            }
            0b001000 => bits(a << (b % u64::from(width)), width),
            0b001001 => a >> (b % u64::from(width)),
            0b001010 => bits(
                (sign_extend(a, width) as i64 >> (b % u64::from(width))) as u64,
                width,
            ),
            0b001011 => ror(a, (b % u64::from(width)) as u32, width),
            0b010000..=0b010011 => {
                let bytes = 1usize << (opcode & 3);
                u64::from(crc32(0xEDB8_8320, self.rd(rn) as u32, b, bytes))
            }
            0b010100..=0b010111 => {
                let bytes = 1usize << (opcode & 3);
                u64::from(crc32(0x82F6_3B78, self.rd(rn) as u32, b, bytes))
            }
            _ => return Err(Trap::unimplemented(pc, insn, "data processing (2 source)")),
        };
        self.wr_sf(rd, result, sf);
        Ok(())
    }

    fn data_processing_one_source(&mut self, insn: u32, pc: u64) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let opcode = (insn >> 10) & 0x3F;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        let width = if sf { 64 } else { 32 };
        let a = bits(self.rd(rn), width);
        let result = match opcode {
            0b000000 => rbit(a, width),
            0b000001 => rev16(a, width),
            0b000010 => {
                if sf {
                    // REV32 reverses the bytes of each 32-bit half.
                    ((a & 0xFFFF_FFFF) as u32).swap_bytes() as u64
                        | ((((a >> 32) & 0xFFFF_FFFF) as u32).swap_bytes() as u64) << 32
                } else {
                    u64::from((a as u32).swap_bytes())
                }
            }
            0b000011 => {
                if sf {
                    a.swap_bytes()
                } else {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
            }
            0b000100 => {
                let leading = if sf {
                    a.leading_zeros()
                } else {
                    (a as u32).leading_zeros()
                };
                u64::from(leading)
            }
            0b000101 => {
                let sign = a >> (width - 1);
                let x = if sign == 1 { !a } else { a };
                let leading = if sf {
                    x.leading_zeros()
                } else {
                    (x as u32).leading_zeros()
                };
                u64::from(leading.saturating_sub(1))
            }
            _ => return Err(Trap::unimplemented(pc, insn, "data processing (1 source)")),
        };
        self.wr_sf(rd, result, sf);
        Ok(())
    }

    fn data_processing_three_source(&mut self, insn: u32, pc: u64) -> Result<(), Trap> {
        let sf = insn >> 31 == 1;
        let op54 = (insn >> 29) & 3;
        let op31 = (insn >> 21) & 7;
        let rm = (insn >> 16) & 0x1F;
        let o0 = (insn >> 15) & 1;
        let ra = (insn >> 10) & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rd = insn & 0x1F;
        if op54 != 0 {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        let a = self.rd(rn);
        let b = self.rd(rm);
        let acc = self.rd(ra);
        let result = match (op31, o0) {
            (0b000, 0) => acc.wrapping_add(a.wrapping_mul(b)),
            (0b000, 1) => acc.wrapping_sub(a.wrapping_mul(b)),
            (0b001, 0) => {
                let product = i64::from(a as u32 as i32) * i64::from(b as u32 as i32);
                acc.wrapping_add(product as u64)
            }
            (0b001, 1) => {
                let product = i64::from(a as u32 as i32) * i64::from(b as u32 as i32);
                acc.wrapping_sub(product as u64)
            }
            (0b010, 0) => {
                let product = i128::from(a as i64) * i128::from(b as i64);
                (product >> 64) as u64
            }
            (0b101, 0) => {
                let product = u64::from(a as u32) * u64::from(b as u32);
                acc.wrapping_add(product)
            }
            (0b101, 1) => {
                let product = u64::from(a as u32) * u64::from(b as u32);
                acc.wrapping_sub(product)
            }
            (0b110, 0) => {
                let product = u128::from(a) * u128::from(b);
                (product >> 64) as u64
            }
            _ => return Err(Trap::unimplemented(pc, insn, "data processing (3 source)")),
        };
        self.wr_sf(rd, result, sf);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Aarch64Config;

    #[test]
    fn hvc_and_smc_are_undefined_at_el0() {
        let mut bus = Bus::new(crate::UnmappedPolicy::Fault);
        let mut cpu = Aarch64::new(Aarch64Config::default());
        cpu.vbar[3] = 0x1000;
        cpu.el = 0;
        // HVC #0 and SMC #0.
        for insn in [0xD400_0002, 0xD400_0003] {
            let before = cpu.undefined_count();
            assert!(cpu.execute(&mut bus, insn, 0x8000).is_err());
            assert_eq!(cpu.undefined_count(), before + 1, "{insn:#x}");
        }
        cpu.el = 1;
        match cpu.execute(&mut bus, 0xD400_0003, 0x8000) {
            Err(Trap::Sync { esr, .. }) => assert_eq!(esr >> 26, 0x17),
            other => panic!("SMC at EL1 goes to EL3: {other:?}"),
        }
    }

    #[test]
    fn reserved_bitfield_and_extract_forms_are_undefined() {
        let mut bus = Bus::new(crate::UnmappedPolicy::Fault);
        let mut cpu = Aarch64::new(Aarch64Config::default());
        // EXTR w0, w1, w2, #40; EXTR x0 with N clear; UBFM w0 with immr 33
        // and with imms 33; SBFM x0 with N clear.
        for insn in [
            0x1382_A020,
            0x9382_0420,
            0x5321_0020,
            0x5300_8420,
            0x9300_0420,
        ] {
            let before = cpu.undefined_count();
            assert!(cpu.execute(&mut bus, insn, 0x8000).is_err(), "{insn:#x}");
            assert_eq!(cpu.undefined_count(), before + 1, "{insn:#x}");
        }
        // EXTR w0, w1, w2, #8 and UBFM w0, w1, #4, #7 still run.
        cpu.x[1] = 0x1234_5678;
        cpu.x[2] = 0x9ABC_DEF0;
        cpu.execute(&mut bus, 0x1382_2020, 0x8000).unwrap();
        assert_eq!(cpu.x[0], 0x789A_BCDE);
        cpu.execute(&mut bus, 0x5304_1C20, 0x8000).unwrap();
        assert_eq!(cpu.x[0], 0x7);
    }
}
