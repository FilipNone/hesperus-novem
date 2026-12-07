// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The `private/` folder holds vendor files and hardware captures that can't
//! be committed. This module knows the expected layout and reports what's there.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use novem_firmware::{Format, upd};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub enum Priority {
    /// Boot is impossible without it.
    Blocker,
    /// Needed to get past early boot.
    High,
    /// Needed for specific subsystems.
    Medium,
    /// Useful for verification and polish.
    Low,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Requirement {
    pub id: &'static str,
    pub dir: &'static str,
    pub what: &'static str,
    pub why: &'static str,
    pub priority: Priority,
}

const fn r(
    id: &'static str,
    dir: &'static str,
    priority: Priority,
    what: &'static str,
    why: &'static str,
) -> Requirement {
    Requirement {
        id,
        dir,
        what,
        why,
        priority,
    }
}

use Priority::{Blocker, High, Low, Medium};

pub const REQUIREMENTS: &[Requirement] = &[
    r(
        "body-firmware",
        "firmware/body",
        Blocker,
        "Official DC-S9 firmware update files (.bin, UPD format), every version you can get",
        "Partition layout, version diffs, and the encrypted payload we must eventually run",
    ),
    r(
        "flash-dump",
        "dumps/flash",
        Blocker,
        "Full raw dump of the camera's boot storage (eMMC/NAND/SPI NOR), read off the board",
        "Contains the installed firmware as the SoC sees it, plus calibration and settings",
    ),
    r(
        "bootrom-dump",
        "dumps/bootrom",
        Blocker,
        "SoC mask ROM dump, or RAM dumps of the running camera if the ROM can't be read",
        "First code the SoC runs; holds or derives the firmware decryption keys",
    ),
    r(
        "board-photos",
        "board",
        High,
        "High-resolution photos of both sides of the main PCB and all flex boards, chip markings legible",
        "Identifies the SoC, DRAM, flash, PMIC, Wi-Fi/BT module, touch controller and test pads",
    ),
    r(
        "uart-logs",
        "captures/uart",
        High,
        "Serial console logs from power-on, if a debug UART is found",
        "Boot messages reveal memory map, clock setup and task names",
    ),
    r(
        "datasheets",
        "datasheets",
        High,
        "Datasheets for any identified chips (SoC if available, PMIC, flash, LCD, touch, Wi-Fi/BT)",
        "Register maps for the peripherals we have to model",
    ),
    r(
        "calibration",
        "dumps/calibration",
        Medium,
        "Per-unit EEPROM/adjustment data if stored outside the main flash",
        "Sensor, IBIS and lens calibration the firmware checks at boot",
    ),
    r(
        "lens-firmware",
        "firmware/lens",
        Medium,
        "Lens firmware (.plf) for the lenses you own",
        "Lets us emulate the lens MCU instead of faking lens replies",
    ),
    r(
        "lens-captures",
        "captures/lens",
        Medium,
        "Logic analyzer captures of the L-mount contacts during power-on, AF, zoom and aperture changes",
        "Body-to-lens protocol",
    ),
    r(
        "usb-captures",
        "captures/usb",
        Medium,
        "USB captures (pcapng) of tethering, LUMIX Lab wired mode, webcam mode and mass storage",
        "PTP/MTP vendor commands and USB descriptors",
    ),
    r(
        "wireless-captures",
        "captures/wireless",
        Medium,
        "Wi-Fi and Bluetooth LE captures while pairing with LUMIX Lab / LUMIX Sync",
        "Network and BLE protocols",
    ),
    r(
        "display-captures",
        "captures/display",
        Medium,
        "Captures of the LCD and touch controller buses (MIPI/SPI/I2C) at power-on",
        "Panel and touch init sequences",
    ),
    r(
        "sensor-captures",
        "captures/sensor",
        Medium,
        "Captures of the image sensor control bus (I2C/SPI) when switching modes",
        "Sensor register programming for each photo/video mode",
    ),
    r(
        "sample-media",
        "media",
        Low,
        "Sample files straight from the camera: JPG, RW2, MOV, MP4 with full metadata, plus an SD card image",
        "Reference output for file format and image pipeline checks",
    ),
    r(
        "ui-reference",
        "reference",
        Low,
        "Screenshots or screen recordings of every menu, and short videos of boot and power-off",
        "Pixel and timing reference for the display output",
    ),
    r(
        "body-photos",
        "photos",
        Low,
        "Official product photos of the black S9: rear.png (rear, 1000x1000), top.png (top, 2000x2000), rear-open.png (rear with the monitor out, 1500x540)",
        "The desktop GUI draws the body from them; without them it shows a plain drawing",
    ),
    r(
        "manuals",
        "manuals",
        Low,
        "Owner's manual PDF and, if you have it, a service manual",
        "Feature behaviour and service/test modes",
    ),
];

