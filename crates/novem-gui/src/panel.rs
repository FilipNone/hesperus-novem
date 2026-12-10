// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::collections::VecDeque;
use std::path::Path;

use eframe::egui::{self, Color32, Margin, RichText, Ui};
use novem_s9::card::{self, Entry};
use novem_s9::{Dial, Facing, InputEvent, InputState, Monitor, RunState, ShutterStage, Status};

const AMBER: Color32 = Color32::from_rgb(0xff, 0xbf, 0x00);
const GREEN: Color32 = Color32::from_rgb(0x57, 0xc2, 0x6a);
const RED: Color32 = Color32::from_rgb(0xff, 0x55, 0x4d);
const FLASH: Color32 = Color32::from_rgb(0x2a, 0x4a, 0x6a);
const FLASH_SECONDS: f64 = 0.8;
/// How tall the console view may get before it scrolls.
const CONSOLE_HEIGHT: f32 = 260.0;

#[derive(Debug, Clone, Copy)]
pub struct LogEntry {
    pub frame: u64,
    pub time: f64,
    pub event: InputEvent,
}

/// Everything the panel draws, gathered so the app can hand it over in one go.
pub struct View<'a> {
    pub status: &'a Status,
    pub input: &'a InputState,
    pub log: &'a VecDeque<LogEntry>,
    pub now: f64,
    pub photos: Option<&'a str>,
    /// Tail of the firmware's serial output.
    pub console: &'a mut String,
    /// Scroll offset that puts the newest line on the bottom edge, measured
    /// from the console's own layout.
    pub console_bottom: &'a mut f32,
    /// The image the machine is running.
    pub firmware: Option<&'a str>,
    /// Why there is no image to run.
    pub firmware_error: Option<&'a str>,
    /// The image came from a firmware install, so it can be removed.
    pub installed: bool,
    /// The install card is over the camera, so the panel needn't offer it.
    pub install_shown: bool,
    /// "Remove firmware" was clicked and waits for a yes or no.
    pub confirm_remove: bool,
    pub card: Option<CardView<'a>>,
}

/// The SD card as the panel shows it.
#[derive(Debug)]
pub struct CardView<'a> {
    pub root: &'a Path,
    pub entries: &'a [Entry],
    pub error: Option<&'a str>,
    /// A file just copied, and when, so its row can light up.
    pub fresh: Option<(&'a str, f64)>,
    /// A copy is running.
    pub copying: bool,
    pub slot: Slot,
}

/// Where the card is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    In,
    Out,
    /// Out to pick up changed files, on its way back in.
    Swapping,
}

/// Something clicked in the panel, for the app to carry out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Show the install card again.
    Install,
    /// Ask whether to remove the firmware.
    ConfirmRemove,
    KeepFirmware,
    RemoveFirmware,
    AddToCard,
    OpenCard,
    ChooseCard,
    RemoveFromCard(String),
    /// Put in a battery with this much charge.
    Battery(u8),
}

