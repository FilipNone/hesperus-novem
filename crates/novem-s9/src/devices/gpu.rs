// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The Vivante GC355 OpenVG core at 0x16E00000, as the application's
//! galcore driver drives it.
//!
//! Identity words were read on a running S9. The front end follows the
//! VG kernel driver Vivante publishes under MIT/GPL (galcore 6.4.11,
//! `archvg/`): the driver writes a GPU address to 0x500 and a length in
//! 64-bit units to 0x504, and the front end runs FE 2.0 commands, opcode
//! in bits 31:28, until an END. EVENT (state 0x0E01) and END set a bit in
//! the interrupt status at 0x10, which reading clears.

use std::io::Write;

use novem_core::bus::AccessSize;
use novem_core::device::{Device, DmaMemory};
use novem_core::irq::SharedIrqLines;

/// GPU bus addresses with bit 31 set are DRAM offsets.
const DRAM_BASE: u64 = 0x4_0000_0000;
const DRAM_FLAG: u32 = 0x8000_0000;

const CONTROL: u64 = 0x000;
const IDLE: u64 = 0x004;
const INT_STATUS: u64 = 0x010;
const INT_ENABLE: u64 = 0x014;
const MMU_FE: u64 = 0x400;
const FE_ADDRESS: u64 = 0x500;
const FE_COUNT: u64 = 0x504;

const STATE_EVENT: usize = 0x0E01;
const STATE_MMU_FLUSH: usize = 0x0E04;
/// Number of 32-bit states the 12-bit index reaches.
pub const STATE_COUNT: usize = 0x1000;
/// Entries in the driver's 32 KiB MMUv1 page table.
const MMU_ENTRIES: u32 = 8192;
/// Commands run per submit before the front end gives up, so a broken
/// FETCH loop can't hang the machine.
const MAX_COMMANDS: usize = 1 << 20;

/// Something that turns the VG state into pixels. The front end calls
/// `state` for every state it loads, so a renderer can act when a draw
/// trigger is written.
pub trait VgPipe: Send + std::fmt::Debug {
    fn state(&mut self, index: usize, value: u32, states: &[u32], memory: &mut GpuMemory<'_>);
    /// Path data streamed by a DATA command.
    fn data(&mut self, data: &[u8], states: &[u32], memory: &mut GpuMemory<'_>);
    /// State kept between commands, for a saved machine.
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        Ok(Vec::new())
    }
    fn load_state(&mut self, _state: &[u8]) -> novem_core::StateResult<()> {
        Ok(())
    }
}

/// A pipe that only keeps state.
#[derive(Debug, Default)]
pub struct NullPipe;

impl VgPipe for NullPipe {
    fn state(&mut self, _: usize, _: u32, _: &[u32], _: &mut GpuMemory<'_>) {}
    fn data(&mut self, _: &[u8], _: &[u32], _: &mut GpuMemory<'_>) {}
}

/// Memory as the GPU sees it, through the MMU.
///
/// The CPU doesn't run while the GPU works through a submit, so the GPU
/// keeps the pages it touches in a small write-back cache and writes them
/// back when the submit ends. Drawing reads and writes every pixel on its
/// own, and going to the bus for each would dominate.
pub struct GpuMemory<'a> {
    memory: &'a mut dyn DmaMemory,
    mmu: u32,
    /// The last MMU entry looked up: page index and entry.
    last_page: Option<(u32, u32)>,
    pages: Vec<CachedPage>,
    /// Next cache slot to reuse.
    victim: usize,
}

struct CachedPage {
    /// CPU physical address of the page.
    base: u64,
    data: Box<[u8; PAGE]>,
    dirty: bool,
}

const PAGE: usize = 0x1000;
/// Pages kept: the target row, a source image or two, the scissor mask and
/// the command stream.
const CACHED_PAGES: usize = 16;

impl std::fmt::Debug for GpuMemory<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuMemory").field("mmu", &self.mmu).finish()
    }
}

impl<'a> GpuMemory<'a> {
    pub fn new(memory: &'a mut dyn DmaMemory, mmu: u32) -> Self {
        Self {
            memory,
            mmu,
            last_page: None,
            pages: Vec::with_capacity(CACHED_PAGES),
            victim: 0,
        }
    }

