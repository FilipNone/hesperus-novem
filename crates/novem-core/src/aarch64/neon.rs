// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Advanced SIMD data processing, vector and scalar forms. Scalar forms run
//! the vector code on a single element.

use super::fp::Rounding;
use super::simd::{FBin, FUn, fbin_bits, fun_bits, lane, mask, set_lane, shift_lane, sx};
use super::{Aarch64, Trap};

type Step = Option<Result<(), Trap>>;

fn ok() -> Step {
    Some(Ok(()))
}

fn poly_mul(a: u64, b: u64, bits: u32) -> u128 {
    let mut result = 0u128;
    for bit in 0..bits {
        if (b >> bit) & 1 == 1 {
            result ^= u128::from(a) << bit;
        }
    }
    result
}

/// Bits of the AdvSIMDExpandImm immediate for MOVI and friends.
fn expand_simd_imm(op: u32, cmode: u32, imm8: u64) -> Option<u64> {
    let rep32 = |v: u64| v | (v << 32);
    let rep16 = |v: u64| v | (v << 16) | (v << 32) | (v << 48);
    Some(match cmode >> 1 {
        0 => rep32(imm8),
        1 => rep32(imm8 << 8),
        2 => rep32(imm8 << 16),
        3 => rep32(imm8 << 24),
        4 => rep16(imm8),
        5 => rep16(imm8 << 8),
        6 => {
            if cmode & 1 == 0 {
                rep32((imm8 << 8) | 0xFF)
            } else {
                rep32((imm8 << 16) | 0xFFFF)
            }
        }
        _ => {
            if cmode & 1 == 0 {
                if op == 0 {
                    imm8 * 0x0101_0101_0101_0101
                } else {
                    let mut value = 0u64;
                    for bit in 0..8 {
                        if (imm8 >> bit) & 1 == 1 {
                            value |= 0xFF << (bit * 8);
                        }
                    }
                    value
                }
            } else if op == 0 {
                rep32(super::fp::expand_imm(imm8, 32))
            } else {
                super::fp::expand_imm(imm8, 64)
            }
        }
    })
}

impl Aarch64 {
    pub(crate) fn simd_vector(&mut self, insn: u32) -> Step {
        let q = (insn >> 30) & 1;
        let u = (insn >> 29) & 1;
        let datasize = if q == 1 { 128 } else { 64 };
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rm = (insn >> 16) & 0x1F;
        let size = (insn >> 22) & 3;
        if (insn >> 24) & 1 == 1 {
            // Bit 24 set: shift by immediate, modified immediate, by element.
            if (insn >> 10) & 1 == 1 {
                if (insn >> 19) & 0xF == 0 {
                    return self.modified_immediate(insn, datasize);
                }
                return self.shift_immediate(insn, datasize, false);
            }
            return self.by_element(insn, datasize, false);
        }
        if (insn >> 21) & 1 == 1 {
            match (insn >> 10) & 3 {
                0b00 => return self.three_different(u, size, (insn >> 12) & 0xF, rd, rn, rm, q),
                0b10 => {
                    let opcode = (insn >> 12) & 0x1F;
                    return match (insn >> 17) & 0xF {
                        0b0000 => self.two_misc(u, size, opcode, rd, rn, datasize, false, q),
                        0b1000 => self.across_lanes(u, size, opcode, rd, rn, datasize),
                        _ => None,
                    };
                }
                _ => {
                    let opcode = (insn >> 11) & 0x1F;
                    if (insn >> 10) & 1 == 1 {
                        return self.three_same(u, size, opcode, rd, rn, rm, datasize, false);
                    }
                    return None;
                }
            }
        }
        // Bit 21 clear: copy, permute, extract, table lookup.
        if (insn >> 10) & 1 == 1 && (insn >> 15) & 1 == 0 && (insn >> 21) & 7 == 0 && size == 0 {
            return self.copy(insn, datasize);
        }
        if u == 0 && (insn >> 10) & 3 == 0b10 && (insn >> 15) & 1 == 0 {
            return self.permute(size, (insn >> 12) & 7, rd, rn, rm, datasize);
        }
        if u == 0 && (insn >> 10) & 3 == 0 && (insn >> 15) & 1 == 0 && size == 0 {
            let len = ((insn >> 13) & 3) + 1;
            let extend = (insn >> 12) & 1 == 1;
            return self.table_lookup(len, extend, rd, rn, rm, datasize);
        }
        if u == 1 && (insn >> 10) & 1 == 0 && (insn >> 15) & 1 == 0 && size == 0 {
            let index = (insn >> 11) & 0xF;
            if q == 0 && index >= 8 {
                return None;
            }
            let bytes = (datasize / 8) as usize;
            let n = self.vreg(rn);
            let m = self.vreg(rm);
            let mut out = 0u128;
            for byte in 0..bytes {
                let from = byte + index as usize;
                let value = if from < bytes {
                    lane(n, from, 8)
                } else {
                    lane(m, from - bytes, 8)
                };
                set_lane(&mut out, byte, 8, value);
            }
            self.set_vreg(rd, out, datasize);
            return ok();
        }
        None
    }

    pub(crate) fn simd_scalar(&mut self, insn: u32) -> Step {
        let u = (insn >> 29) & 1;
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rm = (insn >> 16) & 0x1F;
        let size = (insn >> 22) & 3;
        if (insn >> 24) & 1 == 1 {
            if (insn >> 10) & 1 == 1 {
                if (insn >> 19) & 0xF == 0 {
                    return None;
                }
                return self.shift_immediate(insn, 0, true);
            }
            return self.by_element(insn, 0, true);
        }
        if (insn >> 21) & 1 == 1 {
            match (insn >> 10) & 3 {
                0b00 => {
                    let opcode = (insn >> 12) & 0xF;
                    return self.scalar_three_different(size, opcode, rd, rn, rm);
                }
                0b10 => {
                    let opcode = (insn >> 12) & 0x1F;
                    return match (insn >> 17) & 0xF {
                        0b0000 => {
                            let fp = ((0x0C..=0x0F).contains(&opcode) && size >> 1 == 1)
                                || opcode >= 0x18;
                            let esize = if fp { 32 << (size & 1) } else { 8 << size };
                            self.two_misc(u, size, opcode, rd, rn, esize, true, 0)
                        }
                        0b1000 => self.scalar_pairwise(u, size, opcode, rd, rn),
                        _ => None,
                    };
                }
                _ => {
                    if (insn >> 10) & 1 == 1 {
                        let opcode = (insn >> 11) & 0x1F;
                        let esize = if opcode >= 0x18 {
                            32 << (size & 1)
                        } else {
                            8 << size
                        };
                        return self.three_same(u, size, opcode, rd, rn, rm, esize, true);
                    }
                    return None;
                }
            }
        }
        // Scalar copy: DUP (element).
        if (insn >> 10) & 1 == 1 && (insn >> 11) & 0xF == 0 && (insn >> 21) & 7 == 0 && u == 0 {
            let imm5 = (insn >> 16) & 0x1F;
            if imm5 & 0xF == 0 {
                return None;
            }
            let size = imm5.trailing_zeros();
            let esize = 8 << size;
            let index = (imm5 >> (size + 1)) as usize;
            let value = lane(self.vreg(rn), index, esize);
            self.set_vreg(rd, u128::from(value), esize);
            return ok();
        }
        None
    }

    // ---- copy, permute, table lookup, immediates -------------------------

    fn copy(&mut self, insn: u32, datasize: u32) -> Step {
        let op = (insn >> 29) & 1;
        let imm5 = (insn >> 16) & 0x1F;
        let imm4 = (insn >> 11) & 0xF;
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let q = (insn >> 30) & 1;
        if imm5 & 0xF == 0 {
            return None;
        }
        let size = imm5.trailing_zeros();
        let esize = 8 << size;
        let index = (imm5 >> (size + 1)) as usize;
        if op == 1 {
            // INS (element).
            let from = (imm4 >> size) as usize;
            let value = lane(self.vreg(rn), from, esize);
            let mut out = self.vreg(rd);
            set_lane(&mut out, index, esize, value);
            self.simd[rd as usize] = out;
            return ok();
        }
        match imm4 {
            0b0000 | 0b0001 => {
                let value = if imm4 == 0 {
                    lane(self.vreg(rn), index, esize)
                } else {
                    self.rd(rn) & mask(esize)
                };
                let mut out = 0u128;
                for i in 0..(datasize / esize) as usize {
                    set_lane(&mut out, i, esize, value);
                }
                self.set_vreg(rd, out, datasize);
            }
            0b0011 => {
                let mut out = self.vreg(rd);
                set_lane(&mut out, index, esize, self.rd(rn));
                self.simd[rd as usize] = out;
            }
            0b0101 => {
                let value = sx(lane(self.vreg(rn), index, esize), esize) as u64;
                let value = if q == 1 { value } else { value & 0xFFFF_FFFF };
                self.wr(rd, value);
            }
            0b0111 => {
                let value = lane(self.vreg(rn), index, esize);
                self.wr(rd, value);
            }
            _ => return None,
        }
        ok()
    }

