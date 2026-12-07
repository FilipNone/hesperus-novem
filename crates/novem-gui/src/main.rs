// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

mod app;
mod camera;
mod keymap;
mod panel;
#[cfg(test)]
mod snapshot;

use eframe::egui;
use novem_s9::spec;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("Hesperus Novem — {}", spec::MODEL))
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([900.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Novem",
        options,
        Box::new(|cc| Ok(Box::new(app::NovemApp::new(cc)))),
    )
}
