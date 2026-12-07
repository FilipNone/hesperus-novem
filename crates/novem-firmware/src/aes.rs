// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! AES-128 with a configurable round count.
//!
//! The LUMIX updater encrypts type 3 payloads with AES-128-CBC using a
//! five-round key schedule and the 16-byte slot of the partition entry as the
//! IV. Everything else about the cipher is FIPS-197, so the round count is the
//! only thing that varies here: the key schedule stops after `rounds + 1`
//! round keys and the round loop stops after `rounds` rounds.
//!
//! Source: the decryption of the shipped DC-S9 v2.1 image, see docs/firmware.md.

use crate::Error;

pub const BLOCK_LEN: usize = 16;
pub const KEY_LEN: usize = 16;
pub const MIN_ROUNDS: usize = 1;
pub const MAX_ROUNDS: usize = 10;

const RCON: [u8; 11] = [
    0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36,
];

const fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0u8;
    let mut bit = 0;
    while bit < 8 {
        if b & 1 != 0 {
            product ^= a;
        }
        let high = a & 0x80;
        a <<= 1;
        if high != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
        bit += 1;
    }
    product
}

const fn build_sbox() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut inverse = 0u8;
        let mut candidate = 1usize;
        while candidate < 256 {
            if gf_mul(i as u8, candidate as u8) == 1 {
                inverse = candidate as u8;
                break;
            }
            candidate += 1;
        }
        table[i] = inverse
            ^ inverse.rotate_left(1)
            ^ inverse.rotate_left(2)
            ^ inverse.rotate_left(3)
            ^ inverse.rotate_left(4)
            ^ 0x63;
        i += 1;
    }
    table
}

const fn build_inverse_sbox() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        table[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    table
}

const SBOX: [u8; 256] = build_sbox();
const INVERSE_SBOX: [u8; 256] = build_inverse_sbox();

fn sub_bytes(state: &mut [u8; BLOCK_LEN]) {
    for byte in state.iter_mut() {
        *byte = SBOX[*byte as usize];
    }
}

fn inverse_sub_bytes(state: &mut [u8; BLOCK_LEN]) {
    for byte in state.iter_mut() {
        *byte = INVERSE_SBOX[*byte as usize];
    }
}

fn shift_rows(state: &mut [u8; BLOCK_LEN]) {
    let original = *state;
    for row in 1..4 {
        for column in 0..4 {
            state[row + 4 * column] = original[row + 4 * ((column + row) % 4)];
        }
    }
}

fn inverse_shift_rows(state: &mut [u8; BLOCK_LEN]) {
    let original = *state;
    for row in 1..4 {
        for column in 0..4 {
            state[row + 4 * column] = original[row + 4 * ((column + 4 - row) % 4)];
        }
    }
}

fn mix_columns(state: &mut [u8; BLOCK_LEN]) {
    for column in 0..4 {
        let base = 4 * column;
        let a = [
            state[base],
            state[base + 1],
            state[base + 2],
            state[base + 3],
        ];
        state[base] = gf_mul(a[0], 2) ^ gf_mul(a[1], 3) ^ a[2] ^ a[3];
        state[base + 1] = a[0] ^ gf_mul(a[1], 2) ^ gf_mul(a[2], 3) ^ a[3];
        state[base + 2] = a[0] ^ a[1] ^ gf_mul(a[2], 2) ^ gf_mul(a[3], 3);
        state[base + 3] = gf_mul(a[0], 3) ^ a[1] ^ a[2] ^ gf_mul(a[3], 2);
    }
}

