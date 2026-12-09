// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The touch panel's controller: I2C channel 2, address 0x24, with its
//! interrupt on pin 0 (always-on EXIU input 0), low while a report waits.
//!
//! The protocol comes from the application's driver (`touch_panel_inx2.c`,
//! 0x11CCCF0E0 to 0x11CCD0B70). Its interrupt handler (0x11CCD05F0) runs
//! only while pin 0 reads low and reads two bytes, a little-endian report
//! length. The callback (0x11CCD04C0) takes length / 10 as the number of
//! touches and reads the whole report again from the start, at most 27
//! bytes. The parser (0x11CCCF860) finds two 10-byte touch records at
//! report bytes 7 and 17:
//! - byte 1: touch ID in bits 0 to 4 (0x1F is no touch), event in bits 5
//!   and 6 (1 down, 2 moved, 3 lifted) and tip in bit 7;
//! - bytes 2 to 5: x and y, little endian, in panel pixels (0 to 959 and 0
//!   to 639).
//!
//! That's the layout of Cypress's TrueTouch reports, which use 7-byte
//! headers: length, report ID 1, a timestamp and the record count. A read
//! with nothing waiting gets the empty report, length 2.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::gpio::SharedPinInputs;
use super::i2c::I2cSlave;

pub const TOUCH_ADDRESS: u16 = 0x24;
const HEADER_LEN: usize = 7;
const RECORD_LEN: usize = 10;
const REPORT_ID: u8 = 1;
const EMPTY_REPORT: [u8; 2] = [2, 0];

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Event {
    Down = 1,
    Moved = 2,
    Lifted = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Report {
    event: Event,
    x: u16,
    y: u16,
}

/// What the finger has done that the firmware hasn't read yet.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct TouchLink {
    reports: VecDeque<Report>,
    finger: Option<(u16, u16)>,
    timestamp: u16,
    /// Bytes of the front report read since the last start condition.
    cursor: usize,
}

pub type SharedTouchLink = Arc<Mutex<TouchLink>>;

impl TouchLink {
    /// The finger is on the panel at `(x, y)`.
    pub fn touch(&mut self, x: u16, y: u16) {
        let event = match self.finger {
            None => Event::Down,
            Some(at) if at == (x, y) => return,
            Some(_) => Event::Moved,
        };
        self.finger = Some((x, y));
        // A scan only reports where the finger is now.
        if event == Event::Moved
            && self.cursor == 0
            && let Some(last) = self.reports.back_mut()
            && last.event == Event::Moved
        {
            (last.x, last.y) = (x, y);
            return;
        }
        self.reports.push_back(Report { event, x, y });
    }

    /// The finger left the panel.
    pub fn release(&mut self) {
        if let Some((x, y)) = self.finger.take() {
            self.reports.push_back(Report {
                event: Event::Lifted,
                x,
                y,
            });
        }
    }

    /// Whether the interrupt line is pulled low.
    pub fn pending(&self) -> bool {
        !self.reports.is_empty()
    }

    fn report(&self) -> Vec<u8> {
        let Some(report) = self.reports.front() else {
            return EMPTY_REPORT.to_vec();
        };
        let len = HEADER_LEN + RECORD_LEN;
        let [len_lo, len_hi] = (len as u16).to_le_bytes();
        let [ts_lo, ts_hi] = self.timestamp.to_le_bytes();
        let tip = if report.event == Event::Lifted {
            0
        } else {
            0x80
        };
        let [x_lo, x_hi] = report.x.to_le_bytes();
        let [y_lo, y_hi] = report.y.to_le_bytes();
        let pressure = if tip == 0 { 0 } else { 0x40 };
        vec![
            len_lo,
            len_hi,
            REPORT_ID,
            ts_lo,
            ts_hi,
            1,
            0,
            0,
            tip | (report.event as u8) << 5,
            x_lo,
            x_hi,
            y_lo,
            y_hi,
            pressure,
            0x10,
            0x10,
            0,
        ]
    }
}

/// The controller as the I2C bus sees it. It drives the interrupt pin from
/// the link after every transfer.
#[derive(Debug)]
pub struct TouchPanel {
    link: SharedTouchLink,
    pins: SharedPinInputs,
    int_pin: u32,
}