    /// The cache slot holding the page at CPU address `base`, loading it.
    /// `None` if the page isn't plain memory.
    fn page(&mut self, base: u64) -> Option<usize> {
        if let Some(index) = self.pages.iter().position(|page| page.base == base) {
            return Some(index);
        }
        let mut data = Box::new([0u8; PAGE]);
        if !self.memory.read(base, &mut data[..]) {
            return None;
        }
        let page = CachedPage {
            base,
            data,
            dirty: false,
        };
        if self.pages.len() < CACHED_PAGES {
            self.pages.push(page);
            return Some(self.pages.len() - 1);
        }
        let index = self.victim;
        self.victim = (self.victim + 1) % CACHED_PAGES;
        self.write_back(index);
        self.pages[index] = page;
        Some(index)
    }

    fn write_back(&mut self, index: usize) {
        let page = &mut self.pages[index];
        if page.dirty {
            page.dirty = false;
            self.memory.write(page.base, &page.data[..]);
        }
    }

    /// Writes every changed page back to memory.
    pub fn flush(&mut self) {
        for index in 0..self.pages.len() {
            self.write_back(index);
        }
    }

    /// Reads at a CPU address, inside one page.
    fn read_cpu(&mut self, cpu: u64, buf: &mut [u8]) -> bool {
        let offset = (cpu & 0xFFF) as usize;
        match self.page(cpu & !0xFFF) {
            Some(index) => {
                buf.copy_from_slice(&self.pages[index].data[offset..offset + buf.len()]);
                true
            }
            None => self.memory.read(cpu, buf),
        }
    }

    /// Writes at a CPU address, inside one page.
    fn write_cpu(&mut self, cpu: u64, data: &[u8]) -> bool {
        let offset = (cpu & 0xFFF) as usize;
        match self.page(cpu & !0xFFF) {
            Some(index) => {
                let page = &mut self.pages[index];
                page.data[offset..offset + data.len()].copy_from_slice(data);
                page.dirty = true;
                true
            }
            None => self.memory.write(cpu, data),
        }
    }

    /// CPU physical address of GPU address `address`, if it maps.
    pub fn translate(&mut self, address: u32) -> Option<u64> {
        let physical = if address & 3 == 2 {
            let index = address >> 12;
            if index >= MMU_ENTRIES || self.mmu == 0 {
                return None;
            }
            let entry = match self.last_page {
                Some((page, entry)) if page == index => entry,
                _ => {
                    let entry = self.read_physical_u32(self.mmu + index * 4)?;
                    self.last_page = Some((index, entry));
                    entry
                }
            };
            if entry == u32::MAX {
                return None;
            }
            (entry & !0xFFF) | (address & 0xFFC)
        } else {
            address & !3
        };
        bus_to_cpu(physical)
    }

    fn read_physical_u32(&mut self, address: u32) -> Option<u32> {
        let mut buf = [0u8; 4];
        let cpu = bus_to_cpu(address)?;
        self.read_cpu(cpu, &mut buf)
            .then(|| u32::from_le_bytes(buf))
    }

    pub fn read_u32(&mut self, address: u32) -> Option<u32> {
        let cpu = self.translate(address)?;
        let mut buf = [0u8; 4];
        self.read_cpu(cpu, &mut buf)
            .then(|| u32::from_le_bytes(buf))
    }

    /// Reads `buf.len()` bytes from GPU address `address`, page by page.
    pub fn read(&mut self, address: u32, buf: &mut [u8]) -> bool {
        let mut done = 0usize;
        while done < buf.len() {
            let at = address.wrapping_add(done as u32);
            let room = (0x1000 - (at & 0xFFF)) as usize;
            let n = room.min(buf.len() - done);
            let Some(cpu) = self.translate(at & !3) else {
                return false;
            };
            let cpu = cpu + u64::from(at & 3);
            if !self.read_cpu(cpu, &mut buf[done..done + n]) {
                return false;
            }
            done += n;
        }
        true
    }

