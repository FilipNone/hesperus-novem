// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::collections::BTreeMap;

use crate::device::Device;
use crate::irq::IrqController;
use crate::memory::Memory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AccessSize {
    Byte,
    Half,
    Word,
    Double,
}

impl AccessSize {
    pub const fn bytes(self) -> usize {
        match self {
            Self::Byte => 1,
            Self::Half => 2,
            Self::Word => 4,
            Self::Double => 8,
        }
    }

    pub const fn mask(self) -> u64 {
        match self {
            Self::Double => u64::MAX,
            other => (1u64 << (other.bytes() * 8)) - 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AccessKind {
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnmappedPolicy {
    /// Unmapped accesses return an error. Use once the memory map is known.
    Fault,
    /// Unmapped reads return 0, writes are dropped, and both are recorded.
    /// This is the bring-up mode for an undocumented SoC.
    Log,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmappedRecord {
    pub addr: u64,
    pub kind: AccessKind,
    pub size: AccessSize,
    pub count: u64,
    pub last_value: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionInfo {
    pub name: String,
    pub start: u64,
    pub len: u64,
    pub kind: RegionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionKind {
    Ram,
    Rom,
    Device,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BusError {
    #[error("unmapped {kind:?} of {size:?} at {addr:#x}")]
    Unmapped {
        addr: u64,
        kind: AccessKind,
        size: AccessSize,
    },
    #[error("{size:?} access at {addr:#x} crosses the end of region '{region}'")]
    CrossesRegion {
        addr: u64,
        size: AccessSize,
        region: String,
    },
    #[error("write to read-only region '{region}' at {addr:#x}")]
    ReadOnly { addr: u64, region: String },
    #[error("region '{name}' at {start:#x}+{len:#x} overlaps '{other}'")]
    Overlap {
        name: String,
        start: u64,
        len: u64,
        other: String,
    },
    #[error("region '{name}' has zero length or wraps the address space")]
    BadRegion { name: String },
}

#[derive(Debug)]
enum Target {
    Memory(Memory),
    Device(Box<dyn Device>),
}

#[derive(Debug)]
struct Mapping {
    name: String,
    start: u64,
    end: u64,
    target: Target,
    reads: u64,
    writes: u64,
}

#[derive(Debug)]
pub struct Bus {
    mappings: Vec<Mapping>,
    policy: UnmappedPolicy,
    unmapped: BTreeMap<(u64, AccessKind), UnmappedRecord>,
    irq_controller_index: Option<usize>,
}

fn watch_range() -> Option<(u64, u64)> {
    static WATCH: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
    *WATCH.get_or_init(|| {
        let raw = std::env::var("NOVEM_WATCH_PA").ok()?;
        let (base, len) = match raw.split_once(':') {
            Some((base, len)) => (base, len),
            None => (raw.as_str(), "0x8"),
        };
        let base = u64::from_str_radix(base.trim_start_matches("0x"), 16).ok()?;
        let len = u64::from_str_radix(len.trim_start_matches("0x"), 16).ok()?;
        Some((base, len))
    })
}

impl Bus {
    pub fn new(policy: UnmappedPolicy) -> Self {
        Self {
            mappings: Vec::new(),
            policy,
            unmapped: BTreeMap::new(),
            irq_controller_index: None,
        }
    }

    pub fn policy(&self) -> UnmappedPolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: UnmappedPolicy) {
        self.policy = policy;
    }

    pub fn map_memory(
        &mut self,
        name: impl Into<String>,
        base: u64,
        memory: Memory,
    ) -> Result<(), BusError> {
        let len = memory.len() as u64;
        self.insert(name.into(), base, len, Target::Memory(memory))
    }

    pub fn map_device(
        &mut self,
        name: impl Into<String>,
        base: u64,
        len: u64,
        device: Box<dyn Device>,
    ) -> Result<(), BusError> {
        self.insert(name.into(), base, len, Target::Device(device))
    }

    /// The interrupt controller on the bus, if one is mapped. Cores reach it
    /// for the CPU interface registers.
    pub fn irq_controller_mut(&mut self) -> Option<&mut dyn IrqController> {
        if self.irq_controller_index.is_none() {
            let found = self.mappings.iter_mut().position(|m| match &mut m.target {
                Target::Device(device) => device.as_irq_controller().is_some(),
                Target::Memory(_) => false,
            });
            self.irq_controller_index = found;
        }
        let idx = self.irq_controller_index?;
        let Target::Device(device) = &mut self.mappings.get_mut(idx)?.target else {
            return None;
        };
        device.as_irq_controller()
    }

    /// A mapped device by name, for machine wiring and tests.
    pub fn device_mut(&mut self, name: &str) -> Option<&mut dyn Device> {
        let mapping = self.mappings.iter_mut().find(|m| m.name == name)?;
        match &mut mapping.target {
            Target::Device(device) => Some(device.as_mut()),
            Target::Memory(_) => None,
        }
    }

    fn insert(
        &mut self,
        name: String,
        start: u64,
        len: u64,
        target: Target,
    ) -> Result<(), BusError> {
        let Some(end) = start.checked_add(len).filter(|_| len > 0) else {
            return Err(BusError::BadRegion { name });
        };
        let idx = self.mappings.partition_point(|m| m.start < start);
        let neighbours = [idx.checked_sub(1), Some(idx)];
        for other in neighbours
            .into_iter()
            .flatten()
            .filter_map(|i| self.mappings.get(i))
        {
            if start < other.end && other.start < end {
                return Err(BusError::Overlap {
                    name,
                    start,
                    len,
                    other: other.name.clone(),
                });
            }
        }
        self.mappings.insert(
            idx,
            Mapping {
                name,
                start,
                end,
                target,
                reads: 0,
                writes: 0,
            },
        );
        Ok(())
    }

    fn find(&self, addr: u64) -> Option<usize> {
        let idx = self.mappings.partition_point(|m| m.start <= addr);
        let candidate = idx.checked_sub(1)?;
        (addr < self.mappings[candidate].end).then_some(candidate)
    }

    fn locate(&self, addr: u64, size: AccessSize) -> Result<Option<(usize, u64)>, BusError> {
        let Some(idx) = self.find(addr) else {
            return Ok(None);
        };
        let mapping = &self.mappings[idx];
        let last = addr.saturating_add(size.bytes() as u64 - 1);
        if last >= mapping.end {
            return Err(BusError::CrossesRegion {
                addr,
                size,
                region: mapping.name.clone(),
            });
        }
        Ok(Some((idx, addr - mapping.start)))
    }

    fn unmapped(
        &mut self,
        addr: u64,
        kind: AccessKind,
        size: AccessSize,
        value: Option<u64>,
    ) -> Result<u64, BusError> {
        match self.policy {
            UnmappedPolicy::Fault => Err(BusError::Unmapped { addr, kind, size }),
            UnmappedPolicy::Log => {
                let record = self.unmapped.entry((addr, kind)).or_insert(UnmappedRecord {
                    addr,
                    kind,
                    size,
                    count: 0,
                    last_value: None,
                });
                record.count += 1;
                record.size = record.size.max(size);
                if value.is_some() {
                    record.last_value = value;
                }
                Ok(0)
            }
        }
    }

    pub fn read(&mut self, addr: u64, size: AccessSize) -> Result<u64, BusError> {
        let Some((idx, offset)) = self.locate(addr, size)? else {
            return self.unmapped(addr, AccessKind::Read, size, None);
        };
        self.mappings[idx].reads += 1;
        let value = match &mut self.mappings[idx].target {
            Target::Memory(memory) => memory.read(offset, size).unwrap_or(0),
            Target::Device(device) => device.read(offset, size),
        };
        Ok(value & size.mask())
    }

    pub fn write(&mut self, addr: u64, size: AccessSize, value: u64) -> Result<(), BusError> {
        let value = value & size.mask();
        if let Some((base, len)) = watch_range()
            && addr >= base
            && addr < base + len
        {
            crate::diag::trace(format_args!(
                "watch write {addr:#x} <- {value:#x} size={:?}",
                size
            ));
        }
        let Some((idx, offset)) = self.locate(addr, size)? else {
            return self
                .unmapped(addr, AccessKind::Write, size, Some(value))
                .map(drop);
        };
        self.mappings[idx].writes += 1;
        let mapping = &mut self.mappings[idx];
        match &mut mapping.target {
            Target::Memory(memory) => {
                if memory.write(offset, size, value) {
                    Ok(())
                } else {
                    Err(BusError::ReadOnly {
                        addr,
                        region: mapping.name.clone(),
                    })
                }
            }
            Target::Device(device) => {
                device.write(offset, size, value);
                Ok(())
            }
        }
    }

    pub fn read_u8(&mut self, addr: u64) -> Result<u8, BusError> {
        self.read(addr, AccessSize::Byte).map(|v| v as u8)
    }

    pub fn read_u16(&mut self, addr: u64) -> Result<u16, BusError> {
        self.read(addr, AccessSize::Half).map(|v| v as u16)
    }

    pub fn read_u32(&mut self, addr: u64) -> Result<u32, BusError> {
        self.read(addr, AccessSize::Word).map(|v| v as u32)
    }

    pub fn read_u64(&mut self, addr: u64) -> Result<u64, BusError> {
        self.read(addr, AccessSize::Double)
    }

    pub fn write_u8(&mut self, addr: u64, value: u8) -> Result<(), BusError> {
        self.write(addr, AccessSize::Byte, value.into())
    }

    pub fn write_u16(&mut self, addr: u64, value: u16) -> Result<(), BusError> {
        self.write(addr, AccessSize::Half, value.into())
    }

    pub fn write_u32(&mut self, addr: u64, value: u32) -> Result<(), BusError> {
        self.write(addr, AccessSize::Word, value.into())
    }

    pub fn write_u64(&mut self, addr: u64, value: u64) -> Result<(), BusError> {
        self.write(addr, AccessSize::Double, value)
    }

    /// Copies a blob into RAM or ROM, e.g. a boot ROM or RAM dump.
    pub fn load(&mut self, addr: u64, bytes: &[u8]) -> Result<(), BusError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let Some(idx) = self.find(addr) else {
            return Err(BusError::Unmapped {
                addr,
                kind: AccessKind::Write,
                size: AccessSize::Byte,
            });
        };
        let mapping = &mut self.mappings[idx];
        let offset = addr - mapping.start;
        let loaded = match &mut mapping.target {
            Target::Memory(memory) => memory.load(offset, bytes),
            Target::Device(_) => false,
        };
        if loaded {
            Ok(())
        } else {
            Err(BusError::CrossesRegion {
                addr,
                size: AccessSize::Byte,
                region: mapping.name.clone(),
            })
        }
    }

    pub fn regions(&self) -> Vec<RegionInfo> {
        self.mappings
            .iter()
            .map(|m| RegionInfo {
                name: m.name.clone(),
                start: m.start,
                len: m.end - m.start,
                kind: match &m.target {
                    Target::Memory(mem) if mem.is_writable() => RegionKind::Ram,
                    Target::Memory(_) => RegionKind::Rom,
                    Target::Device(_) => RegionKind::Device,
                },
            })
            .collect()
    }

    /// Read and write counts per mapped region, for bring-up diagnostics.
    pub fn region_accesses(&self) -> Vec<(String, u64, u64, u64)> {
        self.mappings
            .iter()
            .map(|m| (m.name.clone(), m.start, m.reads, m.writes))
            .collect()
    }

    pub fn unmapped_accesses(&self) -> impl Iterator<Item = &UnmappedRecord> {
        self.unmapped.values()
    }

    pub fn unmapped_count(&self) -> usize {
        self.unmapped.len()
    }

    pub fn clear_unmapped_log(&mut self) {
        self.unmapped.clear();
    }

    pub fn reset_devices(&mut self) {
        for mapping in &mut self.mappings {
            if let Target::Device(device) = &mut mapping.target {
                device.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::StubDevice;

    fn bus() -> Bus {
        let mut bus = Bus::new(UnmappedPolicy::Fault);
        bus.map_memory("rom", 0x0000_0000, Memory::rom(vec![0xEE; 0x100]))
            .unwrap();
        bus.map_memory("ram", 0x1000_0000, Memory::ram(0x1000))
            .unwrap();
        bus.map_device(
            "stub",
            0x2000_0000,
            0x100,
            Box::new(StubDevice::new("stub")),
        )
        .unwrap();
        bus
    }

    #[test]
    fn routes_to_memory_and_devices() {
        let mut bus = bus();
        bus.write_u32(0x1000_0010, 0xDEAD_BEEF).unwrap();
        assert_eq!(bus.read_u32(0x1000_0010).unwrap(), 0xDEAD_BEEF);
        assert_eq!(bus.read_u8(0x0000_0005).unwrap(), 0xEE);
        bus.write_u32(0x2000_0004, 0x55).unwrap();
        assert_eq!(bus.read_u32(0x2000_0004).unwrap(), 0x55);
    }

    #[test]
    fn rom_write_is_an_error() {
        let mut bus = bus();
        assert!(matches!(
            bus.write_u8(0x10, 1),
            Err(BusError::ReadOnly { .. })
        ));
    }

    #[test]
    fn overlapping_regions_are_rejected() {
        let mut bus = bus();
        let err = bus
            .map_memory("dup", 0x1000_0800, Memory::ram(0x1000))
            .unwrap_err();
        assert!(matches!(err, BusError::Overlap { ref other, .. } if other == "ram"));
        let err = bus
            .map_memory("before", 0x0FFF_FF00, Memory::ram(0x200))
            .unwrap_err();
        assert!(matches!(err, BusError::Overlap { ref other, .. } if other == "ram"));
    }

    #[test]
    fn zero_length_and_wrapping_regions_are_rejected() {
        let mut bus = bus();
        assert!(matches!(
            bus.map_memory("empty", 0x5000_0000, Memory::ram(0)),
            Err(BusError::BadRegion { .. })
        ));
        assert!(matches!(
            bus.map_memory("wrap", u64::MAX, Memory::ram(2)),
            Err(BusError::BadRegion { .. })
        ));
    }

    #[test]
    fn access_crossing_region_end_fails() {
        let mut bus = bus();
        assert!(matches!(
            bus.read_u32(0x1000_0FFE),
            Err(BusError::CrossesRegion { .. })
        ));
    }

    #[test]
    fn fault_policy_reports_unmapped() {
        let mut bus = bus();
        assert_eq!(
            bus.read_u32(0x3000_0000),
            Err(BusError::Unmapped {
                addr: 0x3000_0000,
                kind: AccessKind::Read,
                size: AccessSize::Word
            })
        );
    }

    #[test]
    fn log_policy_records_unmapped_accesses() {
        let mut bus = bus();
        bus.set_policy(UnmappedPolicy::Log);
        assert_eq!(bus.read_u32(0x3000_0000).unwrap(), 0);
        bus.read_u16(0x3000_0000).unwrap();
        bus.write_u32(0x3000_0004, 0x1234).unwrap();
        let records: Vec<_> = bus.unmapped_accesses().cloned().collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].count, 2);
        assert_eq!(records[0].size, AccessSize::Word);
        assert_eq!(records[1].kind, AccessKind::Write);
        assert_eq!(records[1].last_value, Some(0x1234));
    }

    #[test]
    fn values_are_masked_to_access_size() {
        let mut bus = bus();
        bus.write(0x1000_0000, AccessSize::Byte, 0x1FF).unwrap();
        assert_eq!(bus.read_u16(0x1000_0000).unwrap(), 0x00FF);
    }

    #[test]
    fn load_copies_into_rom() {
        let mut bus = bus();
        bus.load(0x8, &[1, 2, 3, 4]).unwrap();
        assert_eq!(bus.read_u32(0x8).unwrap(), 0x0403_0201);
        assert!(bus.load(0xFE, &[0; 4]).is_err());
    }

    #[test]
    fn regions_are_sorted() {
        let bus = bus();
        let names: Vec<_> = bus.regions().into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["rom", "ram", "stub"]);
    }
}
