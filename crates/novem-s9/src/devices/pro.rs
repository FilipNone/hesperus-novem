// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The image pipeline's PRO block (`IM_PRO` in the application) at
//! 0x16000000. Most of it is a latching register file whose unit triggers
//! start and stop at once. The sensor-top sync generators get a model,
//! because the application's frame-driven tasks run off their vertical
//! sync:
//! - Four sync generators with triggers at +0x800 + 0x100 * n.
//! - +0x160 enables the vertical-sync interrupts and +0x164 holds their
//!   flags, bit 8 * n for generator n, cleared by writing ones. The
//!   interrupt handler at 0x11D3B5F00 masks +0x164 with 0x01010101 and
//!   hands it to the callback `CE_SensorCtrl_Set_SGVD_CB` installs.
//! - +0x100 holds other sensor-top flags, also cleared by writing ones.
//! - GIC interrupt 181 (the application's table at 0x10FAB63A8 lists it as
//!   182).
//!
//! The generators' line and frame lengths aren't decoded, so a running
//! generator raises its flag at the display's frame rate.

use novem_core::Cycles;
use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;

use super::regs::{RegisterFile, Rule};

pub const SYNC_GENERATORS: usize = 4;
const SG_TRIGGER: u64 = 0x800;
const SG_STRIDE: u64 = 0x100;
const FLAGS: u64 = 0x100;
const VD_ENABLE: u64 = 0x160;
const VD_FLAGS: u64 = 0x164;
const RUNNING: u64 = 1;
const STOPPED: u64 = 2;

#[derive(Debug)]
pub struct Pro {
    regs: RegisterFile,
    lines: SharedIrqLines,
    irq: u32,
    frame_cycles: Cycles,
    now: Cycles,
    next_vd: [Option<Cycles>; SYNC_GENERATORS],
}

impl Pro {
    /// `triggers` lists the unit trigger registers as (first offset,
    /// stride, units). `one_shot` lists start registers of units that
    /// finish a job at once, with the value they read back while idle.
    pub fn new(
        name: &str,
        triggers: &[(u64, u64, u64)],
        one_shot: &[(u64, u64)],
        lines: SharedIrqLines,
        irq: u32,
        frame_cycles: Cycles,
    ) -> Self {
        let mut regs = RegisterFile::new(name)
            .rule(FLAGS, Rule::WriteOneToClear(u64::from(u32::MAX)))
            .rule(VD_FLAGS, Rule::WriteOneToClear(u64::from(u32::MAX)));
        for (first, stride, count) in triggers {
            for unit in 0..*count {
                let trigger = first + stride * unit;
                regs = regs.reset_value(trigger, STOPPED).rule(
                    trigger,
                    Rule::OnWrite(|v| if v & 3 == RUNNING { RUNNING } else { STOPPED }),
                );
            }
        }
        for (offset, idle) in one_shot {
            regs = regs
                .reset_value(*offset, *idle)
                .rule(*offset, Rule::Fixed(*idle));
        }
        Self {
            regs,
            lines,
            irq,
            frame_cycles: frame_cycles.max(1),
            now: 0,
            next_vd: [None; SYNC_GENERATORS],
        }
    }

    fn update_line(&self) {
        let pending = self.regs.value(VD_FLAGS) & self.regs.value(VD_ENABLE) & 0x0101_0101;
        self.lines.set(self.irq, pending != 0);
    }

    fn generator(offset: u64) -> Option<usize> {
        let index = offset.checked_sub(SG_TRIGGER)? / SG_STRIDE;
        (offset.is_multiple_of(SG_STRIDE) && (index as usize) < SYNC_GENERATORS)
            .then_some(index as usize)
    }

    /// Whether sync generator `n` runs.
    pub fn generator_running(&self, n: usize) -> bool {
        self.regs.value(SG_TRIGGER + SG_STRIDE * n as u64) & 3 == RUNNING
    }
}

