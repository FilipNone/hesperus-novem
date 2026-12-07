// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The firmware update path: verify an `UPD` image, decrypt its partitions and
//! write them into a raw flash image.
//!
//! The order of checks is the camera's: the outer CRC-32 first, then the
//! signature over `file[0x2A0 : 0x16B0]`, then the per-partition SHA-256 of
//! each plaintext. Nothing is written until every partition has been checked,
//! so a rejected image leaves the flash buffer untouched.
//!
//! Source: docs/firmware.md.

use std::ops::Range;

use sha2::{Digest, Sha256};

use crate::Error;
use crate::aes;
use crate::p256;
use crate::upd::{Image, Partition};

/// The bytes the update signature covers: the 64-byte copy of the outer
/// header, the whole 55-entry table and 12 bytes past it.
pub const SIGNED_RANGE: Range<usize> = 0x2A0..0x16B0;

/// Round count of the payload cipher.
pub const AES_ROUNDS: usize = 5;

pub const KEY_LEN: usize = aes::KEY_LEN;
pub const PUBLIC_KEY_LEN: usize = p256::PUBLIC_KEY_LEN;

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    /// AES-128 key of the encrypted partitions.
    pub key: [u8; KEY_LEN],
    /// Verifying key, `X || Y` with both halves little-endian.
    pub public_key: Option<[u8; PUBLIC_KEY_LEN]>,
    pub verify_signature: bool,
    pub verify_digests: bool,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self {
            key: [0; KEY_LEN],
            public_key: None,
            verify_signature: true,
            verify_digests: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AppliedPartition {
    pub name: String,
    pub dest_addr: u32,
    pub size: u32,
    pub encrypted: bool,
    pub digest_ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ApplyReport {
    pub partitions: Vec<AppliedPartition>,
    pub signature_checked: bool,
    pub signature_ok: bool,
}

/// The two passes of [`apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Decrypting and hashing every partition. Nothing is written yet.
    Checking,
    /// Writing the checked plaintext into the flash image.
    Writing,
}

/// How far [`apply_with_progress`] has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress<'a> {
    pub stage: Stage,
    /// The partition being worked on.
    pub partition: &'a str,
    /// Plaintext bytes this stage has been through, out of `total`.
    pub done: u64,
    pub total: u64,
}

impl Progress<'_> {
    /// The whole job from 0 to 1: checking is the first half, writing the
    /// second.
    pub fn fraction(&self) -> f32 {
        let stage = if self.total == 0 {
            1.0
        } else {
            self.done as f32 / self.total as f32
        };
        match self.stage {
            Stage::Checking => stage / 2.0,
            Stage::Writing => 0.5 + stage / 2.0,
        }
    }
}

/// Plaintext bytes between two progress reports.
const PROGRESS_STEP: u64 = 1 << 20;

/// SHA-256 of the signed region.
pub fn signed_digest(image: &Image) -> Result<[u8; 32], Error> {
    let region = image
        .data()
        .get(SIGNED_RANGE.clone())
        .ok_or(Error::TooShort {
            len: image.data().len(),
            need: SIGNED_RANGE.end,
        })?;
    let mut digest = [0u8; 32];
    digest.copy_from_slice(Sha256::digest(region).as_slice());
    Ok(digest)
}

/// Checks the image signature against a public key. A malformed key or a
/// signature that simply does not match both give `Ok(false)`; only a file
/// that is too short to hold the signed region is an error.
pub fn verify_signature(image: &Image, public_key: &[u8; PUBLIC_KEY_LEN]) -> Result<bool, Error> {
    let digest = signed_digest(image)?;
    Ok(p256::verify(&digest, image.signature(), public_key))
}

