// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

/// Shannon entropy in bits per byte, 0.0 to 8.0.
pub fn shannon(data: &[u8]) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut counts = [0u64; 256];
    for &b in data {
        counts[b as usize] += 1;
    }
    let len = data.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / len;
            -p * p.log2()
        })
        .sum()
}

pub fn windows(data: &[u8], window: usize) -> Vec<f64> {
    data.chunks(window.max(1)).map(shannon).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Class {
    /// Every byte is the same value (erased flash, zero fill).
    Fill,
    /// Tables, text, sparse data.
    Structured,
    /// Typical machine code range.
    CodeLike,
    /// Compressed data.
    Dense,
    /// Indistinguishable from random: encrypted, or compressed hard.
    Random,
}

impl Class {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Structured => "structured",
            Self::CodeLike => "code-like",
            Self::Dense => "dense",
            Self::Random => "random/encrypted",
        }
    }
}

pub fn classify(data: &[u8]) -> Class {
    let first = data.first().copied();
    if data.iter().all(|&b| Some(b) == first) {
        return Class::Fill;
    }
    match shannon(data) {
        e if e < 4.5 => Class::Structured,
        e if e < 7.2 => Class::CodeLike,
        e if e < 7.95 => Class::Dense,
        _ => Class::Random,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::pseudo_random;

    #[test]
    fn entropy_bounds() {
        assert_eq!(shannon(&[]), 0.0);
        assert_eq!(shannon(&[7; 100]), 0.0);
        let all: Vec<u8> = (0..=255).collect();
        assert!((shannon(&all) - 8.0).abs() < 1e-9);
    }

    #[test]
    fn classification() {
        assert_eq!(classify(&[0xFF; 64]), Class::Fill);
        assert_eq!(classify(b"aaaaaaaabbbbbbbbccccdd"), Class::Structured);
        assert_eq!(
            classify(&pseudo_random(1 << 16, 0x9E37_79B9)),
            Class::Random
        );
    }

    #[test]
    fn windows_split_input() {
        let mut data = vec![0u8; 256];
        data.extend(0..=255u8);
        let w = windows(&data, 256);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0], 0.0);
        assert!(w[1] > 7.99);
    }
}
