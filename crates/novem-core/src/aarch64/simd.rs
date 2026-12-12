// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Scalar floating point and Advanced SIMD (ARMv8.0-A), and the SIMD
//! structure loads and stores.

use crate::bus::{AccessSize, Bus};

use super::fp::{self, Float, Rounding};
use super::{Aarch64, Trap};

/// FPSR.QC, set when a saturating operation saturates.
const QC: u64 = 1 << 27;

pub(super) fn mask(esize: u32) -> u64 {
    if esize >= 64 {
        u64::MAX
    } else {
        (1u64 << esize) - 1
    }
}

pub(super) fn lane(v: u128, index: usize, esize: u32) -> u64 {
    ((v >> (index as u32 * esize)) as u64) & mask(esize)
}

pub(super) fn set_lane(v: &mut u128, index: usize, esize: u32, value: u64) {
    let shift = index as u32 * esize;
    let m = u128::from(mask(esize)) << shift;
    *v = (*v & !m) | ((u128::from(value & mask(esize))) << shift);
}

pub(super) fn sx(value: u64, esize: u32) -> i64 {
    ((value << (64 - esize)) as i64) >> (64 - esize)
}

pub(super) fn width_mask(datasize: u32) -> u128 {
    if datasize >= 128 {
        u128::MAX
    } else {
        (1u128 << datasize) - 1
    }
}

/// Floating-point ops with two operands, applied lane by lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FBin {
    Add,
    Sub,
    Mul,
    Div,
    Max,
    Min,
    MaxNum,
    MinNum,
    Mulx,
    Abd,
    RecipStep,
    RsqrtStep,
    CmEq,
    CmGe,
    CmGt,
    AcGe,
    AcGt,
    /// d + n * m
    Mla,
    /// d - n * m
    Mls,
}

pub(super) fn fbin<F: Float>(op: FBin, a: F, b: F, d: F) -> u64 {
    let all = |c: bool| if c { mask(F::BITS) } else { 0 };
    match op {
        FBin::Add => fp::add(a, b).raw(),
        FBin::Sub => fp::sub(a, b).raw(),
        FBin::Mul => fp::mul(a, b).raw(),
        FBin::Div => fp::div(a, b).raw(),
        FBin::Max => fp::max(a, b).raw(),
        FBin::Min => fp::min(a, b).raw(),
        FBin::MaxNum => fp::maxnum(a, b).raw(),
        FBin::MinNum => fp::minnum(a, b).raw(),
        FBin::Mulx => fp::mulx(a, b).raw(),
        FBin::Abd => fp::sub(a, b).abs().raw(),
        FBin::RecipStep => fp::recip_step(a, b).raw(),
        FBin::RsqrtStep => fp::rsqrt_step(a, b).raw(),
        FBin::CmEq => all(a == b),
        FBin::CmGe => all(a >= b),
        FBin::CmGt => all(a > b),
        FBin::AcGe => all(a.abs() >= b.abs()),
        FBin::AcGt => all(a.abs() > b.abs()),
        FBin::Mla => fp::muladd(d, a, b).raw(),
        FBin::Mls => fp::muladd(d, a.neg(), b).raw(),
    }
}

pub(super) fn fbin_bits(op: FBin, esize: u32, a: u64, b: u64, d: u64) -> u64 {
    if esize == 32 {
        fbin(op, f32::from_raw(a), f32::from_raw(b), f32::from_raw(d))
    } else {
        fbin(op, f64::from_raw(a), f64::from_raw(b), f64::from_raw(d))
    }
}

/// Floating-point ops with one operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FUn {
    Abs,
    Neg,
    Sqrt,
    Round(Rounding),
    ToSigned(Rounding),
    ToUnsigned(Rounding),
    FromSigned,
    FromUnsigned,
    RecipEst,
    RsqrtEst,
    RecipExp,
    CmGtZero,
    CmGeZero,
    CmEqZero,
    CmLeZero,
    CmLtZero,
}

