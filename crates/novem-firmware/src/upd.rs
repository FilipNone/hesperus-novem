// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Panasonic `UPD` body firmware container.
//!
//! The layout is the one verified against the shipped DC-S9 v2.1 image; see
//! docs/firmware.md for the evidence and the fields that are still unknown.
//!
//! ```text
//! 0x000  outer header, 0x200 bytes, CRC-32 of the inner image at 0x40
//! 0x200  inner image
//!        +0x00  vendor name
//!        +0x20  64-byte ECDSA signature
//!        +0xA0  copy of the outer header, 0x40 bytes
//!        +0xE0  partition table, 92-byte entries, all-zero entry terminates
//!        payload: the slots concatenated in table order
//! ```

use std::fmt;
use std::ops::Range;

use sha2::{Digest, Sha256};

use crate::{Error, ascii_until_nul, read_u32_le};

pub const MAGIC: &[u8] = b"UPD\0";
pub const HEADER_LEN: usize = 0x200;
pub const VENDOR_MARKER: &[u8] = b"panasonic";
pub const VENDOR_MARKER_OFFSET: usize = 0x200;
pub const VENDOR_NAME_LEN: usize = 0x20;
pub const SIGNATURE_OFFSET: usize = 0x220;
pub const SIGNATURE_LEN: usize = 64;
pub const SECOND_RECORD_OFFSET: usize = 0x2A0;
pub const SECOND_RECORD_LEN: usize = 0x40;
pub const TABLE_OFFSET: usize = 0x2E0;
pub const ENTRY_LEN: usize = 92;
pub const MAX_ENTRIES: usize = 512;
/// Entry that carries the container geometry instead of a payload.
pub const CONTAINER_ENTRY_NAME: &str = "boot";

const BLOCK_SIZE: usize = 0x04;
const INNER_OFFSET: usize = 0x38;
const MODEL_ID: Range<usize> = 0x0C..0x1C;
const BUILD_STAMP: usize = 0x24;
const IMAGE_DATA_SIZE: usize = 0x3C;
const CHECKSUM: usize = 0x40;

const E_GEOMETRY: usize = 0x00;
const E_NAME: Range<usize> = 0x0C..0x1C;
const E_SIZE: usize = 0x1C;
const E_DEST_ADDR: usize = 0x20;
const E_TYPE: usize = 0x24;
const E_DIGEST: Range<usize> = 0x28..0x48;
const E_IV: Range<usize> = 0x48..0x58;
const E_TRAILER: Range<usize> = 0x58..0x5C;

/// Entry type for a slot stored as it is.
pub const TYPE_VERBATIM: u32 = 2;
/// Entry type for an AES-128-CBC encrypted slot.
pub const TYPE_ENCRYPTED: u32 = 3;
/// Earlier name for [`TYPE_VERBATIM`].
pub const FLAG_PLAIN: u32 = TYPE_VERBATIM;
/// Earlier name for [`TYPE_ENCRYPTED`].
pub const FLAG_ENCRYPTED: u32 = TYPE_ENCRYPTED;

/// Platform codes seen in the model ID field.
pub const KNOWN_MODELS: &[(&str, &str)] = &[
    ("MC8259", "DC-S9"),
    ("MC8223X", "DC-S5M2X"),
    ("MC8223", "DC-S5M2"),
    ("MC801", "DC-S5"),
    ("MC892", "DC-S1"),
    ("MC893", "DC-S1H"),
];

