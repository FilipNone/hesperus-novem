// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The memory-mapped system counter (ARM CNTControlBase layout) that feeds
//! the cores' generic timers. The application reads CNTCV here, high word,
//! low word, high word again, and spins until it moves.

use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::sched::Cycles;

const CNTCR: u64 = 0x000;
const CNTSR: u64 = 0x004;
const CNTCV_LO: u64 = 0x008;
const CNTCV_HI: u64 = 0x00C;
const CNTFID0: u64 = 0x020;

#[derive(Debug)]
pub struct SystemCounter {
    name: String,
    cpu_hz: u64,
    frequency: u64,
    control: u32,
    now: Cycles,
}

impl SystemCounter {
    pub fn new(name: impl Into<String>, cpu_hz: u64, frequency: u64) -> Self {
        Self {
            name: name.into(),
            cpu_hz,
            frequency,
            // Enabled: the loader that runs before the application starts it.
            control: 1,
            now: 0,
        }
    }

    /// The count at machine cycle `now`, the same value CNTPCT_EL0 reads.
    pub fn count(&self) -> u64 {
        if self.cpu_hz == 0 {
            return 0;
        }
        (u128::from(self.now) * u128::from(self.frequency) / u128::from(self.cpu_hz)) as u64
    }
}

impl Device for SystemCounter {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: control, now)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => control, now)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let count = self.count();
        let value = match offset & !3 {
            CNTCR => u64::from(self.control),
            CNTSR => 0,
            CNTCV_LO if size == AccessSize::Double => count,
            CNTCV_LO => count & 0xFFFF_FFFF,
            CNTCV_HI => count >> 32,
            CNTFID0 => self.frequency,
            _ => 0,
        };
        value & size.mask()
    }

    fn write(&mut self, offset: u64, _size: AccessSize, value: u64) {
        if offset == CNTCR {
            self.control = value as u32 & 0x3;
        }
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        None
    }

    fn tick(&mut self, now: Cycles) {
        self.now = self.now.max(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_at_the_base_frequency() {
        let mut counter = SystemCounter::new("counter", 1_000_000_000, 24_000_000);
        counter.tick(1_000_000_000);
        assert_eq!(counter.read(CNTCV_LO, AccessSize::Word), 24_000_000);
        assert_eq!(counter.read(CNTCV_HI, AccessSize::Word), 0);
        assert_eq!(counter.read(CNTFID0, AccessSize::Word), 24_000_000);
        counter.tick(1_000_000_000 * 200);
        let full = counter.read(CNTCV_LO, AccessSize::Double);
        assert_eq!(full, 4_800_000_000);
        assert_eq!(counter.read(CNTCV_HI, AccessSize::Word), 1);
    }
}