pub(super) fn fun<F: Float>(op: FUn, a: F, raw: u64) -> (u64, bool) {
    let all = |c: bool| if c { mask(F::BITS) } else { 0 };
    let zero = F::zero(false);
    match op {
        FUn::Abs => (a.raw() & !(1 << (F::BITS - 1)), false),
        FUn::Neg => (a.raw() ^ (1 << (F::BITS - 1)), false),
        FUn::Sqrt => (fp::sqrt(a).raw(), false),
        FUn::Round(mode) => (fp::round_int(a, mode).raw(), false),
        FUn::ToSigned(mode) => fp::to_signed(a, mode, F::BITS),
        FUn::ToUnsigned(mode) => fp::to_unsigned(a, mode, F::BITS),
        FUn::FromSigned => (F::from_i64(sx(raw, F::BITS)).raw(), false),
        FUn::FromUnsigned => (F::from_u64(raw & mask(F::BITS)).raw(), false),
        FUn::RecipEst => (fp::recip_estimate_fp(a).raw(), false),
        FUn::RsqrtEst => (fp::rsqrt_estimate_fp(a).raw(), false),
        FUn::RecipExp => {
            // FRECPX: the exponent inverted, the fraction cleared.
            if a.is_nan() {
                return (fp::propagate(&[a]).unwrap_or(a).raw(), false);
            }
            let exp_bits = F::BITS - 1 - F::MANT;
            let exp_mask = (1u64 << exp_bits) - 1;
            let exp = (a.raw() >> F::MANT) & exp_mask;
            let sign = a.raw() & (1 << (F::BITS - 1));
            let new_exp = if exp == 0 {
                exp_mask - 1
            } else {
                !exp & exp_mask
            };
            (sign | (new_exp << F::MANT), false)
        }
        FUn::CmGtZero => (all(a > zero), false),
        FUn::CmGeZero => (all(a >= zero), false),
        FUn::CmEqZero => (all(a == zero), false),
        FUn::CmLeZero => (all(a <= zero), false),
        FUn::CmLtZero => (all(a < zero), false),
    }
}

pub(super) fn fun_bits(op: FUn, esize: u32, a: u64) -> (u64, bool) {
    if esize == 32 {
        fun(op, f32::from_raw(a), a)
    } else {
        fun(op, f64::from_raw(a), a)
    }
}

/// Integer element ops for the three-same group.
pub(super) fn shift_lane(value: u64, shift: i64, esize: u32, signed: bool, round: bool) -> i128 {
    let element = if signed {
        i128::from(sx(value, esize))
    } else {
        i128::from(value)
    };
    if shift >= 0 {
        let shift = shift.min(100) as u32;
        if shift >= 64 + esize {
            if element == 0 {
                0
            } else {
                element.signum() << 100
            }
        } else {
            element << shift
        }
    } else {
        let amount = (-shift).min(120) as u32;
        let bias = if round { 1i128 << (amount - 1) } else { 0 };
        (element + bias) >> amount
    }
}

impl Aarch64 {
    pub(super) fn vreg(&self, n: u32) -> u128 {
        self.simd[n as usize]
    }

    /// Writes a vector result; a 64-bit result clears the upper half.
    pub(super) fn set_vreg(&mut self, n: u32, value: u128, datasize: u32) {
        self.simd[n as usize] = value & width_mask(datasize);
    }

    pub(super) fn sat_signed(&mut self, value: i128, esize: u32) -> u64 {
        let max = (1i128 << (esize - 1)) - 1;
        let min = -(1i128 << (esize - 1));
        if value > max {
            self.fpsr |= QC;
            max as u64 & mask(esize)
        } else if value < min {
            self.fpsr |= QC;
            min as u64 & mask(esize)
        } else {
            value as u64 & mask(esize)
        }
    }

    pub(super) fn sat_unsigned(&mut self, value: i128, esize: u32) -> u64 {
        let max = i128::from(mask(esize));
        if value > max {
            self.fpsr |= QC;
            mask(esize)
        } else if value < 0 {
            self.fpsr |= QC;
            0
        } else {
            value as u64
        }
    }

    pub(super) fn rounding(&self) -> Rounding {
        Rounding::from_fpcr(self.fpcr)
    }

