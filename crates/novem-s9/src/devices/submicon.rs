// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The sub-microcontroller on USIO channel 5 (4 Mbaud, 8E1), which loader1
//! calls the PMIC. It holds the clock, reads most buttons and the mode dial,
//! and keeps a small register file across power cycles.
//!
//! The SoC is always the master. It sends 8-byte frames, `[cmd, p1..p7]`
//! with no checksum, and the controller answers with a fixed number of
//! bytes per command whose first byte echoes the command. The lengths come
//! from the application's request templates at 0x10FA6C720 in `app_image`;
//! loader1 treats a first byte of 0xFE as a refusal, and the application
//! drops any answer that doesn't echo the command.
//!
//! What the answers mean, from the application's reply handlers:
//! - 0x15: the input port, a 24-bit active-low word; bit 12 is MENU/SET.
//! - 0x17: byte 1 is the wake reason; 0 is a plain power-on.
//! - 0x44: the clock, binary hour, minute, second, day, month, year - 2000.
//! - 0x4A: the 20-byte register file.
//! - 0x4C 01: sixteen big-endian 12-bit ADC readings. Buttons sit on
//!   resistor ladders (channels 6, 10 and 11) and the mode dial on channels
//!   5 and 7; a level within 0xE0 of a ladder step counts as pressed.
//!   Channels 2 and 3 read the battery: the reply handler (0x11CC75660)
//!   scales them by 0.25 and 0.271 into tens of millivolts, and the battery
//!   code uses channel 3.
//! - 0x56: a pending-event byte; bit 0 makes the application re-read the
//!   input port. The application reads the port only then, and it keeps
//!   the screen dark until it has, so the controller comes up with the
//!   event already pending, the way the real camera shows its first-start
//!   prompt right after power-on.

use std::sync::{Arc, Mutex};

use super::uart::SerialPeer;
use crate::controls::{Button, InputState, ModeDial};

const COMMAND_LEN: usize = 8;

/// Answer length for a command byte, from the application's templates.
fn answer_len(command: u8, param: u8) -> usize {
    match command {
        0x03 | 0x0C | 0x14 | 0x44 => 8,
        0x41 => 1,
        0x4A => 24,
        0x4C if param == 1 => 36,
        0x52 => 16,
        0x59 => 32,
        _ => 4,
    }
}

/// Ladder levels, on the 12-bit scale. Released buttons pull the line up.
const LADDER: [u16; 5] = [0x000, 0x2E2, 0x688, 0x9A0, 0xC9A];
const RELEASED: u16 = 0xFFF;
/// 8.0 V on the two-cell battery, before the handler's scaling.
const BATTERY_2: u16 = 3200;
const BATTERY_3: u16 = 2952;
/// MENU/SET on the input port.
const PORT_MENU_SET: u32 = 1 << 12;
/// The application reads the port as active low.
const PORT_IDLE: u32 = 0x00FF_FFFF;

/// Calendar time the controller reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ClockTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl Default for ClockTime {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 1,
            day: 1,
            hour: 12,
            minute: 0,
            second: 0,
        }
    }
}

/// What the controller's pins see: the buttons, the mode dial and the
/// battery. The machine updates it as input arrives.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelLines {
    pub port: u32,
    pub adc: [u16; 16],
    /// Events waiting for the next 0x56 poll.
    pub events: u8,
    pub clock: ClockTime,
}

impl Default for PanelLines {
    fn default() -> Self {
        let mut lines = Self {
            port: PORT_IDLE,
            adc: [RELEASED; 16],
            events: 1,
            clock: ClockTime::default(),
        };
        lines.adc[2] = BATTERY_2;
        lines.adc[3] = BATTERY_3;
        lines.apply(&InputState::default());
        lines
    }
}

