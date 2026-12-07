// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Panasonic's downloads: a ZIP with the firmware file inside (`S9___V21.zip`
//! holds `S9___V21.bin`), or the extracted file on its own.
//!
//! Entries are recognised by their magic bytes, so a renamed file or a macOS
//! `__MACOSX` resource fork can't fool the search.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::{Error, Format, detect};

/// Largest firmware file we unpack. The S9 body update is about 170 MB.
pub const MAX_FILE: u64 = 1 << 30;
/// Bytes read from each entry to recognise it.
const HEAD: usize = 64;

/// A firmware file found in a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    /// Its file name, without any folder it sat in inside the archive.
    pub name: String,
    pub format: Format,
    pub data: Vec<u8>,
}

/// Whether `head` starts a ZIP archive.
pub fn is_zip(head: &[u8]) -> bool {
    head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06")
}

/// Every firmware file in `reader`. A ZIP gives the ones inside it; any other
/// file gives itself if it is firmware. `name` is used for a bare file.
pub fn unpack<R: Read + Seek>(name: &str, mut reader: R) -> Result<Vec<Packed>, Error> {
    let mut head = [0u8; 4];
    let len = read_up_to(&mut reader, &mut head)?;
    reader.seek(SeekFrom::Start(0)).map_err(io)?;
    if is_zip(&head[..len]) {
        return unzip(reader);
    }
    let mut packed = Vec::new();
    if let Some(found) = read_entry(name, &mut reader)? {
        packed.push(found);
    }
    Ok(packed)
}

fn unzip<R: Read + Seek>(reader: R) -> Result<Vec<Packed>, Error> {
    let mut archive = zip::ZipArchive::new(reader).map_err(bad_archive)?;
    let mut packed = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(bad_archive)?;
        if !entry.is_file() {
            continue;
        }
        let Some(name) = entry
            .enclosed_name()
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        if entry.size() > MAX_FILE {
            return Err(Error::Archive(format!(
                "{name} says it unpacks to {} bytes, more than any firmware file",
                entry.size()
            )));
        }
        if let Some(found) = read_entry(&name, &mut entry)? {
            packed.push(found);
        }
    }
    Ok(packed)
}

/// Reads one file if its first bytes are firmware, and skips it otherwise
/// without unpacking the rest.
fn read_entry(name: &str, reader: &mut impl Read) -> Result<Option<Packed>, Error> {
    let mut head = [0u8; HEAD];
    let len = read_up_to(reader, &mut head)?;
    let format = detect(&head[..len]);
    if format == Format::Unknown {
        return Ok(None);
    }
    let mut data = head[..len].to_vec();
    reader
        .take(MAX_FILE + 1 - len as u64)
        .read_to_end(&mut data)
        .map_err(io)?;
    if data.len() as u64 > MAX_FILE {
        return Err(Error::Archive(format!(
            "{name} is larger than any firmware file"
        )));
    }
    Ok(Some(Packed {
        name: name.to_owned(),
        format,
        data,
    }))
}

/// Fills `buf` as far as the reader goes, so a short file is not an error.
fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize, Error> {
    let mut len = 0;
    while len < buf.len() {
        match reader.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(io(error)),
        }
    }
    Ok(len)
}

fn io(error: std::io::Error) -> Error {
    Error::Read(error.to_string())
}

fn bad_archive(error: zip::result::ZipError) -> Error {
    Error::Archive(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::upd::{Builder, FLAG_PLAIN};

    fn firmware() -> Vec<u8> {
        Builder::new("MC8259")
            .partition("boot", FLAG_PLAIN, vec![7; 64])
            .build()
    }

    fn zip(entries: &[(&str, &[u8])], method: zip::CompressionMethod) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(method);
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn finds_the_firmware_inside_a_download() {
        let bin = firmware();
        let download = zip(
            &[
                ("readme.txt", b"not firmware"),
                ("S9___V21.bin", &bin),
                ("__MACOSX/._S9___V21.bin", b"\0\x05\x16\x07resource fork"),
            ],
            zip::CompressionMethod::Deflated,
        );
        let found = unpack("S9___V21.zip", Cursor::new(download)).unwrap();
        assert_eq!(
            found,
            [Packed {
                name: "S9___V21.bin".to_owned(),
                format: Format::Upd,
                data: bin,
            }]
        );
    }

    #[test]
    fn folders_inside_the_archive_are_dropped_from_the_name() {
        let bin = firmware();
        let download = zip(
            &[("S9___V21/S9___V21.bin", &bin)],
            zip::CompressionMethod::Stored,
        );
        let found = unpack("x.zip", Cursor::new(download)).unwrap();
        assert_eq!(found[0].name, "S9___V21.bin");
    }

    #[test]
    fn a_bare_firmware_file_is_its_own_package() {
        let bin = firmware();
        let found = unpack("S9___V21.bin", Cursor::new(bin.clone())).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "S9___V21.bin");
        assert_eq!(found[0].data, bin);
    }

    #[test]
    fn anything_else_holds_no_firmware() {
        assert!(
            unpack("notes.txt", Cursor::new(b"hello".to_vec()))
                .unwrap()
                .is_empty()
        );
        assert!(unpack("empty", Cursor::new(Vec::new())).unwrap().is_empty());
        let download = zip(
            &[("photo.jpg", b"\xFF\xD8\xFF")],
            zip::CompressionMethod::Stored,
        );
        assert!(
            unpack("photos.zip", Cursor::new(download))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_broken_archive_is_an_error() {
        let mut download = zip(&[("a.bin", &firmware())], zip::CompressionMethod::Stored);
        download.truncate(40);
        assert!(matches!(
            unpack("a.zip", Cursor::new(download)),
            Err(Error::Archive(_))
        ));
    }
}