    /// Writes `data` to GPU address `address`, page by page.
    pub fn write(&mut self, address: u32, data: &[u8]) -> bool {
        let mut done = 0usize;
        while done < data.len() {
            let at = address.wrapping_add(done as u32);
            let room = (0x1000 - (at & 0xFFF)) as usize;
            let n = room.min(data.len() - done);
            let Some(cpu) = self.translate(at & !3) else {
                return false;
            };
            let cpu = cpu + u64::from(at & 3);
            if !self.write_cpu(cpu, &data[done..done + n]) {
                return false;
            }
            done += n;
        }
        true
    }
}

fn bus_to_cpu(address: u32) -> Option<u64> {
    (address & DRAM_FLAG != 0).then(|| DRAM_BASE + u64::from(address & !DRAM_FLAG))
}

#[derive(Debug)]
pub struct Gc355 {
    name: String,
    identity: &'static [(u64, u32)],
    regs: std::collections::HashMap<u64, u32>,
    pending: Option<(u32, u32)>,
    states: Vec<u32>,
    pipe: Box<dyn VgPipe>,
    lines: SharedIrqLines,
    irq: u32,
    log: Option<std::fs::File>,
    submits: u64,
}

impl Gc355 {
    pub fn new(
        name: impl Into<String>,
        identity: &'static [(u64, u32)],
        pipe: Box<dyn VgPipe>,
        lines: SharedIrqLines,
        irq: u32,
    ) -> Self {
        let log = std::env::var_os("NOVEM_GPU_LOG").and_then(|p| std::fs::File::create(p).ok());
        Self {
            name: name.into(),
            identity,
            regs: std::collections::HashMap::new(),
            pending: None,
            states: vec![0; STATE_COUNT],
            pipe,
            lines,
            irq,
            log,
            submits: 0,
        }
    }

    fn reg(&self, offset: u64) -> u32 {
        self.regs.get(&offset).copied().unwrap_or(0)
    }

    fn raise(&mut self, bit: u32) {
        let status = self.reg(INT_STATUS) | 1 << (bit & 31);
        self.regs.insert(INT_STATUS, status);
    }

    fn update_line(&self) {
        let raised = self.reg(INT_STATUS) & self.reg(INT_ENABLE) != 0;
        self.lines.set(self.irq, raised);
    }

    fn trace(&mut self, args: std::fmt::Arguments<'_>) {
        if let Some(log) = self.log.as_mut() {
            let _ = log.write_fmt(args);
            let _ = log.write_all(b"\n");
        }
    }

    fn load_state(&mut self, index: usize, value: u32, memory: &mut GpuMemory<'_>) {
        let index = index & (STATE_COUNT - 1);
        self.states[index] = value;
        match index {
            STATE_EVENT => self.raise(value & 0x1F),
            STATE_MMU_FLUSH => memory.last_page = None,
            _ => self.pipe.state(index, value, &self.states, memory),
        }
    }

    /// Runs the front end from `address` for `count` 64-bit units.
    fn execute(&mut self, address: u32, count: u32, memory: &mut dyn DmaMemory) {
        let mut gpu = GpuMemory::new(memory, self.reg(MMU_FE));
        self.run_commands(address, count, &mut gpu);
        gpu.flush();
    }