#[derive(Debug, Clone, serde::Serialize)]
pub struct DetectedFirmware {
    pub path: PathBuf,
    pub format: Format,
    pub model_id: Option<String>,
    pub model_name: Option<&'static str>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ItemStatus {
    pub requirement: Requirement,
    pub files: Vec<PathBuf>,
}

impl ItemStatus {
    pub fn present(&self) -> bool {
        !self.files.is_empty()
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Inventory {
    pub root: PathBuf,
    pub exists: bool,
    pub items: Vec<ItemStatus>,
    pub firmware: Vec<DetectedFirmware>,
}

impl Inventory {
    pub fn missing(&self) -> impl Iterator<Item = &ItemStatus> {
        self.items.iter().filter(|i| !i.present())
    }

    pub fn has_s9_body_firmware(&self) -> bool {
        self.firmware
            .iter()
            .any(|f| f.model_id.as_deref() == Some(crate::spec::PLATFORM_CODE))
    }
}

pub fn scan(root: &Path) -> io::Result<Inventory> {
    let exists = root.is_dir();
    let mut items = Vec::with_capacity(REQUIREMENTS.len());
    for requirement in REQUIREMENTS {
        let mut files = Vec::new();
        let dir = root.join(requirement.dir);
        if dir.is_dir() {
            collect_files(&dir, &mut files)?;
        }
        files.sort();
        items.push(ItemStatus {
            requirement: *requirement,
            files,
        });
    }
    let mut firmware = Vec::new();
    for item in items
        .iter()
        .filter(|i| i.requirement.dir.starts_with("firmware"))
    {
        for path in &item.files {
            firmware.push(identify(path)?);
        }
    }
    Ok(Inventory {
        root: root.to_owned(),
        exists,
        items,
        firmware,
    })
}

/// Finds the `private/` folder of the checkout that contains `start`: the
/// nearest ancestor with both `private/` and `Cargo.toml`.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join("private").is_dir() && dir.join("Cargo.toml").is_file())
        .map(|dir| dir.join("private"))
}

/// Where an installed build keeps the same layout when it doesn't run from a
/// checkout: the platform's per-user data folder.
pub fn user_root() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        var("APPDATA").map(|dir| dir.join("Hesperus Novem"))
    } else if cfg!(target_os = "macos") {
        std::env::home_dir().map(|home| home.join("Library/Application Support/Hesperus Novem"))
    } else {
        var("XDG_DATA_HOME")
            .filter(|dir| dir.is_absolute())
            .or_else(|| std::env::home_dir().map(|home| home.join(".local/share")))
            .map(|dir| dir.join("hesperus-novem"))
    }
}

/// The emulated camera's own files, which the frontends write: its flash
/// after a firmware install, and its SD card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraFiles {
    root: PathBuf,
}

