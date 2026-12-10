// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! A host controller with the SD Host Controller Standard's register map
//! (version 3.00), driving one [`SdCard`]. Commands complete as soon as
//! they're written; data moves through the buffer data port or by SDMA or
//! ADMA2 between slices, like the bus's other DMA masters.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::bus::AccessSize;
use crate::device::{Device, DmaMemory};
use crate::irq::SharedIrqLines;
use crate::sd::{Response, SdCard};
use crate::state::{self, StateResult};

/// The card slot, shared with whoever puts cards in and takes them out.
pub type SharedSlot = Arc<Mutex<Option<SdCard>>>;

/// Turns the addresses the host puts on its DMA port into bus addresses.
pub trait DmaMap: Send + std::fmt::Debug {
    fn bus_address(&self, dma: u64) -> u64;
}

/// DMA addresses are bus addresses.
#[derive(Debug, Clone, Copy, Default)]
pub struct Direct;

impl DmaMap for Direct {
    fn bus_address(&self, dma: u64) -> u64 {
        dma
    }
}

pub const SDMA_ADDRESS: u64 = 0x00;
pub const BLOCK_SIZE: u64 = 0x04;
pub const BLOCK_COUNT: u64 = 0x06;
pub const ARGUMENT: u64 = 0x08;
pub const TRANSFER_MODE: u64 = 0x0C;
pub const COMMAND: u64 = 0x0E;
pub const RESPONSE: u64 = 0x10;
pub const BUFFER: u64 = 0x20;
pub const PRESENT_STATE: u64 = 0x24;
pub const HOST_CONTROL: u64 = 0x28;
pub const POWER_CONTROL: u64 = 0x29;
pub const CLOCK_CONTROL: u64 = 0x2C;
pub const SOFTWARE_RESET: u64 = 0x2F;
pub const NORMAL_STATUS: u64 = 0x30;
pub const ERROR_STATUS: u64 = 0x32;
pub const NORMAL_STATUS_ENABLE: u64 = 0x34;
pub const ERROR_STATUS_ENABLE: u64 = 0x36;
pub const NORMAL_SIGNAL_ENABLE: u64 = 0x38;
pub const ERROR_SIGNAL_ENABLE: u64 = 0x3A;
pub const AUTO_CMD_ERROR: u64 = 0x3C;
pub const HOST_CONTROL_2: u64 = 0x3E;
pub const CAPABILITIES: u64 = 0x40;
pub const MAX_CURRENT: u64 = 0x48;
pub const ADMA_ERROR: u64 = 0x54;
pub const ADMA_ADDRESS: u64 = 0x58;
pub const HOST_VERSION: u64 = 0xFE;

const INT_COMMAND_COMPLETE: u16 = 1 << 0;
const INT_TRANSFER_COMPLETE: u16 = 1 << 1;
const INT_BUFFER_WRITE_READY: u16 = 1 << 4;
const INT_BUFFER_READ_READY: u16 = 1 << 5;
const INT_CARD_INSERTION: u16 = 1 << 6;
const INT_CARD_REMOVAL: u16 = 1 << 7;
const INT_ERROR: u16 = 1 << 15;

const ERR_COMMAND_TIMEOUT: u16 = 1 << 0;
const ERR_DATA_TIMEOUT: u16 = 1 << 4;
const ERR_ADMA: u16 = 1 << 9;

const MODE_DMA: u16 = 1 << 0;
const MODE_BLOCK_COUNT: u16 = 1 << 1;
const MODE_AUTO_CMD12: u16 = 1 << 2;
const MODE_AUTO_CMD23: u16 = 2 << 2;
const MODE_READ: u16 = 1 << 4;
const MODE_MULTI: u16 = 1 << 5;

const CMD_DATA_PRESENT: u16 = 1 << 5;

const CLOCK_INTERNAL_ENABLE: u16 = 1 << 0;
const CLOCK_INTERNAL_STABLE: u16 = 1 << 1;

const PRESENT_BUFFER_WRITE: u32 = 1 << 10;
const PRESENT_BUFFER_READ: u32 = 1 << 11;
const PRESENT_CARD_INSERTED: u32 = 1 << 16;
const PRESENT_CARD_STABLE: u32 = 1 << 17;
const PRESENT_CARD_DETECT: u32 = 1 << 18;
const PRESENT_WRITE_ENABLED: u32 = 1 << 19;
const PRESENT_LINES_HIGH: u32 = (0xF << 20) | (1 << 24);
const PRESENT_DATA_INHIBIT: u32 = 1 << 1;
const PRESENT_DAT_ACTIVE: u32 = 1 << 2;

