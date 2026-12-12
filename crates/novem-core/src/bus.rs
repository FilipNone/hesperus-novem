// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::collections::BTreeMap;

use crate::device::{Device, DmaMemory};
use crate::irq::IrqController;
use crate::memory::{Memory, MemoryImage};
use crate::sched::Cycles;
use crate::state::{Blob, StateError, StateResult};

/// What [`Bus::save_state`] keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BusState {
    memories: Vec<(String, MemoryImage)>,
    devices: Vec<(String, Blob)>,
    latched: Vec<(u64, u8)>,
    now: Cycles,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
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
    /// Like `Log`, but unmapped addresses keep what was written to them, the
    /// way `StubDevice` does, so write-then-poll-for-the-same-value loops in
    /// blocks nobody has modelled yet complete.
    Latch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmappedRecord {
    pub addr: u64,
    pub kind: AccessKind,
    pub size: AccessSize,
    pub count: u64,
    pub last_value: Option<u64>,
    /// Machine time of the first and the last access.
    pub first_at: Cycles,
    pub last_at: Cycles,
    /// Program counter of the last access.
    pub last_pc: u64,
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

struct BusDma<'a> {
    bus: &'a mut Bus,
}

impl DmaMemory for BusDma<'_> {
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> bool {
        self.bus.read_block(addr, buf).is_ok()
    }

    fn write(&mut self, addr: u64, data: &[u8]) -> bool {
        self.bus.load(addr, data).is_ok()
    }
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
    /// Machine time of the access in progress.
    now: Cycles,
    /// Bytes written to unmapped addresses, under the `Latch` policy.
    latched: std::collections::HashMap<u64, u8>,
    /// Program counter of the instruction making the access, for
    /// diagnostics.
    pc: u64,
    /// Device reads by address: count and the last program counter.
    device_reads: AddrMap<(u64, u64)>,
    /// The mapping that answered the last lookup, tried first.
    last_hit: std::cell::Cell<usize>,
    /// The last memory mapping hit, tried second, so device accesses don't
    /// push RAM out of the fast path.
    last_memory: std::cell::Cell<usize>,
    /// Changes whenever a mapping comes or goes, or a page starts holding
    /// translated code, so cores know when host page pointers from
    /// [`Bus::host_page`] went stale. Unique across all buses.
    generation: u64,
    /// Changes only when a mapping comes or goes. Unique across all buses.
    map_generation: u64,
    /// Physical pages (address >> 12) that cores translated code from.
    /// Writing one drops it from the set and bumps `code_epoch`.
    code_pages: std::collections::HashSet<u64, std::hash::BuildHasherDefault<AddrHasher>>,
    code_epoch: u64,
    /// The pages that lost their code, oldest first: entry n moved
    /// `code_epoch` from `code_log_start + n` on. Older entries are dropped,
    /// and a change that isn't one page clears the log.
    code_log: std::collections::VecDeque<u64>,
    code_log_start: u64,
    /// How often each page lost its code to a write.
    code_writes: AddrMap<u32>,
    /// Indices of the devices that tick or move data themselves.
    active: Vec<usize>,
    /// Set by an access to the interrupt controller's registers.
    irq_touched: bool,
}

/// Code page writes the bus remembers for translators that fall behind.
const CODE_LOG_LEN: usize = 4096;

fn next_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A cheap hasher for the per-address device read counters.
#[derive(Default)]
struct AddrHasher(u64);

impl std::hash::Hasher for AddrHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01B3);
        }
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = value.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type AddrMap<V> = std::collections::HashMap<u64, V, std::hash::BuildHasherDefault<AddrHasher>>;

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

fn watch_value() -> Option<u64> {
    static WATCH: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *WATCH.get_or_init(|| {
        let raw = std::env::var("NOVEM_WATCH_VALUE").ok()?;
        u64::from_str_radix(raw.trim_start_matches("0x"), 16).ok()
    })
}

impl Bus {
    pub fn new(policy: UnmappedPolicy) -> Self {
        Self {
            mappings: Vec::new(),
            policy,
            unmapped: BTreeMap::new(),
            irq_controller_index: None,
            now: 0,
            latched: std::collections::HashMap::new(),
            pc: 0,
            device_reads: AddrMap::default(),
            last_hit: std::cell::Cell::new(0),
            last_memory: std::cell::Cell::new(0),
            generation: next_generation(),
            map_generation: next_generation(),
            code_pages: Default::default(),
            code_epoch: 0,
            code_log: std::collections::VecDeque::new(),
            code_log_start: 0,
            code_writes: AddrMap::default(),
            active: Vec::new(),
            irq_touched: false,
        }
    }

