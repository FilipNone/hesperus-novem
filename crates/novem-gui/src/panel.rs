// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::collections::VecDeque;

use eframe::egui::{self, Color32, Margin, RichText, Ui};
use novem_s9::{Dial, Facing, InputEvent, InputState, Monitor, RunState, ShutterStage, Status};

const AMBER: Color32 = Color32::from_rgb(0xff, 0xbf, 0x00);
const GREEN: Color32 = Color32::from_rgb(0x57, 0xc2, 0x6a);
const RED: Color32 = Color32::from_rgb(0xff, 0x55, 0x4d);
const FLASH: Color32 = Color32::from_rgb(0x2a, 0x4a, 0x6a);
const FLASH_SECONDS: f64 = 0.8;

#[derive(Debug, Clone, Copy)]
pub struct LogEntry {
    pub frame: u64,
    pub time: f64,
    pub event: InputEvent,
}

pub fn show(
    ui: &mut Ui,
    status: &Status,
    input: &InputState,
    log: &VecDeque<LogEntry>,
    now: f64,
    photos: Option<&str>,
) {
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
            row(ui, "Power", value(on_off(status.powered)));
            row(ui, "Frames", value(status.frames.to_string()));
            row(ui, "Cycles", value(status.cycles.to_string()));
            row(
                ui,
                "PC",
                value(status.pc.map_or("—".to_owned(), |pc| format!("{pc:#010x}"))),
            );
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
    if let RunState::Halted(reason) = &status.run_state {
        ui.label(RichText::new(reason).small().color(RED));
    }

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
