// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The ARM generic timer: four countdown timers that drive PPIs.

use super::Aarch64;

pub(crate) const TIMER_PHYS: usize = 0;
pub(crate) const TIMER_VIRT: usize = 1;
pub(crate) const TIMER_HYP: usize = 2;
pub(crate) const TIMER_SECURE: usize = 3;

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct Timer {
    pub intid: u32,
    pub enabled: bool,
    pub masked: bool,
    pub deadline: u64,
    pub expired: bool,
    pub level: bool,
}

impl Timer {
    pub(crate) fn new(intid: u32) -> Self {
        Self {
            intid,
            enabled: false,
            masked: false,
            deadline: u64::MAX,
            expired: false,
            level: false,
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.intid);
    }
}

impl Aarch64 {
    pub(crate) fn timer_counter(&self, kind: usize) -> u64 {
        if kind == TIMER_VIRT {
            self.virtual_counter()
        } else {
            self.counter()
        }
    }

    pub(crate) fn timer_read_ctl(&self, kind: usize) -> u64 {
        let timer = &self.timers[kind];
        u64::from(timer.enabled) | (u64::from(timer.masked) << 1) | (u64::from(timer.expired) << 2)
    }

    pub(crate) fn timer_write_ctl(&mut self, kind: usize, value: u64) {
        self.timer_check_at = 0;
        let timer = &mut self.timers[kind];
        timer.enabled = value & 1 != 0;
        timer.masked = value & 2 != 0;
        if self.trace_timer {
            crate::diag::trace(format_args!("timer{kind} ctl={value:#x} pc={:#x}", self.pc));
        }
    }

    pub(crate) fn timer_read_tval(&self, kind: usize) -> u64 {
        let now = self.timer_counter(kind);
        let remaining = self.timers[kind].deadline.wrapping_sub(now);
        u64::from(remaining as i64 as i32 as u32)
    }

    pub(crate) fn timer_write_tval(&mut self, kind: usize, value: u64) {
        self.timer_check_at = 0;
        let now = self.timer_counter(kind);
        let delta = i64::from(value as u32 as i32);
        self.timers[kind].deadline = now.wrapping_add(delta as u64);
        if self.trace_timer {
            crate::diag::trace(format_args!(
                "timer{kind} tval={value:#x} now={now:#x} deadline={:#x} pc={:#x}",
                self.timers[kind].deadline, self.pc
            ));
        }
    }

    pub(crate) fn timer_read_cval(&self, kind: usize) -> u64 {
        self.timers[kind].deadline
    }

    pub(crate) fn timer_write_cval(&mut self, kind: usize, value: u64) {
        self.timer_check_at = 0;
        self.timers[kind].deadline = value;
        if self.trace_timer {
            crate::diag::trace(format_args!(
                "timer{kind} cval={value:#x} now={:#x} pc={:#x}",
                self.timer_counter(kind),
                self.pc
            ));
        }
    }
}