    /// True if the device accesses since the last call may have changed
    /// what the interrupt controller tells the cores: one of them went to
    /// the controller, or an interrupt line changed.
    pub fn take_irq_news(&mut self) -> bool {
        let touched = std::mem::take(&mut self.irq_touched);
        touched
            || self
                .irq_controller_mut()
                .is_none_or(|gic| gic.lines_changed())
    }

    fn find_active(&mut self) {
        self.active = self
            .mappings
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(&m.target, Target::Device(d) if d.is_active()))
            .map(|(index, _)| index)
            .collect();
    }

    /// See [`Bus::map_generation`]'s field.
    #[inline]
    pub fn map_generation(&self) -> u64 {
        self.map_generation
    }

    /// Bumped whenever a page holding translated code is written.
    #[inline]
    pub fn code_epoch(&self) -> u64 {
        self.code_epoch
    }

    /// Records that a core translated code from the page at `paddr`, so
    /// writes to it go through the bus and invalidate the translation.
    pub fn mark_code(&mut self, paddr: u64) {
        if self.code_pages.insert(paddr >> 12) {
            // Drop the write pointers cores may hold for the page.
            self.generation = next_generation();
        }
    }

    /// The pages (address >> 12) that lost their code since `epoch`, or
    /// `None` if the bus no longer knows and all code has to go.
    pub fn code_written_since(&self, epoch: u64) -> Option<impl Iterator<Item = u64> + '_> {
        let skip = epoch.checked_sub(self.code_log_start)?;
        Some(self.code_log.iter().skip(skip as usize).copied())
    }

    /// Every page loses its code at once.
    fn forget_code(&mut self) {
        self.code_pages.clear();
        self.code_epoch += 1;
        self.code_log.clear();
        self.code_log_start = self.code_epoch;
        self.code_writes.clear();
    }

    /// How often the page at `paddr` held code that was then written.
    pub fn code_writes(&self, paddr: u64) -> u32 {
        self.code_writes.get(&(paddr >> 12)).copied().unwrap_or(0)
    }

    /// Forgets how often pages lost their code, so all of them can be
    /// translated again.
    pub fn clear_code_writes(&mut self) {
        self.code_writes.clear();
    }

    #[inline]
    fn touch_code(&mut self, addr: u64, len: u64) {
        if self.code_pages.is_empty() {
            return;
        }
        let first = addr >> 12;
        let last = addr.saturating_add(len.max(1) - 1) >> 12;
        for page in first..=last {
            if self.code_pages.remove(&page) {
                self.code_epoch += 1;
                self.code_log.push_back(page);
                if self.code_log.len() > CODE_LOG_LEN {
                    self.code_log.pop_front();
                    self.code_log_start += 1;
                }
                *self.code_writes.entry(page).or_default() += 1;
            }
        }
    }

    /// See [`Bus::host_page`].
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The host address of the RAM or ROM page at `paddr` (4 KiB aligned),
    /// for cores that access memory directly. Writes need writable memory.
    /// The pointer stays valid until [`Bus::generation`] changes. Accesses
    /// through it skip the region counters and the write watches, so
    /// nothing is handed out for writes while a watch is set.
    pub fn host_page(&mut self, paddr: u64, write: bool) -> Option<*mut u8> {
        if write && (watch_range().is_some() || watch_value().is_some()) {
            return None;
        }
        if write && self.code_pages.contains(&(paddr >> 12)) {
            return None;
        }
        let idx = self.find(paddr)?;
        let mapping = &mut self.mappings[idx];
        if paddr.checked_add(0x1000)? > mapping.end || mapping.start & 0xFFF != 0 {
            return None;
        }
        let offset = paddr - mapping.start;
        match &mut mapping.target {
            Target::Memory(memory) if !write || memory.is_writable() => memory.page_ptr(offset),
            _ => None,
        }
    }

    /// Records the program counter of the instruction about to access the
    /// bus.
    pub fn set_pc(&mut self, pc: u64) {
        self.pc = pc;
    }

    /// The most-read device registers: address, read count and the program
    /// counter of the last read.
    pub fn hot_device_registers(&self, count: usize) -> Vec<(u64, u64, u64)> {
        let mut hot: Vec<(u64, u64, u64)> = self
            .device_reads
            .iter()
            .map(|(addr, (reads, pc))| (*addr, *reads, *pc))
            .collect();
        hot.sort_by_key(|(_, reads, _)| std::cmp::Reverse(*reads));
        hot.truncate(count);
        hot
    }

    /// Sets the machine time devices see on the next accesses.
    pub fn set_now(&mut self, now: Cycles) {
        self.now = now;
    }

    pub fn now(&self) -> Cycles {
        self.now
    }

    /// Moves every device's clock to `now`.
    /// The earliest [`Device::next_event`] of the active devices.
    pub fn next_device_event(&self) -> Option<Cycles> {
        self.active
            .iter()
            .filter_map(|&index| match &self.mappings[index].target {
                Target::Device(device) => device.next_event(),
                _ => None,
            })
            .min()
    }

    pub fn tick_devices(&mut self, now: Cycles) {
        self.now = now;
        for &index in &self.active {
            if let Target::Device(device) = &mut self.mappings[index].target {
                device.tick(now);
            }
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

    /// Removes the mapping called `name`. True if there was one.
    pub fn unmap(&mut self, name: &str) -> bool {
        let Some(index) = self.mappings.iter().position(|m| m.name == name) else {
            return false;
        };
        self.mappings.remove(index);
        self.find_active();
        self.generation = next_generation();
        self.map_generation = next_generation();
        self.last_hit.set(0);
        self.last_memory.set(0);
        self.irq_controller_index = None;
        true
    }

    /// Copies `buf.len()` bytes of memory from `addr`. Fails on devices
    /// and unmapped addresses.
    pub fn read_block(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), BusError> {
        let mut done = 0usize;
        while done < buf.len() {
            let at = addr.wrapping_add(done as u64);
            let unmapped = BusError::Unmapped {
                addr: at,
                kind: AccessKind::Read,
                size: AccessSize::Byte,
            };
            let idx = self.find(at).ok_or(unmapped)?;
            let mapping = &self.mappings[idx];
            let Target::Memory(memory) = &mapping.target else {
                return Err(BusError::Unmapped {
                    addr: at,
                    kind: AccessKind::Read,
                    size: AccessSize::Byte,
                });
            };
            let offset = at - mapping.start;
            let room = (mapping.end - at) as usize;
            let len = room.min(buf.len() - done);
            if !memory.read_into(offset, &mut buf[done..done + len]) {
                return Err(BusError::Unmapped {
                    addr: at,
                    kind: AccessKind::Read,
                    size: AccessSize::Byte,
                });
            }
            done += len;
        }
        Ok(())
    }

    /// Runs every device's waiting bus-master transfers.
    pub fn run_dma(&mut self) {
        for slot in 0..self.active.len() {
            let index = self.active[slot];
            let pending = matches!(
                &self.mappings[index].target,
                Target::Device(device) if device.dma_pending()
            );
            if !pending {
                continue;
            }
            // Take the device out so it can reach the rest of the bus.
            let mut target = std::mem::replace(
                &mut self.mappings[index].target,
                Target::Memory(Memory::ram(0)),
            );
            if let Target::Device(device) = &mut target {
                device.run_dma(&mut BusDma { bus: self });
            }
            self.mappings[index].target = target;
        }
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

    /// Every memory's contents and every device's state, by mapping name,
    /// plus what unmapped addresses latched.
    pub fn save_state(&self) -> StateResult<BusState> {
        let mut state = BusState {
            now: self.now,
            ..BusState::default()
        };
        for mapping in &self.mappings {
            match &mapping.target {
                Target::Memory(memory) => {
                    state.memories.push((mapping.name.clone(), memory.image()))
                }
                Target::Device(device) => state
                    .devices
                    .push((mapping.name.clone(), Blob(device.save_state()?))),
            }
        }
        state.latched = self.latched.iter().map(|(a, v)| (*a, *v)).collect();
        state.latched.sort_unstable();
        Ok(state)
    }

    /// Restores [`Bus::save_state`] into a bus with the same mappings.
    /// Host page pointers and translated code from before go stale.
    pub fn load_state(&mut self, state: &BusState) -> StateResult<()> {
        let saved = state.memories.len() + state.devices.len();
        if saved != self.mappings.len() {
            return Err(StateError::Mismatch(format!(
                "{saved} saved regions, {} mapped",
                self.mappings.len()
            )));
        }
        for (name, image) in &state.memories {
            match self.mappings.iter_mut().find(|m| &m.name == name) {
                Some(Mapping {
                    target: Target::Memory(memory),
                    ..
                }) => memory.restore(image)?,
                _ => return Err(StateError::Mismatch(format!("no memory called {name}"))),
            }
        }
        for (name, bytes) in &state.devices {
            match self.mappings.iter_mut().find(|m| &m.name == name) {
                Some(Mapping {
                    target: Target::Device(device),
                    ..
                }) => device
                    .load_state(&bytes.0)
                    .map_err(|err| StateError::Format(format!("{name}: {err}")))?,
                _ => return Err(StateError::Mismatch(format!("no device called {name}"))),
            }
        }
        self.latched = state.latched.iter().copied().collect();
        self.now = state.now;
        self.forget_code();
        self.irq_touched = true;
        self.find_active();
        self.generation = next_generation();
        self.map_generation = next_generation();
        Ok(())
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
        // Indices after the new mapping moved.
        self.find_active();
        self.generation = next_generation();
        self.map_generation = next_generation();
        self.irq_controller_index = None;
        self.last_hit.set(0);
        self.last_memory.set(0);
        Ok(())
    }

    #[inline]
    fn find(&self, addr: u64) -> Option<usize> {
        let last = self.last_hit.get();
        if let Some(mapping) = self.mappings.get(last)
            && addr >= mapping.start
            && addr < mapping.end
        {
            return Some(last);
        }
        let memory = self.last_memory.get();
        if let Some(mapping) = self.mappings.get(memory)
            && addr >= mapping.start
            && addr < mapping.end
        {
            return Some(memory);
        }
        let idx = self.mappings.partition_point(|m| m.start <= addr);
        let candidate = idx.checked_sub(1)?;
        let hit = (addr < self.mappings[candidate].end).then_some(candidate)?;
        if matches!(self.mappings[hit].target, Target::Memory(_)) {
            self.last_memory.set(hit);
        } else {
            self.last_hit.set(hit);
        }
        Some(hit)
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
            UnmappedPolicy::Log | UnmappedPolicy::Latch => {
                let now = self.now;
                let record = self.unmapped.entry((addr, kind)).or_insert(UnmappedRecord {
                    addr,
                    kind,
                    size,
                    count: 0,
                    last_value: None,
                    first_at: now,
                    last_at: now,
                    last_pc: 0,
                });
                record.count += 1;
                record.last_at = now;
                record.last_pc = self.pc;
                record.size = record.size.max(size);
                if value.is_some() {
                    record.last_value = value;
                }
                if self.policy != UnmappedPolicy::Latch {
                    return Ok(0);
                }
                let bytes = size.bytes() as u64;
                if let Some(value) = value {
                    for index in 0..bytes {
                        self.latched
                            .insert(addr.wrapping_add(index), (value >> (8 * index)) as u8);
                    }
                    Ok(0)
                } else {
                    let mut out = 0u64;
                    for index in 0..bytes {
                        let byte = self
                            .latched
                            .get(&addr.wrapping_add(index))
                            .copied()
                            .unwrap_or(0);
                        out |= u64::from(byte) << (8 * index);
                    }
                    Ok(out)
                }
            }
        }
    }

    pub fn read(&mut self, addr: u64, size: AccessSize) -> Result<u64, BusError> {
        let Some((idx, offset)) = self.locate(addr, size)? else {
            return self.unmapped(addr, AccessKind::Read, size, None);
        };
        self.mappings[idx].reads += 1;
        let now = self.now;
        let value = match &mut self.mappings[idx].target {
            Target::Memory(memory) => memory.read(offset, size).unwrap_or(0),
            Target::Device(device) => {
                self.irq_touched |= self.irq_controller_index.is_none_or(|i| i == idx);
                device.tick(now);
                let entry = self.device_reads.entry(addr).or_default();
                entry.0 += 1;
                entry.1 = self.pc;
                let value = device.read(offset, size);
                if let Some((base, len)) = watch_range()
                    && addr >= base
                    && addr < base + len
                {
                    crate::diag::trace(format_args!(
                        "watch read {addr:#x} -> {value:#x} pc={:#x}",
                        self.pc
                    ));
                }
                value
            }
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
                "watch write {addr:#x} <- {value:#x} size={:?} pc={:#x}",
                size, self.pc
            ));
        }
        if let Some(watched) = watch_value()
            && value & 0xFFFF_FFFF == watched
            && (crate::diag::enabled("NOVEM_WATCH_VALUE_DRAM")
                || !(0x4_0000_0000..0x5_0000_0000).contains(&addr))
        {
            crate::diag::trace(format_args!(
                "watch value {addr:#x} <- {value:#x} pc={:#x}",
                self.pc
            ));
        }
        let Some((idx, offset)) = self.locate(addr, size)? else {
            return self
                .unmapped(addr, AccessKind::Write, size, Some(value))
                .map(drop);
        };
        self.touch_code(addr, size.bytes() as u64);
        self.mappings[idx].writes += 1;
        let now = self.now;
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
                device.tick(now);
                device.write(offset, size, value);
                self.irq_touched |= self.irq_controller_index.is_none_or(|i| i == idx);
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
        self.touch_code(addr, bytes.len() as u64);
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

    /// State summaries from every device that has one.
    pub fn describe_devices(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for mapping in &self.mappings {
            if let Target::Device(device) = &mapping.target
                && let Some(text) = device.describe()
            {
                out.push((mapping.name.clone(), text));
            }
        }
        out
    }

    /// The most-read register offsets of every device that counts them.
    pub fn hot_device_reads(&self, per_device: usize) -> Vec<(String, u64, u64, u64)> {
        let mut out = Vec::new();
        for mapping in &self.mappings {
            if let Target::Device(device) = &mapping.target {
                for (offset, count) in device.hot_reads().into_iter().take(per_device) {
                    out.push((mapping.name.clone(), mapping.start, offset, count));
                }
            }
        }
        out
    }

    pub fn unmapped_accesses(&self) -> impl Iterator<Item = &UnmappedRecord> {
        self.unmapped.values()
    }

    pub fn unmapped_count(&self) -> usize {
        self.unmapped.len()
    }

    pub fn clear_unmapped_log(&mut self) {
        self.unmapped.clear();
        self.latched.clear();
    }

    pub fn reset_devices(&mut self) {
        for mapping in &mut self.mappings {
            if let Target::Device(device) = &mut mapping.target {
                device.reset();
            }
        }
    }

    /// Puts the bus back the way power-on finds it: every device reset,
    /// every RAM cleared except the ones named in `keep`, and nothing left
    /// latched at unmapped addresses. ROM keeps its contents. Host page
    /// pointers and translated code go stale.
    pub fn power_on_reset(&mut self, keep: &[&str]) {
        for mapping in &mut self.mappings {
            match &mut mapping.target {
                Target::Device(device) => device.reset(),
                Target::Memory(memory) => {
                    if memory.is_writable() && !keep.contains(&mapping.name.as_str()) {
                        memory.clear();
                    }
                }
            }
        }
        self.latched.clear();
        self.forget_code();
        self.irq_touched = true;
        self.generation = next_generation();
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
    fn state_carries_memory_devices_and_latches() {
        let mut saved = bus();
        saved.set_policy(UnmappedPolicy::Latch);
        saved.write_u32(0x1000_0010, 0xDEAD_BEEF).unwrap();
        saved.write_u32(0x2000_0004, 0x55).unwrap();
        saved.write_u8(0x3000_0000, 0x42).unwrap();
        let state = saved.save_state().unwrap();
        let mut other = bus();
        other.set_policy(UnmappedPolicy::Latch);
        other.load_state(&state).unwrap();
        assert_eq!(other.read_u32(0x1000_0010).unwrap(), 0xDEAD_BEEF);
        assert_eq!(other.read_u32(0x2000_0004).unwrap(), 0x55);
        assert_eq!(other.read_u8(0x3000_0000).unwrap(), 0x42);
        other.unmap("stub");
        assert!(matches!(
            other.load_state(&state),
            Err(StateError::Mismatch(_))
        ));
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
    fn latch_policy_reads_back_writes() {
        let mut bus = bus();
        bus.set_policy(UnmappedPolicy::Latch);
        bus.write_u32(0x3000_0010, 0x1122_3344).unwrap();
        assert_eq!(bus.read_u32(0x3000_0010).unwrap(), 0x1122_3344);
        assert_eq!(bus.read_u8(0x3000_0011).unwrap(), 0x33);
        assert_eq!(bus.read_u32(0x3000_0020).unwrap(), 0);
        assert_eq!(bus.unmapped_count(), 4);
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

    #[test]
    fn code_writes_are_logged_by_page() {
        let mut bus = bus();
        let start = bus.code_epoch();
        bus.mark_code(0x1000_0000);
        bus.write_u32(0x1000_0004, 1).unwrap();
        bus.write_u32(0x1000_0008, 1).unwrap();
        assert_eq!(bus.code_epoch(), start + 1, "one write drops the page");
        let pages: Vec<u64> = bus.code_written_since(start).unwrap().collect();
        assert_eq!(pages, [0x1_0000]);
        assert_eq!(bus.code_written_since(start + 1).unwrap().count(), 0);
        assert_eq!(bus.code_writes(0x1000_0000), 1);

        bus.mark_code(0x1000_0000);
        bus.power_on_reset(&[]);
        assert!(bus.code_written_since(start + 1).is_none());
        assert_eq!(bus.code_written_since(bus.code_epoch()).unwrap().count(), 0);
        assert_eq!(bus.read_u32(0x1000_0004).unwrap(), 0, "RAM cleared");
    }
}