impl Device for Pro {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::state::encode(&(
            novem_core::state::Blob(self.regs.save_state()?),
            self.now,
            self.next_vd,
        ))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let regs: novem_core::state::Blob;
        (regs, self.now, self.next_vd) = novem_core::state::decode(state)?;
        self.regs.load_state(&regs.0)
    }

    fn name(&self) -> &str {
        self.regs.name()
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        self.regs.read(offset, size)
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        self.regs.write(offset, size, value);
        if let Some(n) = Self::generator(offset) {
            self.next_vd[n] = self
                .generator_running(n)
                .then_some(self.now + self.frame_cycles);
        }
        if offset == VD_FLAGS || offset == VD_ENABLE {
            self.update_line();
        }
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        self.next_vd.iter().flatten().copied().min()
    }

    fn tick(&mut self, now: Cycles) {
        if now <= self.now {
            return;
        }
        self.now = now;
        let mut raised = false;
        for n in 0..SYNC_GENERATORS {
            let Some(due) = self.next_vd[n] else {
                continue;
            };
            if now < due {
                continue;
            }
            let missed = (now - due) / self.frame_cycles;
            self.next_vd[n] = Some(due + (missed + 1) * self.frame_cycles);
            let flags = self.regs.value(VD_FLAGS) | 1 << (8 * n);
            self.regs.set_value(VD_FLAGS, flags);
            raised = true;
        }
        if raised {
            self.update_line();
        }
    }

    fn reset(&mut self) {
        self.regs.reset();
        self.next_vd = [None; SYNC_GENERATORS];
        self.update_line();
    }

    fn hot_reads(&self) -> Vec<(u64, u64)> {
        self.regs.hot_reads()
    }

    fn describe(&self) -> Option<String> {
        self.regs.describe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pro() -> (Pro, SharedIrqLines) {
        let lines = novem_core::irq::IrqLines::new();
        let pro = Pro::new(
            "pro",
            &[(SG_TRIGGER, SG_STRIDE, 4)],
            &[(0x2000, 0x200)],
            lines.clone(),
            181,
            1000,
        );
        (pro, lines)
    }

    #[test]
    fn a_running_sync_generator_raises_vertical_sync() {
        let (mut p, lines) = pro();
        p.write(VD_ENABLE, AccessSize::Word, 0x101);
        p.write(SG_TRIGGER + SG_STRIDE, AccessSize::Word, 1);
        assert_eq!(p.read(SG_TRIGGER + SG_STRIDE, AccessSize::Word), 1);
        p.tick(999);
        assert!(!lines.level(181));
        p.tick(1000);
        assert_eq!(p.read(VD_FLAGS, AccessSize::Word), 0x100);
        assert!(lines.level(181));
        p.write(VD_FLAGS, AccessSize::Word, 0x100);
        assert_eq!(p.read(VD_FLAGS, AccessSize::Word), 0);
        assert!(!lines.level(181));
    }

    #[test]
    fn stopped_or_masked_generators_stay_quiet() {
        let (mut p, lines) = pro();
        p.write(SG_TRIGGER + 2 * SG_STRIDE, AccessSize::Word, 1);
        p.tick(1500);
        assert_eq!(p.read(VD_FLAGS, AccessSize::Word), 0x1_0000);
        assert!(!lines.level(181));
        p.write(VD_FLAGS, AccessSize::Word, 0x1_0000);
        p.write(SG_TRIGGER + 2 * SG_STRIDE, AccessSize::Word, 0);
        assert_eq!(p.read(SG_TRIGGER + 2 * SG_STRIDE, AccessSize::Word), 2);
        p.tick(5000);
        assert_eq!(p.read(VD_FLAGS, AccessSize::Word), 0);
    }

    #[test]
    fn one_shot_units_read_idle_after_a_start() {
        let (mut p, _) = pro();
        assert_eq!(p.read(0x2000, AccessSize::Word), 0x200);
        p.write(0x2000, AccessSize::Word, 0x100);
        assert_eq!(p.read(0x2000, AccessSize::Word), 0x200);
    }
}