    fn permute(
        &mut self,
        size: u32,
        opcode: u32,
        rd: u32,
        rn: u32,
        rm: u32,
        datasize: u32,
    ) -> Step {
        let esize = 8 << size;
        let elements = (datasize / esize) as usize;
        let half = elements / 2;
        let n = self.vreg(rn);
        let m = self.vreg(rm);
        let mut out = 0u128;
        let part = usize::from(opcode >> 2 == 1);
        for i in 0..elements {
            let value = match opcode & 3 {
                1 => {
                    // UZP1/UZP2: even or odd elements of n:m.
                    let from = 2 * i + part;
                    if from < elements {
                        lane(n, from, esize)
                    } else {
                        lane(m, from - elements, esize)
                    }
                }
                2 => {
                    // TRN1/TRN2.
                    let pair = i / 2;
                    if i % 2 == 0 {
                        lane(n, 2 * pair + part, esize)
                    } else {
                        lane(m, 2 * pair + part, esize)
                    }
                }
                3 => {
                    // ZIP1/ZIP2.
                    let base = part * half;
                    if i % 2 == 0 {
                        lane(n, base + i / 2, esize)
                    } else {
                        lane(m, base + i / 2, esize)
                    }
                }
                _ => return None,
            };
            set_lane(&mut out, i, esize, value);
        }
        self.set_vreg(rd, out, datasize);
        ok()
    }

    fn table_lookup(
        &mut self,
        len: u32,
        extend: bool,
        rd: u32,
        rn: u32,
        rm: u32,
        datasize: u32,
    ) -> Step {
        let mut table = Vec::with_capacity(64);
        for reg in 0..len {
            let value = self.vreg((rn + reg) % 32);
            for byte in 0..16 {
                table.push(lane(value, byte, 8));
            }
        }
        let indices = self.vreg(rm);
        let mut out = if extend { self.vreg(rd) } else { 0 };
        for byte in 0..(datasize / 8) as usize {
            let index = lane(indices, byte, 8) as usize;
            if let Some(value) = table.get(index) {
                set_lane(&mut out, byte, 8, *value);
            } else if !extend {
                set_lane(&mut out, byte, 8, 0);
            }
        }
        self.set_vreg(rd, out, datasize);
        ok()
    }

    fn modified_immediate(&mut self, insn: u32, datasize: u32) -> Step {
        let op = (insn >> 29) & 1;
        let cmode = (insn >> 12) & 0xF;
        let rd = insn & 0x1F;
        let imm8 = u64::from(((insn >> 11) & 0xE0) | ((insn >> 5) & 0x1F));
        if (insn >> 11) & 1 == 1 {
            return None;
        }
        if cmode == 0xF && op == 1 && datasize == 64 {
            return None;
        }
        let imm = expand_simd_imm(op, cmode, imm8)?;
        let imm128 = u128::from(imm) | (u128::from(imm) << 64);
        let current = self.vreg(rd);
        let is_orr_bic = cmode < 0xC && cmode & 1 == 1;
        let value = if is_orr_bic {
            if op == 0 {
                current | imm128
            } else {
                current & !imm128
            }
        } else if op == 1 && cmode < 0xE {
            !imm128
        } else {
            imm128
        };
        self.set_vreg(rd, value, datasize);
        ok()
    }

