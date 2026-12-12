// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The Cadence HPNFC NAND flash controller (`cdns,hp-nfc` at 0x19800000)
//! with the camera's flash behind it, as loader1 and the application's
//! `md_nf_hwctrl.c` drive it.
//!
//! Register offsets and status bits follow the mainline Linux driver for
//! this controller (`cadence-nand-controller.c`). Both firmware drivers
//! submit PIO commands (CMD_REG0 type 1) and resets (type 2) on thread 0,
//! move page data by bus-master DMA and wait for CMD_STATUS bit 15. With
//! ECC on (ECC_CONFIG_0 bit 0) a read returns the page and its eight
//! metadata bytes; with ECC off it returns the page and the raw spare area.
//! The geometry registers at 0x424 and 0x428 hold what the controller's
//! own device discovery finds.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use novem_core::bus::AccessSize;
use novem_core::device::{Device, DmaMemory};
use novem_core::irq::SharedIrqLines;

use crate::ftl::{META_SIZE, NandArray, PAGE_SIZE, PAGES_PER_BLOCK, SPARE_SIZE};

/// DRAM as the controller's 32-bit DMA port sees it. Bus addresses with
/// bit 31 set land in DRAM at 0x4_0000_0000 plus a window loader1 programs
/// at 0x140400B0 (the DRAM offset of the buffer, masked to 2 GiB), plus the
/// low 31 bits. Lower bus addresses reach the on-chip memories directly.
pub const DMA_DRAM_BASE: u64 = 0x4_0000_0000;
const DMA_DRAM_FLAG: u64 = 0x8000_0000;

/// The DRAM window register, shared with the controller.
pub type DmaWindow = Arc<AtomicU64>;

/// The flash chip, shared with whatever else reads it, such as the boot ROM.
pub type SharedNand = Arc<Mutex<NandArray>>;

const CMD_REG0: u64 = 0x000;
const CMD_REG1: u64 = 0x004;
const CMD_REG2: u64 = 0x008;
const CMD_REG3: u64 = 0x00C;
const CMD_STATUS_PTR: u64 = 0x010;
const CMD_STATUS: u64 = 0x014;
const INTR_STATUS: u64 = 0x110;
const INTR_ENABLE: u64 = 0x114;
const CTRL_STATUS: u64 = 0x118;
const TRD_STATUS: u64 = 0x120;
const TRD_ERR_INT_STATUS: u64 = 0x128;
const TRD_ERR_INT_ENABLE: u64 = 0x130;
const TRD_COMP_INT_STATUS: u64 = 0x138;
const TRD_TIMEOUT_INT_STATUS: u64 = 0x14C;
const TRD_TIMEOUT_INT_ENABLE: u64 = 0x154;
const TRAN_CFG_0: u64 = 0x400;
const TRAN_CFG_1: u64 = 0x404;
const NF_DEV_LAYOUT: u64 = 0x424;
const NF_DEV_PAGE: u64 = 0x428;
const ECC_CONFIG_0: u64 = 0x42C;
const DLL_PHY_CTRL: u64 = 0x1034;

const CTRL_STATUS_INIT_COMP: u32 = 1 << 9;
const INTR_ENABLE_INTR_EN: u32 = 1 << 31;
const CMD_STATUS_COMP: u32 = 1 << 15;
const CMD_STATUS_FAIL: u32 = 1 << 14;
/// DLL update request; the hardware clears it when the DLL has locked.
const DLL_PHY_CTRL_UPDATE: u32 = 1 << 25;

const CT_PIO: u32 = 1;
const CT_RESET: u32 = 2;
/// PIO command bits: raise the thread-complete interrupt, move the data
/// by bus-master DMA.
const PIO_INT: u32 = 1 << 20;
const PIO_DMA_MASTER: u32 = 1 << 21;

const CMD_ERASE: u32 = 0x1000;
const CMD_PROGRAM: u32 = 0x2100;
const CMD_READ: u32 = 0x2200;

/// A command waiting for `run_dma`.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Command {
    reg0: u32,
    row: u32,
    addr: u64,
    tran_cfg: [u32; 2],
    ecc: bool,
}

pub struct NandController {
    name: String,
    array: SharedNand,
    regs: std::collections::HashMap<u64, u32>,
    pending: Option<Command>,
    /// Status per thread, as CMD_STATUS shows it.
    status: [u32; 8],
    window: DmaWindow,
    lines: SharedIrqLines,
    irq: u32,
    trace: bool,
}

