// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! A latching register file for blocks that are only partly understood.
//! Registers read back what was written, like `StubDevice`, except for the
//! few the firmware is seen to depend on, which get a rule. Every rule must
//! cite its evidence where the block is mapped.

use std::collections::BTreeMap;

use novem_core::bus::AccessSize;
use novem_core::device::Device;

#[derive(Debug, Clone, Copy)]
pub enum Rule {
    /// Always reads as this value; writes are ignored.
    Fixed(u64),
    /// Stores `map(written)` instead of the written value.
    OnWrite(fn(u64) -> u64),
    /// Bits set in the mask clear when written as one, the usual interrupt
    /// status convention.
    WriteOneToClear(u64),
    /// Reads as a function of the other registers; writes are stored.
    Computed(fn(&RegisterFile) -> u64),
    /// Reads the register's value with the mask's bits cleared: request
    /// bits the hardware clears as soon as it has acted on them.
    SelfClearing(u64),
}

#[derive(Debug)]
pub struct RegisterFile {
    name: String,
    values: BTreeMap<u64, u64>,
    resets: Vec<(u64, u64)>,
    rules: BTreeMap<u64, Rule>,
    reads: BTreeMap<u64, u64>,
}

impl RegisterFile {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            values: BTreeMap::new(),
            resets: Vec::new(),
            rules: BTreeMap::new(),
            reads: BTreeMap::new(),
        }
    }

    /// Sets a register's value after reset.
    pub fn reset_value(mut self, offset: u64, value: u64) -> Self {
        self.resets.push((offset, value));
        self.values.insert(offset, value);
        self
    }

    pub fn rule(mut self, offset: u64, rule: Rule) -> Self {
        self.rules.insert(offset, rule);
        self
    }

    pub fn value(&self, offset: u64) -> u64 {
        self.values.get(&offset).copied().unwrap_or(0)
    }

    pub fn set_value(&mut self, offset: u64, value: u64) {
        self.values.insert(offset, value);
    }
}

impl Device for RegisterFile {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: values)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => values)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        *self.reads.entry(offset).or_default() += 1;
        let value = match self.rules.get(&offset) {
            Some(Rule::Fixed(value)) => *value,
            Some(Rule::Computed(read)) => read(self),
            Some(Rule::SelfClearing(mask)) => self.value(offset) & !mask,
            _ => self.value(offset),
        };
        value & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let value = value & size.mask();
        match self.rules.get(&offset).copied() {
            Some(Rule::Fixed(_)) => {}
            Some(Rule::OnWrite(map)) => {
                self.values.insert(offset, map(value));
            }
            Some(Rule::Computed(_)) | Some(Rule::SelfClearing(_)) => {
                self.values.insert(offset, value);
            }
            Some(Rule::WriteOneToClear(mask)) => {
                let current = self.value(offset);
                let kept = (value & !mask) | (current & mask & !value);
                self.values.insert(offset, kept);
            }
            None => {
                self.values.insert(offset, value);
            }
        }
    }

    fn reset(&mut self) {
        self.values.clear();
        for (offset, value) in &self.resets {
            self.values.insert(*offset, *value);
        }
    }

    fn describe(&self) -> Option<String> {
        let reset: BTreeMap<u64, u64> = self.resets.iter().copied().collect();
        let mut out = String::new();
        for (offset, value) in &self.values {
            if reset.get(offset).copied().unwrap_or(0) != *value {
                out.push_str(&format!("{offset:x}={value:#x} "));
            }
        }
        (!out.is_empty()).then(|| out + "\n")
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
    fn rules_shape_reads_and_writes() {
        let mut regs = RegisterFile::new("block")
            .reset_value(0x10, 2)
            .rule(0x10, Rule::OnWrite(|v| if v & 3 == 1 { 1 } else { 2 }))
            .rule(0x20, Rule::Fixed(0xABCD))
            .rule(0x30, Rule::WriteOneToClear(0xFF));
        assert_eq!(regs.read(0x10, AccessSize::Word), 2);
        regs.write(0x10, AccessSize::Word, 0);
        assert_eq!(regs.read(0x10, AccessSize::Word), 2);
        regs.write(0x10, AccessSize::Word, 1);
        assert_eq!(regs.read(0x10, AccessSize::Word), 1);
        regs.write(0x20, AccessSize::Word, 5);
        assert_eq!(regs.read(0x20, AccessSize::Word), 0xABCD);
        regs.set_value(0x30, 0x0F);
        regs.write(0x30, AccessSize::Word, 0x03);
        assert_eq!(regs.read(0x30, AccessSize::Word), 0x0C);
        regs.write(0x40, AccessSize::Word, 7);
        assert_eq!(regs.read(0x40, AccessSize::Word), 7);
        let mut regs = regs
            .rule(0x50, Rule::Computed(|r| r.value(0x40) << 4))
            .rule(0x60, Rule::SelfClearing(1));
        assert_eq!(regs.read(0x50, AccessSize::Word), 0x70);
        regs.write(0x60, AccessSize::Word, 3);
        assert_eq!(regs.read(0x60, AccessSize::Word), 2);
        regs.reset();
        assert_eq!(regs.read(0x10, AccessSize::Word), 2);
        assert_eq!(regs.read(0x40, AccessSize::Word), 0);
    }
}