impl TouchPanel {
    pub fn new(link: SharedTouchLink, pins: SharedPinInputs, int_pin: u32) -> Self {
        Self {
            link,
            pins,
            int_pin,
        }
    }
}

/// Sets the interrupt pin from what's waiting.
pub fn drive_int(link: &TouchLink, pins: &SharedPinInputs, int_pin: u32) {
    if let Ok(mut pins) = pins.lock()
        && pins.get(int_pin).is_some()
    {
        pins.set(int_pin, !link.pending());
    }
}

impl I2cSlave for TouchPanel {
    fn write(&mut self, _bytes: &[u8]) -> bool {
        true
    }

    fn read(&mut self, len: usize) -> Option<Vec<u8>> {
        let mut link = self.link.lock().ok()?;
        let report = link.report();
        let start = link.cursor;
        link.cursor += len;
        Some(
            (start..start + len)
                .map(|at| report.get(at).copied().unwrap_or(0))
                .collect(),
        )
    }

    fn stop(&mut self) {
        let Ok(mut link) = self.link.lock() else {
            return;
        };
        if link.pending() && link.cursor >= HEADER_LEN + RECORD_LEN {
            link.reports.pop_front();
            link.timestamp = link.timestamp.wrapping_add(1);
        }
        link.cursor = 0;
        drive_int(&link, &self.pins, self.int_pin);
    }

    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        let link = self
            .link
            .lock()
            .map_err(|_| novem_core::StateError::Format("touch link".into()))?;
        novem_core::state::encode(&*link)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let loaded: TouchLink = novem_core::state::decode(state)?;
        if let Ok(mut link) = self.link.lock() {
            *link = loaded;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::gpio::PinInputs;

    fn panel() -> (TouchPanel, SharedTouchLink, SharedPinInputs) {
        let link = SharedTouchLink::default();
        let pins: SharedPinInputs = Arc::new(Mutex::new(PinInputs::default()));
        pins.lock().unwrap().set(0, true);
        (TouchPanel::new(link.clone(), pins.clone(), 0), link, pins)
    }

    fn read_report(panel: &mut TouchPanel) -> Vec<u8> {
        let head = panel.read(2).unwrap();
        panel.stop();
        let len = usize::from(u16::from_le_bytes([head[0], head[1]]));
        let report = panel.read(len.min(27)).unwrap();
        panel.stop();
        report
    }

    #[test]
    fn a_tap_reads_as_down_then_lifted() {
        let (mut panel, link, pins) = panel();
        assert_eq!(read_report(&mut panel), [2, 0]);
        link.lock().unwrap().touch(700, 600);
        link.lock().unwrap().release();
        drive_int(&link.lock().unwrap(), &pins, 0);
        assert_eq!(pins.lock().unwrap().get(0), Some(false));

        let down = read_report(&mut panel);
        assert_eq!(down.len(), 17);
        assert_eq!(usize::from(down[0]) / 10, 1, "one touch");
        assert_eq!(down[8], 0x80 | 1 << 5);
        assert_eq!(u16::from_le_bytes([down[9], down[10]]), 700);
        assert_eq!(u16::from_le_bytes([down[11], down[12]]), 600);
        assert_eq!(pins.lock().unwrap().get(0), Some(false), "lift waits");

        let lifted = read_report(&mut panel);
        assert_eq!(lifted[8], 3 << 5);
        assert_eq!(pins.lock().unwrap().get(0), Some(true));
        assert_eq!(read_report(&mut panel), [2, 0]);
    }

    #[test]
    fn moves_merge_until_read() {
        let (mut panel, link, _) = panel();
        {
            let mut link = link.lock().unwrap();
            link.touch(10, 10);
            link.touch(20, 10);
            link.touch(30, 10);
        }
        read_report(&mut panel);
        let moved = read_report(&mut panel);
        assert_eq!(moved[8], 0x80 | 2 << 5);
        assert_eq!(u16::from_le_bytes([moved[9], moved[10]]), 30);
        assert!(!link.lock().unwrap().pending());
    }
}
