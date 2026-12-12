// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! GPIO data registers in the pin controllers.
//!
//! The application's pin API (read 0x11D331730, write 0x11D331340) keeps
//! one 32-bit register per 16 pins, listed at 0x11E576A80: pins 0 to 47 at
//! 0x0DFFB000, +0x4 and +0xC (the always-on pin controller), pins 48 to
//! 399 at 0x0D151010 to 0x0D151064, and 400 to 415 at 0x0DFF4100.
//! A write sets the pins whose bit is set in the upper half to the lower
//! half's value, `(level | 0x10000) << bit`; a read gives one bit per pin
//! in the lower half.
//!
//! Pins with an outside level (buttons, sensors) read that level; the rest
//! read back what the firmware last drove. Other offsets in the block keep
//! whatever was written, like `StubDevice`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use novem_core::bus::AccessSize;
use novem_core::device::Device;

/// Levels driven onto pins from outside the SoC, by global pin number, and
/// the levels the firmware drives, for the board around the SoC to see.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct PinInputs {
    levels: BTreeMap<u32, bool>,
    driven: BTreeMap<u32, bool>,
    /// Pins the firmware has driven high since the outputs were released.
    raised: std::collections::BTreeSet<u32>,
}

impl PinInputs {
    pub fn set(&mut self, pin: u32, high: bool) {
        self.levels.insert(pin, high);
    }

    pub fn get(&self, pin: u32) -> Option<bool> {
        self.levels.get(&pin).copied()
    }

    /// The level the firmware last wrote to `pin`, if it ever did.
    pub fn driven(&self, pin: u32) -> Option<bool> {
        self.driven.get(&pin).copied()
    }

    /// Whether the firmware has driven `pin` high since power-up, even if
    /// it has dropped it again since.
    pub fn was_raised(&self, pin: u32) -> bool {
        self.raised.contains(&pin)
    }

    /// Forgets what the firmware drove, as a power cut does.
    pub fn release_outputs(&mut self) {
        self.driven.clear();
        self.raised.clear();
    }
}

pub type SharedPinInputs = Arc<Mutex<PinInputs>>;

#[derive(Debug)]
pub struct GpioBlock {
    name: String,
    /// Data register offset and the first pin it holds.
    ports: Vec<(u64, u32)>,
    latch: BTreeMap<u64, u16>,
    regs: BTreeMap<u64, u64>,
    inputs: SharedPinInputs,
}

impl GpioBlock {
    pub fn new(name: impl Into<String>, ports: Vec<(u64, u32)>, inputs: SharedPinInputs) -> Self {
        Self {
            name: name.into(),
            ports,
            latch: BTreeMap::new(),
            regs: BTreeMap::new(),
            inputs,
        }
    }

    fn port(&self, offset: u64) -> Option<u32> {
        self.ports
            .iter()
            .find(|(port, _)| *port == offset)
            .map(|(_, first)| *first)
    }
}

impl Device for GpioBlock {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: latch, regs)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => latch, regs)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let value = match self.port(offset) {
            Some(first) => {
                let mut bits = self.latch.get(&offset).copied().unwrap_or(0);
                let inputs = self.inputs.lock().expect("pin inputs");
                for bit in 0..16 {
                    if let Some(high) = inputs.get(first + bit) {
                        bits = (bits & !(1 << bit)) | (u16::from(high) << bit);
                    }
                }
                u64::from(bits)
            }
            None => self.regs.get(&offset).copied().unwrap_or(0),
        };
        value & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let value = value & size.mask();
        if let Some(first) = self.port(offset) {
            let mask = (value >> 16) as u16;
            let bits = value as u16;
            let latch = self.latch.entry(offset).or_default();
            *latch = (*latch & !mask) | (bits & mask);
            let mut inputs = self.inputs.lock().expect("pin inputs");
            for bit in (0..16).filter(|bit| mask & (1 << bit) != 0) {
                let high = bits & (1 << bit) != 0;
                inputs.driven.insert(first + bit, high);
                if high {
                    inputs.raised.insert(first + bit);
                }
            }
        } else {
            self.regs.insert(offset, value);
        }
    }

    fn reset(&mut self) {
        self.latch.clear();
        self.regs.clear();
    }

    fn describe(&self) -> Option<String> {
        let mut out = String::new();
        for (offset, bits) in &self.latch {
            out.push_str(&format!("{offset:x}={bits:#06x} "));
        }
        (!out.is_empty()).then(|| out + "\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masked_writes_drive_only_the_selected_pins() {
        let inputs = SharedPinInputs::default();
        let mut gpio = GpioBlock::new("gpio", vec![(0x10, 48)], inputs.clone());
        gpio.write(0x10, AccessSize::Word, (1 | 0x10000) << 3);
        gpio.write(0x10, AccessSize::Word, (0x10000) << 5);
        assert_eq!(gpio.read(0x10, AccessSize::Word), 1 << 3);
        gpio.write(0x10, AccessSize::Word, 0x10000 << 3);
        assert_eq!(gpio.read(0x10, AccessSize::Word), 0);
        let inputs = inputs.lock().unwrap();
        assert_eq!(inputs.driven(48 + 3), Some(false));
        assert_eq!(inputs.driven(48 + 5), Some(false));
        assert_eq!(inputs.driven(48 + 4), None);
    }

    #[test]
    fn outside_levels_win_over_the_latch() {
        let inputs = SharedPinInputs::default();
        let mut gpio = GpioBlock::new("gpio", vec![(0x0, 0), (0x4, 16)], inputs.clone());
        inputs.lock().unwrap().set(18, true);
        assert_eq!(gpio.read(0x4, AccessSize::Word), 1 << 2);
        gpio.write(0x4, AccessSize::Word, 0x10000 << 2);
        assert_eq!(gpio.read(0x4, AccessSize::Word), 1 << 2);
        gpio.write(0x20, AccessSize::Word, 0x55);
        assert_eq!(gpio.read(0x20, AccessSize::Word), 0x55);
    }
}