/// Draws the panel and returns what was clicked.
pub fn show(ui: &mut Ui, view: View<'_>) -> Vec<Ask> {
    let mut asks = Vec::new();
    let View {
        status,
        input,
        log,
        now,
        photos,
        console,
        console_bottom,
        firmware,
        firmware_error,
        installed,
        install_shown,
        confirm_remove,
        card,
    } = view;
    ui.add_space(8.0);
    heading(ui, "Machine");
    egui::Grid::new("novem-machine")
        .num_columns(2)
        .spacing([14.0, 4.0])
        .show(ui, |ui| {
            let (state, color) = match &status.run_state {
                RunState::NoFirmware => ("no firmware", AMBER),
                RunState::Running => ("running", GREEN),
                RunState::Halted(_) => ("halted", RED),
            };
            row(ui, "State", RichText::new(state).monospace().color(color));
            ui.label(RichText::new("Firmware").weak());
            match firmware {
                Some(firmware) => {
                    ui.label(value(firmware.to_owned()));
                }
                None if install_shown => {
                    ui.label(value("not installed".to_owned()));
                }
                None => {
                    if ui
                        .link("Install…")
                        .on_hover_text("Install Panasonic's firmware download")
                        .clicked()
                    {
                        asks.push(Ask::Install);
                    }
                }
            }
            ui.end_row();
            row(ui, "Power", value(on_off(status.powered)));
            row(ui, "Frames", value(status.frames.to_string()));
            row(ui, "Cycles", value(status.cycles.to_string()));
            row(
                ui,
                "PC",
                value(status.pc.map_or("—".to_owned(), |pc| format!("{pc:#010x}"))),
            );
            let clock = status.clock;
            row(
                ui,
                "Clock",
                value(format!(
                    "{}-{:02}-{:02} {:02}:{:02}:{:02}",
                    clock.year, clock.month, clock.day, clock.hour, clock.minute, clock.second
                )),
            );
            ui.label(RichText::new("Battery").weak());
            let mut percent = input.battery;
            if ui
                .add(egui::Slider::new(&mut percent, 0..=100).suffix(" %"))
                .on_hover_text("Charge of the battery in the camera")
                .changed()
            {
                asks.push(Ask::Battery(percent));
            }
            ui.end_row();
            row(ui, "Regions", value(status.regions.len().to_string()));
            row(ui, "Unmapped", value(status.unmapped_accesses.to_string()));
            let body = if photos.is_some() {
                "plain drawing"
            } else {
                "photos"
            };
            row(ui, "Body", value(body));
        });
    if let Some(reason) = photos {
        ui.label(
            RichText::new(format!(
                "Photos not used: {reason}. See docs/private-folder.md."
            ))
            .small()
            .weak(),
        );
    }
    if let Some(reason) = firmware_error {
        ui.label(RichText::new(reason).small().color(RED));
    }
    if let RunState::Halted(reason) = &status.run_state {
        ui.label(RichText::new(reason).small().color(RED));
    }
    if installed {
        remove_firmware(
            ui,
            firmware.unwrap_or("the firmware"),
            confirm_remove,
            &mut asks,
        );
    }

    if let Some(card) = card {
        ui.separator();
        card_section(ui, &card, now, &mut asks);
    }

    ui.separator();
    heading(ui, "Console");
    // A boot log is read from the end, so the view stays on the newest line
    // rather than wherever it happened to be left.
    let output = egui::ScrollArea::vertical()
        .id_salt("novem-console")
        .auto_shrink([false, false])
        .vertical_scroll_offset(*console_bottom)
        .max_height(CONSOLE_HEIGHT)
        .show(ui, |ui| {
            if console.is_empty() {
                ui.label(RichText::new("—").weak());
                return;
            }
            ui.add(
                egui::TextEdit::multiline(console)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .interactive(false),
            );
        });
    *console_bottom = (output.content_size.y - output.inner_rect.height()).max(0.0);

    ui.separator();
    heading(ui, "Input");
    egui::Grid::new("novem-input")
        .num_columns(2)
        .spacing([14.0, 4.0])
        .show(ui, |ui| {
            let pressed: Vec<&str> = input.pressed().map(|b| b.label()).collect();
            let pressed = if pressed.is_empty() {
                "—".to_owned()
            } else {
                pressed.join(", ")
            };
            row(ui, "Pressed", value(pressed));
            row(ui, "Shutter", value(stage_name(input.shutter)));
            let mode = format!("{} · {}", input.mode_dial.short(), input.mode_dial.label());
            row(ui, "Mode", value(mode));
            row(ui, "Front dial", value(format!("{:+}", input.front_dial)));
            row(
                ui,
                "Control dial",
                value(format!("{:+}", input.control_dial)),
            );
            let touch = input
                .touch
                .map_or("—".to_owned(), |(x, y)| format!("{x}, {y}"));
            row(ui, "Touch", value(touch));
            row(ui, "Monitor", value(monitor(input.monitor)));
        });

    ui.separator();
    heading(ui, "Events");
    egui::ScrollArea::vertical()
        .id_salt("novem-events")
        .auto_shrink(false)
        .show(ui, |ui| {
            if log.is_empty() {
                ui.label(RichText::new("—").weak());
            }
            for entry in log {
                let fresh = (1.0 - (now - entry.time) / FLASH_SECONDS).clamp(0.0, 1.0) as f32;
                egui::Frame::NONE
                    .fill(FLASH.gamma_multiply(fresh))
                    .corner_radius(3)
                    .inner_margin(Margin::symmetric(4, 1))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let frame = format!("{:>7}", entry.frame);
                            ui.label(RichText::new(frame).monospace().weak());
                            ui.label(RichText::new(describe(entry.event)).monospace());
                        });
                    });
            }
        });
    asks
}