impl CameraFiles {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
        }
    }

    /// The flash image an install writes and the GUI boots.
    pub fn flash(&self) -> PathBuf {
        self.root.join("camera/flash.bin")
    }

    /// What was installed into `flash`, as JSON.
    pub fn firmware(&self) -> PathBuf {
        self.root.join("camera/firmware.json")
    }

    /// The SD card's root, unless another folder was chosen.
    pub fn default_card(&self) -> PathBuf {
        self.root.join("camera/sd")
    }

    /// Remembers which folder is the SD card.
    pub fn card_choice(&self) -> PathBuf {
        self.root.join("camera/card.json")
    }

    /// Update keys: the AES payload key and the verifying public key.
    pub fn keys(&self) -> PathBuf {
        self.root.join("keys")
    }
}

/// Creates the folder skeleton. Never touches existing files.
pub fn create_layout(root: &Path) -> io::Result<()> {
    for requirement in REQUIREMENTS {
        fs::create_dir_all(root.join(requirement.dir))?;
    }
    fs::create_dir_all(root.join("keys"))
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() && !is_placeholder(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn is_placeholder(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|n| n.to_str()),
        Some(".keep" | ".gitkeep" | "README.md" | ".DS_Store")
    )
}

/// Reads just enough of `path` to tell what firmware it is, if any.
pub fn identify(path: &Path) -> io::Result<DetectedFirmware> {
    use std::io::Read;
    let mut head = Vec::with_capacity(upd::TABLE_OFFSET);
    fs::File::open(path)?
        .take(upd::TABLE_OFFSET as u64)
        .read_to_end(&mut head)?;
    let format = novem_firmware::detect(&head);
    let model_id = match format {
        Format::Upd => upd::Image::parse(&head).ok().map(|i| i.header.model_id),
        _ => None,
    };
    Ok(DetectedFirmware {
        path: path.to_owned(),
        format,
        model_name: model_id.as_deref().and_then(upd::model_name),
        model_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_root_reports_everything_missing() {
        let dir = tempfile::tempdir().unwrap();
        let inv = scan(&dir.path().join("nope")).unwrap();
        assert!(!inv.exists);
        assert_eq!(inv.missing().count(), REQUIREMENTS.len());
    }

    #[test]
    fn layout_then_files_are_detected() {
        let dir = tempfile::tempdir().unwrap();
        create_layout(dir.path()).unwrap();
        let fw = upd::Builder::new("MC8259")
            .partition("boot", upd::FLAG_PLAIN, vec![1; 64])
            .build();
        fs::write(dir.path().join("firmware/body/S9_V20.bin"), fw).unwrap();
        fs::write(dir.path().join("firmware/body/README.md"), "notes").unwrap();
        fs::create_dir_all(dir.path().join("board/main")).unwrap();
        fs::write(dir.path().join("board/main/front.jpg"), [0xFF, 0xD8]).unwrap();

        let inv = scan(dir.path()).unwrap();
        assert!(inv.exists);
        assert!(inv.has_s9_body_firmware());
        assert_eq!(inv.firmware[0].model_name, Some("DC-S9"));
        let present: Vec<_> = inv
            .items
            .iter()
            .filter(|i| i.present())
            .map(|i| i.requirement.id)
            .collect();
        assert_eq!(present, ["body-firmware", "board-photos"]);
    }

    #[test]
    fn find_root_walks_up_to_the_private_folder() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("crates/novem-gui");
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir(dir.path().join("private")).unwrap();
        assert_ne!(find_root(&deep), Some(dir.path().join("private")));
        fs::write(dir.path().join("Cargo.toml"), "[workspace]").unwrap();
        assert_eq!(find_root(&deep), Some(dir.path().join("private")));
    }

    #[test]
    fn requirement_ids_and_dirs_are_unique() {
        let mut ids: Vec<_> = REQUIREMENTS.iter().map(|r| r.id).collect();
        let mut dirs: Vec<_> = REQUIREMENTS.iter().map(|r| r.dir).collect();
        ids.sort_unstable();
        ids.dedup();
        dirs.sort_unstable();
        dirs.dedup();
        assert_eq!(ids.len(), REQUIREMENTS.len());
        assert_eq!(dirs.len(), REQUIREMENTS.len());
    }
}
