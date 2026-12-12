// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! CPU interface registers of an interrupt controller.
//!
//! ARM GICv3 splits the interrupt controller in two halves: memory-mapped
//! distributor and redistributor blocks, and the per-CPU interface that is
//! only reachable through system registers. The core forwards the system
//! register accesses here so the machine keeps one implementation of the
//! controller.

use crate::device::Device;

/// The CPU interface registers a core may access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IccReg {
    Pmr,
    Bpr0,
    Bpr1,
    Ctlr,
    Igrpen0,
    Igrpen1,
    Rpr,
    Hppir0,
    Hppir1,
    Iar0,
    Iar1,
    Eoir0,
    Eoir1,
    Dir,
    Sre,
    Sgi0r,
    Sgi1r,
    Asgi1r,
    Ap0r(u8),
    Ap1r(u8),
}

pub trait IrqController: Device {
    /// Number of CPU interfaces this controller drives.
    fn cpu_count(&self) -> usize;

    /// True when an interrupt is pending and enabled for the given CPU.
    fn irq_pending(&mut self, cpu: usize) -> bool;

    /// True when a group 0 interrupt is pending and enabled for the given CPU.
    fn fiq_pending(&mut self, cpu: usize) -> bool;

    /// Drives a private peripheral interrupt line. Level-triggered PPIs stay
    /// asserted until the source clears them.
    fn set_ppi_level(&mut self, cpu: usize, intid: u32, level: bool);

    fn sysreg_read(&mut self, cpu: usize, reg: IccReg) -> u64;

    fn sysreg_write(&mut self, cpu: usize, reg: IccReg, value: u64);

    /// True if an interrupt line changed since the controller last looked,
    /// so a core's answer from [`IrqController::irq_pending`] may be stale.
    fn lines_changed(&self) -> bool {
        true
    }
}

/// Interrupt lines peripherals drive, indexed by interrupt ID. Devices hold
/// a shared handle and set levels or pulse edges; the interrupt controller
/// picks the changes up when a core looks for pending interrupts.
#[derive(Debug, Default)]
pub struct IrqLines {
    levels: [std::sync::atomic::AtomicU64; LINE_WORDS],
    edges: [std::sync::atomic::AtomicU64; LINE_WORDS],
    dirty: std::sync::atomic::AtomicU64,
}

/// 1024 interrupt IDs, the GICv3 SPI range included.
pub const LINE_COUNT: u32 = 1024;
const LINE_WORDS: usize = (LINE_COUNT / 64) as usize;

pub type SharedIrqLines = std::sync::Arc<IrqLines>;

impl IrqLines {
    pub fn new() -> SharedIrqLines {
        std::sync::Arc::new(Self::default())
    }

    /// Drives a level-sensitive line.
    pub fn set(&self, line: u32, level: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(word) = self.levels.get((line / 64) as usize) else {
            return;
        };
        let bit = 1u64 << (line % 64);
        let old = if level {
            word.fetch_or(bit, Relaxed)
        } else {
            word.fetch_and(!bit, Relaxed)
        };
        if (old & bit != 0) != level {
            self.dirty.fetch_or(1 << (line / 64), Relaxed);
        }
    }

    /// Signals an edge on a line, for edge-triggered sources.
    pub fn pulse(&self, line: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(word) = self.edges.get((line / 64) as usize) {
            word.fetch_or(1 << (line % 64), Relaxed);
            self.dirty.fetch_or(1 << (line / 64), Relaxed);
        }
    }

    pub fn level(&self, line: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.levels
            .get((line / 64) as usize)
            .is_some_and(|word| word.load(Relaxed) & (1 << (line % 64)) != 0)
    }

    /// True if a line changed since the controller last looked.
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(std::sync::atomic::Ordering::Relaxed) != 0
    }

    /// Takes the set of changed 64-line words, as a bit mask, and clears it.
    pub fn take_dirty(&self) -> u64 {
        self.dirty.swap(0, std::sync::atomic::Ordering::Relaxed)
    }

    /// The levels of the 64 lines in `word`.
    pub fn levels_word(&self, word: usize) -> u64 {
        self.levels[word].load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Levels, pending edges and the changed-word mask, for a saved state.
    pub fn snapshot(&self) -> (Vec<u64>, Vec<u64>, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            self.levels.iter().map(|word| word.load(Relaxed)).collect(),
            self.edges.iter().map(|word| word.load(Relaxed)).collect(),
            self.dirty.load(Relaxed),
        )
    }

    /// Puts back what [`IrqLines::snapshot`] returned.
    pub fn restore(&self, levels: &[u64], edges: &[u64], dirty: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        for (word, value) in self.levels.iter().zip(levels) {
            word.store(*value, Relaxed);
        }
        for (word, value) in self.edges.iter().zip(edges) {
            word.store(*value, Relaxed);
        }
        self.dirty.store(dirty, Relaxed);
    }

    /// Drops every line and pending edge, and marks them all changed.
    pub fn clear(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        for word in self.levels.iter().chain(&self.edges) {
            word.store(0, Relaxed);
        }
        self.dirty.store((1 << LINE_WORDS) - 1, Relaxed);
    }

    /// Takes and clears the pending edges of the 64 lines in `word`.
    pub fn take_edges_word(&self, word: usize) -> u64 {
        self.edges[word].swap(0, std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_track_levels_edges_and_changes() {
        let lines = IrqLines::new();
        lines.set(100, true);
        assert!(lines.level(100));
        assert_eq!(lines.take_dirty(), 1 << 1);
        lines.set(100, true);
        assert_eq!(lines.take_dirty(), 0, "no change, nothing dirty");
        lines.pulse(70);
        assert_eq!(lines.take_dirty(), 1 << 1);
        assert_eq!(lines.take_edges_word(1), 1 << 6);
        assert_eq!(lines.take_edges_word(1), 0);
        lines.set(100, true);
        lines.pulse(70);
        lines.take_dirty();
        lines.clear();
        assert!(!lines.level(100));
        assert_eq!(lines.take_edges_word(1), 0);
        assert_eq!(lines.take_dirty(), (1 << LINE_WORDS) - 1);
    }
}