impl std::fmt::Debug for NandController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NandController")
            .field("array", &self.array)
            .field("pending", &self.pending)
            .finish()
    }
}

impl NandController {
    pub fn new(
        name: impl Into<String>,
        array: SharedNand,
        window: DmaWindow,
        lines: SharedIrqLines,
        irq: u32,
    ) -> Self {
        let mut device = Self {
            name: name.into(),
            array,
            regs: std::collections::HashMap::new(),
            pending: None,
            status: [0; 8],
            window,
            lines,
            irq,
            trace: std::env::var_os("NOVEM_TRACE_NAND").is_some(),
        };
        device.reset_registers();
        device
    }

    fn reset_registers(&mut self) {
        self.regs.clear();
        self.regs.insert(CTRL_STATUS, CTRL_STATUS_INIT_COMP);
        self.regs.insert(NF_DEV_LAYOUT, PAGES_PER_BLOCK);
        self.regs
            .insert(NF_DEV_PAGE, ((SPARE_SIZE as u32) << 16) | PAGE_SIZE as u32);
        self.pending = None;
        self.status = [0; 8];
    }

    fn reg(&self, offset: u64) -> u32 {
        self.regs.get(&offset).copied().unwrap_or(0)
    }

    fn thread(&self) -> usize {
        (self.reg(CMD_STATUS_PTR) & 7) as usize
    }

    fn update_line(&self) {
        let enabled = self.reg(INTR_ENABLE) & INTR_ENABLE_INTR_EN != 0;
        let raised = self.reg(INTR_STATUS) & self.reg(INTR_ENABLE) & 0x007F_0000 != 0
            || self.reg(TRD_COMP_INT_STATUS) != 0
            || self.reg(TRD_ERR_INT_STATUS) & self.reg(TRD_ERR_INT_ENABLE) != 0
            || self.reg(TRD_TIMEOUT_INT_STATUS) & self.reg(TRD_TIMEOUT_INT_ENABLE) != 0;
        self.lines.set(self.irq, enabled && raised);
    }

    fn dma_address(&self, bus: u64) -> u64 {
        if bus & DMA_DRAM_FLAG != 0 {
            DMA_DRAM_BASE
                .wrapping_add(self.window.load(Ordering::Relaxed))
                .wrapping_add(bus & (DMA_DRAM_FLAG - 1))
        } else {
            bus
        }
    }

    fn submit(&mut self) {
        let reg0 = self.reg(CMD_REG0);
        let thread = ((reg0 >> 24) & 7) as usize;
        let command = Command {
            reg0,
            row: self.reg(CMD_REG1),
            addr: self
                .dma_address(u64::from(self.reg(CMD_REG2)) | (u64::from(self.reg(CMD_REG3)) << 32)),
            tran_cfg: [self.reg(TRAN_CFG_0), self.reg(TRAN_CFG_1)],
            ecc: self.reg(ECC_CONFIG_0) & 1 != 0,
        };
        if self.trace {
            novem_core::diag::trace(format_args!(
                "[nand] cmd reg0={:#x} row={:#x} addr={:#x} tran={:#x}/{:#x} ecc={}",
                command.reg0,
                command.row,
                command.addr,
                command.tran_cfg[0],
                command.tran_cfg[1],
                command.ecc
            ));
        }
        self.status[thread] = 0;
        self.pending = Some(command);
    }

    /// Bytes moved per page: sectors of `TRAN_CFG_1[15:0]` bytes, the last
    /// one `TRAN_CFG_1[31:16]`, starting at column `TRAN_CFG_0[31:16]`.
    fn page_transfer(tran_cfg: [u32; 2]) -> (usize, usize) {
        let sectors = (tran_cfg[0] & 0xFF) as usize;
        let column = (tran_cfg[0] >> 16) as usize;
        let sector = (tran_cfg[1] & 0xFFFF) as usize;
        let last = (tran_cfg[1] >> 16) as usize;
        let len = if sectors == 0 {
            PAGE_SIZE
        } else {
            sector * (sectors - 1) + last
        };
        (column, len)
    }

    /// The page as the transfer sees it: data, then metadata with ECC on or
    /// the raw spare area with it off.
    fn page_image(&self, row: u32, ecc: bool) -> Vec<u8> {
        let page = self.array.lock().expect("nand").read(row);
        let spare = page.raw_spare();
        let mut out = page.data;
        if ecc {
            out.extend_from_slice(&page.meta);
            out.resize(PAGE_SIZE + SPARE_SIZE, 0xFF);
        } else {
            out.extend_from_slice(&spare);
        }
        out
    }