fn remove_firmware(ui: &mut Ui, name: &str, confirm: bool, asks: &mut Vec<Ask>) {
    if !confirm {
        if ui
            .small_button("Remove firmware")
            .on_hover_text("Empty the camera's flash, as it was before the install")
            .clicked()
        {
            asks.push(Ask::ConfirmRemove);
        }
        return;
    }
    ui.label(
        RichText::new(format!(
            "Remove {name}? The camera's flash goes back to empty."
        ))
        .color(AMBER),
    );
    ui.horizontal(|ui| {
        if ui
            .small_button(RichText::new("Remove").color(RED))
            .clicked()
        {
            asks.push(Ask::RemoveFirmware);
        }
        if ui.small_button("Keep").clicked() {
            asks.push(Ask::KeepFirmware);
        }
    });
}

fn card_section(ui: &mut Ui, card: &CardView<'_>, now: f64, asks: &mut Vec<Ask>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("SD card").strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("Change…")
                .on_hover_text("Use another folder as the SD card")
                .clicked()
            {
                asks.push(Ask::ChooseCard);
            }
            if ui
                .small_button("Open")
                .on_hover_text("Show the card's files in your file manager")
                .clicked()
            {
                asks.push(Ask::OpenCard);
            }
        });
    });
    ui.label(RichText::new(short_path(card.root)).small().weak())
        .on_hover_text(card.root.display().to_string());
    ui.horizontal(|ui| match card.slot {
        Slot::In => {
            ui.label(RichText::new("● In the camera").small().color(GREEN));
        }
        Slot::Out => {
            ui.label(RichText::new("○ Not in the camera").small().weak());
        }
        Slot::Swapping => {
            ui.spinner();
            ui.label(
                RichText::new("Putting the card back in with the new files…")
                    .small()
                    .weak(),
            );
        }
    });
    if let Some(error) = card.error {
        ui.label(RichText::new(error).small().color(RED));
    }
    if card.entries.is_empty() {
        ui.label(RichText::new("Empty").weak());
    }
    for entry in card.entries {
        let fresh = card
            .fresh
            .filter(|(name, _)| *name == entry.name)
            .map_or(0.0, |(_, at)| {
                (1.0 - (now - at) / (FLASH_SECONDS * 3.0)).clamp(0.0, 1.0) as f32
            });
        egui::Frame::NONE
            .fill(FLASH.gamma_multiply(fresh))
            .corner_radius(3)
            .inner_margin(Margin::symmetric(4, 1))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| card_row(ui, entry, asks));
            });
    }
    let updates = card::body_updates(card.entries);
    if updates > 1 {
        ui.label(
            RichText::new(format!(
                "{updates} body updates on the card. The camera only updates with one, so remove the others."
            ))
            .small()
            .color(AMBER),
        );
    }
    ui.add_space(2.0);
    if card.copying {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Copying to the card…").weak());
        });
    } else if ui
        .button("Copy update to card…")
        .on_hover_text(
            "Put a newer firmware on the card, for the camera to update itself from its menu. Dropping the ZIP on the window works too.",
        )
        .clicked()
    {
        asks.push(Ask::AddToCard);
    }
}