/// Walks the plaintext of a partition block by block, so a caller can hash or
/// write it without a second copy in memory.
fn visit_plaintext<F>(
    image: &Image,
    partition: &Partition,
    key: &[u8; KEY_LEN],
    mut visit: F,
) -> Result<(), Error>
where
    F: FnMut(&[u8]),
{
    let stored = image.partition_bytes(partition)?;
    if !partition.is_encrypted() {
        visit(stored);
        return Ok(());
    }
    let cipher = aes::Aes128::new(key, AES_ROUNDS)?;
    aes::cbc_decrypt_with(&cipher, &partition.iv, stored, |block| visit(block))
}

/// The plaintext of one partition. Verbatim partitions give back the bytes
/// they store.
pub fn decrypt_partition(
    image: &Image,
    partition: &Partition,
    key: &[u8; KEY_LEN],
) -> Result<Vec<u8>, Error> {
    let mut plaintext = Vec::with_capacity(partition.size as usize);
    visit_plaintext(image, partition, key, |bytes| {
        plaintext.extend_from_slice(bytes)
    })?;
    Ok(plaintext)
}

/// Checks an update image and writes every partition into `flash` at its
/// destination address.
///
/// Fails with a typed error on a bad outer CRC, a bad or unverifiable
/// signature, a digest mismatch and a destination that does not fit. Nothing
/// is written when any of those fail.
pub fn apply(
    image: &Image,
    options: &UpdateOptions,
    flash: &mut [u8],
) -> Result<ApplyReport, Error> {
    apply_with_progress(image, options, flash, |_| {})
}

/// [`apply`], calling `progress` at the start of every partition and about
/// once a megabyte inside it.
pub fn apply_with_progress(
    image: &Image,
    options: &UpdateOptions,
    flash: &mut [u8],
    mut progress: impl FnMut(Progress<'_>),
) -> Result<ApplyReport, Error> {
    let crc = image.inner_crc32();
    if crc != image.header.checksum {
        return Err(Error::BadCrc {
            expected: image.header.checksum,
            actual: crc,
        });
    }

    let mut signature_ok = false;
    if options.verify_signature {
        let public_key = options.public_key.ok_or(Error::NoPublicKey)?;
        signature_ok = verify_signature(image, &public_key)?;
        if !signature_ok {
            return Err(Error::BadSignature);
        }
    }

    let written: Vec<&Partition> = image
        .partitions
        .iter()
        .filter(|partition| partition.size > 0)
        .collect();

    let total: u64 = written.iter().map(|p| u64::from(p.size)).sum();
    let mut done = 0;
    let mut partitions = Vec::with_capacity(written.len());
    for partition in &written {
        let dest = partition.dest_range();
        if dest.end > flash.len() {
            return Err(Error::DestinationOutOfBounds {
                name: partition.name.clone(),
                dest_addr: partition.dest_addr,
                size: partition.size,
                flash_len: flash.len(),
            });
        }
        let mut hasher = Sha256::new();
        let mut meter = Meter::new(Stage::Checking, &partition.name, done, total);
        meter.report(&mut progress);
        visit_plaintext(image, partition, &options.key, |bytes| {
            hasher.update(bytes);
            meter.advance(bytes.len(), &mut progress);
        })?;
        done = meter.done();
        let digest_ok = hasher.finalize().as_slice() == partition.digest;
        if options.verify_digests && !digest_ok {
            return Err(Error::DigestMismatch {
                name: partition.name.clone(),
            });
        }
        partitions.push(AppliedPartition {
            name: partition.name.clone(),
            dest_addr: partition.dest_addr,
            size: partition.size,
            encrypted: partition.is_encrypted(),
            digest_ok,
        });
    }

    done = 0;
    for partition in &written {
        let mut cursor = partition.dest_range().start;
        let mut meter = Meter::new(Stage::Writing, &partition.name, done, total);
        meter.report(&mut progress);
        visit_plaintext(image, partition, &options.key, |bytes| {
            flash[cursor..cursor + bytes.len()].copy_from_slice(bytes);
            cursor += bytes.len();
            meter.advance(bytes.len(), &mut progress);
        })?;
        done = meter.done();
    }
    progress(Progress {
        stage: Stage::Writing,
        partition: "",
        done: total,
        total,
    });

    Ok(ApplyReport {
        partitions,
        signature_checked: options.verify_signature,
        signature_ok,
    })
}

/// Counts the bytes of one partition and reports every `PROGRESS_STEP`.
struct Meter<'a> {
    stage: Stage,
    partition: &'a str,
    done: u64,
    total: u64,
    pending: u64,
}