impl PanelLines {
    /// Sets the pins from the body's controls. A change on the input port
    /// raises the event that makes the application read it again.
    pub fn apply(&mut self, input: &InputState) {
        let mut port = PORT_IDLE;
        if input.is_pressed(Button::MenuSet) {
            port &= !PORT_MENU_SET;
        }
        if port != self.port {
            self.events |= 1;
        }
        self.port = port;
        let ladder = |buttons: &[(Button, usize)]| {
            buttons
                .iter()
                .find(|(button, _)| input.is_pressed(*button))
                .map_or(RELEASED, |(_, step)| LADDER[*step])
        };
        self.adc[10] = ladder(&[
            (Button::Left, 0),
            (Button::Down, 1),
            (Button::Right, 2),
            (Button::Up, 3),
        ]);
        self.adc[11] = ladder(&[
            (Button::CancelDelete, 0),
            (Button::Playback, 1),
            (Button::AfOn, 2),
        ]);
        self.adc[6] = ladder(&[(Button::QuickMenu, 0), (Button::Disp, 1), (Button::Lut, 2)]);
        let (five, seven) = match input.mode_dial {
            ModeDial::Custom1 => (Some(0), None),
            ModeDial::Custom2 => (Some(1), None),
            ModeDial::Custom3 => (Some(2), None),
            ModeDial::IntelligentAuto => (Some(3), None),
            ModeDial::Program => (Some(4), None),
            ModeDial::SlowQuick => (None, Some(0)),
            ModeDial::CreativeVideo => (None, Some(1)),
            ModeDial::Manual => (None, Some(2)),
            ModeDial::ShutterPriority => (None, Some(3)),
            ModeDial::AperturePriority => (None, Some(4)),
        };
        self.adc[5] = five.map_or(RELEASED, |step| LADDER[step]);
        self.adc[7] = seven.map_or(RELEASED, |step| LADDER[step]);
    }
}

pub type SharedPanelLines = Arc<Mutex<PanelLines>>;

#[derive(Debug)]
pub struct SystemController {
    frame: Vec<u8>,
    lines: SharedPanelLines,
    /// The register file commands 0x45 to 0x48 write and 0x4A reads.
    registers: [u8; 20],
    output_port: u8,
    trace: bool,
}

impl Default for SystemController {
    fn default() -> Self {
        Self::new(Arc::new(Mutex::new(PanelLines::default())))
    }
}

impl SystemController {
    pub fn new(lines: SharedPanelLines) -> Self {
        Self {
            frame: Vec::new(),
            lines,
            registers: [0; 20],
            output_port: 0,
            trace: std::env::var_os("NOVEM_TRACE_SYSCON").is_some(),
        }
    }

    fn answer(&mut self, frame: &[u8]) -> Vec<u8> {
        let command = frame[0];
        let mut answer = vec![0u8; answer_len(command, frame[1])];
        answer[0] = command;
        let Ok(mut lines) = self.lines.lock() else {
            return answer;
        };
        match command {
            0x15 => {
                answer[1] = lines.port as u8;
                answer[2] = (lines.port >> 8) as u8;
                answer[3] = (lines.port >> 16) as u8;
            }
            0x44 => {
                let clock = lines.clock;
                answer[1] = clock.hour;
                answer[2] = clock.minute;
                answer[3] = clock.second;
                answer[4] = clock.day;
                answer[5] = clock.month;
                answer[6] = clock.year.saturating_sub(2000) as u8;
            }
            0x43 => {
                lines.clock = ClockTime {
                    hour: frame[1],
                    minute: frame[2],
                    second: frame[3],
                    day: frame[4],
                    month: frame[5],
                    year: 2000 + u16::from(frame[6]),
                };
            }
            0x45 => {
                // Register index, value, mask.
                if let Some(register) = self.registers.get_mut(usize::from(frame[1])) {
                    *register = (*register & !frame[3]) | (frame[2] & frame[3]);
                }
            }
            0x4A => answer[1..21].copy_from_slice(&self.registers),
            0x4B => {
                if frame[1] == 1 {
                    self.output_port = (self.output_port & !frame[3]) | (frame[2] & frame[3]);
                }
                answer[1] = self.output_port;
            }
            0x4C if answer.len() == 36 => {
                for (index, value) in lines.adc.iter().enumerate() {
                    answer[1 + 2 * index] = (value >> 8) as u8;
                    answer[2 + 2 * index] = *value as u8;
                }
            }
            0x56 => {
                answer[1] = lines.events;
                lines.events = 0;
            }
            _ => {}
        }
        answer
    }
}

