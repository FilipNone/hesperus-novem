// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! P-256 (secp256r1) ECDSA over a 32-byte digest.
//!
//! The LUMIX updater signs `file[0x2A0 : 0x16B0]` and verifies with a public
//! key that lives in the camera's RAM. Every integer in that scheme is
//! little-endian, which is the only thing that differs from the textbook
//! algorithm:
//!
//! * `z` is the digest read as a little-endian integer,
//! * `r` and `s` are the two halves of the signature read as little-endian,
//! * the public key is 64 bytes of `X || Y`, each half little-endian.
//!
//! Signing derives `k` with RFC 6979 (HMAC-SHA256), so a given key and digest
//! always produce the same signature. Arithmetic is plain 256-bit integer
//! arithmetic over `u64` limbs; the field is small enough that a bit-serial
//! reduction is fast enough for verifying a handful of signatures.
//!
//! Source: the verification of the shipped DC-S9 v2.1 signature, see
//! docs/firmware.md.

use std::cmp::Ordering;

use sha2::{Digest, Sha256};

use crate::Error;

pub const DIGEST_LEN: usize = 32;
pub const PRIVATE_KEY_LEN: usize = 32;
pub const PUBLIC_KEY_LEN: usize = 64;
pub const SIGNATURE_LEN: usize = 64;

const LIMB_BITS: usize = 64;
const LIMBS: usize = 4;
const WIDE_LIMBS: usize = 8;

type Limbs = [u64; LIMBS];

/// Field prime `2^256 - 2^224 + 2^192 + 2^96 - 1`.
const P: Limbs = [
    0xFFFF_FFFF_FFFF_FFFF,
    0x0000_0000_FFFF_FFFF,
    0x0000_0000_0000_0000,
    0xFFFF_FFFF_0000_0001,
];

/// Group order.
const N: Limbs = [
    0xF3B9_CAC2_FC63_2551,
    0xBCE6_FAAD_A717_9E84,
    0xFFFF_FFFF_FFFF_FFFF,
    0xFFFF_FFFF_0000_0000,
];

/// Curve coefficient `b`; `a` is `P - 3`.
const B: Limbs = [
    0x3BCE_3C3E_27D2_604B,
    0x651D_06B0_CC53_B0F6,
    0xB3EB_BD55_7698_86BC,
    0x5AC6_35D8_AA3A_93E7,
];

const GX: Limbs = [
    0xF4A1_3945_D898_C296,
    0x7703_7D81_2DEB_33A0,
    0xF8BC_E6E5_63A4_40F2,
    0x6B17_D1F2_E12C_4247,
];

const GY: Limbs = [
    0xCBB6_4068_37BF_51F5,
    0x2BCE_3357_6B31_5ECE,
    0x8EE7_EB4A_7C0F_9E16,
    0x4FE3_42E2_FE1A_7F9B,
];

const ZERO: Limbs = [0; LIMBS];
const ONE: Limbs = [1, 0, 0, 0];
const TWO: Limbs = [2, 0, 0, 0];
const THREE: Limbs = [3, 0, 0, 0];
const FOUR: Limbs = [4, 0, 0, 0];
const EIGHT: Limbs = [8, 0, 0, 0];

fn is_zero(a: &Limbs) -> bool {
    a.iter().all(|&limb| limb == 0)
}

