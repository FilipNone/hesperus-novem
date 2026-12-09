// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::collections::BTreeMap;

use crate::bus::AccessSize;
use crate::sched::Cycles;
use crate::state::{StateError, StateResult};

/// System memory as a bus-master device sees it.
pub trait DmaMemory {
    /// Fills `buf` from `addr`. False if any of it isn't memory.
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> bool;
    /// Copies `data` to `addr`. False if any of it isn't memory.
    fn write(&mut self, addr: u64, data: &[u8]) -> bool;
}

pub trait Device: Send + std::fmt::Debug {
    fn name(&self) -> &str;
    fn read(&mut self, offset: u64, size: AccessSize) -> u64;
    fn write(&mut self, offset: u64, size: AccessSize, value: u64);
    fn reset(&mut self) {}
    /// True for devices that implement [`Device::tick`] or bus-master
    /// transfers. The bus only visits these between slices, so a device
    /// that overrides either must return true here.
    fn is_active(&self) -> bool {
        false
    }

    /// The machine cycle of the next change an active device makes on its
    /// own, or `None` if none is coming. The machine skips idle time up to
    /// the earliest one, so a device that can't tell returns `Some(0)`.
    fn next_event(&self) -> Option<Cycles> {
        self.is_active().then_some(0)
    }
    /// Moves the device's clock to machine cycle `now`. The bus calls it
    /// before every access, and the machine once per slice, so time-driven
    /// devices can count and raise interrupts.
    fn tick(&mut self, _now: Cycles) {}
    /// Register offsets by read count, most read first, for bring-up
    /// diagnostics. Devices that don't count return nothing.
    fn hot_reads(&self) -> Vec<(u64, u64)> {
        Vec::new()
    }
    /// True when the device has bus-master transfers waiting for
    /// `run_dma`.
    fn dma_pending(&self) -> bool {
        false
    }
    /// Runs the device's waiting bus-master transfers. The bus calls it
    /// between slices, so a transfer completes some time after the register
    /// write that started it, as on hardware.
    fn run_dma(&mut self, _memory: &mut dyn DmaMemory) {}
    /// A short state summary for fault reports, if the device has one.
    fn describe(&self) -> Option<String> {
        None
    }
    /// Interrupt controllers expose their CPU interface registers through this.
    fn as_irq_controller(&mut self) -> Option<&mut dyn crate::irq::IrqController> {
        None
    }
    /// The device's state for a saved machine. Devices that can't save
    /// make the whole save fail.
    fn save_state(&self) -> StateResult<Vec<u8>> {
        Err(StateError::Unsupported(self.name().to_owned()))
    }
    /// Restores what [`Device::save_state`] returned, into a device built
    /// the same way.
    fn load_state(&mut self, _state: &[u8]) -> StateResult<()> {
        Err(StateError::Unsupported(self.name().to_owned()))
    }
}

/// Placeholder for a peripheral we don't understand yet. Reads return the
/// last value written to the same offset, and every access is counted, so
/// firmware polling loops show up in the stats.
#[derive(Debug, Clone, Default)]
pub struct StubDevice {
    name: String,
    registers: BTreeMap<u64, u64>,
    reads: BTreeMap<u64, u64>,
    writes: BTreeMap<u64, u64>,
}

impl StubDevice {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn preset(&mut self, offset: u64, value: u64) {
        self.registers.insert(offset, value);
    }

    pub fn read_counts(&self) -> &BTreeMap<u64, u64> {
        &self.reads
    }

    pub fn write_counts(&self) -> &BTreeMap<u64, u64> {
        &self.writes
    }
}

impl Device for StubDevice {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        *self.reads.entry(offset).or_default() += 1;
        self.registers.get(&offset).copied().unwrap_or(0) & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        *self.writes.entry(offset).or_default() += 1;
        self.registers.insert(offset, value & size.mask());
    }

    fn reset(&mut self) {
        self.registers.clear();
    }

    fn save_state(&self) -> StateResult<Vec<u8>> {
        crate::state::encode(&self.registers)
    }

    fn load_state(&mut self, state: &[u8]) -> StateResult<()> {
        self.registers = crate::state::decode(state)?;
        Ok(())
    }

    fn hot_reads(&self) -> Vec<(u64, u64)> {
        let mut hot: Vec<(u64, u64)> = self.reads.iter().map(|(o, c)| (*o, *c)).collect();
        hot.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        hot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_latches_and_counts() {
        let mut stub = StubDevice::new("timer");
        stub.preset(0x10, 0xFFFF_FFFF);
        assert_eq!(stub.read(0x10, AccessSize::Half), 0xFFFF);
        stub.write(0x4, AccessSize::Word, 7);
        assert_eq!(stub.read(0x4, AccessSize::Word), 7);
        assert_eq!(stub.read_counts()[&0x10], 1);
        assert_eq!(stub.write_counts()[&0x4], 1);
        stub.reset();
        assert_eq!(stub.read(0x4, AccessSize::Word), 0);
    }
}
