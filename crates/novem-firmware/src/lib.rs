// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

pub mod aes;
pub mod entropy;
pub mod isa;
pub mod lz4;
pub mod p256;
pub mod package;
pub mod plf;
pub mod upd;
pub mod update;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Format {
    Upd,
    Plf,
    Unknown,
}

pub fn detect(data: &[u8]) -> Format {
    if data.starts_with(upd::MAGIC) {
        Format::Upd
    } else if data.starts_with(plf::SOF_MARKER) {
        Format::Plf
    } else {
        Format::Unknown
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("file is too short ({len} bytes, need at least {need})")]
    TooShort { len: usize, need: usize },
    #[error("bad magic: expected {expected}")]
    BadMagic { expected: &'static str },
    #[error("no partition named '{0}'")]
    NoSuchPartition(String),
    #[error("partition '{name}' points outside the file")]
    PartitionOutOfBounds { name: String },
    #[error("the table has no container entry, so the payload offsets are unknown")]
    NoContainerGeometry,
    #[error("bad AES round count {rounds}, expected 1 to 10")]
    BadRoundCount { rounds: usize },
    #[error("ciphertext of {len} bytes is not a multiple of the 16-byte block")]
    BadBlockLength { len: usize },
    #[error("private key is not a scalar of P-256")]
    BadPrivateKey,
    #[error("outer CRC-32 mismatch: header says {expected:#010x}, image is {actual:#010x}")]
    BadCrc { expected: u32, actual: u32 },
    #[error("signature check requested without a public key")]
    NoPublicKey,
    #[error("the signature over the partition table does not verify")]
    BadSignature,
    #[error("SHA-256 of partition '{name}' does not match the table")]
    DigestMismatch { name: String },
    #[error(
        "partition '{name}' wants {size:#x} bytes at {dest_addr:#x}, flash image is {flash_len:#x} bytes"
    )]
    DestinationOutOfBounds {
        name: String,
        dest_addr: u32,
        size: u32,
        flash_len: usize,
    },
    #[error("LZ4 data is corrupt: {0}")]
    Lz4(String),
    #[error("the archive can't be unpacked: {0}")]
    Archive(String),
    #[error("read failed: {0}")]
    Read(String),
}

pub(crate) fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Lowercase hex of the SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest
        .as_slice()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn ascii_until_nul(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '.'
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod testutil {
    pub fn pseudo_random(len: usize, mut seed: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 24) as u8
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_formats_by_magic() {
        assert_eq!(detect(b"UPD\0rest"), Format::Upd);
        assert_eq!(detect(b"LENS-UPDATE-FILE-SOF:xx"), Format::Plf);
        assert_eq!(detect(b"\x7fELF"), Format::Unknown);
        assert_eq!(detect(b""), Format::Unknown);
    }

    #[test]
    fn ascii_helper_stops_at_nul_and_masks_binary() {
        assert_eq!(ascii_until_nul(b"MC8259\0\0junk"), "MC8259");
        assert_eq!(ascii_until_nul(&[b'a', 0x01, b'b']), "a.b");
    }
}