fn compare(a: &Limbs, b: &Limbs) -> Ordering {
    for i in (0..LIMBS).rev() {
        match a[i].cmp(&b[i]) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

fn add_with_carry(a: &Limbs, b: &Limbs) -> (Limbs, bool) {
    let mut out = ZERO;
    let mut carry = 0u64;
    for i in 0..LIMBS {
        let (sum, carry_a) = a[i].overflowing_add(b[i]);
        let (sum, carry_b) = sum.overflowing_add(carry);
        out[i] = sum;
        carry = u64::from(carry_a) + u64::from(carry_b);
    }
    (out, carry != 0)
}

fn sub_with_borrow(a: &Limbs, b: &Limbs) -> (Limbs, bool) {
    let mut out = ZERO;
    let mut borrow = 0u64;
    for i in 0..LIMBS {
        let (diff, borrow_a) = a[i].overflowing_sub(b[i]);
        let (diff, borrow_b) = diff.overflowing_sub(borrow);
        out[i] = diff;
        borrow = u64::from(borrow_a) + u64::from(borrow_b);
    }
    (out, borrow != 0)
}

fn add_mod(a: &Limbs, b: &Limbs, modulus: &Limbs) -> Limbs {
    let (sum, carry) = add_with_carry(a, b);
    if carry || compare(&sum, modulus) != Ordering::Less {
        sub_with_borrow(&sum, modulus).0
    } else {
        sum
    }
}

fn sub_mod(a: &Limbs, b: &Limbs, modulus: &Limbs) -> Limbs {
    let (diff, borrow) = sub_with_borrow(a, b);
    if borrow {
        add_with_carry(&diff, modulus).0
    } else {
        diff
    }
}

fn mul_wide(a: &Limbs, b: &Limbs) -> [u64; WIDE_LIMBS] {
    let mut out = [0u64; WIDE_LIMBS];
    for i in 0..LIMBS {
        let mut carry = 0u128;
        for j in 0..LIMBS {
            let value = u128::from(a[i]) * u128::from(b[j]) + u128::from(out[i + j]) + carry;
            out[i + j] = value as u64;
            carry = value >> LIMB_BITS;
        }
        out[i + LIMBS] = carry as u64;
    }
    out
}

fn compare_wide(a: &[u64; LIMBS + 1], modulus: &Limbs) -> Ordering {
    if a[LIMBS] != 0 {
        return Ordering::Greater;
    }
    compare(&[a[0], a[1], a[2], a[3]], modulus)
}

fn sub_wide(a: &mut [u64; LIMBS + 1], modulus: &Limbs) {
    let mut borrow = 0u64;
    for i in 0..LIMBS {
        let (diff, borrow_a) = a[i].overflowing_sub(modulus[i]);
        let (diff, borrow_b) = diff.overflowing_sub(borrow);
        a[i] = diff;
        borrow = u64::from(borrow_a) + u64::from(borrow_b);
    }
    a[LIMBS] = a[LIMBS].wrapping_sub(borrow);
}

/// Remainder of a 512-bit value, one bit at a time. The remainder never
/// exceeds twice the modulus, so a single conditional subtraction per bit is
/// enough.
fn reduce(value: &[u64; WIDE_LIMBS], modulus: &Limbs) -> Limbs {
    let mut remainder = [0u64; LIMBS + 1];
    let mut top = WIDE_LIMBS * LIMB_BITS;
    while top > 0 && (value[(top - 1) / LIMB_BITS] >> ((top - 1) % LIMB_BITS)) & 1 == 0 {
        top -= 1;
    }
    for bit in (0..top).rev() {
        let mut carry = 0u64;
        for limb in remainder.iter_mut() {
            let next = *limb >> (LIMB_BITS - 1);
            *limb = (*limb << 1) | carry;
            carry = next;
        }
        remainder[0] |= (value[bit / LIMB_BITS] >> (bit % LIMB_BITS)) & 1;
        if compare_wide(&remainder, modulus) != Ordering::Less {
            sub_wide(&mut remainder, modulus);
        }
    }
    [remainder[0], remainder[1], remainder[2], remainder[3]]
}

fn remainder_of(a: &Limbs, modulus: &Limbs) -> Limbs {
    reduce(&[a[0], a[1], a[2], a[3], 0, 0, 0, 0], modulus)
}

fn mul_mod(a: &Limbs, b: &Limbs, modulus: &Limbs) -> Limbs {
    reduce(&mul_wide(a, b), modulus)
}

fn pow_mod(base: &Limbs, exponent: &Limbs, modulus: &Limbs) -> Limbs {
    let mut result = ONE;
    let mut power = *base;
    for bit in 0..LIMBS * LIMB_BITS {
        if (exponent[bit / LIMB_BITS] >> (bit % LIMB_BITS)) & 1 == 1 {
            result = mul_mod(&result, &power, modulus);
        }
        power = mul_mod(&power, &power, modulus);
    }
    result
}

/// Modular inverse through Fermat's little theorem; both moduli are prime.
fn inv_mod(a: &Limbs, modulus: &Limbs) -> Limbs {
    let (exponent, _) = sub_with_borrow(modulus, &TWO);
    pow_mod(a, &exponent, modulus)
}

fn from_le_bytes(bytes: &[u8]) -> Limbs {
    let mut out = ZERO;
    let (chunks, _) = bytes.as_chunks::<8>();
    for (i, chunk) in chunks.iter().take(LIMBS).enumerate() {
        out[i] = u64::from_le_bytes(*chunk);
    }
    out
}

fn from_be_bytes(bytes: &[u8]) -> Limbs {
    let mut out = ZERO;
    let offset = bytes.len().saturating_sub(LIMBS * 8);
    let (chunks, _) = bytes[offset..].as_chunks::<8>();
    for (i, chunk) in chunks.iter().enumerate() {
        out[LIMBS - 1 - i] = u64::from_be_bytes(*chunk);
    }
    out
}

fn to_le_bytes(a: &Limbs) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, limb) in a.iter().enumerate() {
        out[8 * i..8 * i + 8].copy_from_slice(&limb.to_le_bytes());
    }
    out
}