    /// CPACR_EL1.FPEN and the CPTR_ELx.TFP traps.
    pub(crate) fn check_fp_access(&self) -> Result<(), Trap> {
        let trap = Trap::Sync {
            esr: (0x07 << 26) | (1 << 25) | 0x01E0_0000,
            far: None,
        };
        if self.el <= 1 {
            let fpen = (self.cpacr[1] >> 20) & 3;
            let allowed = match fpen {
                0b11 => true,
                0b01 => self.el == 1,
                _ => false,
            };
            if !allowed {
                return Err(trap);
            }
        }
        if self.el <= 2 && self.cptr[2] & (1 << 10) != 0 && self.scr & 1 != 0 {
            return Err(Trap::Sync {
                esr: (0x07 << 26) | (1 << 25) | 0x01E0_0000,
                far: None,
            });
        }
        if self.cptr[3] & (1 << 10) != 0 {
            return Err(Trap::Sync {
                esr: (0x07 << 26) | (1 << 25) | 0x01E0_0000,
                far: None,
            });
        }
        Ok(())
    }

    /// Entry point for every instruction in the scalar floating-point and
    /// Advanced SIMD encoding space.
    pub(crate) fn simd_fp(&mut self, _bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        self.check_fp_access()?;
        let group = (insn >> 24) & 0x1F;
        let top = insn >> 30;
        let result = if top & 1 == 0 && (group == 0x1E || group == 0x1F) && (insn >> 29) & 1 == 0 {
            if group == 0x1F {
                self.fp_three_source(insn)
            } else {
                self.fp_scalar(insn)
            }
        } else if top == 0b01 && (group == 0x1E || group == 0x1F) {
            self.simd_scalar(insn)
        } else if insn >> 31 == 0 && (group == 0x0E || group == 0x0F) {
            self.simd_vector(insn)
        } else {
            None
        };
        match result {
            Some(Ok(())) => Ok(()),
            Some(Err(trap)) => Err(trap),
            None => Err(Trap::unimplemented(pc, insn, "SIMD/FP instruction")),
        }
    }

    // ---- scalar floating point -------------------------------------------

    fn fp_width(ftype: u32) -> Option<u32> {
        match ftype {
            0 => Some(32),
            1 => Some(64),
            3 => Some(16),
            _ => None,
        }
    }

    fn fp_get(&self, n: u32, esize: u32) -> u64 {
        (self.simd[n as usize] as u64) & mask(esize)
    }

    fn fp_set(&mut self, n: u32, value: u64, esize: u32) {
        self.simd[n as usize] = u128::from(value & mask(esize));
    }

