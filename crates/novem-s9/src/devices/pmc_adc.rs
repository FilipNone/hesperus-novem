// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The always-on ADC at 0x0DFF5000 (`DD_PMC_ADC` in the application): eight
//! channels the SoC samples itself, next to the sixteen the system
//! controller reports over the UART.
//!
//! Layout from the application's driver (0x11CE1F7C0 onwards):
//! - +0x00 control: bits 7:0 select channels, bit 8 starts a conversion,
//!   bit 9 powers the converter.
//! - +0x04 and +0x08 configuration; +0x08 bits 9:8 read 1 in single mode.
//! - +0x0C status: bit 0 busy, bits 3:1 conversion flags. The interrupt
//!   handler (0x11CE1FC10) clears the flags by writing them as zero.
//! - +0x10 + 4n: channel n's result.
//! - +0x30 and +0x34: comparison thresholds; reset puts 0x3FF in +0x34,
//!   which suggests 10-bit results.
//!
//! A conversion finishes a short time after the start bit and raises
//! interrupt 394, the application's interrupt-table entry for this block.

use novem_core::Cycles;
use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;

const CONTROL: u64 = 0x00;
const STATUS: u64 = 0x0C;
const RESULTS: u64 = 0x10;
const START: u32 = 1 << 8;
const BUSY: u32 = 1 << 0;
const DONE: u32 = 1 << 3;
const FLAGS: u32 = 0xE;
/// Conversion time in machine cycles.
const CONVERSION_CYCLES: Cycles = 4_000;
/// Mid-scale on a 10-bit converter, for channels whose use isn't known.
const DEFAULT_LEVEL: u16 = 0x200;
/// Channel 2 is the battery in tens of millivolts: the battery code
/// (0x11C7A01A0) takes the lower of it and the system controller's scaled
/// battery reading, and powers off below 6.43 V.
const BATTERY_CHANNEL: usize = 2;

#[derive(Debug)]
pub struct PmcAdc {
    name: String,
    registers: [u32; 0x40],
    inputs: [u16; 8],
    lines: SharedIrqLines,
    irq: u32,
    battery: super::power::SharedBattery,
    now: Cycles,
    done_at: Option<Cycles>,
}

impl PmcAdc {
    pub fn new(
        name: impl Into<String>,
        lines: SharedIrqLines,
        irq: u32,
        battery: super::power::SharedBattery,
    ) -> Self {
        Self {
            name: name.into(),
            registers: [0; 0x40],
            inputs: [DEFAULT_LEVEL; 8],
            lines,
            irq,
            battery,
            now: 0,
            done_at: None,
        }
    }

    fn reg(&self, offset: u64) -> u32 {
        self.registers[(offset / 4) as usize]
    }

    fn set_reg(&mut self, offset: u64, value: u32) {
        self.registers[(offset / 4) as usize] = value;
    }

    fn update_line(&self) {
        self.lines.set(self.irq, self.reg(STATUS) & FLAGS != 0);
    }

    fn finish(&mut self) {
        let Some(due) = self.done_at else {
            return;
        };
        if self.now < due {
            return;
        }
        self.done_at = None;
        self.inputs[BATTERY_CHANNEL] = self.battery.load(std::sync::atomic::Ordering::Relaxed);
        let selected = self.reg(CONTROL) & 0xFF;
        for channel in 0..8u64 {
            if selected & (1 << channel) != 0 {
                let level = u32::from(self.inputs[channel as usize]);
                self.set_reg(RESULTS + 4 * channel, level);
            }
        }
        self.set_reg(CONTROL, self.reg(CONTROL) & !START);
        self.set_reg(STATUS, (self.reg(STATUS) & !BUSY) | DONE);
        self.update_line();
    }
}

impl Device for PmcAdc {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        let registers: &[u32] = &self.registers;
        novem_core::state::encode(&(registers, self.inputs, self.now, self.done_at))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let registers: Vec<u32>;
        (registers, self.inputs, self.now, self.done_at) = novem_core::state::decode(state)?;
        if registers.len() != self.registers.len() {
            return Err(novem_core::StateError::Mismatch(self.name.clone()));
        }
        self.registers.copy_from_slice(&registers);
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        if offset >= 0x100 {
            return 0;
        }
        let word = u64::from(self.reg(offset & !3));
        (word >> (8 * (offset & 3))) & size.mask()
    }

    fn write(&mut self, offset: u64, _size: AccessSize, value: u64) {
        if offset >= 0x100 {
            return;
        }
        let offset = offset & !3;
        let value = value as u32;
        match offset {
            CONTROL => {
                self.set_reg(CONTROL, value);
                if value & START != 0 && self.done_at.is_none() {
                    self.set_reg(STATUS, self.reg(STATUS) | BUSY);
                    self.done_at = Some(self.now + CONVERSION_CYCLES);
                }
            }
            STATUS => {
                let busy = self.reg(STATUS) & BUSY;
                self.set_reg(STATUS, (value & !BUSY) | busy);
                self.update_line();
            }
            // Results are read-only.
            0x10..=0x2C => {}
            _ => self.set_reg(offset, value),
        }
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        self.done_at
    }

    fn tick(&mut self, now: Cycles) {
        self.now = self.now.max(now);
        self.finish();
    }

    fn reset(&mut self) {
        self.registers = [0; 0x40];
        self.done_at = None;
        self.update_line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversion_fills_the_selected_channels_and_interrupts() {
        let lines = novem_core::irq::IrqLines::new();
        let battery = super::super::power::shared_battery(80);
        let mut adc = PmcAdc::new("adc", lines.clone(), 394, battery.clone());
        adc.write(CONTROL, AccessSize::Word, 0x200 | 0x05);
        adc.write(CONTROL, AccessSize::Word, 0x200 | 0x05 | u64::from(START));
        assert_eq!(adc.read(STATUS, AccessSize::Word) & 1, 1, "busy");
        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(STATUS, AccessSize::Word) & 1, 0);
        assert!(lines.level(394));
        assert_eq!(
            adc.read(RESULTS, AccessSize::Word),
            u64::from(DEFAULT_LEVEL)
        );
        assert_eq!(adc.read(RESULTS + 4, AccessSize::Word), 0);
        assert_eq!(adc.read(RESULTS + 8, AccessSize::Word), 806);
        // The handler writes the flags back as zero.
        let status = adc.read(STATUS, AccessSize::Word);
        adc.write(STATUS, AccessSize::Word, status & 0xFFF1);
        assert!(!lines.level(394));
    }
}
