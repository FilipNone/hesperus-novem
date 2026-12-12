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
//! - 0x03: board ID in byte 1 and firmware version in bytes 2 (high) and 4
//!   (low), decoded at 0x11CC76D90. A firmware update reads them before it
//!   writes anything (0x11CB2E8D0): a different board stops it, and a
//!   different version makes it reflash the controller first.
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

use novem_core::Cycles;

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

/// What the controller reports to 0x03. Firmware 2.1 expects board 0x0F
/// (eep_fix +0x1800A) and ships controller firmware 1.05 (the USBCHARGE
/// partition's header +0x0A), so a camera on 2.1 has that version.
const BOARD_ID: u8 = 0x0F;
const FIRMWARE_VERSION: u16 = 0x0105;

/// Ladder levels, on the 12-bit scale. Released buttons pull the line up.
const LADDER: [u16; 5] = [0x000, 0x2E2, 0x688, 0x9A0, 0xC9A];
const RELEASED: u16 = 0xFFF;
/// Events the 0x56 poll reports. The application's poll handler
/// (0x11CC784A0) reads the input port with 0x15 on bit 0 and the clock
/// with 0x44 on bit 2; bits 1, 3 and 4 go back with a 0x57 command.
const EVENT_PORT: u8 = 1 << 0;
const EVENT_CLOCK: u8 = 1 << 2;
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

impl ClockTime {
    /// Seconds since 2000-01-01 00:00:00.
    pub fn seconds(self) -> i64 {
        let days = days_from_civil(i64::from(self.year), self.month, self.day)
            - days_from_civil(2000, 1, 1);
        days * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }

    /// The time `seconds` after 2000-01-01 00:00:00.
    pub fn from_seconds(seconds: i64) -> Self {
        let days = seconds.div_euclid(86_400) + days_from_civil(2000, 1, 1);
        let rest = seconds.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Self {
            year: year.clamp(0, i64::from(u16::MAX)) as u16,
            month,
            day,
            hour: (rest / 3600) as u8,
            minute: (rest / 60 % 60) as u8,
            second: (rest % 60) as u8,
        }
    }

    pub fn plus_seconds(self, seconds: i64) -> Self {
        Self::from_seconds(self.seconds() + seconds)
    }
}

/// Days since 1970-01-01 of a Gregorian date, after Howard Hinnant's
/// `days_from_civil`.
fn days_from_civil(year: i64, month: u8, day: u8) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The Gregorian date `days` after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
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
    /// The controller's real-time clock, and the machine cycle its last
    /// whole second started at.
    pub clock: ClockTime,
    pub clock_mark: Cycles,
    /// Machine time when the lines were last brought up to date.
    pub now: Cycles,
}

impl Default for PanelLines {
    fn default() -> Self {
        let mut lines = Self {
            port: PORT_IDLE,
            adc: [RELEASED; 16],
            events: EVENT_PORT,
            clock: ClockTime::default(),
            clock_mark: 0,
            now: 0,
        };
        lines.apply(&InputState::default());
        lines
    }
}

impl PanelLines {
    /// Moves the clock on to machine time `now`, at `hz` cycles a second.
    /// Each new second raises the clock event, which is the only time the
    /// application reads the clock after boot (0x11CC79110, 0x11CC9A4C0).
    pub fn tick(&mut self, now: Cycles, hz: u64) {
        self.now = now;
        let seconds = now.saturating_sub(self.clock_mark) / hz.max(1);
        if seconds > 0 {
            self.clock = self.clock.plus_seconds(seconds as i64);
            self.clock_mark += seconds * hz;
            self.events |= EVENT_CLOCK;
        }
    }