    fn execute(&mut self, command: Command, memory: &mut dyn DmaMemory) -> bool {
        let kind = command.reg0 >> 30;
        if kind == CT_RESET {
            return true;
        }
        if kind != CT_PIO {
            return false;
        }
        let code = command.reg0 & 0xFF00;
        let pages = (command.reg0 & 0xFF) + 1;
        // The row address keeps the chip select in bits 31:24.
        let row = command.row & 0x00FF_FFFF;
        match code {
            CMD_READ | CMD_PROGRAM => {
                if command.reg0 & PIO_DMA_MASTER == 0 {
                    return false;
                }
                let (column, len) = Self::page_transfer(command.tran_cfg);
                for index in 0..pages {
                    let addr = command.addr + u64::from(index) * len as u64;
                    let page = row + index;
                    if code == CMD_READ {
                        let image = self.page_image(page, command.ecc);
                        let mut buf = vec![0xFF; len];
                        for (at, byte) in buf.iter_mut().enumerate() {
                            if let Some(value) = image.get(column + at) {
                                *byte = *value;
                            }
                        }
                        if !memory.write(addr, &buf) {
                            return false;
                        }
                    } else {
                        let mut buf = vec![0xFF; len];
                        if !memory.read(addr, &mut buf) {
                            return false;
                        }
                        let mut image = vec![0xFF; PAGE_SIZE + SPARE_SIZE];
                        for (at, byte) in buf.iter().enumerate() {
                            if let Some(cell) = image.get_mut(column + at) {
                                *cell = *byte;
                            }
                        }
                        // Metadata follows the page with ECC on, and sits
                        // after the bad-block marker in a raw spare area.
                        let meta_at = if command.ecc {
                            PAGE_SIZE
                        } else {
                            PAGE_SIZE + 2
                        };
                        let mut meta = [0xFF; META_SIZE];
                        meta.copy_from_slice(&image[meta_at..meta_at + META_SIZE]);
                        if self.trace {
                            novem_core::diag::trace(format_args!(
                                "[nand] program row={page:#x} meta={meta:02x?} data={:02x?}",
                                &image[..32]
                            ));
                        }
                        self.array
                            .lock()
                            .expect("nand")
                            .program(page, &image[..PAGE_SIZE], &meta);
                    }
                }
                true
            }
            CMD_ERASE => {
                self.array
                    .lock()
                    .expect("nand")
                    .erase(row / PAGES_PER_BLOCK);
                true
            }
            // Reset, set-feature and the other plain commands need no data.
            _ => true,
        }
    }
}

/// The interconnect register that places the NAND controller's DRAM DMA
/// window. Only the two words at 0x140400B0 are modelled.
#[derive(Debug)]
pub struct NandDmaWindow {
    name: &'static str,
    window: DmaWindow,
}

impl NandDmaWindow {
    pub fn new(window: DmaWindow) -> Self {
        Self::named("nand-dma-window", window)
    }

    /// The same register for another DMA master.
    pub fn named(name: &'static str, window: DmaWindow) -> Self {
        Self { name, window }
    }
}

/// Bus addresses through a DRAM window, for DMA masters on the same 32-bit
/// port as the NAND controller.
#[derive(Debug, Clone)]
pub struct WindowMap(pub DmaWindow);

impl novem_core::sdhci::DmaMap for WindowMap {
    fn bus_address(&self, dma: u64) -> u64 {
        if dma & DMA_DRAM_FLAG != 0 {
            DMA_DRAM_BASE
                .wrapping_add(self.0.load(Ordering::Relaxed))
                .wrapping_add(dma & (DMA_DRAM_FLAG - 1))
        } else {
            dma
        }
    }
}

impl Device for NandDmaWindow {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::state::encode(&self.window.load(Ordering::Relaxed))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        self.window
            .store(novem_core::state::decode(state)?, Ordering::Relaxed);
        Ok(())
    }

    fn name(&self) -> &str {
        self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let value = self.window.load(Ordering::Relaxed);
        (value >> (8 * (offset & 7))) & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let shift = 8 * (offset & 7);
        let mask = size.mask() << shift;
        let current = self.window.load(Ordering::Relaxed);
        self.window.store(
            (current & !mask) | ((value << shift) & mask),
            Ordering::Relaxed,
        );
    }

    fn reset(&mut self) {
        self.window.store(0, Ordering::Relaxed);
    }
}

