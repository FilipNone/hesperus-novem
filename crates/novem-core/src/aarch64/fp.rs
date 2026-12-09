// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Floating-point arithmetic with the AArch64 rules the host's IEEE types
//! don't give for free: NaN propagation, the min/max variants, rounding to
//! integers in a chosen mode, saturating conversions, half precision and the
//! reciprocal estimates.

/// Rounding modes, numbered as FPCR.RMode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rounding {
    TiesEven,
    PlusInf,
    MinusInf,
    Zero,
    TiesAway,
}

impl Rounding {
    pub(crate) fn from_fpcr(fpcr: u64) -> Self {
        match (fpcr >> 22) & 3 {
            0 => Self::TiesEven,
            1 => Self::PlusInf,
            2 => Self::MinusInf,
            _ => Self::Zero,
        }
    }
}

/// Operations shared by single and double precision.
pub(crate) trait Float: Copy + PartialOrd + std::fmt::Debug {
    const BITS: u32;
    const MANT: u32;
    fn from_raw(bits: u64) -> Self;
    fn raw(self) -> u64;
    fn from_f64(value: f64) -> Self;
    fn to_f64(self) -> f64;
    fn add(self, other: Self) -> Self;
    fn sub(self, other: Self) -> Self;
    fn mul(self, other: Self) -> Self;
    fn div(self, other: Self) -> Self;
    fn fma(self, b: Self, c: Self) -> Self;
    fn sqrt(self) -> Self;
    fn neg(self) -> Self;
    fn abs(self) -> Self;
    fn is_nan(self) -> bool;
    fn is_infinite(self) -> bool;
    fn is_zero(self) -> bool;
    fn sign(self) -> bool;
    fn round_mode(self, mode: Rounding) -> Self;
    fn from_i64(value: i64) -> Self;
    fn from_u64(value: u64) -> Self;
    fn zero(negative: bool) -> Self;
    fn two() -> Self;
    fn three() -> Self;
    fn infinity(negative: bool) -> Self;

    fn is_snan(self) -> bool {
        self.is_nan() && (self.raw() >> (Self::MANT - 1)) & 1 == 0
    }

    fn quiet(self) -> Self {
        Self::from_raw(self.raw() | (1 << (Self::MANT - 1)))
    }

    fn default_nan() -> Self {
        let exp_mask = ((1u64 << (Self::BITS - 1 - Self::MANT)) - 1) << Self::MANT;
        Self::from_raw(exp_mask | (1 << (Self::MANT - 1)))
    }
}

macro_rules! impl_float {
    ($t:ty, $bits:ty, $width:expr, $mant:expr) => {
        impl Float for $t {
            const BITS: u32 = $width;
            const MANT: u32 = $mant;
            fn from_raw(bits: u64) -> Self {
                <$t>::from_bits(bits as $bits)
            }
            fn raw(self) -> u64 {
                u64::from(self.to_bits())
            }
            fn from_f64(value: f64) -> Self {
                value as $t
            }
            fn to_f64(self) -> f64 {
                f64::from(self)
            }
            fn add(self, other: Self) -> Self {
                self + other
            }
            fn sub(self, other: Self) -> Self {
                self - other
            }
            fn mul(self, other: Self) -> Self {
                self * other
            }
            fn div(self, other: Self) -> Self {
                self / other
            }
            fn fma(self, b: Self, c: Self) -> Self {
                self.mul_add(b, c)
            }
            fn sqrt(self) -> Self {
                <$t>::sqrt(self)
            }
            fn neg(self) -> Self {
                -self
            }
            fn abs(self) -> Self {
                <$t>::abs(self)
            }
            fn is_nan(self) -> bool {
                <$t>::is_nan(self)
            }
            fn is_infinite(self) -> bool {
                <$t>::is_infinite(self)
            }
            fn is_zero(self) -> bool {
                self == 0.0
            }
            fn sign(self) -> bool {
                self.is_sign_negative()
            }
            fn round_mode(self, mode: Rounding) -> Self {
                match mode {
                    Rounding::TiesEven => self.round_ties_even(),
                    Rounding::PlusInf => self.ceil(),
                    Rounding::MinusInf => self.floor(),
                    Rounding::Zero => self.trunc(),
                    Rounding::TiesAway => self.round(),
                }
            }
            fn from_i64(value: i64) -> Self {
                value as $t
            }
            fn from_u64(value: u64) -> Self {
                value as $t
            }
            fn zero(negative: bool) -> Self {
                if negative { -0.0 } else { 0.0 }
            }
            fn two() -> Self {
                2.0
            }
            fn three() -> Self {
                3.0
            }
            fn infinity(negative: bool) -> Self {
                if negative {
                    <$t>::NEG_INFINITY
                } else {
                    <$t>::INFINITY
                }
            }
        }
    };
}