    /// Sets the pins from the body's controls. A change on the input port
    /// raises the event that makes the application read it again.
    pub fn apply(&mut self, input: &InputState) {
        let mut port = PORT_IDLE;
        if input.is_pressed(Button::MenuSet) {
            port &= !PORT_MENU_SET;
        }
        if port != self.port {
            self.events |= EVENT_PORT;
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
        let battery = super::power::battery_centivolts(input.battery);
        (self.adc[2], self.adc[3]) = super::power::controller_battery_inputs(battery);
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
                lines.clock_mark = lines.now;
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
            // Bulk writes of the same bank, seven bytes at a time; the
            // application's register cache sends them (0x11CC793C0).
            0x46..=0x48 => {
                let first = usize::from(command - 0x46) * 7;
                let count = (self.registers.len() - first).min(7);
                self.registers[first..first + count].copy_from_slice(&frame[1..=count]);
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
            0x03 => {
                let [high, low] = FIRMWARE_VERSION.to_be_bytes();
                answer[1] = BOARD_ID;
                answer[2] = high;
                answer[4] = low;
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
    fn the_clock_runs_and_can_be_set() {
        let lines: SharedPanelLines = Arc::default();
        let mut syscon = SystemController::new(lines.clone());
        let hz = 1000;
        lines.lock().unwrap().clock = ClockTime {
            year: 2024,
            month: 2,
            day: 28,
            hour: 23,
            minute: 59,
            second: 30,
        };
        lines.lock().unwrap().tick(29_400, hz);
        assert_eq!(
            send(&mut syscon, [0x44, 0, 0, 0, 0, 0, 0, 0]),
            [0x44, 23, 59, 59, 28, 2, 24, 0]
        );
        lines.lock().unwrap().tick(31_000, hz);
        assert_eq!(send(&mut syscon, [0x56, 0, 0, 0, 0, 0, 0, 0])[1] & 4, 4);
        assert_eq!(
            send(&mut syscon, [0x44, 0, 0, 0, 0, 0, 0, 0]),
            [0x44, 0, 0, 1, 29, 2, 24, 0],
            "leap day"
        );
        send(&mut syscon, [0x43, 6, 30, 0, 1, 1, 25, 0]);
        lines.lock().unwrap().tick(32_999, hz);
        assert_eq!(
            send(&mut syscon, [0x44, 0, 0, 0, 0, 0, 0, 0]),
            [0x44, 6, 30, 1, 1, 1, 25, 0]
        );
    }

    #[test]
    fn calendar_arithmetic_matches_known_dates() {
        let time = ClockTime {
            year: 2026,
            month: 12,
            day: 31,
            hour: 23,
            minute: 59,
            second: 59,
        };
        let next = time.plus_seconds(1);
        assert_eq!(
            (next.year, next.month, next.day, next.hour),
            (2027, 1, 1, 0)
        );
        assert_eq!(ClockTime::from_seconds(time.seconds()), time);
        assert_eq!(
            ClockTime::from_seconds(0),
            ClockTime {
                year: 2000,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0
            }
        );
    }

    #[test]
    fn the_register_file_keeps_masked_writes() {
        let mut syscon = SystemController::default();
        send(&mut syscon, [0x45, 0x0C, 0xFF, 0x24, 0, 0, 0, 0]);
        let file = send(&mut syscon, [0x4A, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(file[1 + 0x0C], 0x24);
    }

    #[test]
    fn it_reports_its_board_and_version() {
        let mut syscon = SystemController::default();
        let answer = send(&mut syscon, [0x03, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(answer, [0x03, 0x0F, 0x01, 0x00, 0x05, 0, 0, 0]);
    }

    #[test]
    fn bulk_writes_fill_the_bank_seven_bytes_at_a_time() {
        let mut syscon = SystemController::default();
        send(&mut syscon, [0x46, 1, 2, 0x82, 0x65, 5, 6, 7]);
        send(&mut syscon, [0x47, 8, 9, 10, 11, 12, 13, 14]);
        send(&mut syscon, [0x48, 15, 16, 17, 18, 19, 20, 0xEE]);
        let file = send(&mut syscon, [0x4A, 0, 0, 0, 0, 0, 0, 0]);
        let expected: Vec<u8> = [1, 2, 0x82, 0x65].into_iter().chain(5..=20).collect();
        assert_eq!(file[1..21], expected[..]);
    }
}