fn inverse_mix_columns(state: &mut [u8; BLOCK_LEN]) {
    for column in 0..4 {
        let base = 4 * column;
        let a = [
            state[base],
            state[base + 1],
            state[base + 2],
            state[base + 3],
        ];
        state[base] = gf_mul(a[0], 14) ^ gf_mul(a[1], 11) ^ gf_mul(a[2], 13) ^ gf_mul(a[3], 9);
        state[base + 1] = gf_mul(a[0], 9) ^ gf_mul(a[1], 14) ^ gf_mul(a[2], 11) ^ gf_mul(a[3], 13);
        state[base + 2] = gf_mul(a[0], 13) ^ gf_mul(a[1], 9) ^ gf_mul(a[2], 14) ^ gf_mul(a[3], 11);
        state[base + 3] = gf_mul(a[0], 11) ^ gf_mul(a[1], 13) ^ gf_mul(a[2], 9) ^ gf_mul(a[3], 14);
    }
}

fn add_round_key(state: &mut [u8; BLOCK_LEN], round_key: &[u8; BLOCK_LEN]) {
    for (byte, key_byte) in state.iter_mut().zip(round_key) {
        *byte ^= key_byte;
    }
}

/// AES-128 with a truncated key schedule.
#[derive(Debug, Clone)]
pub struct Aes128 {
    round_keys: [[u8; BLOCK_LEN]; MAX_ROUNDS + 1],
    rounds: usize,
}

impl Aes128 {
    /// Builds the cipher. `rounds` must be in `MIN_ROUNDS..=MAX_ROUNDS`.
    pub fn new(key: &[u8; KEY_LEN], rounds: usize) -> Result<Self, Error> {
        if !(MIN_ROUNDS..=MAX_ROUNDS).contains(&rounds) {
            return Err(Error::BadRoundCount { rounds });
        }
        let mut words = [[0u8; 4]; 4 * (MAX_ROUNDS + 1)];
        for (i, word) in words.iter_mut().take(4).enumerate() {
            word.copy_from_slice(&key[4 * i..4 * i + 4]);
        }
        for i in 4..4 * (rounds + 1) {
            let mut temp = words[i - 1];
            if i % 4 == 0 {
                temp = [
                    SBOX[temp[1] as usize] ^ RCON[i / 4],
                    SBOX[temp[2] as usize],
                    SBOX[temp[3] as usize],
                    SBOX[temp[0] as usize],
                ];
            }
            for j in 0..4 {
                words[i][j] = words[i - 4][j] ^ temp[j];
            }
        }
        let mut round_keys = [[0u8; BLOCK_LEN]; MAX_ROUNDS + 1];
        for (round, round_key) in round_keys.iter_mut().enumerate().take(rounds + 1) {
            for column in 0..4 {
                round_key[4 * column..4 * column + 4].copy_from_slice(&words[4 * round + column]);
            }
        }
        Ok(Self { round_keys, rounds })
    }

    pub fn rounds(&self) -> usize {
        self.rounds
    }

    pub fn encrypt_block(&self, block: &mut [u8; BLOCK_LEN]) {
        add_round_key(block, &self.round_keys[0]);
        for round_key in self.round_keys.iter().take(self.rounds).skip(1) {
            sub_bytes(block);
            shift_rows(block);
            mix_columns(block);
            add_round_key(block, round_key);
        }
        sub_bytes(block);
        shift_rows(block);
        add_round_key(block, &self.round_keys[self.rounds]);
    }

    pub fn decrypt_block(&self, block: &mut [u8; BLOCK_LEN]) {
        add_round_key(block, &self.round_keys[self.rounds]);
        for round_key in self.round_keys[1..self.rounds].iter().rev() {
            inverse_shift_rows(block);
            inverse_sub_bytes(block);
            add_round_key(block, round_key);
            inverse_mix_columns(block);
        }
        inverse_shift_rows(block);
        inverse_sub_bytes(block);
        add_round_key(block, &self.round_keys[0]);
    }
}

fn check_length(len: usize) -> Result<(), Error> {
    if !len.is_multiple_of(BLOCK_LEN) {
        return Err(Error::BadBlockLength { len });
    }
    Ok(())
}