pub fn model_name(model_id: &str) -> Option<&'static str> {
    KNOWN_MODELS
        .iter()
        .find(|(id, _)| *id == model_id)
        .map(|(_, name)| *name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct BuildStamp {
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

impl BuildStamp {
    pub fn from_bcd(raw: u32) -> Option<Self> {
        let digit_pair = |shift: u32| {
            let b = (raw >> shift) as u8;
            let (hi, lo) = (b >> 4, b & 0x0F);
            (hi < 10 && lo < 10).then_some(hi * 10 + lo)
        };
        let stamp = Self {
            month: digit_pair(24)?,
            day: digit_pair(16)?,
            hour: digit_pair(8)?,
            minute: digit_pair(0)?,
        };
        let valid = (1..=12).contains(&stamp.month)
            && (1..=31).contains(&stamp.day)
            && stamp.hour < 24
            && stamp.minute < 60;
        valid.then_some(stamp)
    }
}

impl fmt::Display for BuildStamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02}/{:02} {:02}:{:02}",
            self.month, self.day, self.hour, self.minute
        )
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Header {
    pub block_size: u32,
    pub model_id: String,
    pub model_name: Option<&'static str>,
    pub build_stamp_raw: u32,
    pub build_stamp: Option<BuildStamp>,
    /// Offset of the inner image, always 0x200 in the shipped image.
    pub inner_offset: u32,
    /// Size of the inner image, which is what the CRC covers.
    pub image_data_size: u32,
    /// CRC-32 of `file[inner_offset : inner_offset + image_data_size]`.
    pub checksum: u32,
    pub vendor_name: String,
    pub has_vendor_marker: bool,
    pub signature_hex: Option<String>,
    pub second_record_ok: bool,
    #[serde(skip)]
    signature: [u8; SIGNATURE_LEN],
}

impl Header {
    pub fn signature(&self) -> &[u8; SIGNATURE_LEN] {
        &self.signature
    }
}

/// Where the payload starts, how long it is and how many entries the table
/// holds. Only the container entry carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Geometry {
    /// Payload offset counted from the start of the inner image.
    pub payload_offset: u32,
    pub payload_size: u32,
    pub entry_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Kind {
    Verbatim,
    Encrypted,
    Unknown(u32),
}

impl Kind {
    pub fn from_raw(raw: u32) -> Self {
        match raw {
            TYPE_VERBATIM => Kind::Verbatim,
            TYPE_ENCRYPTED => Kind::Encrypted,
            other => Kind::Unknown(other),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Kind::Verbatim => "verbatim".to_owned(),
            Kind::Encrypted => "encrypted".to_owned(),
            Kind::Unknown(raw) => format!("unknown({raw})"),
        }
    }
}

/// Earlier name for [`Kind`].
pub type Protection = Kind;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Partition {
    pub index: usize,
    pub name: String,
    pub size: u32,
    /// Where the updater writes this partition in the camera's flash.
    pub dest_addr: u32,
    pub kind: Kind,
    pub kind_raw: u32,
    /// SHA-256 of the plaintext.
    pub digest: [u8; 32],
    /// CBC initialisation vector, zero for verbatim partitions.
    pub iv: [u8; 16],
    /// The slot's bytes in the file: the slots follow each other in table
    /// order from the payload offset.
    pub file_range: Range<usize>,
    /// Set on the container entry only.
    pub geometry: Option<Geometry>,
}

impl Partition {
    pub fn protection(&self) -> Kind {
        self.kind
    }

    pub fn is_encrypted(&self) -> bool {
        self.kind == Kind::Encrypted
    }

    pub fn digest_hex(&self) -> String {
        hex::encode(self.digest)
    }

    pub fn iv_hex(&self) -> String {
        hex::encode(self.iv)
    }

