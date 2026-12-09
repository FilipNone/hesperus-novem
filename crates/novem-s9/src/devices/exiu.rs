// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! External interrupt unit: turns pin edges and levels into interrupts.
//!
//! The layout comes from the application's EXIU driver (`DD_EXIU_*`,
//! 0x11CE354A0 to 0x11CE360D0): EIMASK at 0x00, EIREQSTA at 0x08, EIREQCLR
//! at 0x10, EILVL at 0x14 and EIEDG at 0x18. Each of the unit's 16 inputs
//! has two request bits, `n` and `n + 16`, so one input can raise on both
//! edges. An input's two bits share one interrupt line.

use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;

use super::gpio::SharedPinInputs;

const EIMASK: u64 = 0x00;
const EIREQSTA: u64 = 0x08;
const EIREQCLR: u64 = 0x10;
const EILVL: u64 = 0x14;
const EIEDG: u64 = 0x18;

#[derive(Debug)]
pub struct Exiu {
    name: String,
    mask: u32,
    status: u32,
    level: u32,
    edge: u32,
    /// (input, pin) for the inputs wired to a known pin.
    wiring: Vec<(u32, u32)>,
    pins: SharedPinInputs,
    last: Vec<bool>,
    lines: SharedIrqLines,
    /// Interrupt ID of input 0; input `n` is `first_irq + n`.
    first_irq: u32,
    /// The pending bits last driven onto the lines.
    driven: Option<u32>,
}

impl Exiu {
    pub fn new(
        name: impl Into<String>,
        wiring: Vec<(u32, u32)>,
        pins: SharedPinInputs,
        lines: SharedIrqLines,
        first_irq: u32,
    ) -> Self {
        let last = vec![true; wiring.len()];
        Self {
            name: name.into(),
            mask: 0,
            status: 0,
            level: 0,
            edge: 0,
            wiring,
            pins,
            last,
            lines,
            first_irq,
            driven: None,
        }
    }

    /// Looks at the wired pins and latches the requests they make.
    fn sample(&mut self) {
        let pins = self.pins.lock().expect("pin inputs");
        for (index, &(input, pin)) in self.wiring.iter().enumerate() {
            let now = pins.get(pin).unwrap_or(true);
            let before = std::mem::replace(&mut self.last[index], now);
            for bit in [input, input + 16] {
                let high = self.level & (1 << bit) != 0;
                let fired = if self.edge & (1 << bit) != 0 {
                    before != now && now == high
                } else {
                    now == high
                };
                if fired {
                    self.status |= 1 << bit;
                }
            }
        }
        drop(pins);
        self.update();
    }

    fn update(&mut self) {
        let pending = self.status & !self.mask;
        if self.driven == Some(pending) {
            return;
        }
        self.driven = Some(pending);
        for input in 0..16 {
            let raised = pending & (1 << input | 1 << (input + 16)) != 0;
            self.lines.set(self.first_irq + input, raised);
        }
    }
}

impl Device for Exiu {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: mask, status, level, edge, last, driven)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        (
            self.mask,
            self.status,
            self.level,
            self.edge,
            self.last,
            self.driven,
        ) = novem_core::state::decode(state)?;
        if self.last.len() != self.wiring.len() {
            return Err(novem_core::StateError::Mismatch(format!(
                "{} has {} wired pins, the state {}",
                self.name,
                self.wiring.len(),
                self.last.len()
            )));
        }
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        self.sample();
        let value = match offset {
            EIMASK => self.mask,
            EIREQSTA => self.status & !self.mask,
            EILVL => self.level,
            EIEDG => self.edge,
            _ => 0,
        };
        u64::from(value) & size.mask()
    }

    fn write(&mut self, offset: u64, _size: AccessSize, value: u64) {
        let value = value as u32;
        match offset {
            EIMASK => self.mask = value,
            EIREQCLR => self.status &= !value,
            EILVL => self.level = value,
            EIEDG => self.edge = value,
            _ => {}
        }
        self.update();
    }

    fn reset(&mut self) {
        self.mask = 0;
        self.status = 0;
        self.level = 0;
        self.edge = 0;
        self.last.iter_mut().for_each(|l| *l = true);
        self.driven = None;
        self.update();
    }

    fn is_active(&self) -> bool {
        true
    }

    /// Pins only change when the machine applies its queued changes.
    fn next_event(&self) -> Option<novem_core::Cycles> {
        None
    }

    fn tick(&mut self, _now: novem_core::Cycles) {
        self.sample();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use novem_core::irq::IrqLines;

    #[test]
    fn a_falling_edge_raises_until_cleared() {
        let pins = SharedPinInputs::default();
        let lines = IrqLines::new();
        let mut exiu = Exiu::new("exiu", vec![(8, 141)], pins.clone(), lines.clone(), 91);
        // Bit 8 on the falling edge, bit 24 on the rising one.
        exiu.write(EIEDG, AccessSize::Word, 1 << 8 | 1 << 24);
        exiu.write(EILVL, AccessSize::Word, 1 << 24);
        pins.lock().unwrap().set(141, true);
        exiu.tick(0);
        assert!(!lines.level(99));
        pins.lock().unwrap().set(141, false);
        exiu.tick(1);
        assert!(lines.level(99));
        assert_eq!(exiu.read(EIREQSTA, AccessSize::Word), 1 << 8);
        exiu.write(EIREQCLR, AccessSize::Word, 1 << 8);
        assert!(!lines.level(99));
        pins.lock().unwrap().set(141, true);
        exiu.tick(2);
        assert_eq!(exiu.read(EIREQSTA, AccessSize::Word), 1 << 24);
    }

    #[test]
    fn masked_requests_stay_quiet() {
        let pins = SharedPinInputs::default();
        let lines = IrqLines::new();
        let mut exiu = Exiu::new("exiu", vec![(8, 141)], pins.clone(), lines.clone(), 91);
        exiu.write(EIEDG, AccessSize::Word, 1 << 8 | 1 << 24);
        exiu.write(EIMASK, AccessSize::Word, 1 << 8 | 1 << 24);
        pins.lock().unwrap().set(141, false);
        exiu.tick(0);
        assert!(!lines.level(99));
    }
}