    fn run_commands(&mut self, address: u32, count: u32, gpu: &mut GpuMemory<'_>) {
        self.submits += 1;
        let submit = self.submits;
        self.trace(format_args!("submit {submit} {address:#x} x{count}"));
        let mut pc = address;
        let mut end = address.wrapping_add(count * 8);
        let mut stack: Option<(u32, u32)> = None;
        for _ in 0..MAX_COMMANDS {
            if pc >= end {
                self.trace(format_args!("  ran off the end at {pc:#x}"));
                return;
            }
            let Some(word) = gpu.read_u32(pc) else {
                self.trace(format_args!("  unmapped command at {pc:#x}"));
                self.raise(31);
                return;
            };
            let arg = gpu.read_u32(pc + 4).unwrap_or(0);
            match word >> 28 {
                0x0 => {
                    self.trace(format_args!("  {pc:#x} END {}", word & 0x1F));
                    self.raise(word & 0x1F);
                    return;
                }
                0x1 | 0x2 => pc += 8,
                0x3 => {
                    let count = ((word >> 16) & 0xFFF) as usize;
                    let index = (word & 0xFFF) as usize;
                    let mut values = Vec::with_capacity(count);
                    for n in 0..count {
                        values.push(gpu.read_u32(pc + 4 + 4 * n as u32).unwrap_or(0));
                    }
                    if self.log.is_some() {
                        let list: Vec<String> = values.iter().map(|v| format!("{v:08x}")).collect();
                        self.trace(format_args!(
                            "  {pc:#x} STATE {index:#05x} {}",
                            list.join(" ")
                        ));
                    }
                    for (n, value) in values.into_iter().enumerate() {
                        self.load_state(index + n, value, gpu);
                    }
                    let bytes = 4 * (count as u32 + 1);
                    pc += (bytes + 7) & !7;
                }
                0x4 => {
                    let units = word & 0x1F_FFFF;
                    let mut data = vec![0u8; units as usize * 8];
                    if !gpu.read(pc + 8, &mut data) {
                        self.trace(format_args!("  {pc:#x} DATA unmapped"));
                    }
                    if self.log.is_some() {
                        let list: Vec<String> = data
                            .chunks(4)
                            .map(|c| {
                                format!("{:08x}", u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                            })
                            .collect();
                        self.trace(format_args!("  {pc:#x} DATA {}", list.join(" ")));
                    }
                    self.pipe.data(&data, &self.states, gpu);
                    pc += 8 + units * 8;
                }
                0x9 => {
                    self.trace(format_args!("  {pc:#x} RESTART {word:#x} {arg:#x}"));
                    pc += 8;
                }
                0x5 => {
                    self.trace(format_args!(
                        "  {pc:#x} FETCH {arg:#x} x{}",
                        word & 0x1F_FFFF
                    ));
                    pc = arg;
                    end = arg.wrapping_add((word & 0x1F_FFFF) * 8);
                }
                0x6 => {
                    self.trace(format_args!(
                        "  {pc:#x} CALL {arg:#x} x{}",
                        word & 0x1F_FFFF
                    ));
                    stack = Some((pc + 8, end));
                    pc = arg;
                    end = arg.wrapping_add((word & 0x1F_FFFF) * 8);
                }
                0x7 => {
                    let Some((back, back_end)) = stack.take() else {
                        self.trace(format_args!("  {pc:#x} RETURN with no CALL"));
                        return;
                    };
                    pc = back;
                    end = back_end;
                }
                _ => {
                    self.trace(format_args!("  {pc:#x} unknown {word:#010x} {arg:#010x}"));
                    pc += 8;
                }
            }
        }
    }
}

impl Device for Gc355 {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::state::encode(&(
            &self.regs,
            &self.pending,
            &self.states,
            novem_core::state::Blob(self.pipe.save_state()?),
            &self.submits,
        ))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let pipe: novem_core::state::Blob;
        (self.regs, self.pending, self.states, pipe, self.submits) =
            novem_core::state::decode(state)?;
        self.pipe.load_state(&pipe.0)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, _size: AccessSize) -> u64 {
        if let Some(&(_, value)) = self.identity.iter().find(|(o, _)| *o == offset) {
            return u64::from(value);
        }
        let value = match offset {
            // Soft reset (bit 12) clears itself; 3D and 2D report idle.
            CONTROL => (self.reg(CONTROL) & !(1 << 12)) | 3 << 16,
            IDLE => 0x7FFF_FFFF,
            INT_STATUS => {
                let value = self.reg(INT_STATUS);
                self.regs.insert(INT_STATUS, 0);
                self.update_line();
                value
            }
            _ => self.reg(offset),
        };
        u64::from(value)
    }