    /// Bytes this partition occupies in flash.
    pub fn dest_range(&self) -> Range<usize> {
        let start = self.dest_addr as usize;
        start..start.saturating_add(self.size as usize)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum DigestResult {
    /// SHA-256 of the stored bytes matches the entry digest.
    Verified,
    Mismatch,
    /// The digest covers the plaintext, so it can only be checked after
    /// decryption.
    NeedsDecryption,
    /// The entry has no payload.
    Empty,
    OutOfBounds,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DigestCheck {
    pub partition: String,
    pub result: DigestResult,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Report {
    pub file_len: usize,
    pub size_matches_header: bool,
    pub crc32_of_payload: u32,
    pub crc32_matches_checksum: bool,
    pub layout_issues: Vec<String>,
    pub digests: Vec<DigestCheck>,
}

#[derive(Debug, Clone)]
pub struct Image<'a> {
    pub header: Header,
    pub partitions: Vec<Partition>,
    pub geometry: Option<Geometry>,
    data: &'a [u8],
}

impl<'a> Image<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, Error> {
        if !data.starts_with(MAGIC) {
            return Err(Error::BadMagic { expected: "UPD\\0" });
        }
        if data.len() < TABLE_OFFSET {
            return Err(Error::TooShort {
                len: data.len(),
                need: TABLE_OFFSET,
            });
        }
        let u32_at = |offset| read_u32_le(data, offset).unwrap_or(0);
        let model_id = ascii_until_nul(&data[MODEL_ID]);
        let build_stamp_raw = u32_at(BUILD_STAMP);
        let vendor_name = ascii_until_nul(
            data.get(VENDOR_MARKER_OFFSET..VENDOR_MARKER_OFFSET + VENDOR_NAME_LEN)
                .unwrap_or_default(),
        );
        let mut signature = [0u8; SIGNATURE_LEN];
        signature.copy_from_slice(
            data.get(SIGNATURE_OFFSET..SIGNATURE_OFFSET + SIGNATURE_LEN)
                .unwrap_or_default(),
        );
        let header = Header {
            block_size: u32_at(BLOCK_SIZE),
            model_name: model_name(&model_id),
            model_id,
            build_stamp_raw,
            build_stamp: BuildStamp::from_bcd(build_stamp_raw),
            inner_offset: u32_at(INNER_OFFSET),
            image_data_size: u32_at(IMAGE_DATA_SIZE),
            checksum: u32_at(CHECKSUM),
            has_vendor_marker: vendor_name == "panasonic",
            vendor_name,
            signature_hex: signature
                .iter()
                .any(|&b| b != 0)
                .then(|| hex::encode(signature)),
            second_record_ok: data
                .get(SECOND_RECORD_OFFSET..SECOND_RECORD_OFFSET + SECOND_RECORD_LEN)
                .is_some_and(|record| record.starts_with(MAGIC)),
            signature,
        };
        let entries = parse_table(data);
        let geometry = entries
            .iter()
            .find(|entry| entry.name == CONTAINER_ENTRY_NAME)
            .and_then(|entry| entry.geometry);
        let mut partitions = entries;
        if !partitions.is_empty() {
            let geometry = geometry.ok_or(Error::NoContainerGeometry)?;
            let mut cursor = header.inner_offset as usize + geometry.payload_offset as usize;
            for partition in &mut partitions {
                partition.file_range = cursor..cursor.saturating_add(partition.size as usize);
                cursor = cursor.saturating_add(partition.size as usize);
            }
        }
        Ok(Self {
            header,
            partitions,
            geometry,
            data,
        })
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn signature(&self) -> &[u8; SIGNATURE_LEN] {
        self.header.signature()
    }

    pub fn partition(&self, name: &str) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.name == name)
    }

