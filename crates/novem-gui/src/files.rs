// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The desktop's own file dialog and file manager. Dialogs run on a thread so
//! the window keeps drawing, and the compositor never sees it hang.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use rfd::{AsyncFileDialog, FileHandle};

/// What a dialog is asking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Panasonic's download, to install.
    Install,
    /// Files holding the update keys.
    Keys,
    /// A download to copy onto the SD card.
    ToCard,
    /// A folder to use as the SD card.
    CardFolder,
}

/// A dialog that is open.
#[derive(Debug)]
pub struct Picker {
    pub want: Want,
    answer: Receiver<Vec<PathBuf>>,
}

impl Picker {
    /// Opens the dialog over `parent`.
    pub fn open(want: Want, parent: Option<&eframe::Frame>, start: Option<&Path>) -> Self {
        let mut dialog = AsyncFileDialog::new();
        if let Some(frame) = parent {
            dialog = dialog.set_parent(frame);
        }
        if let Some(dir) = start {
            dialog = dialog.set_directory(dir);
        }
        let firmware = |title: &str| {
            dialog
                .clone()
                .set_title(title)
                .add_filter(
                    "Panasonic firmware",
                    &["zip", "ZIP", "bin", "BIN", "plf", "PLF"],
                )
                .pick_file()
        };
        let answer = match want {
            Want::Install => wait_one(firmware("Choose the DC-S9 firmware to install")),
            Want::ToCard => wait_one(firmware("Choose an update to copy onto the SD card")),
            Want::Keys => wait_many(
                dialog
                    .set_title("Choose the files that hold the firmware keys")
                    .pick_files(),
            ),
            Want::CardFolder => wait_one(
                dialog
                    .set_title("Choose a folder to use as the SD card")
                    .pick_folder(),
            ),
        };
        Self { want, answer }
    }

    /// `Some` once the dialog has closed, with what was picked: nothing if
    /// it was cancelled.
    pub fn poll(&self) -> Option<Vec<PathBuf>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Vec::new()),
        }
    }
}

fn wait_one(
    dialog: impl Future<Output = Option<FileHandle>> + Send + 'static,
) -> Receiver<Vec<PathBuf>> {
    wait_many(async move { dialog.await.map(|file| vec![file]) })
}

fn wait_many(
    dialog: impl Future<Output = Option<Vec<FileHandle>>> + Send + 'static,
) -> Receiver<Vec<PathBuf>> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let picked = pollster::block_on(dialog)
            .unwrap_or_default()
            .iter()
            .map(|file| file.path().to_owned())
            .collect();
        let _ = tx.send(picked);
    });
    rx
}

/// Shows a folder in the desktop's file manager.
pub fn reveal(dir: &Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let dir = dir.to_owned();
    // Waited on in the background so it doesn't linger as a zombie.
    thread::spawn(move || {
        let _ = Command::new(program).arg(dir).status();
    });
}