    fn fp_scalar(&mut self, insn: u32) -> Option<Result<(), Trap>> {
        let ftype = (insn >> 22) & 3;
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rm = (insn >> 16) & 0x1F;
        if (insn >> 21) & 1 == 0 {
            return self.fp_fixed_conversion(insn);
        }
        if (insn >> 10) & 0x3F == 0 {
            return self.fp_int_conversion(insn);
        }
        let esize = Self::fp_width(ftype)?;
        if (insn >> 10) & 0x1F == 0x10 {
            let opcode = (insn >> 15) & 0x3F;
            return self.fp_one_source(opcode, ftype, esize, rd, rn);
        }
        if esize == 16 {
            return None;
        }
        if (insn >> 10) & 0xF == 0x8 {
            let opcode2 = insn & 0x1F;
            let a = self.fp_get(rn, esize);
            let b = if opcode2 & 0x8 != 0 {
                0
            } else {
                self.fp_get(rm, esize)
            };
            let flags = if esize == 32 {
                fp::compare(f32::from_raw(a), f32::from_raw(b))
            } else {
                fp::compare(f64::from_raw(a), f64::from_raw(b))
            };
            self.set_nzcv(flags);
            return Some(Ok(()));
        }
        if (insn >> 10) & 0x7 == 0x4 {
            let imm8 = u64::from((insn >> 13) & 0xFF);
            let value = fp::expand_imm(imm8, esize);
            self.fp_set(rd, value, esize);
            return Some(Ok(()));
        }
        match (insn >> 10) & 3 {
            0b01 => {
                let cond = (insn >> 12) & 0xF;
                let flags = if self.condition_holds(cond) {
                    let a = self.fp_get(rn, esize);
                    let b = self.fp_get(rm, esize);
                    if esize == 32 {
                        fp::compare(f32::from_raw(a), f32::from_raw(b))
                    } else {
                        fp::compare(f64::from_raw(a), f64::from_raw(b))
                    }
                } else {
                    (insn & 0xF) as u8
                };
                self.set_nzcv(flags);
                Some(Ok(()))
            }
            0b10 => {
                let opcode = (insn >> 12) & 0xF;
                let a = self.fp_get(rn, esize);
                let b = self.fp_get(rm, esize);
                let op = match opcode {
                    0 => FBin::Mul,
                    1 => FBin::Div,
                    2 => FBin::Add,
                    3 => FBin::Sub,
                    4 => FBin::Max,
                    5 => FBin::Min,
                    6 => FBin::MaxNum,
                    7 => FBin::MinNum,
                    8 => {
                        // FNMUL negates the product, NaN included.
                        let product = fbin_bits(FBin::Mul, esize, a, b, 0);
                        let value = fun_bits(FUn::Neg, esize, product).0;
                        self.fp_set(rd, value, esize);
                        return Some(Ok(()));
                    }
                    _ => return None,
                };
                let value = fbin_bits(op, esize, a, b, 0);
                self.fp_set(rd, value, esize);
                Some(Ok(()))
            }
            _ => {
                let cond = (insn >> 12) & 0xF;
                let value = if self.condition_holds(cond) {
                    self.fp_get(rn, esize)
                } else {
                    self.fp_get(rm, esize)
                };
                self.fp_set(rd, value, esize);
                Some(Ok(()))
            }
        }
    }

    fn set_nzcv(&mut self, flags: u8) {
        self.n = flags & 8 != 0;
        self.z = flags & 4 != 0;
        self.c = flags & 2 != 0;
        self.v = flags & 1 != 0;
    }

    fn fp_one_source(
        &mut self,
        opcode: u32,
        ftype: u32,
        esize: u32,
        rd: u32,
        rn: u32,
    ) -> Option<Result<(), Trap>> {
        let a = self.fp_get(rn, esize);
        if (4..=7).contains(&opcode) {
            // FCVT between precisions.
            let target = match opcode {
                4 => 32,
                5 => 64,
                7 => 16,
                _ => return None,
            };
            if target == esize {
                return None;
            }
            let as_f64 = match esize {
                16 => f64::from(fp::f16_to_f32(a as u16)),
                32 => f64::from(f32::from_raw(a)),
                _ => f64::from_raw(a),
            };
            let quiet_nan = |bits: u64| bits;
            let value = match target {
                16 => {
                    let single = if esize == 64 {
                        f64_to_f32_round(f64::from_raw(a))
                    } else {
                        f32::from_raw(a)
                    };
                    u64::from(fp::f32_to_f16(single))
                }
                32 => {
                    if esize == 64 {
                        u64::from(f64_to_f32_round(as_f64).to_bits())
                    } else {
                        u64::from((as_f64 as f32).to_bits())
                    }
                }
                _ => quiet_nan(as_f64.to_bits()),
            };
            self.fp_set(rd, value, target);
            return Some(Ok(()));
        }
        if esize == 16 {
            return None;
        }
        let _ = ftype;
        let op = match opcode {
            0 => {
                self.fp_set(rd, a, esize);
                return Some(Ok(()));
            }
            1 => FUn::Abs,
            2 => FUn::Neg,
            3 => FUn::Sqrt,
            8 => FUn::Round(Rounding::TiesEven),
            9 => FUn::Round(Rounding::PlusInf),
            10 => FUn::Round(Rounding::MinusInf),
            11 => FUn::Round(Rounding::Zero),
            12 => FUn::Round(Rounding::TiesAway),
            14 | 15 => FUn::Round(self.rounding()),
            _ => return None,
        };
        let value = fun_bits(op, esize, a).0;
        self.fp_set(rd, value, esize);
        Some(Ok(()))
    }