/// CBC decryption that hands every plaintext block to `visit` as it goes, so
/// callers can hash or write a payload without holding a second copy of it.
pub fn cbc_decrypt_with<F>(
    cipher: &Aes128,
    iv: &[u8; BLOCK_LEN],
    ciphertext: &[u8],
    mut visit: F,
) -> Result<(), Error>
where
    F: FnMut(&[u8; BLOCK_LEN]),
{
    check_length(ciphertext.len())?;
    let mut previous = *iv;
    let (blocks, _) = ciphertext.as_chunks::<BLOCK_LEN>();
    for chunk in blocks {
        let ciphertext_block = *chunk;
        let mut block = ciphertext_block;
        cipher.decrypt_block(&mut block);
        for (byte, prev) in block.iter_mut().zip(previous) {
            *byte ^= prev;
        }
        visit(&block);
        previous = ciphertext_block;
    }
    Ok(())
}

pub fn cbc_decrypt(
    key: &[u8; KEY_LEN],
    rounds: usize,
    iv: &[u8; BLOCK_LEN],
    ciphertext: &[u8],
) -> Result<Vec<u8>, Error> {
    let cipher = Aes128::new(key, rounds)?;
    let mut plaintext = Vec::with_capacity(ciphertext.len());
    cbc_decrypt_with(&cipher, iv, ciphertext, |block| {
        plaintext.extend_from_slice(block)
    })?;
    Ok(plaintext)
}