impl SerialPeer for SystemController {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: frame, registers, output_port)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => frame, registers, output_port)
    }

    fn receive(&mut self, byte: u8) -> Vec<u8> {
        self.frame.push(byte);
        if self.frame.len() < COMMAND_LEN {
            return Vec::new();
        }
        let frame = std::mem::take(&mut self.frame);
        let answer = self.answer(&frame);
        if self.trace {
            novem_core::diag::trace(format_args!("[syscon] {frame:02x?} -> {answer:02x?}"));
        }
        answer
    }

    fn reset(&mut self) {
        self.frame.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::InputEvent;

    fn send(syscon: &mut SystemController, frame: [u8; 8]) -> Vec<u8> {
        let mut answer = Vec::new();
        for byte in frame {
            answer = syscon.receive(byte);
        }
        answer
    }

    #[test]
    fn answers_echo_the_command_with_its_length() {
        let mut syscon = SystemController::default();
        for (frame, len) in [
            ([0x40, 1, 1, 0, 0, 0, 0, 0], 4),
            ([0x4A, 0, 0, 0, 0, 0, 0, 0], 24),
            ([0x4C, 1, 0, 0, 0, 0, 0, 0], 36),
            ([0x44, 0, 0, 0, 0, 0, 0, 0], 8),
        ] {
            let answer = send(&mut syscon, frame);
            assert_eq!(answer.len(), len);
            assert_eq!(answer[0], frame[0]);
        }
    }

    #[test]
    fn buttons_move_the_ladders_and_the_port() {
        let lines: SharedPanelLines = Arc::default();
        let mut syscon = SystemController::new(lines.clone());
        // Clear the power-on event.
        send(&mut syscon, [0x56, 0, 0, 0, 0, 0, 0, 0]);
        let adc = |answer: &[u8], channel: usize| {
            u16::from_be_bytes([answer[1 + 2 * channel], answer[2 + 2 * channel]])
        };
        let idle = send(&mut syscon, [0x4C, 1, 0, 0, 0, 0, 0, 0]);
        assert!(
            LADDER
                .iter()
                .all(|step| adc(&idle, 10).abs_diff(*step) >= 0xE0)
        );

        let mut input = InputState::default();
        input.apply(InputEvent::Press(Button::Up));
        input.apply(InputEvent::Press(Button::MenuSet));
        lines.lock().unwrap().apply(&input);
        let pressed = send(&mut syscon, [0x4C, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(adc(&pressed, 10), 0x9A0);
        let events = send(&mut syscon, [0x56, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(events[1] & 1, 1, "the port changed");
        let port = send(&mut syscon, [0x15, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(port[2] & 0x10, 0, "MENU/SET reads low");
        assert_eq!(send(&mut syscon, [0x56, 0, 0, 0, 0, 0, 0, 0])[1], 0);
    }

    #[test]
    fn the_port_is_read_once_after_power_on() {
        let mut syscon = SystemController::default();
        let events = send(&mut syscon, [0x56, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(events[1] & 1, 1);
        assert_eq!(send(&mut syscon, [0x56, 0, 0, 0, 0, 0, 0, 0])[1], 0);
    }

    #[test]
    fn the_register_file_keeps_masked_writes() {
        let mut syscon = SystemController::default();
        send(&mut syscon, [0x45, 0x0C, 0xFF, 0x24, 0, 0, 0, 0]);
        let file = send(&mut syscon, [0x4A, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(file[1 + 0x0C], 0x24);
    }
}
