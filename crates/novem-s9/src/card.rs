// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The SD card, kept as a folder that stands for the card's root. The camera
//! looks for a body update at the root and refuses to update when it finds
//! more than one (Panasonic's update procedure).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use novem_firmware::Format;

use crate::install::{self, InstallError, version_from_name};
use crate::private::{self, CameraFiles};
use crate::spec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    root: PathBuf,
}

/// A file or folder at the card's root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub folder: bool,
    pub firmware: Option<CardFirmware>,
}

/// Firmware found on the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardFirmware {
    pub format: Format,
    pub model_id: Option<String>,
    pub model_name: Option<&'static str>,
    pub version: Option<String>,
}

impl CardFirmware {
    /// A body update for this camera, the kind its updater picks up.
    pub fn is_body_update(&self) -> bool {
        self.format == Format::Upd && self.model_id.as_deref() == Some(spec::PLATFORM_CODE)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Choice {
    folder: PathBuf,
}

impl Card {
    /// The card in use: the folder chosen last, or the default one.
    pub fn open(files: &CameraFiles) -> Self {
        let chosen = fs::read(files.card_choice())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Choice>(&bytes).ok())
            .map(|choice| choice.folder)
            .filter(|folder| folder.is_dir());
        Self {
            root: chosen.unwrap_or_else(|| files.default_card()),
        }
    }

    /// Uses `folder` as the card from now on.
    pub fn choose(files: &CameraFiles, folder: &Path) -> Result<Self, InstallError> {
        let choice = Choice {
            folder: folder.to_owned(),
        };
        let json = serde_json::to_vec_pretty(&choice).expect("plain struct");
        install::write_atomic(&files.card_choice(), &json)?;
        Ok(Self {
            root: folder.to_owned(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// What's at the root, folders first, then by name. A card that hasn't
    /// been written yet is empty.
    pub fn entries(&self) -> io::Result<Vec<Entry>> {
        let listing = match fs::read_dir(&self.root) {
            Ok(listing) => listing,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut entries = Vec::new();
        for item in listing {
            let item = item?;
            let meta = item.metadata()?;
            let name = item.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let firmware = if meta.is_file() {
                identify(&item.path(), &name)
            } else {
                None
            };
            entries.push(Entry {
                name,
                size: meta.len(),
                folder: meta.is_dir(),
                firmware,
            });
        }
        entries.sort_by(|a, b| b.folder.cmp(&a.folder).then_with(|| a.name.cmp(&b.name)));
        Ok(entries)
    }

    /// Copies a file to the root, replacing one with the same name.
    pub fn put(&self, name: &str, data: &[u8]) -> Result<PathBuf, InstallError> {
        let path = self.root.join(file_name(name)?);
        install::write_atomic(&path, data)?;
        Ok(path)
    }

    /// Deletes a file from the root.
    pub fn remove(&self, name: &str) -> Result<(), InstallError> {
        let path = self.root.join(file_name(name)?);
        fs::remove_file(&path).map_err(|error| InstallError::Io {
            path,
            message: error.to_string(),
        })
    }
}

/// How many body updates are on the card. The camera wants exactly one.
pub fn body_updates(entries: &[Entry]) -> usize {
    entries
        .iter()
        .filter(|e| {
            e.firmware
                .as_ref()
                .is_some_and(CardFirmware::is_body_update)
        })
        .count()
}

/// A bare file name, so nothing lands outside the card.
fn file_name(name: &str) -> Result<&str, InstallError> {
    Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| *n == name)
        .ok_or_else(|| InstallError::Io {
            path: PathBuf::from(name),
            message: "not a plain file name".to_owned(),
        })
}

fn identify(path: &Path, name: &str) -> Option<CardFirmware> {
    let found = private::identify(path).ok()?;
    (found.format != Format::Unknown).then(|| CardFirmware {
        format: found.format,
        model_id: found.model_id,
        model_name: found.model_name,
        version: version_from_name(name),
    })
}

#[cfg(test)]
mod tests {
    use novem_firmware::upd::{Builder, FLAG_PLAIN};

    use super::*;

    fn update(model: &str) -> Vec<u8> {
        Builder::new(model)
            .partition("boot", FLAG_PLAIN, vec![1; 64])
            .build()
    }

    #[test]
    fn a_fresh_card_is_the_default_folder_and_empty() {
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let card = Card::open(&files);
        assert_eq!(card.root(), files.default_card());
        assert!(card.entries().unwrap().is_empty());
    }

    #[test]
    fn firmware_on_the_card_is_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let card = Card::open(&CameraFiles::new(dir.path()));
        card.put("S9___V21.bin", &update(spec::PLATFORM_CODE))
            .unwrap();
        card.put("S5M2_V30.bin", &update("MC8223")).unwrap();
        card.put("notes.txt", b"hello").unwrap();
        fs::create_dir(card.root().join("DCIM")).unwrap();

        let entries = card.entries().unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["DCIM", "S5M2_V30.bin", "S9___V21.bin", "notes.txt"]);
        let s9 = entries[2].firmware.as_ref().unwrap();
        assert!(s9.is_body_update());
        assert_eq!(s9.version.as_deref(), Some("2.1"));
        assert!(!entries[1].firmware.as_ref().unwrap().is_body_update());
        assert!(entries[3].firmware.is_none());
        assert_eq!(body_updates(&entries), 1);

        card.put("S9___V20.bin", &update(spec::PLATFORM_CODE))
            .unwrap();
        assert_eq!(body_updates(&card.entries().unwrap()), 2);
        card.remove("S9___V20.bin").unwrap();
        assert_eq!(body_updates(&card.entries().unwrap()), 1);
    }

    #[test]
    fn names_cannot_climb_out_of_the_card() {
        let dir = tempfile::tempdir().unwrap();
        let card = Card::open(&CameraFiles::new(dir.path()));
        assert!(card.put("../escape.bin", b"x").is_err());
        assert!(card.put("/tmp/escape.bin", b"x").is_err());
        assert!(card.remove("..").is_err());
    }

    #[test]
    fn the_chosen_folder_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let mine = dir.path().join("my card");
        fs::create_dir(&mine).unwrap();
        Card::choose(&files, &mine).unwrap();
        assert_eq!(Card::open(&files).root(), mine);

        // A folder that has gone away falls back to the default card.
        fs::remove_dir(&mine).unwrap();
        assert_eq!(Card::open(&files).root(), files.default_card());
    }
}