fn to_be_bytes(a: &Limbs) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, limb) in a.iter().enumerate() {
        out[24 - 8 * i..32 - 8 * i].copy_from_slice(&limb.to_be_bytes());
    }
    out
}

/// Jacobian projective point; `z == 0` is the point at infinity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Point {
    x: Limbs,
    y: Limbs,
    z: Limbs,
}

const INFINITY: Point = Point {
    x: ZERO,
    y: ZERO,
    z: ZERO,
};

fn generator() -> Point {
    Point {
        x: GX,
        y: GY,
        z: ONE,
    }
}

fn is_infinity(point: &Point) -> bool {
    is_zero(&point.z)
}

fn point_double(point: &Point) -> Point {
    if is_infinity(point) || is_zero(&point.y) {
        return INFINITY;
    }
    // Formulas for a = -3.
    let delta = mul_mod(&point.z, &point.z, &P);
    let gamma = mul_mod(&point.y, &point.y, &P);
    let beta = mul_mod(&point.x, &gamma, &P);
    let left = sub_mod(&point.x, &delta, &P);
    let right = add_mod(&point.x, &delta, &P);
    let alpha = mul_mod(&mul_mod(&left, &right, &P), &THREE, &P);
    let x3 = sub_mod(
        &mul_mod(&alpha, &alpha, &P),
        &mul_mod(&beta, &EIGHT, &P),
        &P,
    );
    let yz = add_mod(&point.y, &point.z, &P);
    let z3 = sub_mod(&sub_mod(&mul_mod(&yz, &yz, &P), &gamma, &P), &delta, &P);
    let gamma_squared = mul_mod(&gamma, &gamma, &P);
    let y3 = sub_mod(
        &mul_mod(&alpha, &sub_mod(&mul_mod(&beta, &FOUR, &P), &x3, &P), &P),
        &mul_mod(&gamma_squared, &EIGHT, &P),
        &P,
    );
    Point {
        x: x3,
        y: y3,
        z: z3,
    }
}

