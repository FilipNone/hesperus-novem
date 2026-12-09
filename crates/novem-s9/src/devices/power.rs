// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Power: the power ICs on I2C channel 1 and the battery the camera
//! measures.
//!
//! loader1 (0x08200704) sets up two of the power ICs from a table of
//! register and value pairs: fourteen at address 0x6B, then register 0x0C
//! again (0xE0 or 0xF0), then six at 0x66. The application's power IC
//! driver (`power_ic_v11_standard.c`, 0x11CB571E0 onwards) addresses 0x66,
//! 0x68 and 0x6B, rewrites register 0x0C of 0x6B, and only reads them back
//! in a debug path. What the registers do isn't known, so each IC is a
//! plain register file: the first byte of a write picks the register, and
//! data bytes and reads step through from there.
//!
//! The camera measures the battery itself, on the system controller's ADC
//! channels 2 and 3 and on channel 2 of the SoC's own ADC; see
//! [`battery_centivolts`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use super::i2c::I2cSlave;

/// The power ICs' addresses on I2C channel 1.
pub const POWER_IC_ADDRESSES: [u16; 3] = [0x66, 0x68, 0x6B];

#[derive(Debug)]
pub struct PowerIc {
    name: String,
    registers: Vec<u8>,
    pointer: u8,
    trace: bool,
}

impl PowerIc {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            registers: vec![0; 0x100],
            pointer: 0,
            trace: std::env::var_os("NOVEM_TRACE_I2C").is_some(),
        }
    }

    pub fn register(&self, index: u8) -> u8 {
        self.registers[usize::from(index)]
    }
}

impl I2cSlave for PowerIc {
    fn write(&mut self, bytes: &[u8]) -> bool {
        let Some((&pointer, data)) = bytes.split_first() else {
            return true;
        };
        self.pointer = pointer;
        for &byte in data {
            self.registers[usize::from(self.pointer)] = byte;
            self.pointer = self.pointer.wrapping_add(1);
        }
        if self.trace && !data.is_empty() {
            novem_core::diag::trace(format_args!(
                "[{}] {pointer:#04x} <- {data:02x?}",
                self.name
            ));
        }
        true
    }

    fn read(&mut self, len: usize) -> Option<Vec<u8>> {
        Some(
            (0..len)
                .map(|_| {
                    let byte = self.registers[usize::from(self.pointer)];
                    self.pointer = self.pointer.wrapping_add(1);
                    byte
                })
                .collect(),
        )
    }

    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::state::encode(&(
            novem_core::state::Blob(self.registers.clone()),
            self.pointer,
        ))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let registers: novem_core::state::Blob;
        (registers, self.pointer) = novem_core::state::decode(state)?;
        if registers.0.len() != self.registers.len() {
            return Err(novem_core::StateError::Mismatch(self.name.clone()));
        }
        self.registers = registers.0;
        Ok(())
    }
}

/// The battery's voltage in hundredths of a volt, shared between the parts
/// that measure it.
pub type SharedBattery = Arc<AtomicU16>;

pub fn shared_battery(percent: u8) -> SharedBattery {
    Arc::new(AtomicU16::new(battery_centivolts(percent)))
}

pub fn set_battery(battery: &SharedBattery, percent: u8) {
    battery.store(battery_centivolts(percent), Ordering::Relaxed);
}

/// Charge and voltage pairs for the two-cell battery. The application
/// counts bars down at 8.06, 7.75, 7.50, 7.14 and 6.78 V (the table at
/// 0x10FA4B470, read by 0x11C7A1960) and powers off below 6.43 V
/// (0x11C7A01A0), so the curve puts a bar every 20 percent and runs out
/// just under the cut-off. Full charge is 8.30 V.
const CURVE: [(u8, u16); 7] = [
    (0, 640),
    (5, 678),
    (20, 714),
    (40, 750),
    (60, 775),
    (80, 806),
    (100, 830),
];

/// The battery voltage at `percent` charge, in hundredths of a volt.
pub fn battery_centivolts(percent: u8) -> u16 {
    let percent = percent.min(100);
    let upper = CURVE
        .iter()
        .position(|&(at, _)| at >= percent)
        .unwrap_or(CURVE.len() - 1);
    if upper == 0 {
        return CURVE[0].1;
    }
    let (p0, v0) = CURVE[upper - 1];
    let (p1, v1) = CURVE[upper];
    let span = u32::from(p1 - p0);
    let into = u32::from(percent - p0);
    (u32::from(v0) + (u32::from(v1 - v0) * into + span / 2) / span) as u16
}

/// What the system controller's ADC reads for a battery at `centivolts`:
/// channel 2, which the application scales by 25 / 100, and channel 3,
/// scaled by 271 / 1000 (0x11CC75660).
pub fn controller_battery_inputs(centivolts: u16) -> (u16, u16) {
    let centivolts = u32::from(centivolts);
    let channel2 = centivolts * 4;
    let channel3 = (centivolts * 1000).div_ceil(271);
    (channel2.min(0xFFF) as u16, channel3.min(0xFFF) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_step_from_the_pointer() {
        let mut ic = PowerIc::new("pmic");
        assert!(ic.write(&[0x0C, 0xF0]));
        assert!(ic.write(&[0x02, 0x51, 0x03]));
        assert_eq!(ic.register(0x0C), 0xF0);
        assert_eq!(ic.register(0x03), 0x03);
        assert!(ic.write(&[0x02]));
        assert_eq!(ic.read(2), Some(vec![0x51, 0x03]));
    }

    #[test]
    fn the_curve_crosses_each_firmware_threshold() {
        assert_eq!(battery_centivolts(100), 830);
        assert_eq!(battery_centivolts(80), 806);
        assert_eq!(battery_centivolts(20), 714);
        assert!(battery_centivolts(0) < 643, "below the cut-off");
        assert!(battery_centivolts(1) >= 643, "still on");
        let mut last = 0;
        for percent in 0..=100 {
            let volts = battery_centivolts(percent);
            assert!(volts >= last);
            last = volts;
        }
    }

    #[test]
    fn controller_inputs_scale_back_to_the_voltage() {
        for centivolts in [640, 750, 800, 830] {
            let (two, three) = controller_battery_inputs(centivolts);
            assert_eq!(u32::from(two) * 25 / 100, u32::from(centivolts));
            assert_eq!(u32::from(three) * 271 / 1000, u32::from(centivolts));
        }
    }
}