impl_float!(f32, u32, 32, 23);
impl_float!(f64, u64, 64, 52);

/// The NaN an operation with NaN inputs returns: the first signalling NaN,
/// else the first quiet one, quietened.
pub(crate) fn propagate<F: Float>(operands: &[F]) -> Option<F> {
    if let Some(snan) = operands.iter().find(|v| v.is_snan()) {
        return Some(snan.quiet());
    }
    operands.iter().find(|v| v.is_nan()).map(|v| v.quiet())
}

pub(crate) fn add<F: Float>(a: F, b: F) -> F {
    propagate(&[a, b]).unwrap_or_else(|| nan_or(a.add(b)))
}

pub(crate) fn sub<F: Float>(a: F, b: F) -> F {
    propagate(&[a, b]).unwrap_or_else(|| nan_or(a.sub(b)))
}

pub(crate) fn mul<F: Float>(a: F, b: F) -> F {
    propagate(&[a, b]).unwrap_or_else(|| nan_or(a.mul(b)))
}

pub(crate) fn div<F: Float>(a: F, b: F) -> F {
    propagate(&[a, b]).unwrap_or_else(|| nan_or(a.div(b)))
}

/// a + b * c, fused.
pub(crate) fn muladd<F: Float>(a: F, b: F, c: F) -> F {
    propagate(&[a, b, c]).unwrap_or_else(|| nan_or(b.fma(c, a)))
}

pub(crate) fn sqrt<F: Float>(a: F) -> F {
    propagate(&[a]).unwrap_or_else(|| nan_or(a.sqrt()))
}

/// Invalid operations give the default NaN rather than the host's.
fn nan_or<F: Float>(value: F) -> F {
    if value.is_nan() {
        F::default_nan()
    } else {
        value
    }
}

/// FMULX: like FMUL, but zero times infinity is two with the product's sign.
pub(crate) fn mulx<F: Float>(a: F, b: F) -> F {
    if let Some(nan) = propagate(&[a, b]) {
        return nan;
    }
    if (a.is_zero() && b.is_infinite()) || (a.is_infinite() && b.is_zero()) {
        let two = F::two();
        return if a.sign() != b.sign() { two.neg() } else { two };
    }
    a.mul(b)
}

pub(crate) fn max<F: Float>(a: F, b: F) -> F {
    if let Some(nan) = propagate(&[a, b]) {
        return nan;
    }
    if a.is_zero() && b.is_zero() {
        return F::zero(a.sign() && b.sign());
    }
    if a > b { a } else { b }
}

pub(crate) fn min<F: Float>(a: F, b: F) -> F {
    if let Some(nan) = propagate(&[a, b]) {
        return nan;
    }
    if a.is_zero() && b.is_zero() {
        return F::zero(a.sign() || b.sign());
    }
    if a < b { a } else { b }
}

/// FMAXNM and FMINNM prefer a number over a quiet NaN.
pub(crate) fn maxnum<F: Float>(a: F, b: F) -> F {
    match (a.is_nan() && !a.is_snan(), b.is_nan() && !b.is_snan()) {
        (true, false) => max(b, b),
        (false, true) => max(a, a),
        _ => max(a, b),
    }
}

pub(crate) fn minnum<F: Float>(a: F, b: F) -> F {
    match (a.is_nan() && !a.is_snan(), b.is_nan() && !b.is_snan()) {
        (true, false) => min(b, b),
        (false, true) => min(a, a),
        _ => min(a, b),
    }
}