fn point_add(p: &Point, q: &Point) -> Point {
    if is_infinity(p) {
        return *q;
    }
    if is_infinity(q) {
        return *p;
    }
    let z1z1 = mul_mod(&p.z, &p.z, &P);
    let z2z2 = mul_mod(&q.z, &q.z, &P);
    let u1 = mul_mod(&p.x, &z2z2, &P);
    let u2 = mul_mod(&q.x, &z1z1, &P);
    let s1 = mul_mod(&mul_mod(&p.y, &q.z, &P), &z2z2, &P);
    let s2 = mul_mod(&mul_mod(&q.y, &p.z, &P), &z1z1, &P);
    let h = sub_mod(&u2, &u1, &P);
    let difference = sub_mod(&s2, &s1, &P);
    if is_zero(&h) {
        return if is_zero(&difference) {
            point_double(p)
        } else {
            INFINITY
        };
    }
    let two_h = add_mod(&h, &h, &P);
    let i = mul_mod(&two_h, &two_h, &P);
    let j = mul_mod(&h, &i, &P);
    let r = add_mod(&difference, &difference, &P);
    let v = mul_mod(&u1, &i, &P);
    let x3 = sub_mod(
        &sub_mod(&mul_mod(&r, &r, &P), &j, &P),
        &add_mod(&v, &v, &P),
        &P,
    );
    let s1j = mul_mod(&s1, &j, &P);
    let y3 = sub_mod(
        &mul_mod(&r, &sub_mod(&v, &x3, &P), &P),
        &add_mod(&s1j, &s1j, &P),
        &P,
    );
    let zz = add_mod(&p.z, &q.z, &P);
    let z3 = mul_mod(
        &sub_mod(&sub_mod(&mul_mod(&zz, &zz, &P), &z1z1, &P), &z2z2, &P),
        &h,
        &P,
    );
    Point {
        x: x3,
        y: y3,
        z: z3,
    }
}

fn scalar_mul(scalar: &Limbs, point: &Point) -> Point {
    let mut acc = INFINITY;
    for bit in (0..LIMBS * LIMB_BITS).rev() {
        acc = point_double(&acc);
        if (scalar[bit / LIMB_BITS] >> (bit % LIMB_BITS)) & 1 == 1 {
            acc = point_add(&acc, point);
        }
    }
    acc
}

fn to_affine(point: &Point) -> Option<(Limbs, Limbs)> {
    if is_infinity(point) {
        return None;
    }
    let z_inverse = inv_mod(&point.z, &P);
    let z_inverse_squared = mul_mod(&z_inverse, &z_inverse, &P);
    let z_inverse_cubed = mul_mod(&z_inverse_squared, &z_inverse, &P);
    Some((
        mul_mod(&point.x, &z_inverse_squared, &P),
        mul_mod(&point.y, &z_inverse_cubed, &P),
    ))
}

fn on_curve(x: &Limbs, y: &Limbs) -> bool {
    if compare(x, &P) != Ordering::Less || compare(y, &P) != Ordering::Less {
        return false;
    }
    let left = mul_mod(y, y, &P);
    let x3 = mul_mod(&mul_mod(x, x, &P), x, &P);
    let right = add_mod(&sub_mod(&x3, &mul_mod(x, &THREE, &P), &P), &B, &P);
    left == right
}

/// Decodes `X || Y`, both little-endian, and rejects anything that is not a
/// point of the curve.
fn decode_point(public_key: &[u8; PUBLIC_KEY_LEN]) -> Option<(Limbs, Limbs)> {
    let x = from_le_bytes(&public_key[..32]);
    let y = from_le_bytes(&public_key[32..]);
    on_curve(&x, &y).then_some((x, y))
}

fn digest_scalar(digest: &[u8; DIGEST_LEN]) -> Limbs {
    remainder_of(&from_le_bytes(digest), &N)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(Sha256::digest(key).as_slice());
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; 64];
    let mut outer_pad = [0x5cu8; 64];
    for i in 0..64 {
        inner_pad[i] ^= block[i];
        outer_pad[i] ^= block[i];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(data);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner);
    let mut out = [0u8; 32];
    out.copy_from_slice(outer.finalize().as_slice());
    out
}

/// RFC 6979 deterministic nonce generator, HMAC-SHA256 over the digest bytes.
#[derive(Debug, Clone)]
struct NonceGenerator {
    key: [u8; 32],
    value: [u8; 32],
    private_key: [u8; 32],
}

