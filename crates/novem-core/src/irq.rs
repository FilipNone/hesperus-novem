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
}