/// FRECPS: 2 - a * b, fused.
pub(crate) fn recip_step<F: Float>(a: F, b: F) -> F {
    if let Some(nan) = propagate(&[a, b]) {
        return nan;
    }
    if (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite()) {
        return F::two();
    }
    a.neg().fma(b, F::two())
}

/// FRSQRTS: (3 - a * b) / 2, fused.
pub(crate) fn rsqrt_step<F: Float>(a: F, b: F) -> F {
    if let Some(nan) = propagate(&[a, b]) {
        return nan;
    }
    if (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite()) {
        return F::from_f64(1.5);
    }
    a.neg().fma(b, F::three()).div(F::two())
}

/// Rounds to an integral value, keeping the sign of zero.
pub(crate) fn round_int<F: Float>(a: F, mode: Rounding) -> F {
    if a.is_nan() {
        return propagate(&[a]).unwrap_or(a);
    }
    if a.is_infinite() || a.is_zero() {
        return a;
    }
    let rounded = a.round_mode(mode);
    if rounded.is_zero() {
        F::zero(a.sign())
    } else {
        rounded
    }
}

/// Converts to a signed integer of `bits` bits, saturating. NaN gives 0.
pub(crate) fn to_signed<F: Float>(a: F, mode: Rounding, bits: u32) -> (u64, bool) {
    if a.is_nan() {
        return (0, true);
    }
    let value = a.to_f64();
    let rounded = a.round_mode(mode).to_f64();
    let max = (1i128 << (bits - 1)) - 1;
    let min = -(1i128 << (bits - 1));
    let wide = if rounded >= 9.3e18 {
        i128::MAX
    } else if rounded <= -9.3e18 {
        i128::MIN
    } else {
        rounded as i128
    };
    let clamped = wide.clamp(min, max);
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    ((clamped as u64) & mask, clamped != wide || rounded != value)
}

/// Converts to an unsigned integer of `bits` bits, saturating.
pub(crate) fn to_unsigned<F: Float>(a: F, mode: Rounding, bits: u32) -> (u64, bool) {
    if a.is_nan() {
        return (0, true);
    }
    let value = a.to_f64();
    let rounded = a.round_mode(mode).to_f64();
    let max = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    let wide: i128 = if rounded >= 1.9e19 {
        i128::MAX
    } else if rounded < 0.0 {
        -1
    } else {
        rounded as i128
    };
    let clamped = wide.clamp(0, max as i128);
    (clamped as u64, clamped != wide || rounded != value)
}

/// Single to half precision, rounding to nearest even.
pub(crate) fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x7F_FFFF;
    if exp == 0xFF {
        if mant == 0 {
            return sign | 0x7C00;
        }
        return sign | 0x7E00 | ((mant >> 13) as u16 & 0x1FF);
    }
    let half_exp = exp - 127 + 15;
    if half_exp >= 0x1F {
        return sign | 0x7C00;
    }
    if half_exp <= 0 {
        if half_exp < -10 {
            return sign;
        }
        let full = mant | 0x80_0000;
        let shift = (14 - half_exp) as u32;
        let half = full >> shift;
        let rest = full & ((1 << shift) - 1);
        let halfway = 1 << (shift - 1);
        let round = rest > halfway || (rest == halfway && half & 1 == 1);
        return sign | (half + u32::from(round)) as u16;
    }
    let half = ((half_exp as u32) << 10) | (mant >> 13);
    let rest = mant & 0x1FFF;
    let round = rest > 0x1000 || (rest == 0x1000 && half & 1 == 1);
    sign | (half + u32::from(round)) as u16
}

pub(crate) fn f16_to_f32(value: u16) -> f32 {
    let sign = u32::from(value & 0x8000) << 16;
    let exp = u32::from((value >> 10) & 0x1F);
    let mant = u32::from(value & 0x3FF);
    let bits = match (exp, mant) {
        (0, 0) => sign,
        (0, _) => {
            // Subnormal: normalise.
            let mut e = 127 - 15 + 1;
            let mut m = mant;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3FF) << 13)
        }
        (0x1F, 0) => sign | 0x7F80_0000,
        (0x1F, _) => sign | 0x7FC0_0000 | (mant << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (mant << 13),
    };
    f32::from_bits(bits)
}