impl NonceGenerator {
    fn new(private_key: &Limbs, digest: &[u8; DIGEST_LEN]) -> Self {
        let private_key = to_be_bytes(private_key);
        let bits2octets = to_be_bytes(&remainder_of(&from_be_bytes(digest), &N));
        let mut generator = Self {
            key: [0x00; 32],
            value: [0x01; 32],
            private_key,
        };
        let mut seed = Vec::with_capacity(32 + 1 + 32 + 32);
        seed.extend_from_slice(&generator.value);
        seed.push(0x00);
        seed.extend_from_slice(&generator.private_key);
        seed.extend_from_slice(&bits2octets);
        generator.key = hmac_sha256(&generator.key, &seed);
        generator.value = hmac_sha256(&generator.key, &generator.value);
        seed.clear();
        seed.extend_from_slice(&generator.value);
        seed.push(0x01);
        seed.extend_from_slice(&generator.private_key);
        seed.extend_from_slice(&bits2octets);
        generator.key = hmac_sha256(&generator.key, &seed);
        generator.value = hmac_sha256(&generator.key, &generator.value);
        generator
    }

    fn next(&mut self) -> Limbs {
        loop {
            self.value = hmac_sha256(&self.key, &self.value);
            let candidate = from_be_bytes(&self.value);
            if !is_zero(&candidate) && compare(&candidate, &N) == Ordering::Less {
                return candidate;
            }
            let mut seed = Vec::with_capacity(33);
            seed.extend_from_slice(&self.value);
            seed.push(0x00);
            self.key = hmac_sha256(&self.key, &seed);
            self.value = hmac_sha256(&self.key, &self.value);
        }
    }
}

/// Verifies an ECDSA signature over a 32-byte digest.
///
/// Returns `false` for a malformed signature, an out-of-range `r` or `s`, a
/// public key that is not a point of the curve, and a signature that simply
/// does not match.
pub fn verify(
    digest: &[u8; DIGEST_LEN],
    signature: &[u8; SIGNATURE_LEN],
    public_key: &[u8; PUBLIC_KEY_LEN],
) -> bool {
    let Some((x, y)) = decode_point(public_key) else {
        return false;
    };
    let r = from_le_bytes(&signature[..32]);
    let s = from_le_bytes(&signature[32..]);
    if is_zero(&r)
        || is_zero(&s)
        || compare(&r, &N) != Ordering::Less
        || compare(&s, &N) != Ordering::Less
    {
        return false;
    }
    let z = digest_scalar(digest);
    let w = inv_mod(&s, &N);
    let u1 = mul_mod(&z, &w, &N);
    let u2 = mul_mod(&r, &w, &N);
    let q = Point { x, y, z: ONE };
    let point = point_add(&scalar_mul(&u1, &generator()), &scalar_mul(&u2, &q));
    let Some((point_x, _)) = to_affine(&point) else {
        return false;
    };
    remainder_of(&point_x, &N) == r
}

/// Signs a 32-byte digest with a little-endian private key.
pub fn sign(
    digest: &[u8; DIGEST_LEN],
    private_key: &[u8; PRIVATE_KEY_LEN],
) -> Result<[u8; SIGNATURE_LEN], Error> {
    let d = from_le_bytes(private_key);
    if is_zero(&d) || compare(&d, &N) != Ordering::Less {
        return Err(Error::BadPrivateKey);
    }
    let z = digest_scalar(digest);
    let mut nonces = NonceGenerator::new(&d, digest);
    loop {
        let k = nonces.next();
        let Some((x, _)) = to_affine(&scalar_mul(&k, &generator())) else {
            continue;
        };
        let r = remainder_of(&x, &N);
        if is_zero(&r) {
            continue;
        }
        let s = mul_mod(&inv_mod(&k, &N), &add_mod(&z, &mul_mod(&r, &d, &N), &N), &N);
        if is_zero(&s) {
            continue;
        }
        let mut signature = [0u8; SIGNATURE_LEN];
        signature[..32].copy_from_slice(&to_le_bytes(&r));
        signature[32..].copy_from_slice(&to_le_bytes(&s));
        return Ok(signature);
    }
}

/// Public key `X || Y`, both little-endian, for a little-endian private key.
pub fn public_key(private_key: &[u8; PRIVATE_KEY_LEN]) -> Result<[u8; PUBLIC_KEY_LEN], Error> {
    let d = from_le_bytes(private_key);
    if is_zero(&d) || compare(&d, &N) != Ordering::Less {
        return Err(Error::BadPrivateKey);
    }
    let (x, y) = to_affine(&scalar_mul(&d, &generator())).ok_or(Error::BadPrivateKey)?;
    let mut out = [0u8; PUBLIC_KEY_LEN];
    out[..32].copy_from_slice(&to_le_bytes(&x));
    out[32..].copy_from_slice(&to_le_bytes(&y));
    Ok(out)
}