impl<'a> Meter<'a> {
    fn new(stage: Stage, partition: &'a str, done: u64, total: u64) -> Self {
        Self {
            stage,
            partition,
            done,
            total,
            pending: 0,
        }
    }

    fn advance(&mut self, bytes: usize, progress: &mut impl FnMut(Progress<'_>)) {
        self.pending += bytes as u64;
        if self.pending >= PROGRESS_STEP {
            self.done += self.pending;
            self.pending = 0;
            self.report(progress);
        }
    }

    fn report(&self, progress: &mut impl FnMut(Progress<'_>)) {
        progress(Progress {
            stage: self.stage,
            partition: self.partition,
            done: self.done,
            total: self.total,
        });
    }

    fn done(&self) -> u64 {
        self.done + self.pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::pseudo_random;
    use crate::upd::{Builder, SIGNATURE_LEN, SIGNATURE_OFFSET, TYPE_ENCRYPTED, TYPE_VERBATIM};

    /// Synthetic payload key, generated for these tests only. Not key
    /// material from any camera.
    const AES_KEY: [u8; 16] = [
        0x0f, 0x1e, 0x2d, 0x3c, 0x4b, 0x5a, 0x69, 0x78, 0x87, 0x96, 0xa5, 0xb4, 0xc3, 0xd2, 0xe1,
        0xf0,
    ];
    /// Synthetic signing key, generated for these tests only.
    const PRIVATE_KEY: [u8; 32] = [0x42; 32];

    fn loader() -> Vec<u8> {
        pseudo_random(4096, 1)
    }

    fn program() -> Vec<u8> {
        pseudo_random(8192, 2)
    }

    fn lut() -> Vec<u8> {
        vec![0; 1024]
    }

    /// A synthetic image with a valid signature over SIGNED_RANGE.
    fn signed_image() -> (Vec<u8>, [u8; PUBLIC_KEY_LEN]) {
        let mut data = Builder::new("MC8259")
            .key(AES_KEY)
            .partition_at("loader1", TYPE_ENCRYPTED, 0x0, loader())
            .partition_at("program", TYPE_ENCRYPTED, 0x80000, program())
            .partition_at("lut_data", TYPE_VERBATIM, 0x100000, lut())
            .partition_at("storage", TYPE_VERBATIM, 0x200000, Vec::new())
            .build();
        let public_key = p256::public_key(&PRIVATE_KEY).unwrap();
        let digest = {
            let mut hasher = Sha256::new();
            hasher.update(&data[SIGNED_RANGE.clone()]);
            let mut out = [0u8; 32];
            out.copy_from_slice(hasher.finalize().as_slice());
            out
        };
        let signature = p256::sign(&digest, &PRIVATE_KEY).unwrap();
        data[SIGNATURE_OFFSET..SIGNATURE_OFFSET + SIGNATURE_LEN].copy_from_slice(&signature);
        crate::upd::refresh_checksum(&mut data);
        (data, public_key)
    }

    fn options(public_key: [u8; PUBLIC_KEY_LEN]) -> UpdateOptions {
        UpdateOptions {
            key: AES_KEY,
            public_key: Some(public_key),
            verify_signature: true,
            verify_digests: true,
        }
    }

    #[test]
    fn signed_range_is_the_header_copy_and_the_table() {
        assert_eq!(SIGNED_RANGE, 0x2A0..0x16B0);
        assert_eq!(SIGNED_RANGE.len(), 5136);
        assert_eq!(SIGNED_RANGE.len(), 0x40 + 55 * 92 + 12);
    }

    #[test]
    fn verifies_a_signature_over_the_signed_range() {
        let (data, public_key) = signed_image();
        let image = Image::parse(&data).unwrap();
        assert!(verify_signature(&image, &public_key).unwrap());
        let other_key = p256::public_key(&[0x24; 32]).unwrap();
        assert!(!verify_signature(&image, &other_key).unwrap());
        assert!(!verify_signature(&image, &[0u8; PUBLIC_KEY_LEN]).unwrap());
    }

    #[test]
    fn verify_signature_rejects_a_file_shorter_than_the_signed_range() {
        let (data, public_key) = signed_image();
        let short = &data[..SIGNED_RANGE.end - 1];
        let image = Image::parse(short).unwrap();
        assert!(matches!(
            verify_signature(&image, &public_key),
            Err(Error::TooShort { .. })
        ));
    }

    #[test]
    fn decrypt_partition_returns_plaintext() {
        let (data, _) = signed_image();
        let image = Image::parse(&data).unwrap();
        let loader1 = image.partition("loader1").unwrap();
        assert_eq!(
            decrypt_partition(&image, loader1, &AES_KEY).unwrap(),
            loader()
        );
        let lut_entry = image.partition("lut_data").unwrap();
        assert_eq!(
            decrypt_partition(&image, lut_entry, &AES_KEY).unwrap(),
            lut()
        );
        // The stored bytes of an encrypted slot are not the plaintext.
        assert_ne!(image.partition_bytes(loader1).unwrap(), loader());
    }

    #[test]
    fn apply_writes_every_partition_into_flash() {
        let (data, public_key) = signed_image();
        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0xFFu8; 0x300000];
        let report = apply(&image, &options(public_key), &mut flash).unwrap();
        assert!(report.signature_checked);
        assert!(report.signature_ok);
        assert_eq!(report.partitions.len(), 3, "size-0 partitions are skipped");
        assert!(report.partitions.iter().all(|p| p.digest_ok));
        assert_eq!(
            report.partitions[0],
            AppliedPartition {
                name: "loader1".to_owned(),
                dest_addr: 0,
                size: 4096,
                encrypted: true,
                digest_ok: true,
            }
        );
        assert_eq!(&flash[0..4096], loader().as_slice());
        assert_eq!(&flash[0x80000..0x80000 + 8192], program().as_slice());
        assert_eq!(&flash[0x100000..0x100000 + 1024], lut().as_slice());
        // Nothing else was touched.
        assert!(flash[4096..0x80000].iter().all(|&b| b == 0xFF));
        assert!(flash[0x100400..].iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn progress_checks_everything_before_writing_anything() {
        let (data, public_key) = signed_image();
        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0xFFu8; 0x300000];
        let mut seen = Vec::new();
        apply_with_progress(&image, &options(public_key), &mut flash, |p| {
            seen.push((
                p.stage,
                p.partition.to_owned(),
                p.done,
                p.total,
                p.fraction(),
            ));
        })
        .unwrap();
        let total = 4096 + 8192 + 1024;
        assert!(seen.iter().all(|s| s.3 == total));
        let first_write = seen.iter().position(|s| s.0 == Stage::Writing).unwrap();
        assert!(seen[..first_write].iter().all(|s| s.0 == Stage::Checking));
        let names: Vec<_> = seen[..first_write].iter().map(|s| s.1.as_str()).collect();
        assert_eq!(names, ["loader1", "program", "lut_data"]);
        assert!(seen.windows(2).all(|w| w[0].4 <= w[1].4), "never goes back");
        assert_eq!(seen.first().unwrap().4, 0.0);
        assert_eq!(seen.last().unwrap().4, 1.0);
    }

    #[test]
    fn apply_rejects_a_bad_crc() {
        let (mut data, public_key) = signed_image();
        let image = Image::parse(&data).unwrap();
        let target = image.partition("lut_data").unwrap().file_range.start;
        data[target] ^= 0xFF;
        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0u8; 0x300000];
        assert!(matches!(
            apply(&image, &options(public_key), &mut flash),
            Err(Error::BadCrc { .. })
        ));
        assert!(flash.iter().all(|&b| b == 0), "nothing may be written");
    }

    #[test]
    fn apply_rejects_a_bad_signature() {
        let (mut data, public_key) = signed_image();
        data[SIGNATURE_OFFSET] ^= 0x01;
        crate::upd::refresh_checksum(&mut data);
        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0u8; 0x300000];
        assert!(matches!(
            apply(&image, &options(public_key), &mut flash),
            Err(Error::BadSignature)
        ));
        assert!(flash.iter().all(|&b| b == 0), "nothing may be written");

        // Without a key there is nothing to verify against.
        let mut no_key = options(public_key);
        no_key.public_key = None;
        assert!(matches!(
            apply(&image, &no_key, &mut flash),
            Err(Error::NoPublicKey)
        ));
    }

    #[test]
    fn apply_rejects_a_tampered_digest() {
        let (mut data, public_key) = signed_image();
        let image = Image::parse(&data).unwrap();
        let entry = image.partition("program").unwrap().index;
        let digest_at = crate::upd::TABLE_OFFSET + entry * crate::upd::ENTRY_LEN + 0x28;
        data[digest_at] ^= 0x01;
        // Re-sign, so only the digest check can fail.
        let digest = {
            let mut hasher = Sha256::new();
            hasher.update(&data[SIGNED_RANGE.clone()]);
            let mut out = [0u8; 32];
            out.copy_from_slice(hasher.finalize().as_slice());
            out
        };
        let signature = p256::sign(&digest, &PRIVATE_KEY).unwrap();
        data[SIGNATURE_OFFSET..SIGNATURE_OFFSET + SIGNATURE_LEN].copy_from_slice(&signature);
        crate::upd::refresh_checksum(&mut data);

        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0u8; 0x300000];
        assert!(matches!(
            apply(&image, &options(public_key), &mut flash),
            Err(Error::DigestMismatch { name }) if name == "program"
        ));
        assert!(flash.iter().all(|&b| b == 0), "nothing may be written");

        // The same image applies when the digests are not enforced, and the
        // report still says which partition did not match.
        let mut lenient = options(public_key);
        lenient.verify_digests = false;
        let report = apply(&image, &lenient, &mut flash).unwrap();
        assert!(!report.partitions[1].digest_ok);
        assert!(report.partitions[0].digest_ok);
    }