impl Device for NandController {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::state::encode(&(
            novem_core::state::Blob(self.array.lock().expect("nand").save_overlay()),
            &self.regs,
            &self.pending,
            &self.status,
        ))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let overlay: novem_core::state::Blob;
        (overlay, self.regs, self.pending, self.status) = novem_core::state::decode(state)?;
        self.array.lock().expect("nand").load_overlay(&overlay.0)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let value = match offset {
            CMD_STATUS => self.status[self.thread()],
            TRD_STATUS => u32::from(self.pending.is_some()),
            CTRL_STATUS => {
                let busy = if self.pending.is_some() { 1 << 8 } else { 0 };
                self.reg(CTRL_STATUS) | busy
            }
            _ => self.reg(offset),
        };
        u64::from(value) & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let value = (value & size.mask()) as u32;
        match offset {
            // Interrupt status registers clear the bits written as one.
            INTR_STATUS | TRD_ERR_INT_STATUS | TRD_COMP_INT_STATUS | TRD_TIMEOUT_INT_STATUS => {
                let current = self.reg(offset);
                self.regs.insert(offset, current & !value);
                self.update_line();
            }
            CTRL_STATUS | TRD_STATUS | CMD_STATUS => {}
            DLL_PHY_CTRL => {
                self.regs.insert(offset, value & !DLL_PHY_CTRL_UPDATE);
            }
            CMD_REG0 => {
                self.regs.insert(offset, value);
                self.submit();
            }
            _ => {
                self.regs.insert(offset, value);
                if offset == INTR_ENABLE {
                    self.update_line();
                }
            }
        }
    }

    fn reset(&mut self) {
        self.reset_registers();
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
        let Some(command) = self.pending.take() else {
            return;
        };
        let thread = ((command.reg0 >> 24) & 7) as usize;
        let ok = self.execute(command, memory);
        if self.trace && !ok {
            novem_core::diag::trace(format_args!("[nand] command {:#x} failed", command.reg0));
        }
        self.status[thread] = if ok {
            CMD_STATUS_COMP
        } else {
            CMD_STATUS_COMP | CMD_STATUS_FAIL
        };
        let interrupt = command.reg0 >> 30 != CT_PIO || command.reg0 & PIO_INT != 0;
        if interrupt {
            let bit = 1 << thread;
            if ok {
                let current = self.reg(TRD_COMP_INT_STATUS);
                self.regs.insert(TRD_COMP_INT_STATUS, current | bit);
            } else {
                let current = self.reg(TRD_ERR_INT_STATUS);
                self.regs.insert(TRD_ERR_INT_STATUS, current | bit);
            }
        }
        self.update_line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ftl::{BLOCK_SIZE, RESERVED_BLOCKS};
    use novem_core::irq::IrqLines;

    struct Ram(Vec<u8>);

    impl DmaMemory for Ram {
        fn read(&mut self, addr: u64, buf: &mut [u8]) -> bool {
            let start = addr as usize;
            match self.0.get(start..start + buf.len()) {
                Some(bytes) => {
                    buf.copy_from_slice(bytes);
                    true
                }
                None => false,
            }
        }

        fn write(&mut self, addr: u64, data: &[u8]) -> bool {
            let start = addr as usize;
            match self.0.get_mut(start..start + data.len()) {
                Some(bytes) => {
                    bytes.copy_from_slice(data);
                    true
                }
                None => false,
            }
        }
    }

    const FIRST: u32 = (RESERVED_BLOCKS + 4) * PAGES_PER_BLOCK;

    fn controller() -> (NandController, SharedIrqLines) {
        let mut image = vec![0xFF; BLOCK_SIZE * 8];
        for page in 0..PAGES_PER_BLOCK as usize * 2 {
            let at = 4 * BLOCK_SIZE + page * PAGE_SIZE;
            image[at..at + PAGE_SIZE].fill(page as u8);
        }
        let lines = IrqLines::new();
        let nand = NandController::new(
            "nand",
            Arc::new(Mutex::new(NandArray::from_image(image))),
            DmaWindow::default(),
            lines.clone(),
            231,
        );
        (nand, lines)
    }

    fn word(nand: &mut NandController, offset: u64, value: u32) {
        nand.write(offset, AccessSize::Word, u64::from(value));
    }

    #[test]
    fn reports_discovered_geometry_and_ready() {
        let (mut nand, _) = controller();
        assert_ne!(
            nand.read(CTRL_STATUS, AccessSize::Word) as u32 & CTRL_STATUS_INIT_COMP,
            0
        );
        assert_eq!(nand.read(NF_DEV_LAYOUT, AccessSize::Word), 64);
        assert_eq!(nand.read(NF_DEV_PAGE, AccessSize::Word), 0x40_0800);
    }

    #[test]
    fn ecc_read_returns_page_and_metadata_by_dma() {
        let (mut nand, lines) = controller();
        let mut ram = Ram(vec![0; 0x10000]);
        word(&mut nand, INTR_ENABLE, INTR_ENABLE_INTR_EN);
        word(&mut nand, ECC_CONFIG_0, 0x301);
        // Two 1024-byte sectors, the last with the 8 metadata bytes.
        word(&mut nand, TRAN_CFG_0, 2);
        word(&mut nand, TRAN_CFG_1, (0x408 << 16) | 0x400);
        word(&mut nand, CMD_REG1, FIRST);
        word(&mut nand, CMD_REG2, 0x1000);
        word(&mut nand, CMD_REG3, 0);
        word(&mut nand, CMD_REG0, 0x4020_2200 | PIO_INT | 1);
        assert_eq!(nand.read(TRD_STATUS, AccessSize::Word), 1);
        nand.run_dma(&mut ram);
        assert_eq!(
            nand.read(CMD_STATUS, AccessSize::Word) as u32,
            CMD_STATUS_COMP
        );
        assert_eq!(ram.0[0x1000], 0);
        assert_eq!(
            ram.0[0x1000 + PAGE_SIZE..0x1000 + PAGE_SIZE + 4],
            [0, 0, 4, 0]
        );
        assert_eq!(ram.0[0x1000 + PAGE_SIZE + 8], 1, "second page follows");
        assert!(lines.level(231));
        word(&mut nand, TRD_COMP_INT_STATUS, 1);
        assert!(!lines.level(231));
    }

    #[test]
    fn raw_read_returns_the_spare_area() {
        let (mut nand, _) = controller();
        let mut ram = Ram(vec![0; 0x10000]);
        word(&mut nand, ECC_CONFIG_0, 0x300);
        word(&mut nand, TRAN_CFG_0, 2);
        word(&mut nand, TRAN_CFG_1, (0x440 << 16) | 0x400);
        word(&mut nand, CMD_REG1, FIRST);
        word(&mut nand, CMD_REG2, 0);
        word(&mut nand, CMD_REG0, 0x4020_2200);
        nand.run_dma(&mut ram);
        assert_eq!(ram.0[PAGE_SIZE..PAGE_SIZE + 6], [0xFF, 0xFF, 0, 0, 4, 0]);
    }

    #[test]
    fn dram_buffers_go_through_the_window() {
        let (nand, _) = controller();
        nand.window.store(0x8000_0000, Ordering::Relaxed);
        assert_eq!(nand.dma_address(0x8000_1000), 0x4_8000_1000);
        assert_eq!(nand.dma_address(0x1800_2200), 0x1800_2200);
    }

    #[test]
    fn program_and_erase_change_the_flash() {
        let (mut nand, _) = controller();
        let mut ram = Ram(vec![0x5A; 0x1000]);
        let row = (RESERVED_BLOCKS + 20) * PAGES_PER_BLOCK;
        word(&mut nand, ECC_CONFIG_0, 0x301);
        word(&mut nand, TRAN_CFG_0, 2);
        word(&mut nand, TRAN_CFG_1, (0x408 << 16) | 0x400);
        word(&mut nand, CMD_REG1, row);
        word(&mut nand, CMD_REG2, 0);
        word(&mut nand, CMD_REG0, 0x4020_2100);
        nand.run_dma(&mut ram);
        let page = nand.array.lock().unwrap().read(row);
        assert_eq!(page.data[0], 0x5A);
        assert_eq!(page.meta, [0x5A; META_SIZE]);
        word(&mut nand, CMD_REG1, row);
        word(&mut nand, CMD_REG0, 0x4000_1000);
        nand.run_dma(&mut ram);
        assert!(!nand.array.lock().unwrap().read(row).programmed);
    }
}