/// The 8-bit reciprocal estimate of the architecture's RecipEstimate, for an
/// input scaled into [256, 512).
fn recip_estimate(a: u64) -> u64 {
    let a = a * 2 + 1;
    let b = (1u64 << 19) / a;
    b.div_ceil(2)
}

/// The 8-bit reciprocal square root estimate, for an input in [128, 512).
fn rsqrt_estimate(a: u64) -> u64 {
    let a = if a < 256 {
        a * 2 + 1
    } else {
        (a >> 1 << 1) * 2 + 2
    };
    let mut b = 512u64;
    while a * (b + 1) * (b + 1) < (1 << 28) {
        b += 1;
    }
    b.div_ceil(2)
}

/// FRECPE.
pub(crate) fn recip_estimate_fp<F: Float>(a: F) -> F {
    if a.is_nan() {
        return propagate(&[a]).unwrap_or(a);
    }
    if a.is_infinite() {
        return F::zero(a.sign());
    }
    if a.is_zero() {
        return F::infinity(a.sign());
    }
    let exp_bits = F::BITS - 1 - F::MANT;
    let bias = (1i64 << (exp_bits - 1)) - 1;
    let raw = a.raw();
    let mut exp = ((raw >> F::MANT) & ((1 << exp_bits) - 1)) as i64;
    let mut frac = raw & ((1 << F::MANT) - 1);
    if exp == 0 {
        // Subnormal inputs too small to invert overflow to infinity.
        if frac >> (F::MANT - 2) == 0 {
            return F::infinity(a.sign());
        }
        if frac >> (F::MANT - 1) == 0 {
            exp = -1;
            frac = (frac << 2) & ((1 << F::MANT) - 1);
        } else {
            frac = (frac << 1) & ((1 << F::MANT) - 1);
        }
    }
    let scaled = 256 + (frac >> (F::MANT - 8));
    let estimate = recip_estimate(scaled);
    let result_exp = 2 * bias - 1 - exp;
    let mut frac_out = (estimate & 0xFF) << (F::MANT - 8);
    let mut exp_out = result_exp;
    if exp_out == 0 {
        frac_out = (1 << (F::MANT - 1)) | (frac_out >> 1);
    } else if exp_out == -1 {
        frac_out = (1 << (F::MANT - 2)) | (frac_out >> 2);
        exp_out = 0;
    }
    if exp_out >= (1 << exp_bits) - 1 {
        return F::infinity(a.sign());
    }
    let sign = u64::from(a.sign()) << (F::BITS - 1);
    F::from_raw(sign | ((exp_out as u64) << F::MANT) | frac_out)
}

/// FRSQRTE.
pub(crate) fn rsqrt_estimate_fp<F: Float>(a: F) -> F {
    if a.is_nan() {
        return propagate(&[a]).unwrap_or(a);
    }
    if a.is_zero() {
        return F::infinity(a.sign());
    }
    if a.sign() {
        return F::default_nan();
    }
    if a.is_infinite() {
        return F::zero(false);
    }
    let exp_bits = F::BITS - 1 - F::MANT;
    let bias = (1i64 << (exp_bits - 1)) - 1;
    let raw = a.raw();
    let mut exp = ((raw >> F::MANT) & ((1 << exp_bits) - 1)) as i64;
    let mut frac = raw & ((1 << F::MANT) - 1);
    if exp == 0 {
        while frac >> (F::MANT - 1) == 0 {
            frac <<= 1;
            exp -= 1;
        }
        frac = (frac << 1) & ((1 << F::MANT) - 1);
    }
    let scaled = if exp & 1 == 0 {
        256 + (frac >> (F::MANT - 8))
    } else {
        128 + (frac >> (F::MANT - 7))
    };
    let estimate = rsqrt_estimate(scaled);
    let result_exp = (3 * bias - 1 - exp) / 2;
    F::from_raw(((result_exp as u64) << F::MANT) | ((estimate & 0xFF) << (F::MANT - 8)))
}