/// Host Control 1's DMA select field.
const DMA_SELECT_SHIFT: u8 = 3;

/// What the host reports in the Capabilities registers, and how its DMA
/// addresses reach memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdhciConfig {
    pub capabilities: u64,
    pub max_current: u64,
    /// Version register: vendor version in the high byte, the spec
    /// version in the low one (2 for 3.00).
    pub version: u16,
}

impl Default for SdhciConfig {
    fn default() -> Self {
        Self {
            // 3.3 V, high speed, SDMA, ADMA2, 64-bit system bus, 512-byte
            // blocks, a 50 MHz base clock and a 1 MHz timeout clock.
            capabilities: (1 << 24) | (1 << 21) | (1 << 22) | (1 << 19) | (1 << 28) | (50 << 8) | 1,
            max_current: 0x00_0040,
            version: 0x0002,
        }
    }
}

/// The data phase in progress.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum DataPhase {
    #[default]
    Idle,
    /// Bytes the card sent, waiting for the buffer port or DMA.
    Read { blocks_left: u32 },
    /// Blocks the card is waiting for.
    Write { blocks_left: u32 },
}

#[derive(Debug)]
pub struct Sdhci {
    name: String,
    config: SdhciConfig,
    dma_map: Box<dyn DmaMap>,
    slot: SharedSlot,
    lines: SharedIrqLines,
    irq: u32,
    /// The standard registers as bytes, for the plain ones.
    regs: [u8; 0x100],
    /// Vendor registers above the standard map. They hold what's written.
    vendor: std::collections::BTreeMap<u64, u64>,
    phase: DataPhase,
    /// PIO read data for the current block, or write data gathered so far.
    buffer: VecDeque<u8>,
    dma_waiting: bool,
    /// Whether a card was in the slot when last looked at.
    had_card: bool,
    level: bool,
    trace: bool,
}

impl Sdhci {
    pub fn new(
        name: impl Into<String>,
        config: SdhciConfig,
        slot: SharedSlot,
        lines: SharedIrqLines,
        irq: u32,
    ) -> Self {
        let mut host = Self {
            name: name.into(),
            config,
            dma_map: Box::new(Direct),
            slot,
            lines,
            irq,
            regs: [0; 0x100],
            vendor: std::collections::BTreeMap::new(),
            phase: DataPhase::Idle,
            buffer: VecDeque::new(),
            dma_waiting: false,
            had_card: false,
            level: false,
            trace: crate::diag::enabled("NOVEM_TRACE_SD"),
        };
        host.reset_all();
        host
    }

    /// Uses `map` for the addresses DMA puts on the bus.
    pub fn with_dma_map(mut self, map: Box<dyn DmaMap>) -> Self {
        self.dma_map = map;
        self
    }

    fn reset_all(&mut self) {
        self.regs = [0; 0x100];
        self.put64(CAPABILITIES, self.config.capabilities);
        self.put64(MAX_CURRENT, self.config.max_current);
        self.put16(HOST_VERSION, self.config.version);
        self.reset_data();
    }

    fn reset_data(&mut self) {
        self.phase = DataPhase::Idle;
        self.buffer.clear();
        self.dma_waiting = false;
    }

    fn get16(&self, at: u64) -> u16 {
        u16::from_le_bytes([self.regs[at as usize], self.regs[at as usize + 1]])
    }