    pub fn partition_bytes(&self, partition: &Partition) -> Result<&'a [u8], Error> {
        self.data
            .get(partition.file_range.clone())
            .ok_or_else(|| Error::PartitionOutOfBounds {
                name: partition.name.clone(),
            })
    }

    /// File offset of the first payload byte.
    pub fn payload_offset(&self) -> Option<usize> {
        self.geometry
            .map(|geometry| self.header.inner_offset as usize + geometry.payload_offset as usize)
    }

    /// CRC-32 of the inner image, the value the outer header stores at 0x40.
    pub fn inner_crc32(&self) -> u32 {
        let start = self.header.inner_offset as usize;
        let end = start.saturating_add(self.header.image_data_size as usize);
        crc32fast::hash(self.data.get(start..end).unwrap_or_default())
    }

    pub fn check(&self) -> Report {
        let inner_start = self.header.inner_offset as usize;
        let inner_end = inner_start.saturating_add(self.header.image_data_size as usize);
        let covered = self.data.get(inner_start..inner_end).unwrap_or_default();
        let crc = self.inner_crc32();
        Report {
            file_len: self.data.len(),
            size_matches_header: covered.len() == self.header.image_data_size as usize
                && inner_end == self.data.len(),
            crc32_of_payload: crc,
            crc32_matches_checksum: crc == self.header.checksum,
            layout_issues: self.layout_issues(),
            digests: self
                .partitions
                .iter()
                .map(|p| DigestCheck {
                    partition: p.name.clone(),
                    result: self.check_digest(p),
                })
                .collect(),
        }
    }

    fn check_digest(&self, partition: &Partition) -> DigestResult {
        if partition.size == 0 {
            return DigestResult::Empty;
        }
        if partition.is_encrypted() {
            return DigestResult::NeedsDecryption;
        }
        let Ok(bytes) = self.partition_bytes(partition) else {
            return DigestResult::OutOfBounds;
        };
        if Sha256::digest(bytes).as_slice() == partition.digest {
            DigestResult::Verified
        } else {
            DigestResult::Mismatch
        }
    }

    fn layout_issues(&self) -> Vec<String> {
        let mut issues = Vec::new();
        let inner_end = (self.header.inner_offset as usize)
            .saturating_add(self.header.image_data_size as usize);
        if inner_end != self.data.len() {
            issues.push(format!(
                "inner image ends at {:#x}, file is {:#x} bytes",
                inner_end,
                self.data.len()
            ));
        }
        if !self.header.has_vendor_marker {
            issues.push(format!(
                "vendor name at {VENDOR_MARKER_OFFSET:#x} is {:?}, expected \"panasonic\"",
                self.header.vendor_name
            ));
        }
        if !self.header.second_record_ok {
            issues.push(format!("no UPD header copy at {SECOND_RECORD_OFFSET:#x}"));
        }
        match self.geometry {
            None => issues.push("no container entry, payload offsets are unknown".to_owned()),
            Some(geometry) => {
                if geometry.entry_count as usize != self.partitions.len() {
                    issues.push(format!(
                        "container entry says {} entries, table holds {}",
                        geometry.entry_count,
                        self.partitions.len()
                    ));
                }
                let total: u64 = self.partitions.iter().map(|p| u64::from(p.size)).sum();
                if total != u64::from(geometry.payload_size) {
                    issues.push(format!(
                        "entry sizes add up to {total:#x}, payload size is {:#x}",
                        geometry.payload_size
                    ));
                }
                let payload_end = self
                    .payload_offset()
                    .unwrap_or(0)
                    .saturating_add(geometry.payload_size as usize);
                if payload_end != self.data.len() {
                    issues.push(format!(
                        "payload ends at {payload_end:#x}, file is {:#x} bytes",
                        self.data.len()
                    ));
                }
            }
        }
        for partition in &self.partitions {
            if partition.file_range.end > self.data.len() {
                issues.push(format!(
                    "{}: slot ends at {:#x}, past the end of the file ({:#x})",
                    partition.name,
                    partition.file_range.end,
                    self.data.len()
                ));
            }
            if partition.is_encrypted() && partition.size % 16 != 0 {
                issues.push(format!(
                    "{}: encrypted size {:#x} is not a multiple of 16",
                    partition.name, partition.size
                ));
            }
            if partition.kind == Kind::Verbatim && partition.iv != [0u8; 16] {
                issues.push(format!(
                    "{}: verbatim partition with a non-zero IV",
                    partition.name
                ));
            }
        }
        let mut spans: Vec<_> = self
            .partitions
            .iter()
            .filter(|p| p.size > 0)
            .map(|p| (p.dest_range(), p.name.as_str()))
            .collect();
        spans.sort_by_key(|(range, _)| (range.start, range.end));
        for pair in spans.windows(2) {
            let ((a, a_name), (b, b_name)) = (&pair[0], &pair[1]);
            if a.end > b.start {
                issues.push(format!(
                    "{a_name} and {b_name} overlap in flash by {:#x} bytes",
                    a.end - b.start
                ));
            }
        }
        issues
    }
}

