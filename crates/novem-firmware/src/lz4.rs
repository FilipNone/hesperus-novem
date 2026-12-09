// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! LZ4 block decompression, and the `compress_pr` partition that wraps one.
//!
//! `compress_pr` starts with a 0x800-byte header: the decompressed size at
//! +0x0, the compressed size at +0x4, zero padding, and the raw LZ4 block from
//! +0x800. The camera unpacks it into DRAM as the main application.

use crate::Error;

/// Where the LZ4 block starts inside `compress_pr`.
pub const COMPRESSED_PROGRAM_DATA: usize = 0x800;

/// Decompresses one raw LZ4 block (no frame header) of known output size.
pub fn decompress_block(input: &[u8], output_len: usize) -> Result<Vec<u8>, Error> {
    let corrupt = |what: &str| Error::Lz4(what.to_owned());
    let mut out: Vec<u8> = Vec::with_capacity(output_len);
    let mut pos = 0usize;
    let read_length = |pos: &mut usize, mut len: usize| -> Result<usize, Error> {
        if len == 15 {
            loop {
                let byte = *input
                    .get(*pos)
                    .ok_or_else(|| corrupt("length runs past the end"))?;
                *pos += 1;
                len += usize::from(byte);
                if byte != 255 {
                    break;
                }
            }
        }
        Ok(len)
    };
    while pos < input.len() {
        let token = input[pos];
        pos += 1;
        let literals = read_length(&mut pos, usize::from(token >> 4))?;
        let end = pos
            .checked_add(literals)
            .filter(|end| *end <= input.len())
            .ok_or_else(|| corrupt("literals run past the end"))?;
        out.extend_from_slice(&input[pos..end]);
        pos = end;
        if pos == input.len() || out.len() >= output_len {
            break;
        }
        let offset_bytes = input
            .get(pos..pos + 2)
            .ok_or_else(|| corrupt("match offset runs past the end"))?;
        let offset = usize::from(u16::from_le_bytes([offset_bytes[0], offset_bytes[1]]));
        pos += 2;
        if offset == 0 || offset > out.len() {
            return Err(corrupt("match offset outside the output"));
        }
        let length = read_length(&mut pos, usize::from(token & 0xF))? + 4;
        let start = out.len() - offset;
        for index in 0..length {
            let byte = out[start + index];
            out.push(byte);
        }
    }
    if out.len() != output_len {
        return Err(corrupt("decompressed size differs from the header"));
    }
    Ok(out)
}

/// Unpacks a `compress_pr` partition into the program image it carries.
pub fn decompress_program(partition: &[u8]) -> Result<Vec<u8>, Error> {
    let header = partition
        .get(..8)
        .ok_or_else(|| Error::Lz4("partition shorter than its header".to_owned()))?;
    let output_len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let input_len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let input = partition
        .get(COMPRESSED_PROGRAM_DATA..COMPRESSED_PROGRAM_DATA + input_len)
        .ok_or_else(|| Error::Lz4("compressed size runs past the partition".to_owned()))?;
    decompress_block(input, output_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_and_an_overlapping_match() {
        // "abc" then a match of 9 bytes at offset 3, then the final literals
        // "xyz" that every LZ4 block ends with.
        let block = [0x35, b'a', b'b', b'c', 3, 0, 0x30, b'x', b'y', b'z'];
        let out = decompress_block(&block, 15).unwrap();
        assert_eq!(out, b"abcabcabcabcxyz");
    }

    #[test]
    fn long_lengths_use_extra_bytes() {
        // 15 + 5 = 20 literal bytes.
        let mut block = vec![0xF0, 5];
        block.extend_from_slice(&[7u8; 20]);
        assert_eq!(decompress_block(&block, 20).unwrap(), vec![7u8; 20]);
    }

    #[test]
    fn a_bad_offset_is_an_error() {
        let block = [0x10, b'a', 9, 0, 0x00];
        assert!(decompress_block(&block, 10).is_err());
    }

    #[test]
    fn program_header_gives_the_sizes() {
        let block = [0x35, b'a', b'b', b'c', 3, 0, 0x30, b'x', b'y', b'z'];
        let mut partition = vec![0u8; COMPRESSED_PROGRAM_DATA];
        partition[0..4].copy_from_slice(&15u32.to_le_bytes());
        partition[4..8].copy_from_slice(&(block.len() as u32).to_le_bytes());
        partition.extend_from_slice(&block);
        partition.resize(partition.len() + 64, 0xFF);
        assert_eq!(decompress_program(&partition).unwrap(), b"abcabcabcabcxyz");
    }

    /// Unpacks a real `compress_pr` when `NOVEM_COMPRESS_PR` names one, and
    /// compares it with `NOVEM_PROGRAM` if that is set too.
    #[test]
    fn real_program() {
        let Ok(path) = std::env::var("NOVEM_COMPRESS_PR") else {
            return;
        };
        let partition = std::fs::read(path).unwrap();
        let program = decompress_program(&partition).unwrap();
        if let Ok(expected) = std::env::var("NOVEM_PROGRAM") {
            assert!(std::fs::read(expected).unwrap() == program);
        }
    }
}