    fn put16(&mut self, at: u64, value: u16) {
        self.regs[at as usize..at as usize + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn get32(&self, at: u64) -> u32 {
        u32::from_le_bytes(self.regs[at as usize..at as usize + 4].try_into().unwrap())
    }

    fn put32(&mut self, at: u64, value: u32) {
        self.regs[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(&mut self, at: u64, value: u64) {
        self.regs[at as usize..at as usize + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn card_present(&self) -> bool {
        self.slot.lock().is_ok_and(|slot| slot.is_some())
    }

    fn raise(&mut self, normal: u16, error: u16) {
        let normal = normal & self.get16(NORMAL_STATUS_ENABLE) | (normal & INT_ERROR);
        let error = error & self.get16(ERROR_STATUS_ENABLE);
        let mut status = self.get16(NORMAL_STATUS) | normal;
        let errors = self.get16(ERROR_STATUS) | error;
        if errors != 0 {
            status |= INT_ERROR;
        }
        self.put16(NORMAL_STATUS, status);
        self.put16(ERROR_STATUS, errors);
        self.update_irq();
    }

    fn update_irq(&mut self) {
        let normal = self.get16(NORMAL_STATUS) & self.get16(NORMAL_SIGNAL_ENABLE) & !INT_ERROR;
        let error = self.get16(ERROR_STATUS) & self.get16(ERROR_SIGNAL_ENABLE);
        let level = normal != 0 || error != 0;
        if level != self.level {
            self.level = level;
            self.lines.set(self.irq, level);
        }
    }

    /// Raises insertion or removal when the slot changed.
    fn check_slot(&mut self) {
        let present = self.card_present();
        if present != self.had_card {
            self.had_card = present;
            self.raise(
                if present {
                    INT_CARD_INSERTION
                } else {
                    INT_CARD_REMOVAL
                },
                0,
            );
        }
    }

    fn present_state(&self) -> u32 {
        let mut state = PRESENT_LINES_HIGH | PRESENT_WRITE_ENABLED;
        if self.card_present() {
            state |= PRESENT_CARD_INSERTED | PRESENT_CARD_STABLE | PRESENT_CARD_DETECT;
        } else {
            state |= PRESENT_CARD_STABLE;
        }
        match self.phase {
            DataPhase::Idle => {}
            DataPhase::Read { .. } => {
                state |= PRESENT_DATA_INHIBIT | PRESENT_DAT_ACTIVE | (1 << 9);
                if !self.buffer.is_empty() && !self.dma() {
                    state |= PRESENT_BUFFER_READ;
                }
            }
            DataPhase::Write { .. } => {
                state |= PRESENT_DATA_INHIBIT | PRESENT_DAT_ACTIVE | (1 << 8);
                if !self.dma() {
                    state |= PRESENT_BUFFER_WRITE;
                }
            }
        }
        state
    }

    fn block_size(&self) -> usize {
        match (self.get16(BLOCK_SIZE) & 0xFFF) as usize {
            0 => 512,
            size => size,
        }
    }

    fn dma(&self) -> bool {
        self.get16(TRANSFER_MODE) & MODE_DMA != 0
    }

    /// Sends a command to the card and records its response.
    fn issue(&mut self) {
        let command = self.get16(COMMAND);
        let index = ((command >> 8) & 0x3F) as u8;
        let arg = self.get32(ARGUMENT);
        let mode = self.get16(TRANSFER_MODE);
        let data = command & CMD_DATA_PRESENT != 0;
        if data && mode & (3 << 2) == MODE_AUTO_CMD23 && mode & MODE_MULTI != 0 {
            // Auto CMD23 takes its argument from Argument 2, at 0x00.
            let count = self.get32(SDMA_ADDRESS);
            self.send(23, count);
        }
        let expects_response = command & 3 != 0;
        if self.trace {
            let count = self.get16(BLOCK_COUNT);
            crate::diag::trace(format_args!(
                "[{}] CMD{index} arg={arg:#x} mode={mode:#x} blocks={count}",
                self.name
            ));
        }
        let response = match self.send(index, arg) {
            Some(response) => response,
            None if expects_response || !self.card_present() => {
                self.raise(0, ERR_COMMAND_TIMEOUT);
                return;
            }
            None => Response::None,
        };
        self.store_response(response, RESPONSE);
        self.raise(INT_COMMAND_COMPLETE, 0);
        if !data {
            if matches!(response, Response::Short { busy: true, .. }) {
                self.raise(INT_TRANSFER_COMPLETE, 0);
            }
            return;
        }
        let blocks = if mode & MODE_MULTI == 0 {
            1
        } else if mode & MODE_BLOCK_COUNT != 0 {
            u32::from(self.get16(BLOCK_COUNT)).max(1)
        } else {
            u32::MAX
        };
        self.buffer.clear();
        if mode & MODE_READ != 0 {
            self.phase = DataPhase::Read {
                blocks_left: blocks,
            };
            if self.dma() {
                self.dma_waiting = true;
            } else {
                self.fill_read_buffer();
            }
        } else {
            self.phase = DataPhase::Write {
                blocks_left: blocks,
            };
            if self.dma() {
                self.dma_waiting = true;
            } else {
                self.raise(INT_BUFFER_WRITE_READY, 0);
            }
        }
    }

    /// The card's response, or `None` when there's no card or it stayed
    /// quiet.
    fn send(&mut self, index: u8, arg: u32) -> Option<Response> {
        let mut slot = self.slot.lock().ok()?;
        let card = slot.as_mut()?;
        match card.command(index, arg) {
            Response::None => None,
            response => Some(response),
        }
    }

    fn store_response(&mut self, response: Response, at: u64) {
        match response {
            Response::None => {}
            Response::Short { value, .. } => self.put32(at, value),
            Response::Long(words) => {
                // The CRC byte is dropped: RESP[119:0] holds bits 127:8.
                let wide = (u128::from(words[0]) << 96)
                    | (u128::from(words[1]) << 64)
                    | (u128::from(words[2]) << 32)
                    | u128::from(words[3]);
                let stored = wide >> 8;
                for word in 0..4 {
                    self.put32(RESPONSE + word * 4, (stored >> (32 * word)) as u32);
                }
            }
        }
    }

    /// Reads the card's next block into the buffer for the port.
    fn fill_read_buffer(&mut self) {
        let DataPhase::Read { blocks_left } = self.phase else {
            return;
        };
        if blocks_left == 0 {
            return;
        }
        let block = self.next_card_block();
        match block {
            Some(bytes) => {
                self.buffer.extend(bytes);
                self.raise(INT_BUFFER_READ_READY, 0);
            }
            None => {
                self.phase = DataPhase::Idle;
                self.raise(0, ERR_DATA_TIMEOUT);
            }
        }
    }

    fn next_card_block(&mut self) -> Option<Vec<u8>> {
        let size = self.block_size();
        let mut slot = self.slot.lock().ok()?;
        let card = slot.as_mut()?;
        let mut bytes = card.read_data()?;
        bytes.resize(size, 0);
        Some(bytes)
    }

    /// One block done; ends the transfer after the last.
    fn block_done(&mut self) {
        let left = match &mut self.phase {
            DataPhase::Read { blocks_left } | DataPhase::Write { blocks_left } => {
                *blocks_left = blocks_left.saturating_sub(1);
                *blocks_left
            }
            DataPhase::Idle => return,
        };
        let mode = self.get16(TRANSFER_MODE);
        if mode & MODE_BLOCK_COUNT != 0 && mode & MODE_MULTI != 0 {
            let count = self.get16(BLOCK_COUNT).saturating_sub(1);
            self.put16(BLOCK_COUNT, count);
        }
        if left == 0 {
            self.finish_transfer();
        }
    }

    fn finish_transfer(&mut self) {
        let mode = self.get16(TRANSFER_MODE);
        self.phase = DataPhase::Idle;
        self.buffer.clear();
        if mode & MODE_MULTI != 0
            && mode & (3 << 2) == MODE_AUTO_CMD12
            && let Some(response) = self.send(12, 0)
        {
            self.store_response(response, RESPONSE + 12);
        }
        self.raise(INT_TRANSFER_COMPLETE, 0);
    }

    fn read_port(&mut self, size: AccessSize) -> u64 {
        let mut value = 0u64;
        for byte in 0..size.bytes() {
            let Some(b) = self.buffer.pop_front() else {
                break;
            };
            value |= u64::from(b) << (8 * byte);
        }
        if self.buffer.is_empty() && matches!(self.phase, DataPhase::Read { .. }) && !self.dma() {
            self.block_done();
            self.fill_read_buffer();
        }
        value
    }

    fn write_port(&mut self, size: AccessSize, value: u64) {
        if !matches!(self.phase, DataPhase::Write { .. }) {
            return;
        }
        for byte in 0..size.bytes() {
            self.buffer.push_back((value >> (8 * byte)) as u8);
        }
        if self.buffer.len() >= self.block_size() {
            let block: Vec<u8> = self.buffer.drain(..self.block_size()).collect();
            if let Ok(mut slot) = self.slot.lock()
                && let Some(card) = slot.as_mut()
            {
                card.write_data(&block);
            }
            self.block_done();
            if matches!(self.phase, DataPhase::Write { .. }) {
                self.raise(INT_BUFFER_WRITE_READY, 0);
            }
        }
    }

    /// The memory runs a DMA transfer covers: SDMA's one buffer, or
    /// ADMA2's descriptor list. `None` with an ADMA error.
    fn dma_runs(&mut self, memory: &mut dyn DmaMemory) -> Option<Vec<(u64, usize)>> {
        let select = (self.regs[HOST_CONTROL as usize] >> DMA_SELECT_SHIFT) & 3;
        if select == 0 {
            let total = self.block_size() * self.blocks_requested() as usize;
            let address = u64::from(self.get32(SDMA_ADDRESS));
            return Some(vec![(address, total)]);
        }
        let wide = select == 3;
        let mut runs = Vec::new();
        let mut at = u64::from_le_bytes(
            self.regs[ADMA_ADDRESS as usize..ADMA_ADDRESS as usize + 8]
                .try_into()
                .unwrap(),
        );
        if !wide {
            at &= 0xFFFF_FFFF;
        }
        for _ in 0..4096 {
            let len = if wide { 16 } else { 8 };
            let mut raw = [0u8; 16];
            if !memory.read(self.dma_map.bus_address(at), &mut raw[..len]) {
                return None;
            }
            let attributes = u16::from_le_bytes([raw[0], raw[1]]);
            let length = match u16::from_le_bytes([raw[2], raw[3]]) {
                0 => 0x1_0000,
                n => usize::from(n),
            };
            let address = if wide {
                u64::from_le_bytes(raw[4..12].try_into().unwrap())
            } else {
                u64::from(u32::from_le_bytes(raw[4..8].try_into().unwrap()))
            };
            if attributes & 1 == 0 {
                return None;
            }
            match (attributes >> 4) & 3 {
                // Transfer.
                2 => runs.push((address, length)),
                // Link.
                3 => {
                    at = address;
                    continue;
                }
                _ => {}
            }
            if attributes & 2 != 0 {
                return Some(runs);
            }
            at += len as u64;
        }
        None
    }

    /// Ends a DMA transfer with an error: a bad descriptor or address, or
    /// a card that stopped sending.
    fn dma_failed(&mut self, error: u16) {
        if error == ERR_ADMA {
            self.regs[ADMA_ERROR as usize] = 1;
        }
        self.phase = DataPhase::Idle;
        self.raise(0, error);
    }

    fn blocks_requested(&self) -> u32 {
        match self.phase {
            DataPhase::Read { blocks_left } | DataPhase::Write { blocks_left } => {
                blocks_left.min(u32::from(self.get16(BLOCK_COUNT)).max(1))
            }
            DataPhase::Idle => 0,
        }
    }
}

impl Device for Sdhci {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        self.check_slot();
        if offset == BUFFER {
            return self.read_port(size);
        }
        if offset >= 0x100 {
            return self.vendor.get(&offset).copied().unwrap_or(0) & size.mask();
        }
        if (PRESENT_STATE..PRESENT_STATE + 4).contains(&offset) {
            let shift = (offset - PRESENT_STATE) * 8;
            return (u64::from(self.present_state()) >> shift) & size.mask();
        }
        let mut value = 0u64;
        for byte in 0..size.bytes() as u64 {
            let at = (offset + byte) as usize;
            if at < self.regs.len() {
                value |= u64::from(self.regs[at]) << (8 * byte);
            }
        }
        value
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        self.check_slot();
        if offset == BUFFER {
            self.write_port(size, value);
            return;
        }
        if offset >= 0x100 {
            self.vendor.insert(offset, value & size.mask());
            return;
        }
        let mut issue = false;
        for byte in 0..size.bytes() as u64 {
            let at = offset + byte;
            let b = (value >> (8 * byte)) as u8;
            match at {
                // Read-only: response, present state, capabilities and the
                // version.
                0x10..=0x1F | 0x24..=0x27 | 0x40..=0x4F | 0xFC..=0xFF => {}
                // Write 1 to clear.
                0x30..=0x33 => {
                    self.regs[at as usize] &= !b;
                }
                0x2C => {
                    let mut b = b & !(CLOCK_INTERNAL_STABLE as u8);
                    if b & CLOCK_INTERNAL_ENABLE as u8 != 0 {
                        b |= CLOCK_INTERNAL_STABLE as u8;
                    }
                    self.regs[at as usize] = b;
                }
                0x2F => {
                    if b & 1 != 0 {
                        self.reset_all();
                    } else if b & 6 != 0 {
                        if b & 4 != 0 {
                            self.reset_data();
                        }
                        let status = self.get16(NORMAL_STATUS)
                            & !(if b & 2 != 0 { INT_COMMAND_COMPLETE } else { 0 });
                        self.put16(NORMAL_STATUS, status);
                    }
                    // Resets clear themselves.
                    self.regs[at as usize] = 0;
                }
                0x0F => {
                    self.regs[at as usize] = b;
                    issue = true;
                }
                _ => self.regs[at as usize] = b,
            }
        }
        if (NORMAL_STATUS..NORMAL_STATUS + 4).contains(&offset) {
            let normal = self.get16(NORMAL_STATUS);
            let summary = if self.get16(ERROR_STATUS) != 0 {
                normal | INT_ERROR
            } else {
                normal & !INT_ERROR
            };
            self.put16(NORMAL_STATUS, summary);
        }
        if issue {
            self.issue();
        }
        self.update_irq();
    }

    fn reset(&mut self) {
        self.reset_all();
        self.had_card = false;
        self.level = false;
        self.lines.set(self.irq, false);
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<crate::sched::Cycles> {
        self.dma_waiting.then_some(0)
    }

    fn dma_pending(&self) -> bool {
        self.dma_waiting
    }

    fn run_dma(&mut self, memory: &mut dyn DmaMemory) {
        self.dma_waiting = false;
        let Some(runs) = self.dma_runs(memory) else {
            self.dma_failed(ERR_ADMA);
            return;
        };
        let reading = matches!(self.phase, DataPhase::Read { .. });
        let size = self.block_size();
        let mut pending: Vec<u8> = Vec::new();
        for (address, length) in runs {
            let address = self.dma_map.bus_address(address);
            if reading {
                while pending.len() < length {
                    if !matches!(self.phase, DataPhase::Read { .. }) {
                        break;
                    }
                    let Some(block) = self.next_card_block() else {
                        self.dma_failed(ERR_DATA_TIMEOUT);
                        return;
                    };
                    pending.extend(block);
                    self.block_done();
                }
                let take = length.min(pending.len());
                if !memory.write(address, &pending[..take]) {
                    self.dma_failed(ERR_ADMA);
                    return;
                }
                pending.drain(..take);
            } else {
                let mut data = vec![0u8; length];
                if !memory.read(address, &mut data) {
                    self.dma_failed(ERR_ADMA);
                    return;
                }
                pending.extend(data);
                while pending.len() >= size && matches!(self.phase, DataPhase::Write { .. }) {
                    let block: Vec<u8> = pending.drain(..size).collect();
                    if let Ok(mut slot) = self.slot.lock()
                        && let Some(card) = slot.as_mut()
                    {
                        card.write_data(&block);
                    }
                    self.block_done();
                }
            }
            if matches!(self.phase, DataPhase::Idle) {
                break;
            }
        }
        if !matches!(self.phase, DataPhase::Idle) {
            // A descriptor list shorter than the block count stops the
            // transfer where it ends, as a stop-at-block-gap would.
            self.finish_transfer();
        }
    }

    fn save_state(&self) -> StateResult<Vec<u8>> {
        let regs: &[u8] = &self.regs;
        let buffer: Vec<u8> = self.buffer.iter().copied().collect();
        state::encode(&(
            regs,
            &self.vendor,
            &self.phase,
            buffer,
            self.dma_waiting,
            self.had_card,
            self.level,
        ))
    }

    fn load_state(&mut self, bytes: &[u8]) -> StateResult<()> {
        let regs: Vec<u8>;
        let buffer: Vec<u8>;
        (
            regs,
            self.vendor,
            self.phase,
            buffer,
            self.dma_waiting,
            self.had_card,
            self.level,
        ) = state::decode(bytes)?;
        if regs.len() != self.regs.len() {
            return Err(state::StateError::Mismatch(self.name.clone()));
        }
        self.regs.copy_from_slice(&regs);
        self.buffer = buffer.into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irq::IrqLines;
    use crate::sd::{BLOCK, SparseStore};

    const IRQ: u32 = 40;

    struct Ram(Vec<u8>);

    impl DmaMemory for Ram {
        fn read(&mut self, addr: u64, buf: &mut [u8]) -> bool {
            let at = addr as usize;
            buf.copy_from_slice(&self.0[at..at + buf.len()]);
            true
        }
        fn write(&mut self, addr: u64, data: &[u8]) -> bool {
            let at = addr as usize;
            self.0[at..at + data.len()].copy_from_slice(data);
            true
        }
    }

    fn host() -> (Sdhci, SharedSlot, SharedIrqLines) {
        let slot: SharedSlot = Arc::new(Mutex::new(Some(SdCard::new(Box::new(SparseStore::new(
            1 << 20,
        ))))));
        let lines = IrqLines::new();
        let host = Sdhci::new(
            "sd",
            SdhciConfig::default(),
            slot.clone(),
            lines.clone(),
            IRQ,
        );
        (host, slot, lines)
    }

    fn command(host: &mut Sdhci, index: u16, arg: u32, flags: u16) -> u32 {
        host.write(NORMAL_STATUS, AccessSize::Word, 0xFFFF_FFFF);
        host.write(ARGUMENT, AccessSize::Word, u64::from(arg));
        host.write(COMMAND, AccessSize::Half, u64::from((index << 8) | flags));
        assert_ne!(
            host.read(NORMAL_STATUS, AccessSize::Half) & u64::from(INT_COMMAND_COMPLETE),
            0,
            "CMD{index} completes"
        );
        host.read(RESPONSE, AccessSize::Word) as u32
    }

    fn select(host: &mut Sdhci) {
        host.write(NORMAL_STATUS_ENABLE, AccessSize::Word, 0xFFFF_FFFF);
        command(host, 0, 0, 0);
        command(host, 8, 0x1AA, 0x1A);
        command(host, 55, 0, 0x1A);
        command(host, 41, 0x40FF_8000, 0x02);
        command(host, 2, 0, 0x09);
        let rca = command(host, 3, 0, 0x1A) & 0xFFFF_0000;
        command(host, 9, rca, 0x09);
        let c_size = (host.read(RESPONSE + 4, AccessSize::Word) >> 8) & 0x3F_FFFF;
        assert_eq!((c_size + 1) * 1024, 1 << 20, "CSD shifted by a byte");
        command(host, 7, rca, 0x1B);
    }

    #[test]
    fn the_clock_reports_stable_and_reset_clears_itself() {
        let (mut host, _, _) = host();
        host.write(CLOCK_CONTROL, AccessSize::Half, 1);
        assert_eq!(host.read(CLOCK_CONTROL, AccessSize::Half) & 2, 2);
        host.write(SOFTWARE_RESET, AccessSize::Byte, 1);
        assert_eq!(host.read(SOFTWARE_RESET, AccessSize::Byte), 0);
        assert_ne!(
            host.read(PRESENT_STATE, AccessSize::Word) & u64::from(PRESENT_CARD_INSERTED),
            0
        );
    }

    #[test]
    fn pio_reads_come_through_the_buffer_port() {
        let (mut host, slot, lines) = host();
        slot.lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .store_mut()
            .write_block(5, &[0x11; BLOCK]);
        select(&mut host);
        host.write(
            NORMAL_SIGNAL_ENABLE,
            AccessSize::Half,
            u64::from(INT_BUFFER_READ_READY),
        );
        host.write(BLOCK_SIZE, AccessSize::Half, 512);
        host.write(TRANSFER_MODE, AccessSize::Half, u64::from(MODE_READ));
        command(&mut host, 17, 5, 0x3A);
        assert!(lines.level(IRQ));
        assert_ne!(
            host.read(PRESENT_STATE, AccessSize::Word) & u64::from(PRESENT_BUFFER_READ),
            0
        );
        for _ in 0..128 {
            assert_eq!(host.read(BUFFER, AccessSize::Word), 0x1111_1111);
        }
        assert_ne!(
            host.read(NORMAL_STATUS, AccessSize::Half) & u64::from(INT_TRANSFER_COMPLETE),
            0
        );
    }

    #[test]
    fn adma2_moves_blocks_both_ways() {
        let (mut host, _, _) = host();
        select(&mut host);
        let mut ram = Ram(vec![0; 0x10000]);
        // Two transfer descriptors and an end mark, 64-bit format.
        let descriptor = |len: u16, addr: u64, end: bool| {
            let mut d = vec![0u8; 16];
            let attributes: u16 = 0x21 | if end { 2 } else { 0 };
            d[0..2].copy_from_slice(&attributes.to_le_bytes());
            d[2..4].copy_from_slice(&len.to_le_bytes());
            d[4..12].copy_from_slice(&addr.to_le_bytes());
            d
        };
        ram.0[0x100..0x110].copy_from_slice(&descriptor(512, 0x1000, false));
        ram.0[0x110..0x120].copy_from_slice(&descriptor(512, 0x3000, true));
        ram.0[0x1000..0x1200].fill(0xAA);
        ram.0[0x3000..0x3200].fill(0xBB);
        host.write(HOST_CONTROL, AccessSize::Byte, 3 << DMA_SELECT_SHIFT);
        host.write(ADMA_ADDRESS, AccessSize::Double, 0x100);
        host.write(BLOCK_SIZE, AccessSize::Half, 512);
        host.write(BLOCK_COUNT, AccessSize::Half, 2);
        let write = MODE_DMA | MODE_BLOCK_COUNT | MODE_MULTI | MODE_AUTO_CMD12;
        host.write(TRANSFER_MODE, AccessSize::Half, u64::from(write));
        command(&mut host, 25, 8, 0x3A);
        assert!(host.dma_pending());
        host.run_dma(&mut ram);
        assert_ne!(
            host.read(NORMAL_STATUS, AccessSize::Half) & u64::from(INT_TRANSFER_COMPLETE),
            0
        );

        ram.0[0x1000..0x1200].fill(0);
        ram.0[0x3000..0x3200].fill(0);
        host.write(BLOCK_COUNT, AccessSize::Half, 2);
        host.write(
            TRANSFER_MODE,
            AccessSize::Half,
            u64::from(write | MODE_READ),
        );
        command(&mut host, 18, 8, 0x3A);
        host.run_dma(&mut ram);
        assert_eq!(ram.0[0x1000], 0xAA);
        assert_eq!(ram.0[0x31FF], 0xBB);
    }

    #[test]
    fn a_descriptor_without_its_valid_bit_is_an_adma_error() {
        let (mut host, _, _) = host();
        select(&mut host);
        let mut ram = Ram(vec![0; 0x1000]);
        // Attribute 0x20: a transfer descriptor with the valid bit clear.
        ram.0[0x100..0x108].copy_from_slice(&[0x20, 0, 0, 2, 0, 0x08, 0, 0]);
        host.write(HOST_CONTROL, AccessSize::Byte, 2 << DMA_SELECT_SHIFT);
        host.write(ADMA_ADDRESS, AccessSize::Word, 0x100);
        host.write(BLOCK_SIZE, AccessSize::Half, 512);
        host.write(
            TRANSFER_MODE,
            AccessSize::Half,
            u64::from(MODE_DMA | MODE_READ),
        );
        command(&mut host, 17, 0, 0x3A);
        host.run_dma(&mut ram);
        let status = host.read(NORMAL_STATUS, AccessSize::Word);
        assert_ne!((status >> 16) & u64::from(ERR_ADMA), 0);
        assert_eq!(host.read(ADMA_ERROR, AccessSize::Byte), 1);
        assert_eq!(
            host.read(PRESENT_STATE, AccessSize::Word) & u64::from(PRESENT_DATA_INHIBIT),
            0,
            "the data lines are free again"
        );
    }

    #[test]
    fn an_empty_slot_times_out_and_raises_the_error_summary() {
        let (mut host, slot, _) = host();
        host.write(NORMAL_STATUS_ENABLE, AccessSize::Word, 0xFFFF_FFFF);
        *slot.lock().unwrap() = None;
        host.write(COMMAND, AccessSize::Half, 0);
        let status = host.read(NORMAL_STATUS, AccessSize::Word);
        assert_ne!(status & u64::from(INT_ERROR), 0);
        assert_ne!((status >> 16) & u64::from(ERR_COMMAND_TIMEOUT), 0);
        assert_ne!(status & u64::from(INT_CARD_REMOVAL), 0, "the card left");
    }
}