/// URECPE on a 32-bit fixed-point fraction.
pub(crate) fn unsigned_recip_estimate(value: u32) -> u32 {
    if value >> 31 == 0 {
        return 0xFFFF_FFFF;
    }
    let estimate = recip_estimate(u64::from(value >> 23));
    (estimate as u32) << 23
}

/// URSQRTE on a 32-bit fixed-point fraction.
pub(crate) fn unsigned_rsqrt_estimate(value: u32) -> u32 {
    if value >> 30 == 0 {
        return 0xFFFF_FFFF;
    }
    let estimate = rsqrt_estimate(u64::from(value >> 23));
    (estimate as u32) << 23
}

/// FCMP flags: NZCV for less, equal, greater and unordered.
pub(crate) fn compare<F: Float>(a: F, b: F) -> u8 {
    if a.is_nan() || b.is_nan() {
        0b0011
    } else if a == b {
        0b0110
    } else if a < b {
        0b1000
    } else {
        0b0010
    }
}

/// VFPExpandImm for an 8-bit FMOV immediate.
pub(crate) fn expand_imm(imm8: u64, bits: u32) -> u64 {
    let sign = (imm8 >> 7) & 1;
    let b6 = (imm8 >> 6) & 1;
    let low = imm8 & 0x3F;
    match bits {
        16 => {
            (sign << 15) | ((1 - b6) << 14) | ((if b6 == 1 { 0b11 } else { 0 }) << 12) | (low << 6)
        }
        32 => {
            let exp = ((1 - b6) << 7) | (if b6 == 1 { 0b11111 << 2 } else { 0 }) | ((low >> 4) & 3);
            (sign << 31) | (exp << 23) | ((low & 0xF) << 19)
        }
        _ => {
            let exp = ((1 - b6) << 10) | (if b6 == 1 { 0xFF << 2 } else { 0 }) | ((low >> 4) & 3);
            (sign << 63) | (exp << 52) | ((low & 0xF) << 48)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_precision_round_trips() {
        for value in [0.0f32, 1.0, -2.5, 65504.0, 6.103_515_6e-5, 5.960_464_5e-8] {
            assert_eq!(f16_to_f32(f32_to_f16(value)), value);
        }
        assert_eq!(f32_to_f16(1.0), 0x3C00);
        assert_eq!(f32_to_f16(f32::INFINITY), 0x7C00);
        assert_eq!(f32_to_f16(100_000.0), 0x7C00);
    }

    #[test]
    fn conversions_saturate_and_round() {
        assert_eq!(to_signed(2.5f64, Rounding::TiesEven, 32).0, 2);
        assert_eq!(to_signed(2.5f64, Rounding::TiesAway, 32).0, 3);
        assert_eq!(
            to_signed(-1.5f32, Rounding::MinusInf, 32).0,
            (-2i32) as u32 as u64
        );
        assert_eq!(to_signed(1e20f64, Rounding::Zero, 32).0, 0x7FFF_FFFF);
        assert_eq!(to_unsigned(-3.0f32, Rounding::Zero, 64).0, 0);
        assert_eq!(to_unsigned(f64::NAN, Rounding::Zero, 64).0, 0);
    }

    #[test]
    fn min_max_and_nan_rules() {
        assert!(max(f32::NAN, 1.0).is_nan());
        assert_eq!(maxnum(f32::NAN, 1.0), 1.0);
        assert!(min(-0.0f64, 0.0).is_sign_negative());
        assert_eq!(compare(1.0f32, f32::NAN), 0b0011);
        assert_eq!(mulx(0.0f32, f32::NEG_INFINITY), -2.0);
    }

    #[test]
    fn immediates_and_estimates() {
        assert_eq!(f32::from_bits(expand_imm(0x70, 32) as u32), 1.0);
        assert_eq!(f64::from_bits(expand_imm(0x00, 64)), 2.0);
        assert_eq!(f32::from_bits(expand_imm(0xF0, 32) as u32), -1.0);
        let r = recip_estimate_fp(3.0f32);
        assert!((r - 1.0 / 3.0).abs() < 0.002);
        let s = rsqrt_estimate_fp(4.0f64);
        assert!((s - 0.5).abs() < 0.002);
    }
}