/// True when the 64 bytes are a point of P-256.
pub fn point_on_curve(public_key: &[u8; PUBLIC_KEY_LEN]) -> bool {
    decode_point(public_key).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex<const N: usize>(text: &str) -> [u8; N] {
        let mut out = [0u8; N];
        hex::decode_to_slice(text, &mut out).unwrap();
        out
    }

    /// Synthetic key pair, generated for these tests only. Not key material
    /// from any camera.
    const SYNTHETIC_PRIVATE_KEY: &str =
        "ffeeddccbbaa998877665544332211f0ead9c8b7a69584736251403f2e1d0c00";
    const SYNTHETIC_DIGEST: &str =
        "3f72e4292e13e521dffdf43e1e69849c2db14fc409a63faeb1431682bebc0813";
    const SYNTHETIC_PUBLIC_KEY: &str = "cd07592680d1e16f297fcb89193a9f73fb819d27fe9cfb363da34f282c2794af065398ce56cb6207bd87f46808bcb44aa5c2909f9084cfd14c9d764397e25f95";
    const SYNTHETIC_SIGNATURE: &str = "11a0ae951a71620cbc25f32fd3829d67bc7d671755a1ad5e0f09cdce2cb67d65ac6cd231799dfcef3d219173df98a67fd6d36ee89d7c408779f35aee8bf58168";
    const OTHER_PRIVATE_KEY: &str =
        "4433221100ffeeddccbbaa009988776655443322110099887766554433221100";
    const OTHER_PUBLIC_KEY: &str = "7251ab5f1a33732b9b2219fedf9c499b285ca584d2199e7004b865465e04bc832757beb6251bf414f792465d408427e6908741e0f19b26e9c3f36fa6f4a909c0";
    const OTHER_SIGNATURE: &str = "d036b9a375f22e921e1e83535f885dd233908e8fcd119f2fd1c963d656550e55f0f1ce330ca6f3ac478a8b44c86cc8c1ea160d06700f4e2bf53639615c1f144c";

    fn key_pair() -> ([u8; 32], [u8; 64], [u8; 64], [u8; 32]) {
        let private_key = unhex::<32>(SYNTHETIC_PRIVATE_KEY);
        let public_key = unhex::<64>(SYNTHETIC_PUBLIC_KEY);
        let signature = unhex::<64>(SYNTHETIC_SIGNATURE);
        let digest = unhex::<32>(SYNTHETIC_DIGEST);
        (private_key, public_key, signature, digest)
    }

    #[test]
    fn constants_are_consistent() {
        assert!(on_curve(&GX, &GY), "the generator must be on the curve");
        let order = scalar_mul(&N, &generator());
        assert!(is_infinity(&order), "N * G must be the point at infinity");
        assert_eq!(mul_mod(&P, &P, &P), ZERO);
        assert_eq!(mul_mod(&THREE, &inv_mod(&THREE, &P), &P), ONE);
        assert_eq!(mul_mod(&N, &inv_mod(&N, &N), &N), ZERO);
        assert_eq!(add_mod(&P, &ONE, &P), ONE);
        assert_eq!(sub_mod(&ZERO, &ONE, &P), sub_with_borrow(&P, &ONE).0);
        assert_eq!(mul_mod(&TWO, &inv_mod(&TWO, &P), &P), ONE);
        assert_eq!(remainder_of(&P, &N), sub_with_borrow(&P, &N).0);
    }

    #[test]
    fn public_key_matches_an_independent_implementation() {
        let private_key = unhex::<32>(SYNTHETIC_PRIVATE_KEY);
        assert_eq!(
            public_key(&private_key).unwrap(),
            unhex::<64>(SYNTHETIC_PUBLIC_KEY)
        );
        assert_eq!(
            public_key(&unhex::<32>(OTHER_PRIVATE_KEY)).unwrap(),
            unhex::<64>(OTHER_PUBLIC_KEY)
        );
        assert!(point_on_curve(&unhex::<64>(SYNTHETIC_PUBLIC_KEY)));
    }

    #[test]
    fn verifies_a_signature_from_an_independent_implementation() {
        let (_, public_key, signature, digest) = key_pair();
        assert!(verify(&digest, &signature, &public_key));
        let other_signature = unhex::<64>(OTHER_SIGNATURE);
        assert!(verify(
            &digest,
            &other_signature,
            &unhex::<64>(OTHER_PUBLIC_KEY)
        ));
    }

    #[test]
    fn signs_deterministically_and_verifies() {
        let (private_key, public_key, signature, digest) = key_pair();
        let produced = sign(&digest, &private_key).unwrap();
        assert_eq!(produced, signature, "RFC 6979 k must be reproducible");
        assert!(verify(&digest, &produced, &public_key));
        assert_eq!(sign(&digest, &private_key).unwrap(), produced);
    }

    #[test]
    fn rejects_a_tampered_signature() {
        let (_, public_key, signature, digest) = key_pair();
        let mut tampered = signature;
        tampered[0] ^= 0x01;
        assert!(!verify(&digest, &tampered, &public_key));
        let mut tampered = signature;
        tampered[63] ^= 0x80;
        assert!(!verify(&digest, &tampered, &public_key));
    }

    #[test]
    fn rejects_a_tampered_digest() {
        let (_, public_key, signature, digest) = key_pair();
        let mut other_digest = digest;
        other_digest[5] ^= 0x10;
        assert!(!verify(&other_digest, &signature, &public_key));
    }

    #[test]
    fn rejects_a_signature_made_with_another_key() {
        let (_, public_key, _, digest) = key_pair();
        let other_signature = unhex::<64>(OTHER_SIGNATURE);
        assert!(!verify(&digest, &other_signature, &public_key));
    }

    #[test]
    fn rejects_a_point_that_is_not_on_the_curve() {
        let (_, public_key, signature, digest) = key_pair();
        let mut off_curve = public_key;
        // Bump Y: the point leaves the curve with overwhelming probability.
        off_curve[32] = off_curve[32].wrapping_add(1);
        assert!(!point_on_curve(&off_curve));
        assert!(!verify(&digest, &signature, &off_curve));
        let mut off_curve = public_key;
        off_curve[0] = off_curve[0].wrapping_add(1);
        assert!(!point_on_curve(&off_curve));
        assert!(!verify(&digest, &signature, &off_curve));
    }

    #[test]
    fn rejects_out_of_range_scalars() {
        let (_, pubkey, signature, digest) = key_pair();
        let mut zero_r = signature;
        zero_r[..32].fill(0);
        assert!(!verify(&digest, &zero_r, &pubkey));
        let mut zero_s = signature;
        zero_s[32..].fill(0);
        assert!(!verify(&digest, &zero_s, &pubkey));
        let mut order_r = signature;
        order_r[..32].copy_from_slice(&to_le_bytes(&N));
        assert!(!verify(&digest, &order_r, &pubkey));
        let mut all_ones = signature;
        all_ones.fill(0xff);
        assert!(!verify(&digest, &all_ones, &pubkey));
        assert!(sign(&digest, &[0u8; 32]).is_err());
        assert!(sign(&digest, &to_le_bytes(&N)).is_err());
        assert!(public_key(&[0u8; 32]).is_err());
    }

    #[test]
    fn hmac_matches_a_known_vector() {
        // RFC 4231 test case 1.
        let mac = hmac_sha256(&[0x0b; 20], b"Hi There");
        assert_eq!(
            mac,
            unhex::<32>("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
        );
    }

    #[test]
    fn byte_conversions_round_trip() {
        let value = unhex::<32>("00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff");
        let limbs = from_le_bytes(&value);
        assert_eq!(to_le_bytes(&limbs), value);
        let big_endian = to_be_bytes(&limbs);
        assert_eq!(from_be_bytes(&big_endian), limbs);
    }
}
