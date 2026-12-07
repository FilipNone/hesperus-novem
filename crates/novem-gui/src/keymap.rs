// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use eframe::egui::{Event, InputState, Key};
use novem_s9::{Button, Dial, ShutterStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Hold(Button),
    Shutter(ShutterStage),
    Rotate(Dial, i32),
    Mode(i32),
    Power,
    /// Moves the monitor to its next preset pose.
    Monitor,
}

impl Action {
    fn is_held(self) -> bool {
        matches!(self, Self::Hold(_) | Self::Shutter(_))
    }
}

pub const KEYMAP: &[(Key, Action)] = &[
    (Key::ArrowUp, Action::Hold(Button::Up)),
    (Key::ArrowRight, Action::Hold(Button::Right)),
    (Key::ArrowDown, Action::Hold(Button::Down)),
    (Key::ArrowLeft, Action::Hold(Button::Left)),
    (Key::Enter, Action::Hold(Button::MenuSet)),
    (Key::Backspace, Action::Hold(Button::CancelDelete)),
    (Key::Escape, Action::Hold(Button::CancelDelete)),
    (Key::Q, Action::Hold(Button::QuickMenu)),
    (Key::L, Action::Hold(Button::Lut)),
    (Key::A, Action::Hold(Button::AfOn)),
    (Key::P, Action::Hold(Button::Playback)),
    (Key::D, Action::Hold(Button::Disp)),
    (Key::E, Action::Hold(Button::ExposureComp)),
    (Key::R, Action::Hold(Button::VideoRec)),
    (Key::F, Action::Shutter(ShutterStage::Half)),
    (Key::Space, Action::Shutter(ShutterStage::Full)),
    (Key::OpenBracket, Action::Rotate(Dial::Control, -1)),
    (Key::CloseBracket, Action::Rotate(Dial::Control, 1)),
    (Key::Comma, Action::Rotate(Dial::Front, -1)),
    (Key::Period, Action::Rotate(Dial::Front, 1)),
    (Key::PageUp, Action::Mode(-1)),
    (Key::PageDown, Action::Mode(1)),
    (Key::O, Action::Power),
    (Key::M, Action::Monitor),
];

#[derive(Debug, Default)]
pub struct Keys {
    pub held: Vec<Action>,
    pub taps: Vec<Action>,
}

impl Keys {
    pub fn holds(&self, button: Button) -> bool {
        self.held.contains(&Action::Hold(button))
    }

    pub fn shutter(&self) -> ShutterStage {
        self.held
            .iter()
            .filter_map(|action| match action {
                Action::Shutter(stage) => Some(*stage),
                _ => None,
            })
            .max()
            .unwrap_or_default()
    }
}

pub fn read(input: &InputState) -> Keys {
    let mut keys = Keys::default();
    if input.modifiers.ctrl || input.modifiers.alt || input.modifiers.mac_cmd {
        return keys;
    }
    for &(key, action) in KEYMAP {
        if action.is_held() && input.keys_down.contains(&key) {
            keys.held.push(action);
        }
    }
    for event in &input.events {
        let Event::Key {
            key,
            pressed: true,
            repeat,
            ..
        } = event
        else {
            continue;
        };
        for &(_, action) in KEYMAP.iter().filter(|(k, _)| k == key) {
            if action.is_held() {
                if !keys.held.contains(&action) {
                    keys.held.push(action);
                }
            } else if !(*repeat && matches!(action, Action::Power | Action::Monitor)) {
                keys.taps.push(action);
            }
        }
    }
    keys
}

pub fn keys_for(matches: impl Fn(Action) -> bool) -> String {
    let names: Vec<&str> = KEYMAP
        .iter()
        .filter(|(_, action)| matches(*action))
        .map(|(key, _)| key.symbol_or_name())
        .collect();
    names.join("  ")
}
