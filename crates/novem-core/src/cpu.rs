// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use crate::bus::{Bus, BusError};
use crate::sched::Cycles;
use crate::state::{StateError, StateResult};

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
    /// Runs instructions from cycle `start` until at least `budget` cycles
    /// are used. Returns the cycles used and the instructions stepped, or
    /// the fault that stopped the core.
    fn run_for(
        &mut self,
        bus: &mut Bus,
        start: Cycles,
        budget: Cycles,
    ) -> Result<(Cycles, u32), CpuFault> {
        let mut used: Cycles = 0;
        let mut steps = 0u32;
        while used < budget {
            used += self.step(bus, start + used)?.max(1);
            steps += 1;
        }
        Ok((used, steps))
    }
    fn pc(&self) -> u64;
    fn set_irq_line(&mut self, line: u32, asserted: bool);
    /// Instructions executed since reset.
    fn instructions(&self) -> u64 {
        0
    }
    /// For a core asleep in [`Cpu::is_waiting`], the machine cycle its own
    /// timer wakes it, or `None` if nothing of its own will. Cores that
    /// can't tell return `Some(0)`.
    fn wake_at(&self) -> Option<Cycles> {
        Some(0)
    }
    /// A hash of the architectural registers, for comparing two runs.
    fn state_hash(&self) -> u64 {
        self.pc()
    }
    /// Human-readable state, for fault reports.
    fn describe(&self) -> String {
        format!("{} pc={:#x}", self.name(), self.pc())
    }
    /// Called when the machine moves on to another core. Exclusive monitors
    /// don't survive the switch, so a store-exclusive that straddles it
    /// fails and the firmware retries.
    fn end_slice(&mut self) {}
    /// Translates a virtual address the way a data read at the current
    /// exception level would, for diagnostics.
    fn debug_translate(&mut self, _bus: &mut Bus, _vaddr: u64) -> Option<u64> {
        None
    }
    /// True while the core runs in the secure state.
    fn is_secure(&self) -> bool {
        true
    }
    /// True while the core sleeps in WFI with nothing pending.
    fn is_waiting(&self) -> bool {
        false
    }
    /// Resets the core and starts it at `entry` in exception level `el`, as
    /// a power controller or a loader handing over would.
    fn start_at(&mut self, bus: &mut Bus, entry: u64, el: u8) {
        self.reset(bus);
        let _ = (entry, el);
    }
    /// The core's architectural state for a saved machine, taken between
    /// slices.
    fn save_state(&self) -> StateResult<Vec<u8>> {
        Err(StateError::Unsupported(self.name().to_owned()))
    }
    /// Restores [`Cpu::save_state`]. Caches built from memory, such as
    /// translated code, start again.
    fn load_state(&mut self, _state: &[u8]) -> StateResult<()> {
        Err(StateError::Unsupported(self.name().to_owned()))
    }
}