fn card_row(ui: &mut Ui, entry: &Entry, asks: &mut Vec<Ask>) {
    let name = if entry.folder {
        format!("{}/", entry.name)
    } else {
        entry.name.clone()
    };
    ui.label(RichText::new(name).monospace());
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let Some(firmware) = &entry.firmware else {
            if !entry.folder {
                ui.label(RichText::new(size(entry.size)).weak().monospace());
            }
            return;
        };
        if ui
            .small_button("Remove")
            .on_hover_text("Delete it from the card")
            .clicked()
        {
            asks.push(Ask::RemoveFromCard(entry.name.clone()));
        }
        let version = firmware
            .version
            .as_deref()
            .map_or_else(String::new, |v| format!(" {v}"));
        if firmware.is_body_update() {
            ui.label(RichText::new(format!("{}{version} update", novem_s9::spec::MODEL)).color(GREEN))
                .on_hover_text(
                    "For MENU > Setup > Firmware Version > Firmware Update.\nThe emulator doesn't run the camera's menus yet.",
                );
        } else if let Some(model) = firmware.model_name.or(firmware.model_id.as_deref()) {
            ui.label(RichText::new(format!("{model} firmware")).color(AMBER))
                .on_hover_text("For another camera: this one won't use it");
        } else {
            ui.label(RichText::new(format!("lens firmware{version}")).weak());
        }
    });
}

/// The last two parts of a path, which is what fits.
fn short_path(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|p| p.to_string_lossy()).collect();
    match parts.len() {
        0..=2 => path.display().to_string(),
        n => format!("…/{}/{}", parts[n - 2], parts[n - 1]),
    }
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).strong());
    ui.add_space(2.0);
}

fn row(ui: &mut Ui, key: &str, value: RichText) {
    ui.label(RichText::new(key).weak());
    ui.label(value);
    ui.end_row();
}

fn value(text: impl Into<String>) -> RichText {
    RichText::new(text).monospace()
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn stage_name(stage: ShutterStage) -> &'static str {
    match stage {
        ShutterStage::Released => "released",
        ShutterStage::Half => "half",
        ShutterStage::Full => "full",
    }
}

fn describe(event: InputEvent) -> String {
    let (verb, arg) = match event {
        InputEvent::Press(b) => ("press", b.label().to_owned()),
        InputEvent::Release(b) => ("release", b.label().to_owned()),
        InputEvent::Shutter(stage) => ("shutter", stage_name(stage).to_owned()),
        InputEvent::Rotate { dial, detents } => {
            let name = match dial {
                Dial::Front => "front",
                Dial::Control => "control",
            };
            (name, format!("{detents:+}"))
        }
        InputEvent::ModeDial(mode) => ("mode", mode.short().to_owned()),
        InputEvent::Power(on) => ("power", on_off(on).to_owned()),
        InputEvent::Touch { x, y } => ("touch", format!("{x}, {y}")),
        InputEvent::TouchRelease => ("touch", "up".to_owned()),
        InputEvent::Monitor(m) => ("monitor", monitor(m)),
        InputEvent::Battery(percent) => ("battery", format!("{percent} %")),
    };
    format!("{verb:<8}{arg}")
}

pub fn monitor(m: Monitor) -> String {
    let facing = match m.facing() {
        Facing::Body => "body",
        Facing::Rear => "you",
        Facing::Front => "front",
        Facing::Up => "up",
        Facing::Down => "down",
        Facing::Left => "left",
        Facing::Right => "right",
    };
    format!("{:>3.0}° {:>4.0}° → {facing}", m.swing(), m.turn())
}
