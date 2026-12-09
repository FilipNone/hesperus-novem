// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Physical controls on the S9 body, named after the owner's manual.

use crate::monitor::Monitor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub enum Button {
    ExposureComp,
    VideoRec,
    Lut,
    AfOn,
    QuickMenu,
    Playback,
    MenuSet,
    Disp,
    /// Cancel / Delete, also Fn1.
    CancelDelete,
    /// Up / ISO, also Fn7.
    Up,
    /// Right / White balance, also Fn8.
    Right,
    /// Down / Drive mode, also Fn9.
    Down,
    /// Left / AF mode, also Fn10.
    Left,
    LensRelease,
}

impl Button {
    pub const ALL: [Self; 14] = [
        Self::ExposureComp,
        Self::VideoRec,
        Self::Lut,
        Self::AfOn,
        Self::QuickMenu,
        Self::Playback,
        Self::MenuSet,
        Self::Disp,
        Self::CancelDelete,
        Self::Up,
        Self::Right,
        Self::Down,
        Self::Left,
        Self::LensRelease,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ExposureComp => "Exposure comp.",
            Self::VideoRec => "Video rec.",
            Self::Lut => "LUT",
            Self::AfOn => "AF ON",
            Self::QuickMenu => "Q",
            Self::Playback => "Playback",
            Self::MenuSet => "MENU/SET",
            Self::Disp => "DISP.",
            Self::CancelDelete => "Cancel / Delete",
            Self::Up => "Up / ISO",
            Self::Right => "Right / WB",
            Self::Down => "Down / Drive",
            Self::Left => "Left / AF mode",
            Self::LensRelease => "Lens release",
        }
    }

    pub fn fn_number(self) -> Option<u8> {
        match self {
            Self::CancelDelete => Some(1),
            Self::Up => Some(7),
            Self::Right => Some(8),
            Self::Down => Some(9),
            Self::Left => Some(10),
            _ => None,
        }
    }

    fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum ShutterStage {
    #[default]
    Released,
    Half,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Dial {
    /// Ring around the shutter button.
    Front,
    /// Rear wheel around the 4-way pad.
    Control,
}

/// Mode dial positions as listed in the spec sheet. The physical order on the
/// dial still needs checking against photos of the body.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum ModeDial {
    #[default]
    IntelligentAuto,
    Program,
    AperturePriority,
    ShutterPriority,
    Manual,
    CreativeVideo,
    SlowQuick,
    Custom1,
    Custom2,
    Custom3,
}

impl ModeDial {
    pub const ALL: [Self; 10] = [
        Self::IntelligentAuto,
        Self::Program,
        Self::AperturePriority,
        Self::ShutterPriority,
        Self::Manual,
        Self::CreativeVideo,
        Self::SlowQuick,
        Self::Custom1,
        Self::Custom2,
        Self::Custom3,
    ];

