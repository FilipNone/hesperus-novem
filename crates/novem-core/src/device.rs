// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::collections::BTreeMap;

use crate::bus::AccessSize;

pub trait Device: Send + std::fmt::Debug {
    fn name(&self) -> &str;
    fn read(&mut self, offset: u64, size: AccessSize) -> u64;
    fn write(&mut self, offset: u64, size: AccessSize, value: u64);
    fn reset(&mut self) {}
    /// Interrupt controllers expose their CPU interface registers through this.
    fn as_irq_controller(&mut self) -> Option<&mut dyn crate::irq::IrqController> {
        None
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