    fn fp_three_source(&mut self, insn: u32) -> Option<Result<(), Trap>> {
        let esize = match (insn >> 22) & 3 {
            0 => 32,
            1 => 64,
            _ => return None,
        };
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let ra = (insn >> 10) & 0x1F;
        let rm = (insn >> 16) & 0x1F;
        let o1 = (insn >> 21) & 1;
        let o0 = (insn >> 15) & 1;
        let n = self.fp_get(rn, esize);
        let m = self.fp_get(rm, esize);
        let a = self.fp_get(ra, esize);
        let sign = 1u64 << (esize - 1);
        // FMADD a+n*m, FMSUB a-n*m, FNMADD -a-n*m, FNMSUB -a+n*m.
        let (n, a) = match (o1, o0) {
            (0, 0) => (n, a),
            (0, 1) => (n ^ sign, a),
            (1, 0) => (n ^ sign, a ^ sign),
            _ => (n, a ^ sign),
        };
        let value = fbin_bits(FBin::Mla, esize, n, m, a);
        self.fp_set(rd, value, esize);
        Some(Ok(()))
    }

    fn fp_int_conversion(&mut self, insn: u32) -> Option<Result<(), Trap>> {
        let sf = insn >> 31;
        let ftype = (insn >> 22) & 3;
        let rmode = (insn >> 19) & 3;
        let opcode = (insn >> 16) & 7;
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let int_bits = if sf == 1 { 64 } else { 32 };
        // FMOV between general and FP registers.
        if opcode >= 6 {
            match (ftype, rmode) {
                (0, 0) | (1, 0) | (3, 0) => {
                    let esize = Self::fp_width(ftype)?;
                    if opcode == 6 {
                        let value = self.fp_get(rn, esize);
                        self.wr(rd, value);
                    } else {
                        let value = self.rd(rn) & mask(esize);
                        self.fp_set(rd, value, esize);
                    }
                }
                (2, 1) => {
                    if opcode == 6 {
                        let value = (self.simd[rn as usize] >> 64) as u64;
                        self.wr(rd, value);
                    } else {
                        let low = self.simd[rd as usize] & u128::from(u64::MAX);
                        self.simd[rd as usize] = low | (u128::from(self.rd(rn)) << 64);
                    }
                }
                _ => return None,
            }
            return Some(Ok(()));
        }
        let esize = Self::fp_width(ftype)?;
        if esize == 16 {
            return None;
        }
        match opcode {
            0 | 1 | 4 | 5 => {
                let mode = match (opcode, rmode) {
                    (0 | 1, 0) => Rounding::TiesEven,
                    (0 | 1, 1) => Rounding::PlusInf,
                    (0 | 1, 2) => Rounding::MinusInf,
                    (0 | 1, 3) => Rounding::Zero,
                    (4 | 5, 0) => Rounding::TiesAway,
                    _ => return None,
                };
                let a = self.fp_get(rn, esize);
                let unsigned = opcode & 1 == 1;
                let value = if esize == 32 {
                    let a = f32::from_raw(a);
                    if unsigned {
                        fp::to_unsigned(a, mode, int_bits).0
                    } else {
                        fp::to_signed(a, mode, int_bits).0
                    }
                } else {
                    let a = f64::from_raw(a);
                    if unsigned {
                        fp::to_unsigned(a, mode, int_bits).0
                    } else {
                        fp::to_signed(a, mode, int_bits).0
                    }
                };
                self.wr(rd, value);
            }
            2 | 3 if rmode == 0 => {
                let raw = self.rd(rn) & mask(int_bits);
                let value = int_to_fp(raw, int_bits, opcode == 2, esize, 0);
                self.fp_set(rd, value, esize);
            }
            _ => return None,
        }
        Some(Ok(()))
    }

