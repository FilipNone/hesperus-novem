// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Guesses the instruction set of a plaintext blob by counting prologue,
//! epilogue and nop encodings, then comparing the count with what random
//! bytes would produce. Only meaningful on decrypted code.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Isa {
    Arm32,
    Thumb,
    AArch64,
    RiscV,
}

impl fmt::Display for Isa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Arm32 => "ARM (A32)",
            Self::Thumb => "Thumb/Thumb-2 (T32)",
            Self::AArch64 => "AArch64 (A64)",
            Self::RiscV => "RISC-V",
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Pattern {
    isa: Isa,
    width: usize,
    align: usize,
    mask: u32,
    value: u32,
}

const fn p(isa: Isa, width: usize, align: usize, mask: u32, value: u32) -> Pattern {
    Pattern {
        isa,
        width,
        align,
        mask,
        value,
    }
}

const PATTERNS: &[Pattern] = &[
    p(Isa::AArch64, 4, 4, 0xFFFF_FFFF, 0xD65F_03C0), // ret
    p(Isa::AArch64, 4, 4, 0xFFC0_7FFF, 0xA980_7BFD), // stp x29, x30, [sp, #-n]!
    p(Isa::AArch64, 4, 4, 0xFFFF_FFFF, 0x9100_03FD), // mov x29, sp
    p(Isa::AArch64, 4, 4, 0xFFFF_FFFF, 0xD503_201F), // nop
    p(Isa::Arm32, 4, 4, 0xFFFF_FFFF, 0xE12F_FF1E),   // bx lr
    p(Isa::Arm32, 4, 4, 0xFFFF_4000, 0xE92D_4000),   // push {.., lr}
    p(Isa::Arm32, 4, 4, 0xFFFF_8000, 0xE8BD_8000),   // pop {.., pc}
    p(Isa::Arm32, 4, 4, 0xFFFF_FFFF, 0xE1A0_0000),   // nop (mov r0, r0)
    p(Isa::Thumb, 2, 2, 0xFFFF, 0x4770),             // bx lr
    p(Isa::Thumb, 2, 2, 0xFF00, 0xB500),             // push {.., lr}
    p(Isa::Thumb, 2, 2, 0xFF00, 0xBD00),             // pop {.., pc}
    p(Isa::Thumb, 2, 2, 0xFFFF, 0xBF00),             // nop
    p(Isa::Thumb, 4, 2, 0xC000_FFFF, 0x4000_E92D),   // push.w {.., lr}
    p(Isa::Thumb, 4, 2, 0xC000_FFFF, 0x8000_E8BD),   // pop.w {.., pc}
    p(Isa::RiscV, 4, 4, 0xFFFF_FFFF, 0x0000_8067),   // ret
    p(Isa::RiscV, 2, 2, 0xFFFF, 0x8082),             // c.ret
];

const MIN_HITS: u64 = 16;
const MIN_ENRICHMENT: f64 = 8.0;

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Score {
    pub isa: Isa,
    pub hits: u64,
    /// Hits expected from uniformly random bytes of the same length.
    pub expected: f64,
    pub enrichment: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Probe {
    pub scores: Vec<Score>,
    pub best: Option<Isa>,
}

pub fn probe(data: &[u8]) -> Probe {
    let isas = [Isa::Arm32, Isa::Thumb, Isa::AArch64, Isa::RiscV];
    let mut scores: Vec<Score> = isas
        .iter()
        .map(|&isa| {
            let (hits, expected) = PATTERNS
                .iter()
                .filter(|pat| pat.isa == isa)
                .map(|pat| count(data, pat))
                .fold((0, 0.0), |(h, e), (h2, e2)| (h + h2, e + e2));
            Score {
                isa,
                hits,
                expected,
                enrichment: hits as f64 / expected.max(1e-3),
            }
        })
        .collect();
    scores.sort_by(|a, b| b.enrichment.total_cmp(&a.enrichment));
    let best = scores
        .first()
        .filter(|s| s.hits >= MIN_HITS && s.enrichment >= MIN_ENRICHMENT)
        .map(|s| s.isa);
    Probe { scores, best }
}

fn count(data: &[u8], pat: &Pattern) -> (u64, f64) {
    if data.len() < pat.width {
        return (0, 0.0);
    }
    let positions = (data.len() - pat.width) / pat.align + 1;
    let hits = (0..positions)
        .map(|i| i * pat.align)
        .filter(|&at| {
            let word = match pat.width {
                2 => u32::from(u16::from_le_bytes([data[at], data[at + 1]])),
                _ => u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]),
            };
            word & pat.mask == pat.value
        })
        .count() as u64;
    let expected = positions as f64 / 2f64.powi(pat.mask.count_ones() as i32);
    (hits, expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::pseudo_random;

    fn words(funcs: usize, prologue: &[u32], epilogue: &[u32], seed: u64) -> Vec<u8> {
        let filler = pseudo_random(funcs * 24, seed);
        let mut out = Vec::new();
        for body in filler.chunks(24) {
            prologue.iter().for_each(|w| out.extend(w.to_le_bytes()));
            out.extend(body);
            epilogue.iter().for_each(|w| out.extend(w.to_le_bytes()));
        }
        out
    }

    fn halfwords(funcs: usize, prologue: &[u16], epilogue: &[u16], seed: u64) -> Vec<u8> {
        let filler = pseudo_random(funcs * 12, seed);
        let mut out = Vec::new();
        for body in filler.chunks(12) {
            prologue.iter().for_each(|h| out.extend(h.to_le_bytes()));
            out.extend(body);
            epilogue.iter().for_each(|h| out.extend(h.to_le_bytes()));
        }
        out
    }

    #[test]
    fn recognises_arm32() {
        let code = words(200, &[0xE92D_4010], &[0xE8BD_8010, 0xE12F_FF1E], 3);
        assert_eq!(probe(&code).best, Some(Isa::Arm32));
    }

    #[test]
    fn recognises_aarch64() {
        let code = words(200, &[0xA9BF_7BFD, 0x9100_03FD], &[0xD65F_03C0], 4);
        assert_eq!(probe(&code).best, Some(Isa::AArch64));
    }

    #[test]
    fn recognises_thumb() {
        let code = halfwords(200, &[0xB510], &[0xBD10, 0x4770], 5);
        assert_eq!(probe(&code).best, Some(Isa::Thumb));
    }

    #[test]
    fn recognises_riscv() {
        let code = words(200, &[0xFF01_0113], &[0x0000_8067], 6);
        assert_eq!(probe(&code).best, Some(Isa::RiscV));
    }

    #[test]
    fn random_data_is_inconclusive() {
        assert_eq!(probe(&pseudo_random(1 << 18, 7)).best, None);
        assert_eq!(probe(&[]).best, None);
        assert_eq!(probe(&[0; 4096]).best, None);
    }
}
