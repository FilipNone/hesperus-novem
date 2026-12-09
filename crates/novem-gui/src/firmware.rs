// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Finding a bootable image and handing it to the machine.
//!
//! Two layouts boot: a raw flash image with the `program` partition at its
//! flash address, and a standalone `program` partition. A dump read off the
//! board often starts at the partition, which makes it the second kind, so a
//! file that has no boot table where the flash layout puts one is tried again
//! as a partition.

use std::fmt;
use std::path::{Path, PathBuf};

use novem_s9::boot::{BRINGUP_CMDLINE, Loader1Header};
use novem_s9::install::Installed;
use novem_s9::private::CameraFiles;
use novem_s9::{BootError, BootOptions, Machine};

/// What the command line asked the GUI to boot.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub flash: Option<PathBuf>,
    /// Flash address of the image's first byte.
    pub flash_base: u64,
    pub program: Option<PathBuf>,
    pub cmdline: Option<String>,
}

/// The image the machine ended up running.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub path: PathBuf,
    pub images: usize,
    /// Which of the two layouts the boot table was found in.
    pub layout: &'static str,
    /// Set when the image is the one a firmware install wrote.
    pub installed: Option<Installed>,
}

impl Loaded {
    /// One line for the machine panel.
    pub fn describe(&self) -> String {
        if let Some(installed) = &self.installed {
            return format!("{} · {} images", installed.label(), self.images);
        }
        let name = self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into(),
        );
        format!("{name} · {} · {} images", self.layout, self.images)
    }
}

/// Why nothing boots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// There is no firmware anywhere: the camera wants an install.
    Missing,
    Failed(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str(
                "no firmware found. Install it, pass --flash or --program, or put a dump in private/dumps/flash",
            ),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// Loads the firmware into `machine` and starts the CPU in U-Boot.
pub fn load(
    machine: &mut Machine,
    request: &Request,
    private: Option<&Path>,
) -> Result<Loaded, LoadError> {
    let path = match (&request.flash, &request.program) {
        (Some(_), Some(_)) => {
            return Err(LoadError::Failed(
                "pass either --flash or --program, not both".to_owned(),
            ));
        }
        (Some(path), None) | (None, Some(path)) => path.clone(),
        (None, None) => discover(private).ok_or(LoadError::Missing)?,
    };
    let installed = private
        .map(CameraFiles::new)
        .filter(|files| files.flash() == path)
        .and_then(|files| Installed::load(&files));
    boot(machine, request, path, installed).map_err(LoadError::Failed)
}

fn boot(
    machine: &mut Machine,
    request: &Request,
    path: PathBuf,
    installed: Option<Installed>,
) -> Result<Loaded, String> {
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    // A whole flash image with loader1 at its start boots like the camera.
    // An explicit command line still asks for the Linux-only bring-up.
    let whole = request.program.is_none()
        && request.flash_base == 0
        && request.cmdline.is_none()
        && Loader1Header::parse(&bytes).is_ok();
    if whole {
        return match machine.boot_camera(&bytes) {
            Ok(images) => Ok(Loaded {
                path,
                images: images.len(),
                layout: "whole camera",
                installed,
            }),
            Err(error) => Err(format!("{}: {error}", path.display())),
        };
    }
    let options = BootOptions {
        cmdline: Some(
            request
                .cmdline
                .clone()
                .unwrap_or_else(|| BRINGUP_CMDLINE.to_owned()),
        ),
    };

    // Only a missing table is worth a second try: every other failure means
    // images already landed in DRAM and a retry would leave them mixed.
    if request.program.is_none() {
        match machine.boot_from_flash_at(&bytes, request.flash_base, &options) {
            Ok(images) => {
                return Ok(Loaded {
                    path,
                    images: images.len(),
                    layout: "flash image",
                    installed,
                });
            }
            Err(BootError::NoTable) => {}
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    match machine.boot_from_program_with(&bytes, &options) {
        Ok(images) => Ok(Loaded {
            path,
            images: images.len(),
            layout: "program partition",
            installed,
        }),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// The flash an install wrote, else a dump of the boot storage, else a
/// `program` partition written by `novem fw extract`.
pub(crate) fn discover(private: Option<&Path>) -> Option<PathBuf> {
    let root = private?;
    Some(CameraFiles::new(root).flash())
        .filter(|flash| flash.is_file())
        .or_else(|| first(&root.join("dumps/flash"), |name| name.ends_with(".bin")))
        .or_else(|| first(&root.join("extracted"), |name| name.contains("program")))
}

fn first(dir: &Path, wanted: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut found = Vec::new();
    collect(dir, &mut found);
    found.retain(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(&wanted)
    });
    found.sort();
    found.into_iter().next()
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            flash: Some(PathBuf::from("/nonexistent/flash.bin")),
            ..Request::default()
        }
    }

    #[test]
    fn a_missing_file_is_reported_with_its_path() {
        let mut machine = Machine::default();
        let error = load(&mut machine, &request(), None).unwrap_err();
        assert!(
            error.to_string().contains("/nonexistent/flash.bin"),
            "{error}"
        );
    }

    #[test]
    fn both_images_at_once_is_refused() {
        let mut machine = Machine::default();
        let both = Request {
            flash: Some(PathBuf::from("flash.bin")),
            program: Some(PathBuf::from("program.bin")),
            ..Request::default()
        };
        let error = load(&mut machine, &both, None).unwrap_err();
        assert!(error.to_string().contains("not both"));
    }

    #[test]
    fn nothing_to_boot_asks_for_an_install() {
        let mut machine = Machine::default();
        let error = load(&mut machine, &Request::default(), None).unwrap_err();
        assert_eq!(error, LoadError::Missing);
        assert!(error.to_string().contains("private/dumps/flash"), "{error}");
    }

    #[test]
    fn discovery_prefers_the_installed_flash() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let files = CameraFiles::new(root);
        std::fs::create_dir_all(root.join("dumps/flash")).unwrap();
        std::fs::write(root.join("dumps/flash/dump.bin"), [0u8; 8]).unwrap();
        std::fs::create_dir_all(files.flash().parent().unwrap()).unwrap();
        std::fs::write(files.flash(), [0u8; 8]).unwrap();
        assert_eq!(discover(Some(root)), Some(files.flash()));
    }

    #[test]
    fn discovery_prefers_a_flash_dump_over_extracted_partitions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("dumps/flash")).unwrap();
        std::fs::create_dir_all(root.join("extracted")).unwrap();
        std::fs::write(root.join("dumps/flash/dump.bin"), [0u8; 8]).unwrap();
        std::fs::write(root.join("extracted/05_program.bin"), [0u8; 8]).unwrap();
        assert_eq!(
            discover(Some(root)),
            Some(root.join("dumps/flash/dump.bin"))
        );
    }

    #[test]
    fn discovery_falls_back_to_an_extracted_program_partition() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("extracted")).unwrap();
        std::fs::write(root.join("extracted/05_program.bin"), [0u8; 8]).unwrap();
        assert_eq!(
            discover(Some(root)),
            Some(root.join("extracted/05_program.bin"))
        );
    }
}