    #[test]
    fn apply_rejects_a_destination_that_does_not_fit() {
        let (data, public_key) = signed_image();
        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0u8; 0x80000];
        assert!(matches!(
            apply(&image, &options(public_key), &mut flash),
            Err(Error::DestinationOutOfBounds { name, .. }) if name == "program"
        ));
        assert!(flash.iter().all(|&b| b == 0), "nothing may be written");
    }

    #[test]
    fn apply_without_signature_verification_still_checks_the_digests() {
        let (data, _) = signed_image();
        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0u8; 0x300000];
        let opts = UpdateOptions {
            key: AES_KEY,
            public_key: None,
            verify_signature: false,
            verify_digests: true,
        };
        let report = apply(&image, &opts, &mut flash).unwrap();
        assert!(!report.signature_checked);
        assert!(!report.signature_ok);
        assert_eq!(&flash[0..4096], loader().as_slice());
    }

    #[test]
    fn apply_rejects_a_wrong_aes_key() {
        let (data, public_key) = signed_image();
        let image = Image::parse(&data).unwrap();
        let mut flash = vec![0u8; 0x300000];
        let mut opts = options(public_key);
        opts.key = [0xAA; 16];
        assert!(matches!(
            apply(&image, &opts, &mut flash),
            Err(Error::DigestMismatch { name }) if name == "loader1"
        ));
    }
}