    // ---- three registers, same type -----------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn three_same(
        &mut self,
        u: u32,
        size: u32,
        opcode: u32,
        rd: u32,
        rn: u32,
        rm: u32,
        datasize: u32,
        scalar: bool,
    ) -> Step {
        let n = self.vreg(rn);
        let m = self.vreg(rm);
        let d = self.vreg(rd);
        if opcode >= 0x18 {
            return self.three_same_fp(u, size, opcode, rd, n, m, d, datasize, scalar);
        }
        if opcode == 0x03 {
            let value = match (u, size) {
                (0, 0) => n & m,
                (0, 1) => n & !m,
                (0, 2) => n | m,
                (0, 3) => n | !m,
                (1, 0) => n ^ m,
                (1, 1) => (d & n) | (!d & m),
                (1, 2) => (d & !m) | (n & m),
                _ => (d & m) | (n & !m),
            };
            self.set_vreg(rd, value, datasize);
            return ok();
        }
        // Reserved vector forms: 64-bit lanes need Q, some ops have none,
        // SQDMULH has no bytes and PMUL only bytes.
        if !scalar {
            let no_doubles = matches!(opcode, 0x00 | 0x02 | 0x04 | 0x0C..=0x0F | 0x12..=0x16);
            if (size == 3 && (datasize == 64 || no_doubles))
                || (opcode == 0x16 && size == 0)
                || (opcode == 0x13 && u == 1 && size != 0)
            {
                return None;
            }
        }
        let esize = 8 << size;
        let elements = (datasize / esize) as usize;
        let signed = u == 0;
        let ext = |v: u64| -> i128 {
            if signed {
                i128::from(sx(v, esize))
            } else {
                i128::from(v)
            }
        };
        // Pairwise ops read the concatenation m:n.
        if matches!(opcode, 0x14 | 0x15 | 0x17) {
            if scalar {
                return None;
            }
            let mut out = 0u128;
            for i in 0..elements {
                let (src, j) = if i < elements / 2 {
                    (n, 2 * i)
                } else {
                    (m, 2 * i - elements)
                };
                let a = lane(src, j, esize);
                let b = lane(src, j + 1, esize);
                let value = match opcode {
                    0x14 => {
                        if ext(a) >= ext(b) {
                            a
                        } else {
                            b
                        }
                    }
                    0x15 => {
                        if ext(a) <= ext(b) {
                            a
                        } else {
                            b
                        }
                    }
                    _ => {
                        if u == 1 {
                            return None;
                        }
                        a.wrapping_add(b)
                    }
                };
                set_lane(&mut out, i, esize, value);
            }
            self.set_vreg(rd, out, datasize);
            return ok();
        }
        let mut out = 0u128;
        for i in 0..elements {
            let a = lane(n, i, esize);
            let b = lane(m, i, esize);
            let acc = lane(d, i, esize);
            let all = |c: bool| if c { mask(esize) } else { 0 };
            let value = match opcode {
                0x00 => ((ext(a) + ext(b)) >> 1) as u64,
                0x01 => {
                    if signed {
                        self.sat_signed(ext(a) + ext(b), esize)
                    } else {
                        self.sat_unsigned(ext(a) + ext(b), esize)
                    }
                }
                0x02 => ((ext(a) + ext(b) + 1) >> 1) as u64,
                0x04 => ((ext(a) - ext(b)) >> 1) as u64,
                0x05 => {
                    if signed {
                        self.sat_signed(ext(a) - ext(b), esize)
                    } else {
                        self.sat_unsigned(ext(a) - ext(b), esize)
                    }
                }
                0x06 => all(ext(a) > ext(b)),
                0x07 => all(ext(a) >= ext(b)),
                0x08..=0x0B => {
                    let shift = sx(b & 0xFF, 8);
                    let round = opcode & 2 != 0;
                    let wide = shift_lane(a, shift, esize, signed, round);
                    if opcode & 1 == 1 {
                        if signed {
                            self.sat_signed(wide, esize)
                        } else {
                            self.sat_unsigned(wide, esize)
                        }
                    } else {
                        wide as u64
                    }
                }
                0x0C => {
                    if ext(a) >= ext(b) {
                        a
                    } else {
                        b
                    }
                }
                0x0D => {
                    if ext(a) <= ext(b) {
                        a
                    } else {
                        b
                    }
                }
                0x0E => (ext(a) - ext(b)).unsigned_abs() as u64,
                0x0F => acc.wrapping_add((ext(a) - ext(b)).unsigned_abs() as u64),
                0x10 => {
                    if u == 0 {
                        a.wrapping_add(b)
                    } else {
                        a.wrapping_sub(b)
                    }
                }
                0x11 => {
                    if u == 0 {
                        all(a & b != 0)
                    } else {
                        all(a == b)
                    }
                }
                0x12 => {
                    let product = a.wrapping_mul(b);
                    if u == 0 {
                        acc.wrapping_add(product)
                    } else {
                        acc.wrapping_sub(product)
                    }
                }
                0x13 => {
                    if u == 0 {
                        a.wrapping_mul(b)
                    } else {
                        poly_mul(a, b, 8) as u64
                    }
                }
                0x16 => {
                    let product = 2 * i128::from(sx(a, esize)) * i128::from(sx(b, esize));
                    let round = if u == 1 { 1i128 << (esize - 1) } else { 0 };
                    self.sat_signed((product + round) >> esize, esize)
                }
                _ => return None,
            };
            set_lane(&mut out, i, esize, value);
        }
        self.set_vreg(rd, out, datasize);
        ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn three_same_fp(
        &mut self,
        u: u32,
        size: u32,
        opcode: u32,
        rd: u32,
        n: u128,
        m: u128,
        d: u128,
        datasize: u32,
        scalar: bool,
    ) -> Step {
        let esize = 32 << (size & 1);
        let a_bit = size >> 1;
        let op = match (u, a_bit, opcode) {
            (0, 0, 0x18) => FBin::MaxNum,
            (0, 0, 0x19) => FBin::Mla,
            (0, 0, 0x1A) => FBin::Add,
            (0, 0, 0x1B) => FBin::Mulx,
            (0, 0, 0x1C) => FBin::CmEq,
            (0, 0, 0x1E) => FBin::Max,
            (0, 0, 0x1F) => FBin::RecipStep,
            (0, 1, 0x18) => FBin::MinNum,
            (0, 1, 0x19) => FBin::Mls,
            (0, 1, 0x1A) => FBin::Sub,
            (0, 1, 0x1E) => FBin::Min,
            (0, 1, 0x1F) => FBin::RsqrtStep,
            (1, 0, 0x18) => FBin::MaxNum,
            (1, 0, 0x1A) => FBin::Add,
            (1, 0, 0x1B) => FBin::Mul,
            (1, 0, 0x1C) => FBin::CmGe,
            (1, 0, 0x1D) => FBin::AcGe,
            (1, 0, 0x1E) => FBin::Max,
            (1, 0, 0x1F) => FBin::Div,
            (1, 1, 0x18) => FBin::MinNum,
            (1, 1, 0x1A) => FBin::Abd,
            (1, 1, 0x1C) => FBin::CmGt,
            (1, 1, 0x1D) => FBin::AcGt,
            (1, 1, 0x1E) => FBin::Min,
            _ => return None,
        };
        let pairwise = u == 1 && a_bit == 0 && matches!(opcode, 0x18 | 0x1A | 0x1E)
            || u == 1 && a_bit == 1 && matches!(opcode, 0x18 | 0x1E);
        // Double lanes in a 64-bit vector are reserved.
        if scalar && pairwise || !scalar && esize == 64 && datasize == 64 {
            return None;
        }
        let elements = (datasize / esize).max(1) as usize;
        let mut out = 0u128;
        for i in 0..elements {
            let (a, b) = if pairwise {
                let (src, j) = if i < elements / 2 {
                    (n, 2 * i)
                } else {
                    (m, 2 * i - elements)
                };
                (lane(src, j, esize), lane(src, j + 1, esize))
            } else {
                (lane(n, i, esize), lane(m, i, esize))
            };
            let value = fbin_bits(op, esize, a, b, lane(d, i, esize));
            set_lane(&mut out, i, esize, value);
        }
        self.set_vreg(rd, out, datasize);
        ok()
    }

    // ---- three registers, different types ---------------------------------

    #[allow(clippy::too_many_arguments)]
    fn three_different(
        &mut self,
        u: u32,
        size: u32,
        opcode: u32,
        rd: u32,
        rn: u32,
        rm: u32,
        q: u32,
    ) -> Step {
        let esize = 8 << size;
        if esize == 64 && opcode != 0xE {
            return None;
        }
        let wide = esize * 2;
        let elements = (64 / esize) as usize;
        let part = q as usize;
        let n = self.vreg(rn);
        let m = self.vreg(rm);
        let d = self.vreg(rd);
        let signed = u == 0;
        let ext = |v: u64| -> i128 {
            if signed {
                i128::from(sx(v, esize))
            } else {
                i128::from(v)
            }
        };
        // Narrowing high-half ops: wide sources, narrow result.
        if matches!(opcode, 0x4 | 0x6) {
            let mut out = if part == 1 {
                d & u128::from(u64::MAX)
            } else {
                0
            };
            for i in 0..elements {
                let a = lane(n, i, wide);
                let b = lane(m, i, wide);
                let sum = if opcode == 0x4 {
                    u128::from(a) + u128::from(b)
                } else {
                    u128::from(a).wrapping_sub(u128::from(b))
                };
                let round = if u == 1 { 1u128 << (esize - 1) } else { 0 };
                let value = (sum.wrapping_add(round) >> esize) as u64;
                set_lane(&mut out, i + part * elements, esize, value);
            }
            self.set_vreg(rd, out, if part == 1 { 128 } else { 64 });
            return ok();
        }
        if opcode == 0xE {
            if u == 1 {
                return None;
            }
            let mut out = 0u128;
            if esize == 64 {
                let product = poly_mul(lane(n, part, 64), lane(m, part, 64), 64);
                self.simd[rd as usize] = product;
                return ok();
            }
            if esize != 8 {
                return None;
            }
            for i in 0..elements {
                let a = lane(n, i + part * elements, 8);
                let b = lane(m, i + part * elements, 8);
                set_lane(&mut out, i, 16, poly_mul(a, b, 8) as u64);
            }
            self.simd[rd as usize] = out;
            return ok();
        }
        let mut out = 0u128;
        for i in 0..elements {
            let src = i + part * elements;
            let a_narrow = lane(n, src, esize);
            let b = ext(lane(m, src, esize));
            let acc = lane(d, i, wide);
            let value: u64 = match opcode {
                0x0 => (ext(a_narrow) + b) as u64,
                0x1 => {
                    let a = lane(n, i, wide);
                    (i128::from(a) + b) as u64
                }
                0x2 => (ext(a_narrow) - b) as u64,
                0x3 => {
                    let a = lane(n, i, wide);
                    (i128::from(a) - b) as u64
                }
                0x5 => acc.wrapping_add((ext(a_narrow) - b).unsigned_abs() as u64),
                0x7 => (ext(a_narrow) - b).unsigned_abs() as u64,
                0x8 => acc.wrapping_add((ext(a_narrow) * b) as u64),
                0xA => acc.wrapping_sub((ext(a_narrow) * b) as u64),
                0xC => (ext(a_narrow) * b) as u64,
                0x9 | 0xB | 0xD => {
                    if u == 1 {
                        return None;
                    }
                    let product = self.sat_signed(2 * ext(a_narrow) * b, wide);
                    match opcode {
                        0x9 => self.sat_signed(
                            i128::from(sx(acc, wide)) + i128::from(sx(product, wide)),
                            wide,
                        ),
                        0xB => self.sat_signed(
                            i128::from(sx(acc, wide)) - i128::from(sx(product, wide)),
                            wide,
                        ),
                        _ => product,
                    }
                }
                _ => return None,
            };
            set_lane(&mut out, i, wide, value);
        }
        self.simd[rd as usize] = out;
        ok()
    }

    fn scalar_three_different(
        &mut self,
        size: u32,
        opcode: u32,
        rd: u32,
        rn: u32,
        rm: u32,
    ) -> Step {
        let esize = 8 << size;
        if !matches!(esize, 16 | 32) || !matches!(opcode, 0x9 | 0xB | 0xD) {
            return None;
        }
        let wide = esize * 2;
        let a = i128::from(sx(lane(self.vreg(rn), 0, esize), esize));
        let b = i128::from(sx(lane(self.vreg(rm), 0, esize), esize));
        let acc = i128::from(sx(lane(self.vreg(rd), 0, wide), wide));
        let product = self.sat_signed(2 * a * b, wide);
        let value = match opcode {
            0x9 => self.sat_signed(acc + i128::from(sx(product, wide)), wide),
            0xB => self.sat_signed(acc - i128::from(sx(product, wide)), wide),
            _ => product,
        };
        self.set_vreg(rd, u128::from(value), wide);
        ok()
    }

    // ---- two registers, miscellaneous --------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn two_misc(
        &mut self,
        u: u32,
        size: u32,
        opcode: u32,
        rd: u32,
        rn: u32,
        datasize: u32,
        scalar: bool,
        q: u32,
    ) -> Step {
        let n = self.vreg(rn);
        let d = self.vreg(rd);
        // Floating-point forms.
        if (0x0C..=0x0F).contains(&opcode) && size >> 1 == 1 || opcode >= 0x18 {
            return self.two_misc_fp(u, size, opcode, rd, n, datasize, scalar);
        }
        let esize = 8 << size;
        let elements = (datasize / esize).max(1) as usize;
        match opcode {
            0x12 | 0x14 if !scalar || opcode == 0x14 || u == 1 => {
                return self.narrow(u, size, opcode, rd, n, d, q, scalar);
            }
            0x13 if u == 1 && !scalar => {
                // SHLL: widen and shift by the element size.
                let part = q as usize;
                let count = (64 / esize) as usize;
                let mut out = 0u128;
                for i in 0..count {
                    let value = lane(n, i + part * count, esize) << esize;
                    set_lane(&mut out, i, esize * 2, value);
                }
                self.simd[rd as usize] = out;
                return ok();
            }
            0x16 if !scalar => {
                // FCVTN (single or double to the half width).
                let part = q as usize;
                let src_size = 32 << (size & 1);
                let dst_size = src_size / 2;
                let count = (64 / src_size) as usize;
                let mut out = if part == 1 {
                    d & u128::from(u64::MAX)
                } else {
                    0
                };
                for i in 0..count {
                    let value = lane(n, i, src_size);
                    let narrowed = if src_size == 32 {
                        u64::from(super::fp::f32_to_f16(f32::from_bits(value as u32)))
                    } else if u == 1 {
                        // FCVTXN: round to odd.
                        round_to_odd_f32(f64::from_bits(value))
                    } else {
                        u64::from(narrow_f64(f64::from_bits(value)).to_bits())
                    };
                    set_lane(&mut out, i + part * count, dst_size, narrowed);
                }
                self.set_vreg(rd, out, if part == 1 { 128 } else { 64 });
                return ok();
            }
            0x16 if scalar && u == 1 => {
                let value = round_to_odd_f32(f64::from_bits(lane(n, 0, 64)));
                self.set_vreg(rd, u128::from(value), 32);
                return ok();
            }
            0x17 if !scalar => {
                // FCVTL.
                let part = q as usize;
                let dst_size = 32 << (size & 1);
                let src_size = dst_size / 2;
                let count = (64 / src_size) as usize;
                let mut out = 0u128;
                for i in 0..count {
                    let value = lane(n, i + part * count, src_size);
                    let widened = if src_size == 16 {
                        u64::from(super::fp::f16_to_f32(value as u16).to_bits())
                    } else {
                        f64::from(f32::from_bits(value as u32)).to_bits()
                    };
                    set_lane(&mut out, i, dst_size, widened);
                }
                self.simd[rd as usize] = out;
                return ok();
            }
            0x1C if size >> 1 == 1 => {
                // URECPE / URSQRTE on 32-bit lanes.
                let mut out = 0u128;
                for i in 0..elements.min((datasize / 32) as usize) {
                    let value = lane(n, i, 32) as u32;
                    let est = if u == 0 {
                        super::fp::unsigned_recip_estimate(value)
                    } else {
                        super::fp::unsigned_rsqrt_estimate(value)
                    };
                    set_lane(&mut out, i, 32, u64::from(est));
                }
                self.set_vreg(rd, out, datasize);
                return ok();
            }
            _ => {}
        }
        let mut out = 0u128;
        // Pairwise widening adds.
        if matches!(opcode, 0x02 | 0x06) && !scalar {
            let wide = esize * 2;
            for i in 0..(datasize / wide) as usize {
                let a = lane(n, 2 * i, esize);
                let b = lane(n, 2 * i + 1, esize);
                let sum = if u == 0 {
                    (sx(a, esize) + sx(b, esize)) as u64
                } else {
                    a + b
                };
                let value = if opcode == 0x06 {
                    lane(d, i, wide).wrapping_add(sum)
                } else {
                    sum
                };
                set_lane(&mut out, i, wide, value);
            }
            self.set_vreg(rd, out, datasize);
            return ok();
        }
        if matches!(opcode, 0x00 | 0x01) && !scalar {
            // REV64, REV32, REV16: reverse elements within containers.
            let container = match (u, opcode) {
                (0, 0) => 64,
                (1, 0) => 32,
                (0, 1) => 16,
                _ => return None,
            };
            if esize >= container {
                return None;
            }
            let per = (container / esize) as usize;
            for i in 0..elements {
                let base = i / per * per;
                let from = base + (per - 1 - (i - base));
                set_lane(&mut out, i, esize, lane(n, from, esize));
            }
            self.set_vreg(rd, out, datasize);
            return ok();
        }
        if opcode == 0x05 && !scalar {
            let value = match (u, size) {
                (0, 0) => {
                    for i in 0..elements {
                        set_lane(&mut out, i, 8, u64::from(lane(n, i, 8).count_ones()));
                    }
                    out
                }
                (1, 0) => !n,
                (1, 1) => {
                    for i in 0..(datasize / 8) as usize {
                        set_lane(
                            &mut out,
                            i,
                            8,
                            u64::from((lane(n, i, 8) as u8).reverse_bits()),
                        );
                    }
                    out
                }
                _ => return None,
            };
            self.set_vreg(rd, value, datasize);
            return ok();
        }
        for i in 0..elements {
            let a = lane(n, i, esize);
            let s = i128::from(sx(a, esize));
            let all = |c: bool| if c { mask(esize) } else { 0 };
            let value = match (opcode, u) {
                (0x03, 0) => {
                    // SUQADD: signed accumulate of an unsigned value.
                    let acc = i128::from(sx(lane(d, i, esize), esize));
                    self.sat_signed(acc + i128::from(a), esize)
                }
                (0x03, 1) => {
                    // USQADD.
                    let acc = i128::from(lane(d, i, esize));
                    self.sat_unsigned(acc + s, esize)
                }
                (0x04, 0) => {
                    // CLS.
                    let v = a << (64 - esize);
                    let v = if (v as i64) < 0 { !v } else { v };
                    u64::from((v.leading_zeros().min(esize)).saturating_sub(1))
                }
                (0x04, 1) => {
                    let v = a << (64 - esize);
                    u64::from(if a == 0 { esize } else { v.leading_zeros() })
                }
                (0x07, 0) => self.sat_signed(s.abs(), esize),
                (0x07, 1) => self.sat_signed(-s, esize),
                (0x08, 0) => all(s > 0),
                (0x08, 1) => all(s >= 0),
                (0x09, 0) => all(s == 0),
                (0x09, 1) => all(s <= 0),
                (0x0A, 0) => all(s < 0),
                (0x0B, 0) => s.unsigned_abs() as u64,
                (0x0B, 1) => (-s) as u64,
                _ => return None,
            };
            set_lane(&mut out, i, esize, value);
        }
        self.set_vreg(rd, out, datasize);
        ok()
    }

    /// XTN, SQXTN, UQXTN and SQXTUN.
    #[allow(clippy::too_many_arguments)]
    fn narrow(
        &mut self,
        u: u32,
        size: u32,
        opcode: u32,
        rd: u32,
        n: u128,
        d: u128,
        q: u32,
        scalar: bool,
    ) -> Step {
        let esize = 8 << size;
        if esize == 64 {
            return None;
        }
        let wide = esize * 2;
        let count = if scalar { 1 } else { (64 / esize) as usize };
        let part = if scalar { 0 } else { q as usize };
        let mut out = if part == 1 {
            d & u128::from(u64::MAX)
        } else {
            0
        };
        for i in 0..count {
            let a = lane(n, i, wide);
            let value = match (opcode, u) {
                (0x12, 0) => a & mask(esize),
                (0x12, 1) => self.sat_unsigned(i128::from(sx(a, wide)), esize),
                (0x14, 0) => self.sat_signed(i128::from(sx(a, wide)), esize),
                (0x14, 1) => self.sat_unsigned(i128::from(a), esize),
                _ => return None,
            };
            set_lane(&mut out, i + part * count, esize, value);
        }
        let datasize = if scalar {
            esize
        } else if part == 1 {
            128
        } else {
            64
        };
        self.set_vreg(rd, out, datasize);
        ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn two_misc_fp(
        &mut self,
        u: u32,
        size: u32,
        opcode: u32,
        rd: u32,
        n: u128,
        datasize: u32,
        scalar: bool,
    ) -> Step {
        let esize = 32 << (size & 1);
        let a_bit = size >> 1;
        let op = match (a_bit, u, opcode) {
            (1, 0, 0x0C) => FUn::CmGtZero,
            (1, 1, 0x0C) => FUn::CmGeZero,
            (1, 0, 0x0D) => FUn::CmEqZero,
            (1, 1, 0x0D) => FUn::CmLeZero,
            (1, 0, 0x0E) => FUn::CmLtZero,
            (1, 0, 0x0F) => FUn::Abs,
            (1, 1, 0x0F) => FUn::Neg,
            (0, 0, 0x18) => FUn::Round(Rounding::TiesEven),
            (0, 1, 0x18) => FUn::Round(Rounding::TiesAway),
            (0, 0, 0x19) => FUn::Round(Rounding::MinusInf),
            (0, 1, 0x19) => FUn::Round(self.rounding()),
            (0, 0, 0x1A) => FUn::ToSigned(Rounding::TiesEven),
            (0, 1, 0x1A) => FUn::ToUnsigned(Rounding::TiesEven),
            (0, 0, 0x1B) => FUn::ToSigned(Rounding::MinusInf),
            (0, 1, 0x1B) => FUn::ToUnsigned(Rounding::MinusInf),
            (0, 0, 0x1C) => FUn::ToSigned(Rounding::TiesAway),
            (0, 1, 0x1C) => FUn::ToUnsigned(Rounding::TiesAway),
            (0, 0, 0x1D) => FUn::FromSigned,
            (0, 1, 0x1D) => FUn::FromUnsigned,
            (1, 0, 0x18) => FUn::Round(Rounding::PlusInf),
            (1, 0, 0x19) => FUn::Round(Rounding::Zero),
            (1, 1, 0x19) => FUn::Round(self.rounding()),
            (1, 0, 0x1A) => FUn::ToSigned(Rounding::PlusInf),
            (1, 1, 0x1A) => FUn::ToUnsigned(Rounding::PlusInf),
            (1, 0, 0x1B) => FUn::ToSigned(Rounding::Zero),
            (1, 1, 0x1B) => FUn::ToUnsigned(Rounding::Zero),
            (1, 0, 0x1D) => FUn::RecipEst,
            (1, 1, 0x1D) => FUn::RsqrtEst,
            (1, 0, 0x1F) if scalar => FUn::RecipExp,
            (1, 1, 0x1F) => FUn::Sqrt,
            _ => return None,
        };
        let elements = (datasize / esize).max(1) as usize;
        let mut out = 0u128;
        for i in 0..elements {
            let value = fun_bits(op, esize, lane(n, i, esize)).0;
            set_lane(&mut out, i, esize, value);
        }
        self.set_vreg(rd, out, datasize);
        ok()
    }

    // ---- across lanes and scalar pairwise -----------------------------------

    fn across_lanes(
        &mut self,
        u: u32,
        size: u32,
        opcode: u32,
        rd: u32,
        rn: u32,
        datasize: u32,
    ) -> Step {
        let n = self.vreg(rn);
        if matches!(opcode, 0x0C | 0x0F) {
            if u == 0 || size & 1 == 1 {
                return None;
            }
            let op = match (opcode, size >> 1) {
                (0x0C, 0) => FBin::MaxNum,
                (0x0C, _) => FBin::MinNum,
                (0x0F, 0) => FBin::Max,
                _ => FBin::Min,
            };
            let elements = (datasize / 32) as usize;
            let mut acc = lane(n, 0, 32);
            for i in 1..elements {
                acc = fbin_bits(op, 32, acc, lane(n, i, 32), 0);
            }
            self.set_vreg(rd, u128::from(acc), 32);
            return ok();
        }
        let esize = 8 << size;
        let elements = (datasize / esize) as usize;
        let signed = u == 0;
        let ext = |v: u64| -> i128 {
            if signed {
                i128::from(sx(v, esize))
            } else {
                i128::from(v)
            }
        };
        let values: Vec<i128> = (0..elements).map(|i| ext(lane(n, i, esize))).collect();
        let (value, width) = match opcode {
            0x03 => (values.iter().sum::<i128>() as u64, esize * 2),
            0x0A => (*values.iter().max()? as u64, esize),
            0x1A => (*values.iter().min()? as u64, esize),
            0x1B if u == 0 => (values.iter().sum::<i128>() as u64, esize),
            _ => return None,
        };
        self.set_vreg(rd, u128::from(value & mask(width)), width);
        ok()
    }

    fn scalar_pairwise(&mut self, u: u32, size: u32, opcode: u32, rd: u32, rn: u32) -> Step {
        let n = self.vreg(rn);
        if u == 0 && opcode == 0x1B && size == 3 {
            let value = lane(n, 0, 64).wrapping_add(lane(n, 1, 64));
            self.set_vreg(rd, u128::from(value), 64);
            return ok();
        }
        if u != 1 {
            return None;
        }
        let esize = 32 << (size & 1);
        let op = match (opcode, size >> 1) {
            (0x0C, 0) => FBin::MaxNum,
            (0x0C, 1) => FBin::MinNum,
            (0x0D, 0) => FBin::Add,
            (0x0F, 0) => FBin::Max,
            (0x0F, 1) => FBin::Min,
            _ => return None,
        };
        let value = fbin_bits(op, esize, lane(n, 0, esize), lane(n, 1, esize), 0);
        self.set_vreg(rd, u128::from(value), esize);
        ok()
    }

    // ---- shifts by immediate ------------------------------------------------

    fn shift_immediate(&mut self, insn: u32, datasize: u32, scalar: bool) -> Step {
        let u = (insn >> 29) & 1;
        let q = (insn >> 30) & 1;
        let immh = (insn >> 19) & 0xF;
        let immhb = (insn >> 16) & 0x7F;
        let opcode = (insn >> 11) & 0x1F;
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let esize = 8u32 << (31 - immh.leading_zeros());
        let n = self.vreg(rn);
        let d = self.vreg(rd);
        let right = 2 * esize - immhb;
        let left = immhb - esize;
        let signed = u == 0;
        // Narrowing shifts.
        if (0x10..=0x13).contains(&opcode) {
            if esize == 64 {
                return None;
            }
            let wide = esize * 2;
            let count = if scalar { 1 } else { (64 / esize) as usize };
            let part = if scalar { 0 } else { q as usize };
            let mut out = if part == 1 {
                d & u128::from(u64::MAX)
            } else {
                0
            };
            for i in 0..count {
                let a = lane(n, i, wide);
                let round = opcode & 1 == 1;
                let value = match (opcode >> 1 & 1, u) {
                    (0, 0) => {
                        if scalar {
                            return None;
                        }
                        (shift_lane(a, -(right as i64), wide, false, round) as u64) & mask(esize)
                    }
                    (0, 1) => {
                        let wide_value = shift_lane(a, -(right as i64), wide, true, round);
                        self.sat_unsigned(wide_value, esize)
                    }
                    (_, 0) => {
                        let wide_value = shift_lane(a, -(right as i64), wide, true, round);
                        self.sat_signed(wide_value, esize)
                    }
                    _ => {
                        let wide_value = shift_lane(a, -(right as i64), wide, false, round);
                        self.sat_unsigned(wide_value, esize)
                    }
                };
                set_lane(&mut out, i + part * count, esize, value);
            }
            let size = if scalar {
                esize
            } else if part == 1 {
                128
            } else {
                64
            };
            self.set_vreg(rd, out, size);
            return ok();
        }
        if opcode == 0x14 {
            // SSHLL / USHLL.
            if scalar || esize == 64 {
                return None;
            }
            let count = (64 / esize) as usize;
            let part = q as usize;
            let mut out = 0u128;
            for i in 0..count {
                let a = lane(n, i + part * count, esize);
                let value = if signed { sx(a, esize) as u64 } else { a };
                set_lane(&mut out, i, esize * 2, value << left);
            }
            self.simd[rd as usize] = out;
            return ok();
        }
        if opcode == 0x1C || opcode == 0x1F {
            if esize < 32 {
                return None;
            }
            let fbits = right;
            let width = if scalar { esize } else { datasize };
            let mut out = 0u128;
            for i in 0..(width / esize) as usize {
                let a = lane(n, i, esize);
                let value = if opcode == 0x1C {
                    super::simd::int_to_fp(a, esize, signed, esize, fbits)
                } else {
                    super::simd::fixed_from_fp(a, esize, fbits, esize, signed, Rounding::Zero)
                };
                set_lane(&mut out, i, esize, value);
            }
            self.set_vreg(rd, out, width);
            return ok();
        }
        let width = if scalar { esize } else { datasize };
        let mut out = 0u128;
        for i in 0..(width / esize) as usize {
            let a = lane(n, i, esize);
            let acc = lane(d, i, esize);
            let value = match opcode {
                0x00 => shift_lane(a, -(right as i64), esize, signed, false) as u64,
                0x02 => {
                    acc.wrapping_add(shift_lane(a, -(right as i64), esize, signed, false) as u64)
                }
                0x04 => shift_lane(a, -(right as i64), esize, signed, true) as u64,
                0x06 => {
                    acc.wrapping_add(shift_lane(a, -(right as i64), esize, signed, true) as u64)
                }
                0x08 if u == 1 => {
                    let m = if right >= esize {
                        0
                    } else {
                        mask(esize) >> right
                    };
                    let shifted = if right >= esize { 0 } else { a >> right };
                    (acc & !m) | shifted
                }
                0x0A => {
                    if u == 0 {
                        a << left
                    } else {
                        let m = mask(esize) << left;
                        (acc & !m) | (a << left)
                    }
                }
                0x0C if u == 1 => {
                    let wide = shift_lane(a, i64::from(left), esize, true, false);
                    self.sat_unsigned(wide, esize)
                }
                0x0E => {
                    let wide = shift_lane(a, i64::from(left), esize, signed, false);
                    if signed {
                        self.sat_signed(wide, esize)
                    } else {
                        self.sat_unsigned(wide, esize)
                    }
                }
                _ => return None,
            };
            set_lane(&mut out, i, esize, value);
        }
        self.set_vreg(rd, out, width);
        ok()
    }

    // ---- by element ------------------------------------------------------------

    fn by_element(&mut self, insn: u32, datasize: u32, scalar: bool) -> Step {
        let u = (insn >> 29) & 1;
        let q = (insn >> 30) & 1;
        let size = (insn >> 22) & 3;
        let l = (insn >> 21) & 1;
        let m_bit = (insn >> 20) & 1;
        let rm4 = (insn >> 16) & 0xF;
        let opcode = (insn >> 12) & 0xF;
        let h = (insn >> 11) & 1;
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let n = self.vreg(rn);
        let d = self.vreg(rd);
        let fp_op = matches!(opcode, 0x1 | 0x5 | 0x9);
        if fp_op && size >> 1 == 1 {
            let esize = 32 << (size & 1);
            let index = if size & 1 == 0 { (h << 1) | l } else { h } as usize;
            let rm = (m_bit << 4) | rm4;
            let element = lane(self.vreg(rm), index, esize);
            let op = match (opcode, u) {
                (0x1, 0) => FBin::Mla,
                (0x5, 0) => FBin::Mls,
                (0x9, 0) => FBin::Mul,
                (0x9, 1) => FBin::Mulx,
                _ => return None,
            };
            let width = if scalar { esize } else { datasize };
            let mut out = 0u128;
            for i in 0..(width / esize) as usize {
                let value = fbin_bits(op, esize, lane(n, i, esize), element, lane(d, i, esize));
                set_lane(&mut out, i, esize, value);
            }
            self.set_vreg(rd, out, width);
            return ok();
        }
        let esize = 8 << size;
        let (index, rm) = match esize {
            16 => ((h << 2) | (l << 1) | m_bit, rm4),
            32 => ((h << 1) | l, (m_bit << 4) | rm4),
            _ => return None,
        };
        let element = lane(self.vreg(rm), index as usize, esize);
        let e = i128::from(sx(element, esize));
        let eu = i128::from(element);
        let signed = u == 0;
        // Long forms: SMLAL, SQDMLAL, SMLSL, SQDMLSL, SMULL, SQDMULL.
        if matches!(opcode, 0x2 | 0x3 | 0x6 | 0x7 | 0xA | 0xB) {
            let wide = esize * 2;
            let count = if scalar { 1 } else { (64 / esize) as usize };
            let part = if scalar { 0 } else { q as usize };
            let mut out = 0u128;
            for i in 0..count {
                let a_raw = lane(n, i + part * count, esize);
                let acc = lane(d, i, wide);
                let value = match opcode {
                    0x2 | 0x6 | 0xA => {
                        if scalar {
                            return None;
                        }
                        let product = if signed {
                            (i128::from(sx(a_raw, esize)) * e) as u64
                        } else {
                            (i128::from(a_raw) * eu) as u64
                        };
                        match opcode {
                            0x2 => acc.wrapping_add(product),
                            0x6 => acc.wrapping_sub(product),
                            _ => product,
                        }
                    }
                    _ => {
                        if u == 1 {
                            return None;
                        }
                        let product = self.sat_signed(2 * i128::from(sx(a_raw, esize)) * e, wide);
                        match opcode {
                            0x3 => self.sat_signed(
                                i128::from(sx(acc, wide)) + i128::from(sx(product, wide)),
                                wide,
                            ),
                            0x7 => self.sat_signed(
                                i128::from(sx(acc, wide)) - i128::from(sx(product, wide)),
                                wide,
                            ),
                            _ => product,
                        }
                    }
                };
                set_lane(&mut out, i, wide, value);
            }
            let width = if scalar { wide } else { 128 };
            self.set_vreg(rd, out, width);
            return ok();
        }
        let width = if scalar { esize } else { datasize };
        let mut out = 0u128;
        for i in 0..(width / esize) as usize {
            let a = lane(n, i, esize);
            let acc = lane(d, i, esize);
            let value = match (opcode, u) {
                (0x0, 1) => acc.wrapping_add(a.wrapping_mul(element)),
                (0x4, 1) => acc.wrapping_sub(a.wrapping_mul(element)),
                (0x8, 0) => a.wrapping_mul(element),
                (0xC, 0) | (0xD, 0) => {
                    let product = 2 * i128::from(sx(a, esize)) * e;
                    let round = if opcode == 0xD {
                        1i128 << (esize - 1)
                    } else {
                        0
                    };
                    self.sat_signed((product + round) >> esize, esize)
                }
                _ => return None,
            };
            set_lane(&mut out, i, esize, value);
        }
        self.set_vreg(rd, out, width);
        ok()
    }
}