    pub fn short(self) -> &'static str {
        match self {
            Self::IntelligentAuto => "iA",
            Self::Program => "P",
            Self::AperturePriority => "A",
            Self::ShutterPriority => "S",
            Self::Manual => "M",
            Self::CreativeVideo => "CV",
            Self::SlowQuick => "S&Q",
            Self::Custom1 => "C1",
            Self::Custom2 => "C2",
            Self::Custom3 => "C3",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::IntelligentAuto => "Intelligent Auto",
            Self::Program => "Program AE",
            Self::AperturePriority => "Aperture Priority",
            Self::ShutterPriority => "Shutter Priority",
            Self::Manual => "Manual Exposure",
            Self::CreativeVideo => "Creative Video",
            Self::SlowQuick => "Slow & Quick",
            Self::Custom1 => "Custom 1",
            Self::Custom2 => "Custom 2",
            Self::Custom3 => "Custom 3",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    /// Turns the dial by `steps` positions. The dial wraps around.
    pub fn turned(self, steps: i32) -> Self {
        let len = Self::ALL.len() as i32;
        let idx = (self.index() as i32 + steps).rem_euclid(len);
        Self::ALL[idx as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub enum InputEvent {
    Press(Button),
    Release(Button),
    Shutter(ShutterStage),
    Rotate {
        dial: Dial,
        detents: i32,
    },
    ModeDial(ModeDial),
    Power(bool),
    /// Touch in LCD pixel coordinates.
    Touch {
        x: u16,
        y: u16,
    },
    TouchRelease,
    /// The monitor was moved by hand to this pose.
    Monitor(Monitor),
    /// A battery with this much charge, in percent, is in the camera.
    Battery(u8),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InputState {
    pressed: u32,
    pub shutter: ShutterStage,
    pub mode_dial: ModeDial,
    pub power: bool,
    pub front_dial: i64,
    pub control_dial: i64,
    pub touch: Option<(u16, u16)>,
    pub monitor: Monitor,
    /// Battery charge in percent.
    pub battery: u8,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            pressed: 0,
            shutter: ShutterStage::default(),
            mode_dial: ModeDial::default(),
            power: false,
            front_dial: 0,
            control_dial: 0,
            touch: None,
            monitor: Monitor::default(),
            battery: 100,
        }
    }
}

impl InputState {
    pub fn is_pressed(&self, button: Button) -> bool {
        self.pressed & button.bit() != 0
    }

    pub fn pressed(&self) -> impl Iterator<Item = Button> + '_ {
        Button::ALL.into_iter().filter(|&b| self.is_pressed(b))
    }

    /// Applies an event and reports whether anything changed.
    pub fn apply(&mut self, event: InputEvent) -> bool {
        let before = self.clone();
        match event {
            InputEvent::Press(b) => self.pressed |= b.bit(),
            InputEvent::Release(b) => self.pressed &= !b.bit(),
            InputEvent::Shutter(stage) => self.shutter = stage,
            InputEvent::Rotate { dial, detents } => {
                let counter = match dial {
                    Dial::Front => &mut self.front_dial,
                    Dial::Control => &mut self.control_dial,
                };
                *counter += i64::from(detents);
            }
            InputEvent::ModeDial(position) => self.mode_dial = position,
            InputEvent::Power(on) => {
                self.power = on;
                if !on {
                    self.pressed = 0;
                    self.shutter = ShutterStage::Released;
                    self.touch = None;
                }
            }
            InputEvent::Touch { x, y } => self.touch = Some((x, y)),
            InputEvent::TouchRelease => self.touch = None,
            InputEvent::Monitor(pose) => self.monitor = pose,
            InputEvent::Battery(percent) => self.battery = percent.min(100),
        }
        *self != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_have_distinct_bits() {
        let mut seen = 0u32;
        for b in Button::ALL {
            assert_eq!(seen & b.bit(), 0, "{b:?}");
            seen |= b.bit();
        }
    }

    #[test]
    fn press_release_and_power_off_clears() {
        let mut s = InputState::default();
        assert!(s.apply(InputEvent::Power(true)));
        assert!(s.apply(InputEvent::Press(Button::Lut)));
        assert!(!s.apply(InputEvent::Press(Button::Lut)));
        s.apply(InputEvent::Shutter(ShutterStage::Half));
        assert_eq!(s.pressed().collect::<Vec<_>>(), [Button::Lut]);
        s.apply(InputEvent::Power(false));
        assert_eq!(s.pressed().count(), 0);
        assert_eq!(s.shutter, ShutterStage::Released);
    }

    #[test]
    fn dials_accumulate_detents() {
        let mut s = InputState::default();
        s.apply(InputEvent::Rotate {
            dial: Dial::Control,
            detents: 3,
        });
        s.apply(InputEvent::Rotate {
            dial: Dial::Control,
            detents: -5,
        });
        assert_eq!(s.control_dial, -2);
        assert_eq!(s.front_dial, 0);
    }

    #[test]
    fn mode_dial_wraps() {
        assert_eq!(ModeDial::IntelligentAuto.turned(-1), ModeDial::Custom3);
        assert_eq!(ModeDial::Custom3.turned(1), ModeDial::IntelligentAuto);
        assert_eq!(ModeDial::Program.turned(3), ModeDial::Manual);
    }

    #[test]
    fn fn_numbers_follow_the_manual() {
        assert_eq!(Button::CancelDelete.fn_number(), Some(1));
        assert_eq!(Button::Up.fn_number(), Some(7));
        assert_eq!(Button::Left.fn_number(), Some(10));
        assert_eq!(Button::Lut.fn_number(), None);
    }
}