    fn write(&mut self, offset: u64, _size: AccessSize, value: u64) {
        let value = value as u32;
        self.regs.insert(offset, value);
        match offset {
            FE_COUNT => self.pending = Some((self.reg(FE_ADDRESS), value)),
            INT_ENABLE => self.update_line(),
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.pending = None;
        self.update_line();
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<novem_core::Cycles> {
        self.dma_pending().then_some(0)
    }

    fn dma_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn run_dma(&mut self, memory: &mut dyn DmaMemory) {
        let Some((address, count)) = self.pending.take() else {
            return;
        };
        self.execute(address, count, memory);
        self.update_line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use novem_core::irq::IrqLines;

    struct Ram(Vec<u8>);

    impl DmaMemory for Ram {
        fn read(&mut self, addr: u64, buf: &mut [u8]) -> bool {
            let Some(at) = addr.checked_sub(DRAM_BASE).map(|a| a as usize) else {
                return false;
            };
            let Some(src) = self.0.get(at..at + buf.len()) else {
                return false;
            };
            buf.copy_from_slice(src);
            true
        }
        fn write(&mut self, addr: u64, data: &[u8]) -> bool {
            let Some(at) = addr.checked_sub(DRAM_BASE).map(|a| a as usize) else {
                return false;
            };
            let Some(dst) = self.0.get_mut(at..at + data.len()) else {
                return false;
            };
            dst.copy_from_slice(data);
            true
        }
    }

    fn put(ram: &mut Ram, at: usize, words: &[u32]) {
        for (n, w) in words.iter().enumerate() {
            ram.0[at + 4 * n..at + 4 * n + 4].copy_from_slice(&w.to_le_bytes());
        }
    }

    #[test]
    fn end_raises_its_interrupt_and_reading_clears_it() {
        let lines = IrqLines::new();
        let mut gpu = Gc355::new("gpu", &[], Box::new(NullPipe), lines.clone(), 151);
        let mut ram = Ram(vec![0; 0x2000]);
        put(
            &mut ram,
            0x100,
            &[
                0x3001_0E01,
                0x0000_0705,
                0x3002_0A00,
                1,
                2,
                0,
                0x0000_000D,
                0,
            ],
        );
        gpu.write(INT_ENABLE, AccessSize::Word, 0xFFFF_FFFF);
        gpu.write(FE_ADDRESS, AccessSize::Word, 0x8000_0100);
        gpu.write(FE_COUNT, AccessSize::Word, 4);
        assert!(gpu.dma_pending());
        gpu.run_dma(&mut ram);
        assert_eq!(gpu.states[0xA00], 1);
        assert_eq!(gpu.states[0xA01], 2);
        assert!(lines.level(151));
        assert_eq!(gpu.read(INT_STATUS, AccessSize::Word), 1 << 13 | 1 << 5);
        assert_eq!(gpu.read(INT_STATUS, AccessSize::Word), 0);
        assert!(!lines.level(151));
    }

    #[test]
    fn fetch_follows_into_another_buffer() {
        let lines = IrqLines::new();
        let mut gpu = Gc355::new("gpu", &[], Box::new(NullPipe), lines, 151);
        let mut ram = Ram(vec![0; 0x2000]);
        put(&mut ram, 0x100, &[0x5000_0002, 0x8000_0200]);
        put(&mut ram, 0x200, &[0x3001_0A05, 7, 0x0000_000D, 0]);
        gpu.write(FE_ADDRESS, AccessSize::Word, 0x8000_0100);
        gpu.write(FE_COUNT, AccessSize::Word, 1);
        gpu.run_dma(&mut ram);
        assert_eq!(gpu.states[0xA05], 7);
        assert_eq!(gpu.reg(INT_STATUS), 1 << 13);
    }

    #[test]
    fn virtual_addresses_go_through_the_page_table() {
        let lines = IrqLines::new();
        let mut gpu = Gc355::new("gpu", &[], Box::new(NullPipe), lines, 151);
        let mut ram = Ram(vec![0; 0x4000]);
        // Page table at 0x1000: virtual page 3 -> DRAM page 2.
        put(&mut ram, 0x1000 + 3 * 4, &[0x8000_2000]);
        put(&mut ram, 0x2010, &[0x3001_0A07, 9, 0x0000_000D, 0]);
        gpu.write(MMU_FE, AccessSize::Word, 0x8000_1000);
        gpu.write(FE_ADDRESS, AccessSize::Word, 0x3012);
        gpu.write(FE_COUNT, AccessSize::Word, 2);
        gpu.run_dma(&mut ram);
        assert_eq!(gpu.states[0xA07], 9);
    }
}