/// Double to single, rounding to nearest even (the host's conversion).
fn narrow_f64(value: f64) -> f32 {
    if value.is_nan() {
        let bits = value.to_bits();
        let sign = ((bits >> 63) as u32) << 31;
        return f32::from_bits(sign | 0x7FC0_0000 | ((bits >> 29) as u32 & 0x3F_FFFF));
    }
    value as f32
}

/// FCVTXN: double to single, rounding to odd.
fn round_to_odd_f32(value: f64) -> u64 {
    let narrowed = value as f32;
    if value.is_nan() || value.is_infinite() || f64::from(narrowed) == value {
        return u64::from(narrow_f64(value).to_bits());
    }
    // Truncate toward zero, then set the lowest bit.
    let mut bits = narrowed.to_bits();
    if f64::from(narrowed).abs() > value.abs() {
        bits -= 1;
    }
    u64::from(bits | 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aarch64::Aarch64Config;
    use crate::bus::{Bus, UnmappedPolicy};
    use crate::memory::Memory;

    /// Encodings assembled with llvm-mc; each must decode and run.
    const ENCODINGS: &[(u32, &str)] = &[
        (0x4e010c20, "dup v0.16b, w1"),
        (0x4e0c0422, "dup v2.4s, v1.s[1]"),
        (0x4ea01c01, "mov v1.16b, v0.16b"),
        (0x6f00e400, "movi v0.2d, #0000000000000000"),
        (0x4f002643, "movi v3.4s, #18, lsl #8"),
        (0x6f008424, "mvni v4.8h, #1"),
        (0x4f03f605, "fmov v5.4s, #1.00000000"),
        (0x4ea28426, "add v6.4s, v1.4s, v2.4s"),
        (0x2ea28426, "sub v6.2s, v1.2s, v2.2s"),
        (0x4e629c27, "mul v7.8h, v1.8h, v2.8h"),
        (0x0e0a3c23, "umov w3, v1.h[2]"),
        (0x4e072c24, "smov x4, v1.b[3]"),
        (0x4e0c1ca8, "mov v8.s[1], w5"),
        (0x6e021829, "ext v9.16b, v1.16b, v2.16b, #3"),
        (0x0e02382a, "zip1 v10.8b, v1.8b, v2.8b"),
        (0x4e82582b, "uzp2 v11.4s, v1.4s, v2.4s"),
        (0x4e42282c, "trn1 v12.8h, v1.8h, v2.8h"),
        (0x4e02002d, "tbl v13.16b, { v1.16b }, v2.16b"),
        (0x6ea28c2e, "cmeq v14.4s, v1.4s, v2.4s"),
        (0x4e20882f, "cmgt v15.16b, v1.16b, #0"),
        (0x4eb1b830, "addv s16, v1.4s"),
        (0x6e30a831, "umaxv b17, v1.16b"),
        (0x6e303832, "uaddlv h18, v1.16b"),
        (0x4f235433, "shl v19.4s, v1.4s, #3"),
        (0x6f7c0434, "ushr v20.2d, v1.2d, #4"),
        (0x4f110435, "sshr v21.8h, v1.8h, #15"),
        (0x0f0c8436, "shrn v22.8b, v1.8h, #4"),
        (0x2f08a437, "ushll v23.8h, v1.8b, #0"),
        (0x0e612838, "xtn v24.4h, v1.4s"),
        (0x4e220c39, "sqadd v25.16b, v1.16b, v2.16b"),
        (0x6e622c3a, "uqsub v26.8h, v1.8h, v2.8h"),
        (0x2ea2c03b, "umull v27.2d, v1.2s, v2.2s"),
        (0x4e62803c, "smlal2 v28.4s, v1.8h, v2.8h"),
        (0x6fa2003d, "mla v29.4s, v1.4s, v2.s[1]"),
        (0x4e22d43e, "fadd v30.4s, v1.4s, v2.4s"),
        (0x4fc2983f, "fmul v31.2d, v1.2d, v2.d[1]"),
        (0x4e22cc23, "fmla v3.4s, v1.4s, v2.4s"),
        (0x1e220820, "fmul s0, s1, s2"),
        (0x1e622820, "fadd d0, d1, d2"),
        (0x1e221823, "fdiv s3, s1, s2"),
        (0x1f420c24, "fmadd d4, d1, d2, d3"),
        (0x1f228c25, "fnmsub s5, s1, s2, s3"),
        (0x1e22c026, "fcvt d6, s1"),
        (0x1e624027, "fcvt s7, d1"),
        (0x1e380028, "fcvtzs w8, s1"),
        (0x9e790029, "fcvtzu x9, d1"),
        (0x1e22002a, "scvtf s10, w1"),
        (0x9e63002b, "ucvtf d11, x1"),
        (0x1e222020, "fcmp s1, s2"),
        (0x1e602038, "fcmpe d1, #0.0"),
        (0x1e224c2c, "fcsel s12, s1, s2, mi"),
        (0x1e27002d, "fmov s13, w1"),
        (0x9e66002e, "fmov x14, d1"),
        (0x1e60100f, "fmov d15, #2.00000000"),
        (0x9eaf0030, "fmov v16.d[1], x1"),
        (0x1e60c031, "fabs d17, d1"),
        (0x1e214032, "fneg s18, s1"),
        (0x1e61c033, "fsqrt d19, d1"),
        (0x1e254034, "frintm s20, s1"),
        (0x1e224835, "fmax s21, s1, s2"),
        (0x1e627836, "fminnm d22, d1, d2"),
        (0x1e220420, "fccmp s1, s2, #0, eq"),
        (0x4ea1b837, "fcvtzs v23.4s, v1.4s"),
        (0x4e61d838, "scvtf v24.2d, v1.2d"),
        (0x0e216839, "fcvtn v25.4h, v1.4s"),
        (0x0e61783a, "fcvtl v26.2d, v1.2s"),
        (0x1e18e029, "fcvtzs w9, s1, #8"),
        (0x9e42c03b, "scvtf d27, x1, #16"),
        (0x6e20583c, "mvn v28.16b, v1.16b"),
        (0x0e20583d, "cnt v29.8b, v1.8b"),
        (0x4ea0083e, "rev64 v30.4s, v1.4s"),
        (0x6e621c3f, "bsl v31.16b, v1.16b, v2.16b"),
        (0x4ea21c20, "orr v0.16b, v1.16b, v2.16b"),
        (0x6f0717e0, "bic v0.4s, #255"),
        (0x4cdfa000, "ld1 { v0.16b, v1.16b }, [x0], #32"),
        (0x4c007820, "st1 { v0.4s }, [x1]"),
        (0x4d40c842, "ld1r { v2.4s }, [x2]"),
        (0x0d409063, "ld1 { v3.s }[1], [x3]"),
        (0x4d9f8484, "st1 { v4.d }[1], [x4], #8"),
        (0x4c4084a5, "ld2 { v5.8h, v6.8h }, [x5]"),
        (0x0c0000c0, "st4 { v0.8b, v1.8b, v2.8b, v3.8b }, [x6]"),
        (0x4ea2bc27, "addp v7.4s, v1.4s, v2.4s"),
        (0x7e30d828, "faddp s8, v1.2s"),
        (0x6e30c829, "fmaxnmv s9, v1.4s"),
        (0x4ea2b42a, "sqdmulh v10.4s, v1.4s, v2.4s"),
        (0x4f72d02b, "sqrdmulh v11.8h, v1.8h, v2.h[3]"),
        (0x2e21482c, "uqxtn v12.8b, v1.8h"),
        (0x6e21282d, "sqxtun2 v13.16b, v1.8h"),
        (0x6f48542e, "sli v14.2d, v1.2d, #8"),
        (0x6f38442f, "sri v15.4s, v1.4s, #8"),
        (0x6f3d3430, "ursra v16.4s, v1.4s, #3"),
        (0x6f226431, "sqshlu v17.4s, v1.4s, #2"),
        (0x2f1d9c32, "uqrshrn v18.4h, v1.4s, #3"),
        (0x6ea24433, "ushl v19.4s, v1.4s, v2.4s"),
        (0x4ee25434, "srshl v20.2d, v1.2d, v2.2d"),
        (0x4ea0b835, "abs v21.4s, v1.4s"),
        (0x7ee0b836, "neg d22, d1"),
        (0x5ee28437, "add d23, d1, d2"),
        (0x6ee23c38, "cmhs v24.2d, v1.2d, v2.2d"),
        (0x6e227439, "uabd v25.16b, v1.16b, v2.16b"),
        (0x6e627c3a, "uaba v26.8h, v1.8h, v2.8h"),
        (0x4e60283b, "saddlp v27.4s, v1.8h"),
        (0x6ea2643c, "umax v28.4s, v1.4s, v2.4s"),
        (0x4e62ac3d, "sminp v29.8h, v1.8h, v2.8h"),
        (0x4ea1d83e, "frecpe v30.4s, v1.4s"),
        (0x4ea2fc3f, "frsqrts v31.4s, v1.4s, v2.4s"),
        (0x6ea0c820, "fcmge v0.4s, v1.4s, #0.0"),
        (0x6ee3ec41, "facgt v1.2d, v2.2d, v3.2d"),
        (0x1e640020, "fcvtas w0, d1"),
        (0x9e200041, "fcvtns x1, s2"),
        (0x1e680062, "fcvtps w2, d3"),
        (0x9e300083, "fcvtms x3, s4"),
        (0x1e6640c5, "frinta d5, d6"),
        (0x1e244107, "frintn s7, s8"),
        (0x1e674149, "frintx d9, d10"),
    ];

    fn setup() -> (Aarch64, Bus) {
        let mut bus = Bus::new(UnmappedPolicy::Fault);
        bus.map_memory("ram", 0x1000, Memory::ram(0x1000)).unwrap();
        let mut cpu = Aarch64::new(Aarch64Config::default());
        cpu.el = 1;
        cpu.cpacr[1] = 3 << 20;
        (cpu, bus)
    }

    fn run(cpu: &mut Aarch64, bus: &mut Bus, word: u32) {
        cpu.execute(bus, word, 0).unwrap();
    }

    fn word(asm: &str) -> u32 {
        ENCODINGS.iter().find(|(_, a)| *a == asm).unwrap().0
    }

    #[test]
    fn every_sampled_encoding_executes() {
        for (encoding, asm) in ENCODINGS {
            let (mut cpu, mut bus) = setup();
            for (reg, x) in cpu.x.iter_mut().enumerate().take(31) {
                *x = 0x1100 + reg as u64 * 0x40;
            }
            let result = cpu.execute(&mut bus, *encoding, 0);
            assert!(result.is_ok(), "{asm} ({encoding:#010x}): {result:?}");
        }
    }

    #[test]
    fn integer_vector_ops() {
        let (mut cpu, mut bus) = setup();
        cpu.x[1] = 0xAB;
        run(&mut cpu, &mut bus, word("dup v0.16b, w1"));
        assert_eq!(cpu.simd[0], 0xABAB_ABAB_ABAB_ABAB_ABAB_ABAB_ABAB_ABAB);
        cpu.simd[1] = 0x0000_0004_0000_0003_0000_0002_0000_0001;
        cpu.simd[2] = 0x0000_0010_0000_0020_0000_0030_FFFF_FFFF;
        run(&mut cpu, &mut bus, word("add v6.4s, v1.4s, v2.4s"));
        assert_eq!(cpu.simd[6], 0x0000_0014_0000_0023_0000_0032_0000_0000);
        run(&mut cpu, &mut bus, word("addv s16, v1.4s"));
        assert_eq!(cpu.simd[16], 10);
        run(&mut cpu, &mut bus, word("dup v2.4s, v1.s[1]"));
        assert_eq!(cpu.simd[2], 0x0000_0002_0000_0002_0000_0002_0000_0002);
        run(&mut cpu, &mut bus, word("umov w3, v1.h[2]"));
        assert_eq!(cpu.x[3], 2);
        cpu.simd[1] = 0x0F0E_0D0C_0B0A_0908_0706_0504_0302_0100;
        cpu.simd[2] = 0x1F1E_1D1C_1B1A_1918_1716_1514_1312_1110;
        run(&mut cpu, &mut bus, word("ext v9.16b, v1.16b, v2.16b, #3"));
        assert_eq!(cpu.simd[9], 0x1211_100F_0E0D_0C0B_0A09_0807_0605_0403);
        run(&mut cpu, &mut bus, word("zip1 v10.8b, v1.8b, v2.8b"));
        assert_eq!(cpu.simd[10], 0x1303_1202_1101_1000);
        cpu.simd[2] = 0x0000_0000_0000_0000_0000_0000_FF00_0F01;
        run(&mut cpu, &mut bus, word("tbl v13.16b, { v1.16b }, v2.16b"));
        assert_eq!(cpu.simd[13], 0x0000_0000_0000_0000_0000_0000_0000_0F01);
        run(&mut cpu, &mut bus, word("movi v3.4s, #18, lsl #8"));
        assert_eq!(cpu.simd[3], 0x0000_1200_0000_1200_0000_1200_0000_1200);
        cpu.simd[1] = 0x00FF_0080;
        run(&mut cpu, &mut bus, word("ushll v23.8h, v1.8b, #0"));
        assert_eq!(cpu.simd[23], 0x0000_00FF_0000_0080);
        cpu.simd[1] = 0x7F00_0100_FFFF_7FFF;
        cpu.simd[2] = 0x0100_0100_0001_0001;
        run(&mut cpu, &mut bus, word("sqadd v25.16b, v1.16b, v2.16b"));
        assert_eq!(cpu.simd[25] as u64, 0x7F00_0200_FF00_7F00);
        assert!(cpu.fpsr & (1 << 27) != 0, "saturation sets QC");
    }

    #[test]
    fn shifts_and_narrowing() {
        let (mut cpu, mut bus) = setup();
        cpu.simd[1] = 0x8000_0000_0000_0001_0000_0010_0000_0003;
        run(&mut cpu, &mut bus, word("shl v19.4s, v1.4s, #3"));
        assert_eq!(cpu.simd[19], 0x0000_0000_0000_0008_0000_0080_0000_0018);
        cpu.simd[1] = 0xFF00_0123_8000_0100;
        run(&mut cpu, &mut bus, word("sshr v21.8h, v1.8h, #15"));
        assert_eq!(cpu.simd[21], 0xFFFF_0000_FFFF_0000);
        run(&mut cpu, &mut bus, word("shrn v22.8b, v1.8h, #4"));
        assert_eq!(cpu.simd[22], 0xF0_12_00_10);
        cpu.simd[1] = 0x0001_0002_0000_FFFF;
        run(&mut cpu, &mut bus, word("xtn v24.4h, v1.4s"));
        assert_eq!(cpu.simd[24], 0x0002_FFFF);
    }

    #[test]
    fn scalar_floating_point() {
        let (mut cpu, mut bus) = setup();
        cpu.simd[1] = u128::from(1.5f32.to_bits());
        cpu.simd[2] = u128::from(4.0f32.to_bits());
        run(&mut cpu, &mut bus, word("fmul s0, s1, s2"));
        assert_eq!(f32::from_bits(cpu.simd[0] as u32), 6.0);
        run(&mut cpu, &mut bus, word("fdiv s3, s1, s2"));
        assert_eq!(f32::from_bits(cpu.simd[3] as u32), 0.375);
        run(&mut cpu, &mut bus, word("fcvt d6, s1"));
        assert_eq!(f64::from_bits(cpu.simd[6] as u64), 1.5);
        run(&mut cpu, &mut bus, word("fcvtzs w8, s1"));
        assert_eq!(cpu.x[8], 1);
        run(&mut cpu, &mut bus, word("fcmp s1, s2"));
        assert!(cpu.n && !cpu.z && !cpu.c);
        run(&mut cpu, &mut bus, word("fcsel s12, s1, s2, mi"));
        assert_eq!(f32::from_bits(cpu.simd[12] as u32), 1.5);
        cpu.x[1] = (-7i64) as u64;
        run(&mut cpu, &mut bus, word("scvtf s10, w1"));
        assert_eq!(f32::from_bits(cpu.simd[10] as u32), -7.0);
        run(&mut cpu, &mut bus, word("fmov d15, #2.00000000"));
        assert_eq!(f64::from_bits(cpu.simd[15] as u64), 2.0);
        cpu.simd[1] = u128::from(2.0f64.to_bits());
        cpu.simd[2] = u128::from(3.0f64.to_bits());
        cpu.simd[3] = u128::from(1.0f64.to_bits());
        run(&mut cpu, &mut bus, word("fmadd d4, d1, d2, d3"));
        assert_eq!(f64::from_bits(cpu.simd[4] as u64), 7.0);
        cpu.simd[1] = u128::from(2.5f32.to_bits());
        run(&mut cpu, &mut bus, word("fcvtzs w9, s1, #8"));
        assert_eq!(cpu.x[9], 640);
        cpu.simd[8] = u128::from(2.5f32.to_bits());
        run(&mut cpu, &mut bus, word("frintn s7, s8"));
        assert_eq!(f32::from_bits(cpu.simd[7] as u32), 2.0);
    }

    #[test]
    fn vector_floating_point() {
        let (mut cpu, mut bus) = setup();
        let pack = |v: [f32; 4]| -> u128 {
            v.iter()
                .enumerate()
                .map(|(i, x)| u128::from(x.to_bits()) << (32 * i))
                .sum()
        };
        cpu.simd[1] = pack([1.0, 2.0, 3.0, 4.0]);
        cpu.simd[2] = pack([0.5, 0.5, 0.5, 0.5]);
        run(&mut cpu, &mut bus, word("fadd v30.4s, v1.4s, v2.4s"));
        assert_eq!(cpu.simd[30], pack([1.5, 2.5, 3.5, 4.5]));
        cpu.simd[3] = pack([1.0, 1.0, 1.0, 1.0]);
        run(&mut cpu, &mut bus, word("fmla v3.4s, v1.4s, v2.4s"));
        assert_eq!(cpu.simd[3], pack([1.5, 2.0, 2.5, 3.0]));
        run(&mut cpu, &mut bus, word("fcvtzs v23.4s, v1.4s"));
        assert_eq!(cpu.simd[23], 0x0000_0004_0000_0003_0000_0002_0000_0001);
        run(&mut cpu, &mut bus, word("fmaxnmv s9, v1.4s"));
        assert_eq!(f32::from_bits(cpu.simd[9] as u32), 4.0);
        run(&mut cpu, &mut bus, word("fcvtl v26.2d, v1.2s"));
        assert_eq!(f64::from_bits(cpu.simd[26] as u64), 1.0);
        assert_eq!(f64::from_bits((cpu.simd[26] >> 64) as u64), 2.0);
    }

    #[test]
    fn structure_loads_and_stores() {
        let (mut cpu, mut bus) = setup();
        for i in 0..64u64 {
            bus.write_u8(0x1000 + i, i as u8).unwrap();
        }
        cpu.x[0] = 0x1000;
        run(
            &mut cpu,
            &mut bus,
            word("ld1 { v0.16b, v1.16b }, [x0], #32"),
        );
        assert_eq!(cpu.x[0], 0x1020);
        assert_eq!(lane(cpu.simd[1], 0, 8), 16);
        cpu.x[5] = 0x1000;
        run(&mut cpu, &mut bus, word("ld2 { v5.8h, v6.8h }, [x5]"));
        assert_eq!(lane(cpu.simd[5], 0, 16), 0x0100);
        assert_eq!(lane(cpu.simd[6], 0, 16), 0x0302);
        cpu.x[2] = 0x1004;
        run(&mut cpu, &mut bus, word("ld1r { v2.4s }, [x2]"));
        assert_eq!(cpu.simd[2], 0x0706_0504_0706_0504_0706_0504_0706_0504);
        cpu.x[1] = 0x1800;
        cpu.simd[0] = 0x0F0E_0D0C_0B0A_0908_0706_0504_0302_0100;
        run(&mut cpu, &mut bus, word("st1 { v0.4s }, [x1]"));
        assert_eq!(bus.read_u64(0x1808).unwrap(), 0x0F0E_0D0C_0B0A_0908);
        cpu.x[4] = 0x1900;
        cpu.simd[4] = 0xAAAA_AAAA_AAAA_AAAA_0000_0000_0000_0000;
        run(&mut cpu, &mut bus, word("st1 { v4.d }[1], [x4], #8"));
        assert_eq!(bus.read_u64(0x1900).unwrap(), 0xAAAA_AAAA_AAAA_AAAA);
        assert_eq!(cpu.x[4], 0x1908);
    }
}