pub fn cbc_encrypt(
    key: &[u8; KEY_LEN],
    rounds: usize,
    iv: &[u8; BLOCK_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, Error> {
    check_length(plaintext.len())?;
    let cipher = Aes128::new(key, rounds)?;
    let mut previous = *iv;
    let mut ciphertext = Vec::with_capacity(plaintext.len());
    let (blocks, _) = plaintext.as_chunks::<BLOCK_LEN>();
    for chunk in blocks {
        let mut block = *chunk;
        for (byte, prev) in block.iter_mut().zip(previous) {
            *byte ^= prev;
        }
        cipher.encrypt_block(&mut block);
        ciphertext.extend_from_slice(&block);
        previous = block;
    }
    Ok(ciphertext)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::pseudo_random;

    const FIPS_KEY: [u8; 16] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f,
    ];
    const FIPS_PLAINTEXT: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];

    fn unhex<const N: usize>(text: &str) -> [u8; N] {
        let mut out = [0u8; N];
        hex::decode_to_slice(text, &mut out).unwrap();
        out
    }

    #[test]
    fn matches_the_fips_197_vector() {
        let cipher = Aes128::new(&FIPS_KEY, 10).unwrap();
        let mut block = FIPS_PLAINTEXT;
        cipher.encrypt_block(&mut block);
        assert_eq!(
            block,
            unhex::<16>("69c4e0d86a7b0430d8cdb78070b4c55a"),
            "10-round encryption"
        );
        cipher.decrypt_block(&mut block);
        assert_eq!(block, FIPS_PLAINTEXT, "10-round decryption");
    }

    #[test]
    fn matches_independent_vectors_at_every_round_count() {
        let key = unhex::<16>("0f1e2d3c4b5a69788796a5b4c3d2e1f0");
        let expected = [
            "cd90d76486cabe1c015c1ba8c28efa58",
            "45f63ff54c7475b6030d3bb7ee8c17c7",
            "8883f6623ea22d5cf76dac3f6d49f24f",
            "40dc12862a73069c06c030e7f75104a8",
            "1692abd105cb044b51bc0867e872cddd",
            "a7cec5655e56fd8bcbd0a0cd657256ed",
            "b09311dc10f127941bd100a4dbc77096",
            "926ad3d58b3e4160c4c3e7a59ffb7bb3",
            "d96aa6b2d50444eef0744e0d42905183",
            "56c284f38f56f11144269af60e62f7b3",
        ];
        for (index, want) in expected.iter().enumerate() {
            let rounds = index + 1;
            let cipher = Aes128::new(&key, rounds).unwrap();
            assert_eq!(cipher.rounds(), rounds);
            let mut block = FIPS_PLAINTEXT;
            cipher.encrypt_block(&mut block);
            assert_eq!(block, unhex::<16>(want), "{rounds} rounds");
            cipher.decrypt_block(&mut block);
            assert_eq!(block, FIPS_PLAINTEXT, "{rounds} rounds round-trip");
        }
    }

    #[test]
    fn round_trips_random_blocks_at_every_round_count() {
        let key = unhex::<16>("1f0e1d0c0b0a09080706050403020100");
        let plaintext = pseudo_random(64, 7);
        for rounds in MIN_ROUNDS..=MAX_ROUNDS {
            let cipher = Aes128::new(&key, rounds).unwrap();
            let mut block = [0u8; BLOCK_LEN];
            block.copy_from_slice(&plaintext[16..32]);
            let original = block;
            cipher.encrypt_block(&mut block);
            assert_ne!(block, original, "{rounds} rounds must change the block");
            cipher.decrypt_block(&mut block);
            assert_eq!(block, original, "{rounds} rounds");
        }
    }

    #[test]
    fn cbc_decrypt_matches_an_independent_vector() {
        let key = unhex::<16>("0f1e2d3c4b5a69788796a5b4c3d2e1f0");
        let iv = unhex::<16>("000102030405060708090a0b0c0d0e0f");
        let ciphertext =
            hex::decode("56deb9ab554beb45b229e21ac8bbb3eb6aea4ce83807f71768fc9aba27020dc9d85ee2c0d296123757f33651583519841beb59b4f77eb8391e7d4ded2fbfc15c")
                .unwrap();
        let plaintext = cbc_decrypt(&key, 5, &iv, &ciphertext).unwrap();
        assert_eq!(plaintext, (0..64).collect::<Vec<u8>>());
    }

    #[test]
    fn cbc_round_trips_and_chains_blocks() {
        let key = unhex::<16>("a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5");
        let iv = unhex::<16>("00112233445566778899aabbccddeeff");
        let plaintext = pseudo_random(16 * 9, 3);
        for rounds in MIN_ROUNDS..=MAX_ROUNDS {
            let ciphertext = cbc_encrypt(&key, rounds, &iv, &plaintext).unwrap();
            assert_eq!(
                cbc_decrypt(&key, rounds, &iv, &ciphertext).unwrap(),
                plaintext
            );
        }
        // Two identical plaintext blocks encrypt differently under CBC.
        let repeated = [0u8; 32];
        let ciphertext = cbc_encrypt(&key, 5, &iv, &repeated).unwrap();
        assert_ne!(ciphertext[..16], ciphertext[16..]);
    }

    #[test]
    fn rejects_bad_parameters() {
        let key = [0u8; KEY_LEN];
        assert!(matches!(
            Aes128::new(&key, 0),
            Err(Error::BadRoundCount { rounds: 0 })
        ));
        assert!(matches!(
            Aes128::new(&key, 11),
            Err(Error::BadRoundCount { rounds: 11 })
        ));
        let iv = [0u8; BLOCK_LEN];
        assert!(matches!(
            cbc_decrypt(&key, 5, &iv, &[0u8; 17]),
            Err(Error::BadBlockLength { len: 17 })
        ));
        assert!(matches!(
            cbc_encrypt(&key, 5, &iv, &[0u8; 15]),
            Err(Error::BadBlockLength { len: 15 })
        ));
    }

    #[test]
    fn tables_are_consistent() {
        for (i, byte) in SBOX.iter().enumerate() {
            assert_eq!(INVERSE_SBOX[*byte as usize] as usize, i);
        }
        assert_eq!(SBOX[0x00], 0x63);
        assert_eq!(SBOX[0x01], 0x7c);
        assert_eq!(SBOX[0xff], 0x16);
    }
}
