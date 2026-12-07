// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use crate::bus::{Bus, BusError};
use crate::sched::Cycles;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CpuFault {
    #[error(transparent)]
    Bus(#[from] BusError),
    #[error("undefined instruction {word:#x} at {pc:#x}")]
    Undefined { pc: u64, word: u64 },
    #[error("unimplemented: {what} at {pc:#x}")]
    Unimplemented { pc: u64, what: String },
    /// The firmware asked the machine to stop. Not an error.
    #[error("firmware requested shutdown: {reason}")]
    Shutdown { reason: String },
}

/// Interface every CPU core implements. `now` is the machine's cycle count,
/// which cores use to drive their timers.
pub trait Cpu: Send + std::fmt::Debug {
    fn name(&self) -> &str;
    fn reset(&mut self, bus: &mut Bus);
    /// Runs one instruction and returns the cycles it took.
    fn step(&mut self, bus: &mut Bus, now: Cycles) -> Result<Cycles, CpuFault>;
    fn pc(&self) -> u64;
    fn set_irq_line(&mut self, line: u32, asserted: bool);
    /// Instructions executed since reset.
    fn instructions(&self) -> u64 {
        0
    }
    /// Human-readable state, for fault reports.
    fn describe(&self) -> String {
        format!("{} pc={:#x}", self.name(), self.pc())
    }
}
