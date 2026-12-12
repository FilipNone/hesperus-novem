// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The reset and clock-gate controller at 0x0D154000, as loader1 drives
//! it.
//!
//! The gates come in groups of three registers: a state word at 0x40 + 4n,
//! a set alias at 0x240 + 4n and a clear alias at 0x340 + 4n. Bits 0 to 3
//! of the second group are the four cores: setting one releases that core
//! from reset (loader1 writes 6 to 0x0D154244 to start cores 1 and 2, and 8
//! to start core 3 for a PSCI CPU_ON), and the state word tells PSCI
//! AFFINITY_INFO and the application whether core 3 is up. 0x30 bit 0 is
//! an apply request the hardware clears. Writing 1 to bit 0 of 0x24 resets
//! the whole chip, which loader1 does when the PMIC doesn't answer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use novem_core::bus::AccessSize;
use novem_core::device::Device;

use super::regs::RegisterFile;

const CORE_GATES: u64 = 0x44;
const SET: u64 = 0x200;
const CLEAR: u64 = 0x300;
const APPLY: u64 = 0x30;
const SOFT_RESET: u64 = 0x24;

/// Requests the controller makes of the machine, and the cores' state.
#[derive(Debug, Default)]
pub struct CoreControl {
    /// Cores released from reset and not yet started by the machine.
    pending_release: AtomicU32,
    /// Set when firmware asked for a whole-chip reset.
    chip_reset: AtomicU32,
    /// Bit n set while core n sleeps in WFI.
    wfi: AtomicU32,
}

pub type SharedCoreControl = Arc<CoreControl>;

impl CoreControl {
    pub fn new() -> SharedCoreControl {
        Arc::new(Self::default())
    }

    /// Takes the mask of cores to start.
    pub fn take_releases(&self) -> u32 {
        self.pending_release.swap(0, Ordering::Relaxed)
    }

    pub fn take_chip_reset(&self) -> bool {
        self.chip_reset.swap(0, Ordering::Relaxed) != 0
    }

    /// Records which cores sleep in WFI, bit n for core n.
    pub fn set_wfi(&self, mask: u32) {
        self.wfi.store(mask, Ordering::Relaxed);
    }
}

/// The cluster's WFI status word at 0x0C86A010: bit n is set while core n
/// sleeps in WFI. Loader1's CPU_ON, AFFINITY_INFO and SYSTEM_OFF read it,
/// and the application polls it before SYSTEM_OFF until every other core
/// has parked (`0x11C87C6D0`). Cores held in reset read 0.
#[derive(Debug)]
pub struct WfiStatus {
    control: SharedCoreControl,
}

impl WfiStatus {
    pub fn new(control: SharedCoreControl) -> Self {
        Self { control }
    }
}

impl Device for WfiStatus {
    // The machine works the mask out again after every round.
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        Ok(Vec::new())
    }

    fn load_state(&mut self, _state: &[u8]) -> novem_core::StateResult<()> {
        Ok(())
    }

    fn name(&self) -> &str {
        "cpu-status"
    }

    fn read(&mut self, _offset: u64, _size: AccessSize) -> u64 {
        u64::from(self.control.wfi.load(Ordering::Relaxed))
    }

    fn write(&mut self, _offset: u64, _size: AccessSize, _value: u64) {}
}

#[derive(Debug)]
pub struct ResetController {
    regs: RegisterFile,
    control: SharedCoreControl,
    /// Cores out of reset at power-on.
    boot_cores: u32,
}

impl ResetController {
    pub fn new(control: SharedCoreControl, boot_cores: u32) -> Self {
        let mut device = Self {
            regs: RegisterFile::new("reset-ctl"),
            control,
            boot_cores,
        };
        device.reset();
        device
    }

    fn set_gates(&mut self, offset: u64, value: u64) {
        let old = self.regs.value(offset);
        self.regs.set_value(offset, value);
        if offset == CORE_GATES {
            let released = (value & !old) as u32 & 0xF;
            if released != 0 {
                self.control
                    .pending_release
                    .fetch_or(released, Ordering::Relaxed);
            }
        }
    }
}

impl Device for ResetController {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        self.regs.save_state()
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        self.regs.load_state(state)
    }

    fn name(&self) -> &str {
        "reset-ctl"
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let value = match offset {
            APPLY => self.regs.value(offset) & !1,
            o if (SET..SET + 0x100).contains(&o) => self.regs.value(o - SET),
            o if (CLEAR..CLEAR + 0x100).contains(&o) => self.regs.value(o - CLEAR),
            _ => self.regs.value(offset),
        };
        value & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let value = value & size.mask();
        match offset {
            o if (SET..SET + 0x100).contains(&o) => {
                let target = o - SET;
                let current = self.regs.value(target);
                self.set_gates(target, current | value);
            }
            o if (CLEAR..CLEAR + 0x100).contains(&o) => {
                let target = o - CLEAR;
                let current = self.regs.value(target);
                self.set_gates(target, current & !value);
            }
            o if (0x40..0x100).contains(&o) => self.set_gates(o, value),
            SOFT_RESET => {
                self.regs.set_value(offset, value);
                if value & 1 != 0 {
                    self.control.chip_reset.store(1, Ordering::Relaxed);
                }
            }
            _ => self.regs.set_value(offset, value),
        }
    }

    fn reset(&mut self) {
        self.regs.reset();
        self.regs.set_value(CORE_GATES, u64::from(self.boot_cores));
        self.control.take_releases();
        self.control.take_chip_reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_core_gates_releases_cores() {
        let control = CoreControl::new();
        let mut ctl = ResetController::new(control.clone(), 1);
        assert_eq!(ctl.read(CORE_GATES, AccessSize::Word), 1);
        ctl.write(SET + 0x44, AccessSize::Word, 6);
        assert_eq!(control.take_releases(), 6);
        assert_eq!(control.take_releases(), 0);
        assert_eq!(ctl.read(CORE_GATES, AccessSize::Word), 7);
        ctl.write(SET + 0x44, AccessSize::Word, 8);
        assert_eq!(control.take_releases(), 8);
        // Bits the application sets further up don't start cores.
        ctl.write(SET + 0x44, AccessSize::Word, 0x3000_0000);
        assert_eq!(control.take_releases(), 0);
        ctl.write(CLEAR + 0x44, AccessSize::Word, 8);
        assert_eq!(ctl.read(CORE_GATES, AccessSize::Word), 0x3000_0007);
    }

    #[test]
    fn apply_clears_and_soft_reset_requests_a_chip_reset() {
        let control = CoreControl::new();
        let mut ctl = ResetController::new(control.clone(), 1);
        ctl.write(APPLY, AccessSize::Word, 1);
        assert_eq!(ctl.read(APPLY, AccessSize::Word), 0);
        ctl.write(SOFT_RESET, AccessSize::Word, 1);
        assert!(control.take_chip_reset());
    }
}
