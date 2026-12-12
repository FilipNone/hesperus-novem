// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The camera installs Panasonic's update from an SD card, through its own
//! menu, the way a user would. Only one version of the firmware exists, so
//! the installed one is lowered first; the update's own checks all run.
//!
//! Needs an installed flash image (`private/camera/flash.bin`) and the same
//! version's update file in `private/firmware/body`, or `NOVEM_UPDATE`.
//! Screens along the way go to `target/firmware-update`.

use std::path::{Path, PathBuf};

use novem_core::sd::SdCard;
use novem_firmware::upd::Image;
use novem_s9::install::{
    installed_version, parse_version, set_installed_version, version_from_name,
};
use novem_s9::private::{self, CameraFiles};
use novem_s9::{Button, InputEvent, Machine};

/// Partitions the camera writes itself, which the update merges with what
/// is there or leaves alone: settings, logs and the LUT it builds at run
/// time.
const KEPT: [&str; 6] = [
    "eep_",
    "history",
    "lens_hist",
    "wifi_info",
    "menu_save",
    "lut_data",
];

/// Emulated time a key stays down, and the wait after it, in frames. Much
/// longer and the menu repeats the key.
const HOLD: u32 = 6;
const SETTLE: u32 = 30;

struct Camera {
    machine: Machine,
    shots: PathBuf,
    step: usize,
}

impl Camera {
    fn frames(&mut self, count: u32) {
        for _ in 0..count {
            self.machine.run_frame().expect("the camera runs");
        }
    }

    fn press(&mut self, button: Button, what: &str) {
        self.machine.send(InputEvent::Press(button));
        self.frames(HOLD);
        self.machine.send(InputEvent::Release(button));
        self.frames(SETTLE);
        self.shot(what);
    }

    fn shot(&mut self, what: &str) {
        self.machine.scan_out();
        let screen = self.machine.lcd();
        let path = self.shots.join(format!("{:02}-{what}.png", self.step));
        self.step += 1;
        image::save_buffer(
            path,
            screen.as_bytes(),
            screen.width() as u32,
            screen.height() as u32,
            image::ColorType::Rgba8,
        )
        .expect("screen saved");
    }

    /// The version the flash holds now.
    fn version(&self) -> Option<u16> {
        let nand = self.machine.flash()?.lock().ok()?;
        let view = nand.flash_view()?;
        let mut start = vec![0u8; 0x20_0000];
        view.read(0, &mut start);
        installed_version(&start)
    }
}

fn update_file(root: &Path) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("NOVEM_UPDATE") {
        return Some(path.into());
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(root.join("firmware/body"))
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| private::identify(path).is_ok_and(|found| found.model_name == Some("DC-S9")))
        .collect();
    found.sort();
    found.pop()
}

#[test]
#[ignore = "needs an installed flash image and Panasonic's update file; takes minutes"]
fn the_camera_updates_itself_from_the_card() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let Some(root) = private::find_root(manifest) else {
        println!("skipped: no private folder");
        return;
    };
    let (Ok(installed), Some(update)) = (
        std::fs::read(CameraFiles::new(&root).flash()),
        update_file(&root),
    ) else {
        println!("skipped: needs private/camera/flash.bin and an update file");
        return;
    };
    let name = update.file_name().unwrap().to_string_lossy().into_owned();
    let version = installed_version(&installed).expect("the flash has a version block");
    let offered = version_from_name(&name)
        .and_then(|text| parse_version(&text))
        .expect("the file name has a version");
    assert_eq!(offered, version, "{name} has to be the installed version");

    let mut flash = installed.clone();
    let lower = if version & 0xF0 != 0 {
        version - 0x10
    } else {
        version - 0x100
    };
    set_installed_version(&mut flash, lower).unwrap();

    let card = tempfile::tempdir().unwrap();
    std::fs::copy(&update, card.path().join(&name)).unwrap();
    let built = novem_s9::card_image::build(card.path()).unwrap();
    let shots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/firmware-update");
    let _ = std::fs::remove_dir_all(&shots);
    std::fs::create_dir_all(&shots).unwrap();

    let mut machine = Machine::default();
    machine.insert_card(SdCard::new(Box::new(built.store)));
    machine.send(InputEvent::Power(true));
    machine.boot_camera(&flash).unwrap();
    let mut camera = Camera {
        machine,
        shots,
        step: 0,
    };
    let started = std::time::Instant::now();

    // First boot: time zone, clock, the lens question.
    camera.frames(120);
    camera.shot("time-zone");
    for what in ["map", "clock", "clock-set"] {
        camera.press(Button::MenuSet, what);
    }
    camera.press(Button::Up, "hour");
    camera.press(Button::MenuSet, "clock-done");
    camera.press(Button::MenuSet, "lens-question");
    camera.press(Button::MenuSet, "live-view");

    // MENU > Setup > Others 1 > Firmware Version > Firmware Update.
    camera.press(Button::MenuSet, "menu");
    for _ in 0..3 {
        camera.press(Button::Down, "tab");
    }
    camera.press(Button::Right, "setup");
    for _ in 0..4 {
        camera.press(Button::Down, "page");
    }
    camera.press(Button::Right, "others-1");
    for _ in 0..6 {
        camera.press(Button::Down, "item");
    }
    camera.press(Button::MenuSet, "firmware-version");
    camera.press(Button::MenuSet, "firmware-update");
    // It reads the file's header off the card before it asks.
    camera.frames(150);
    camera.shot("start-update");
    camera.press(Button::Left, "yes");
    camera.press(Button::MenuSet, "updating");
    println!(
        "update started after {:.0} s",
        started.elapsed().as_secs_f64()
    );

    // The camera writes the flash, then resets the chip and starts again.
    let mut seconds = 0;
    while camera.version() != Some(version) {
        assert!(
            seconds < 600,
            "no new version after {seconds} emulated seconds"
        );
        camera.frames(60);
        seconds += 1;
    }
    println!(
        "version written after {seconds} emulated s, {:.0} s",
        started.elapsed().as_secs_f64()
    );
    camera.frames(60 * 20);
    camera.shot("restarted");
    println!("done after {:.0} s", started.elapsed().as_secs_f64());

    let after = {
        let nand = camera.machine.flash().unwrap().lock().unwrap();
        nand.export_image().expect("a partition table")
    };
    let bytes = std::fs::read(&update).unwrap();
    let image = Image::parse(&bytes).unwrap();
    let mut compared = 0;
    for partition in image.partitions.iter().filter(|p| p.size > 0) {
        if KEPT.iter().any(|kept| partition.name.starts_with(kept)) {
            continue;
        }
        let range = partition.dest_addr as usize..(partition.dest_addr + partition.size) as usize;
        assert!(
            after[range.clone()] == installed[range],
            "{} differs from a fresh install",
            partition.name
        );
        compared += 1;
    }
    assert!(compared > 30, "only {compared} partitions compared");
}