fn parse_table(data: &[u8]) -> Vec<Partition> {
    let mut partitions = Vec::new();
    for index in 0..MAX_ENTRIES {
        let start = TABLE_OFFSET + index * ENTRY_LEN;
        let Some(entry) = data.get(start..start + ENTRY_LEN) else {
            break;
        };
        if entry.iter().all(|&b| b == 0) {
            break;
        }
        let u32_at = |offset| read_u32_le(entry, offset).unwrap_or(0);
        let name = ascii_until_nul(&entry[E_NAME]);
        let geometry = (name == CONTAINER_ENTRY_NAME).then(|| Geometry {
            payload_offset: u32_at(E_GEOMETRY),
            payload_size: u32_at(E_GEOMETRY + 4),
            entry_count: u32_at(E_GEOMETRY + 8),
        });
        let mut digest = [0u8; 32];
        digest.copy_from_slice(&entry[E_DIGEST]);
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&entry[E_IV]);
        let kind_raw = u32_at(E_TYPE);
        partitions.push(Partition {
            index,
            name,
            size: u32_at(E_SIZE),
            dest_addr: u32_at(E_DEST_ADDR),
            kind: Kind::from_raw(kind_raw),
            kind_raw,
            digest,
            iv,
            file_range: 0..0,
            geometry,
        });
    }
    partitions
}

/// Writes a synthetic image in the verified layout. Used by tests and for
/// exercising tools without vendor files.
#[derive(Debug, Clone, Default)]
pub struct Builder {
    model_id: String,
    build_stamp: u32,
    key: Option<[u8; 16]>,
    partitions: Vec<(String, u32, u32, Vec<u8>)>,
}

impl Builder {
    pub fn new(model_id: &str) -> Self {
        Self {
            model_id: model_id.to_owned(),
            ..Self::default()
        }
    }

    pub fn build_stamp(mut self, raw: u32) -> Self {
        self.build_stamp = raw;
        self
    }

    /// AES key for the encrypted partitions. Without one, encrypted entries
    /// store the bytes they are given, which is only useful for exercising
    /// the parser.
    pub fn key(mut self, key: [u8; 16]) -> Self {
        self.key = Some(key);
        self
    }

    /// Adds a partition whose flash address follows the previous one.
    pub fn partition(self, name: &str, kind: u32, bytes: Vec<u8>) -> Self {
        let dest_addr = self
            .partitions
            .last()
            .map_or(0, |(_, _, dest, bytes)| dest + bytes.len() as u32);
        self.partition_at(name, kind, dest_addr, bytes)
    }

    pub fn partition_at(mut self, name: &str, kind: u32, dest_addr: u32, bytes: Vec<u8>) -> Self {
        self.partitions
            .push((name.to_owned(), kind, dest_addr, bytes));
        self
    }