    fn fp_fixed_conversion(&mut self, insn: u32) -> Option<Result<(), Trap>> {
        let sf = insn >> 31;
        let ftype = (insn >> 22) & 3;
        let rmode = (insn >> 19) & 3;
        let opcode = (insn >> 16) & 7;
        let scale = (insn >> 10) & 0x3F;
        let rd = insn & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let int_bits = if sf == 1 { 64 } else { 32 };
        let esize = match ftype {
            0 => 32,
            1 => 64,
            _ => return None,
        };
        let fbits = 64 - scale;
        match (rmode, opcode) {
            (3, 0) | (3, 1) => {
                let a = self.fp_get(rn, esize);
                let value = fixed_from_fp(a, esize, fbits, int_bits, opcode == 0, Rounding::Zero);
                self.wr(rd, value);
            }
            (0, 2) | (0, 3) => {
                let raw = self.rd(rn) & mask(int_bits);
                let value = int_to_fp(raw, int_bits, opcode == 2, esize, fbits);
                self.fp_set(rd, value, esize);
            }
            _ => return None,
        }
        Some(Ok(()))
    }
}

/// Narrows a double to single precision with the host's round-to-nearest.
fn f64_to_f32_round(value: f64) -> f32 {
    if value.is_nan() {
        let bits = value.to_bits();
        let sign = ((bits >> 63) as u32) << 31;
        return f32::from_bits(sign | 0x7FC0_0000 | ((bits >> 29) as u32 & 0x3F_FFFF));
    }
    value as f32
}

/// SCVTF/UCVTF with `fbits` fraction bits.
pub(super) fn int_to_fp(raw: u64, int_bits: u32, signed: bool, esize: u32, fbits: u32) -> u64 {
    let scale = 2f64.powi(-(fbits as i32));
    if esize == 32 {
        let value = if signed {
            sx(raw, int_bits) as f32
        } else {
            raw as f32
        };
        if fbits == 0 {
            return u64::from(value.to_bits());
        }
        // Scale in double precision, then round once to single.
        let exact = if signed {
            sx(raw, int_bits) as f64
        } else {
            raw as f64
        };
        let _ = value;
        u64::from(((exact * scale) as f32).to_bits())
    } else {
        let value = if signed {
            sx(raw, int_bits) as f64
        } else {
            raw as f64
        };
        (value * scale).to_bits()
    }
}

/// FCVTZS/FCVTZU with `fbits` fraction bits.
pub(super) fn fixed_from_fp(
    a: u64,
    esize: u32,
    fbits: u32,
    int_bits: u32,
    signed: bool,
    mode: Rounding,
) -> u64 {
    let scale = 2f64.powi(fbits as i32);
    let value = if esize == 32 {
        f64::from(f32::from_raw(a)) * scale
    } else {
        f64::from_raw(a) * scale
    };
    if signed {
        fp::to_signed(value, mode, int_bits).0
    } else {
        fp::to_unsigned(value, mode, int_bits).0
    }
}