    pub fn build(&self) -> Vec<u8> {
        let entry_count = self.partitions.len() + 1;
        let table_end = TABLE_OFFSET + (entry_count + 1) * ENTRY_LEN;
        let payload_start = table_end.next_multiple_of(HEADER_LEN);
        let payload_size = self
            .partitions
            .iter()
            .map(|(_, _, _, b)| b.len())
            .sum::<usize>();
        let image_data_size = payload_start - HEADER_LEN + payload_size;
        let mut out = vec![0u8; HEADER_LEN + image_data_size];

        let put = |out: &mut Vec<u8>, at: usize, value: u32| {
            out[at..at + 4].copy_from_slice(&value.to_le_bytes());
        };
        out[..4].copy_from_slice(MAGIC);
        put(&mut out, BLOCK_SIZE, 512);
        put(&mut out, 0x08, 512);
        let id = self.model_id.as_bytes();
        let id_len = id.len().min(MODEL_ID.len());
        out[MODEL_ID.start..MODEL_ID.start + id_len].copy_from_slice(&id[..id_len]);
        put(&mut out, BUILD_STAMP, self.build_stamp);
        put(&mut out, INNER_OFFSET, HEADER_LEN as u32);
        put(&mut out, IMAGE_DATA_SIZE, image_data_size as u32);
        out[VENDOR_MARKER_OFFSET..VENDOR_MARKER_OFFSET + VENDOR_MARKER.len()]
            .copy_from_slice(VENDOR_MARKER);

        let record = out[..SECOND_RECORD_LEN].to_vec();
        out[SECOND_RECORD_OFFSET..SECOND_RECORD_OFFSET + SECOND_RECORD_LEN]
            .copy_from_slice(&record);

        let write_entry = |out: &mut Vec<u8>,
                           index: usize,
                           name: &str,
                           kind: u32,
                           dest_addr: u32,
                           size: usize,
                           digest: &[u8],
                           iv: &[u8; 16],
                           geometry: Option<(u32, u32, u32)>| {
            let entry = TABLE_OFFSET + index * ENTRY_LEN;
            if let Some((offset, payload, count)) = geometry {
                put(out, entry + E_GEOMETRY, offset);
                put(out, entry + E_GEOMETRY + 4, payload);
                put(out, entry + E_GEOMETRY + 8, count);
            }
            let name = name.as_bytes();
            let name_len = name.len().min(E_NAME.len());
            out[entry + E_NAME.start..entry + E_NAME.start + name_len]
                .copy_from_slice(&name[..name_len]);
            put(out, entry + E_SIZE, size as u32);
            put(out, entry + E_DEST_ADDR, dest_addr);
            put(out, entry + E_TYPE, kind);
            out[entry + E_DIGEST.start..entry + E_DIGEST.end].copy_from_slice(digest);
            out[entry + E_IV.start..entry + E_IV.end].copy_from_slice(iv);
            out[entry + E_TRAILER.start..entry + E_TRAILER.end].fill(0);
        };

        let empty_digest = Sha256::digest([]).as_slice().to_vec();
        write_entry(
            &mut out,
            0,
            CONTAINER_ENTRY_NAME,
            TYPE_VERBATIM,
            0,
            0,
            &empty_digest,
            &[0u8; 16],
            Some((
                (payload_start - HEADER_LEN) as u32,
                payload_size as u32,
                entry_count as u32,
            )),
        );

        let mut cursor = payload_start;
        for (index, (name, kind, dest_addr, bytes)) in self.partitions.iter().enumerate() {
            let digest = Sha256::digest(bytes).as_slice().to_vec();
            let iv = if *kind == TYPE_ENCRYPTED {
                entry_iv(index + 1)
            } else {
                [0u8; 16]
            };
            let stored = match (self.key, *kind) {
                (Some(key), TYPE_ENCRYPTED) => {
                    crate::aes::cbc_encrypt(&key, crate::update::AES_ROUNDS, &iv, bytes)
                        .unwrap_or_else(|_| bytes.clone())
                }
                _ => bytes.clone(),
            };
            write_entry(
                &mut out,
                index + 1,
                name,
                *kind,
                *dest_addr,
                stored.len(),
                &digest,
                &iv,
                None,
            );
            out[cursor..cursor + stored.len()].copy_from_slice(&stored);
            cursor += stored.len();
        }

        refresh_checksum(&mut out);
        out
    }
}

/// Deterministic per-entry IV for synthetic images.
fn entry_iv(index: usize) -> [u8; 16] {
    let mut iv = [0u8; 16];
    for (i, byte) in iv.iter_mut().enumerate() {
        *byte = (index as u8)
            .wrapping_mul(0x9d)
            .wrapping_add((i as u8).wrapping_mul(7).wrapping_add(1));
    }
    iv
}