impl Aarch64 {
    /// LD1-LD4 and ST1-LD4, multiple and single structures, and LD1R-LD4R.
    pub(crate) fn simd_structure(&mut self, bus: &mut Bus, insn: u32, pc: u64) -> Result<(), Trap> {
        self.check_fp_access()?;
        let q = (insn >> 30) & 1;
        let load = (insn >> 22) & 1 == 1;
        let single = (insn >> 24) & 1 == 1;
        let post = (insn >> 23) & 1 == 1;
        let rm = (insn >> 16) & 0x1F;
        let rn = (insn >> 5) & 0x1F;
        let rt = insn & 0x1F;
        let datasize: u32 = if q == 1 { 128 } else { 64 };
        let base = if rn == 31 { self.sp() } else { self.rd(rn) };
        let el = self.el;
        let unimplemented = || Trap::unimplemented(pc, insn, "SIMD structure load/store");
        let access = |bytes: u32| match bytes {
            1 => AccessSize::Byte,
            2 => AccessSize::Half,
            4 => AccessSize::Word,
            _ => AccessSize::Double,
        };
        let mut offset = 0u64;
        if !single {
            if (insn >> 21) & 1 == 1 && !post {
                return Err(unimplemented());
            }
            let (rpt, selem) = match (insn >> 12) & 0xF {
                0b0000 => (1, 4),
                0b0010 => (4, 1),
                0b0100 => (1, 3),
                0b0110 => (3, 1),
                0b0111 => (1, 1),
                0b1000 => (1, 2),
                0b1010 => (2, 1),
                _ => {
                    self.undefined_count += 1;
                    return Err(Trap::undefined());
                }
            };
            let size = (insn >> 10) & 3;
            if size == 3 && q == 0 && selem != 1 {
                self.undefined_count += 1;
                return Err(Trap::undefined());
            }
            let esize = 8u32 << size;
            let ebytes = esize / 8;
            let elements = (datasize / esize) as usize;
            let mut regs: Vec<u128> = (0..4)
                .map(|i| self.simd[((rt + i) % 32) as usize])
                .collect();
            if load {
                for reg in regs.iter_mut().take((rpt * selem) as usize) {
                    *reg = 0;
                }
            }
            for r in 0..rpt {
                for e in 0..elements {
                    for s in 0..selem {
                        let index = ((r + s) % 4) as usize;
                        let addr = base.wrapping_add(offset);
                        if load {
                            let value = self.read_mem(bus, addr, access(ebytes), el)?;
                            set_lane(&mut regs[index], e, esize, value);
                        } else {
                            let value = lane(regs[index], e, esize);
                            self.write_mem(bus, addr, access(ebytes), value, el)?;
                        }
                        offset += u64::from(ebytes);
                    }
                }
            }
            if load {
                for i in 0..(rpt * selem) {
                    let value = regs[(i % 4) as usize];
                    self.set_vreg((rt + i) % 32, value, datasize);
                }
            }
        } else {
            let r = (insn >> 21) & 1;
            let opcode = (insn >> 13) & 7;
            let s_bit = (insn >> 12) & 1;
            let size = (insn >> 10) & 3;
            let selem = (((opcode & 1) << 1) | r) + 1;
            let mut scale = opcode >> 1;
            let mut replicate = false;
            let index = match scale {
                0 => ((q << 3) | (s_bit << 2) | size) as usize,
                1 => {
                    if size & 1 == 1 {
                        self.undefined_count += 1;
                        return Err(Trap::undefined());
                    }
                    ((q << 2) | (s_bit << 1) | (size >> 1)) as usize
                }
                2 => {
                    if size & 2 != 0 {
                        self.undefined_count += 1;
                        return Err(Trap::undefined());
                    }
                    if size & 1 == 0 {
                        ((q << 1) | s_bit) as usize
                    } else {
                        if s_bit == 1 {
                            self.undefined_count += 1;
                            return Err(Trap::undefined());
                        }
                        scale = 3;
                        q as usize
                    }
                }
                _ => {
                    if !load || s_bit == 1 {
                        self.undefined_count += 1;
                        return Err(Trap::undefined());
                    }
                    scale = size;
                    replicate = true;
                    0
                }
            };
            let esize = 8u32 << scale;
            let ebytes = esize / 8;
            for s in 0..selem {
                let reg = (rt + s) % 32;
                let addr = base.wrapping_add(offset);
                if replicate {
                    let value = self.read_mem(bus, addr, access(ebytes), el)?;
                    let mut out = 0u128;
                    for e in 0..(datasize / esize) as usize {
                        set_lane(&mut out, e, esize, value);
                    }
                    self.set_vreg(reg, out, datasize);
                } else if load {
                    let value = self.read_mem(bus, addr, access(ebytes), el)?;
                    let mut out = self.simd[reg as usize];
                    set_lane(&mut out, index, esize, value);
                    self.simd[reg as usize] = out;
                } else {
                    let value = lane(self.simd[reg as usize], index, esize);
                    self.write_mem(bus, addr, access(ebytes), value, el)?;
                }
                offset += u64::from(ebytes);
            }
        }
        if post {
            let step = if rm == 31 { offset } else { self.rd(rm) };
            let value = base.wrapping_add(step);
            if rn == 31 {
                self.set_sp(value);
            } else {
                self.wr(rn, value);
            }
        }
        Ok(())
    }
}