/// Recomputes the outer CRC-32 over the inner image and stores it at 0x40.
pub fn refresh_checksum(data: &mut [u8]) {
    let Some(inner_offset) = read_u32_le(data, INNER_OFFSET) else {
        return;
    };
    let Some(image_data_size) = read_u32_le(data, IMAGE_DATA_SIZE) else {
        return;
    };
    let start = inner_offset as usize;
    let end = start.saturating_add(image_data_size as usize);
    let crc = crc32fast::hash(data.get(start..end).unwrap_or_default());
    if let Some(field) = data.get_mut(CHECKSUM..CHECKSUM + 4) {
        field.copy_from_slice(&crc.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::pseudo_random;

    fn sample() -> Vec<u8> {
        Builder::new("MC8259")
            .build_stamp(0x0513_2030)
            .partition("loader1", TYPE_ENCRYPTED, pseudo_random(4096, 1))
            .partition("program", TYPE_ENCRYPTED, pseudo_random(8192, 2))
            .partition("lut_data", TYPE_VERBATIM, vec![0; 1024])
            .partition("mbr_dummy_d", TYPE_VERBATIM, vec![0xFF; 512])
            .build()
    }

    #[test]
    fn parses_header() {
        let data = sample();
        let image = Image::parse(&data).unwrap();
        let h = &image.header;
        assert_eq!(h.model_id, "MC8259");
        assert_eq!(h.model_name, Some("DC-S9"));
        assert_eq!(h.block_size, 512);
        assert_eq!(h.build_stamp.unwrap().to_string(), "05/13 20:30");
        assert_eq!(h.vendor_name, "panasonic");
        assert!(h.has_vendor_marker);
        assert!(h.second_record_ok);
        assert_eq!(h.inner_offset, 0x200);
        assert_eq!(h.image_data_size as usize, data.len() - HEADER_LEN);
    }

    #[test]
    fn parses_the_container_entry_and_the_table() {
        let data = sample();
        let image = Image::parse(&data).unwrap();
        let names: Vec<_> = image.partitions.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            ["boot", "loader1", "program", "lut_data", "mbr_dummy_d"]
        );
        let boot = image.partition("boot").unwrap();
        assert_eq!(boot.size, 0);
        assert_eq!(boot.kind, Kind::Verbatim);
        assert_eq!(boot.digest_hex(), hex::encode(Sha256::digest([])));
        let geometry = image.geometry.unwrap();
        assert_eq!(geometry.entry_count as usize, image.partitions.len());
        assert_eq!(
            image.payload_offset(),
            Some(HEADER_LEN + geometry.payload_offset as usize)
        );
        assert_eq!(
            geometry.payload_size as usize,
            4096 + 8192 + 1024 + 512,
            "payload size is the sum of the slots"
        );
    }

    #[test]
    fn payload_slots_follow_each_other_in_table_order() {
        let data = sample();
        let image = Image::parse(&data).unwrap();
        let start = image.payload_offset().unwrap();
        let mut cursor = start;
        for partition in &image.partitions {
            assert_eq!(partition.file_range.start, cursor, "{}", partition.name);
            assert_eq!(
                partition.file_range.len(),
                partition.size as usize,
                "{}",
                partition.name
            );
            cursor += partition.size as usize;
        }
        assert_eq!(cursor, data.len(), "the last slot ends the file");
        let program = image.partition("program").unwrap();
        assert_eq!(
            image.partition_bytes(program).unwrap(),
            pseudo_random(8192, 2)
        );
    }

    #[test]
    fn destination_addresses_are_flash_addresses() {
        let data = Builder::new("MC8259")
            .partition_at("loader1", TYPE_ENCRYPTED, 0, pseudo_random(64, 1))
            .partition_at("program", TYPE_ENCRYPTED, 0x80000, pseudo_random(128, 2))
            .partition_at("storage", TYPE_VERBATIM, 0xA460000, vec![0; 32])
            .build();
        let image = Image::parse(&data).unwrap();
        let addresses: Vec<_> = image.partitions.iter().map(|p| p.dest_addr).collect();
        assert_eq!(addresses, [0, 0, 0x80000, 0xA460000]);
        assert_eq!(
            image.partition("storage").unwrap().dest_range(),
            0xA460000..0xA460020
        );
        // The last destination is far past the end of the file, which is what
        // rules out the file-offset reading of the field.
        assert!(image.partition("storage").unwrap().dest_addr as usize > data.len());
    }

    #[test]
    fn encrypted_entries_carry_an_iv_and_verbatim_ones_do_not() {
        let data = sample();
        let image = Image::parse(&data).unwrap();
        let loader = image.partition("loader1").unwrap();
        assert_eq!(loader.kind, Kind::Encrypted);
        assert_eq!(loader.kind_raw, TYPE_ENCRYPTED);
        assert_ne!(loader.iv, [0u8; 16]);
        let lut = image.partition("lut_data").unwrap();
        assert_eq!(lut.kind, Kind::Verbatim);
        assert_eq!(lut.iv, [0u8; 16]);
    }

    #[test]
    fn check_reports_a_consistent_synthetic_image() {
        let data = sample();
        let report = Image::parse(&data).unwrap().check();
        assert!(report.size_matches_header);
        assert!(report.crc32_matches_checksum);
        assert!(
            report.layout_issues.is_empty(),
            "{:?}",
            report.layout_issues
        );
        let results: Vec<_> = report.digests.iter().map(|d| d.result).collect();
        assert_eq!(
            results,
            [
                DigestResult::Empty,
                DigestResult::NeedsDecryption,
                DigestResult::NeedsDecryption,
                DigestResult::Verified,
                DigestResult::Verified
            ]
        );
    }

    #[test]
    fn detects_a_digest_mismatch_and_a_truncated_file() {
        let mut data = sample();
        let lut = Image::parse(&data)
            .unwrap()
            .partition("lut_data")
            .unwrap()
            .file_range
            .clone();
        data[lut.start] = 1;
        let report = Image::parse(&data).unwrap().check();
        assert!(!report.crc32_matches_checksum);
        assert_eq!(report.digests[3].result, DigestResult::Mismatch);

        let short = &sample()[..lut.start + 10];
        let report = Image::parse(short).unwrap().check();
        assert!(!report.size_matches_header);
        assert_eq!(report.digests[3].result, DigestResult::OutOfBounds);
        assert!(!report.layout_issues.is_empty());
    }

    #[test]
    fn check_reports_layout_problems() {
        let mut data = sample();
        let entry = TABLE_OFFSET + 2 * ENTRY_LEN;
        // Claim a payload that runs past the end of the file.
        data[entry + E_SIZE..entry + E_SIZE + 4].copy_from_slice(&0x10_0000u32.to_le_bytes());
        refresh_checksum(&mut data);
        let report = Image::parse(&data).unwrap().check();
        assert!(report.crc32_matches_checksum);
        assert!(
            report
                .layout_issues
                .iter()
                .any(|issue| issue.contains("past the end of the file")),
            "{:?}",
            report.layout_issues
        );

        let mut data = sample();
        data[entry + E_TYPE..entry + E_TYPE + 4].copy_from_slice(&7u32.to_le_bytes());
        let image = Image::parse(&data).unwrap();
        assert_eq!(image.partitions[2].kind, Kind::Unknown(7));
        assert_eq!(image.partitions[2].kind.label(), "unknown(7)");
    }

    #[test]
    fn stops_at_the_terminator_and_rejects_bad_input() {
        let mut data = sample();
        let terminator = TABLE_OFFSET + 6 * ENTRY_LEN;
        data[terminator..terminator + ENTRY_LEN].fill(0xAB);
        assert_eq!(Image::parse(&data).unwrap().partitions.len(), 5);

        assert!(matches!(Image::parse(b"NOPE"), Err(Error::BadMagic { .. })));
        assert!(matches!(
            Image::parse(b"UPD\0short"),
            Err(Error::TooShort { .. })
        ));
    }

    #[test]
    fn a_header_only_prefix_still_parses() {
        // novem-s9 identifies firmware from the first TABLE_OFFSET bytes.
        let data = sample();
        let image = Image::parse(&data[..TABLE_OFFSET]).unwrap();
        assert_eq!(image.header.model_id, "MC8259");
        assert!(image.partitions.is_empty());
        assert!(image.geometry.is_none());
    }

    #[test]
    fn bcd_stamp_rejects_garbage() {
        assert_eq!(BuildStamp::from_bcd(0x1312_2030), None);
        assert_eq!(BuildStamp::from_bcd(0x0A01_0000), None);
        assert!(BuildStamp::from_bcd(0x1231_2359).is_some());
    }

    #[test]
    fn refresh_checksum_restores_the_crc() {
        let mut data = sample();
        let good = Image::parse(&data).unwrap().check();
        assert!(good.crc32_matches_checksum);
        data[CHECKSUM] ^= 0xFF;
        assert!(!Image::parse(&data).unwrap().check().crc32_matches_checksum);
        refresh_checksum(&mut data);
        assert!(Image::parse(&data).unwrap().check().crc32_matches_checksum);
    }
}
