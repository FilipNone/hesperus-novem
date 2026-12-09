// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Skipping loops that can't make progress until something else happens.
//!
//! The RTOS spins rather than sleeping in two places: its scheduler's idle
//! loop and its spinlocks. Within one slice no other core runs, devices
//! don't tick and DMA doesn't move, so a loop that only reads RAM and
//! comes back to the same instruction with every register unchanged would
//! keep doing exactly that until the slice ends or a timer fires. Those
//! iterations are counted as run without running them. The result is the
//! same as running them: same cycles and the same instruction count.

use crate::sched::Cycles;

use super::{Aarch64, Exclusive};

#[derive(Debug, Default)]
pub(crate) struct SpinDetector {
    target: u64,
    effects: u64,
    count: u32,
    /// The iteration that takes the next snapshot. It doubles after every
    /// miss, so a loop that scans memory without storing only pays for a
    /// few snapshots.
    snapshot_at: u32,
    snapshot: Option<Box<Snapshot>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    instructions: u64,
    x: [u64; 31],
    sp: [u64; 4],
    simd: [u128; 32],
    flags: [bool; 4],
    daif: u8,
    el: u8,
    sp_sel: bool,
    fpsr: u64,
    exclusive: Option<(u64, crate::bus::AccessSize)>,
}

impl SpinDetector {
    pub(crate) fn reset(&mut self) {
        self.count = 0;
        self.snapshot_at = 1;
        self.target = u64::MAX;
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.instructions = u64::MAX;
        }
    }
}

fn exclusive_key(exclusive: Option<Exclusive>) -> Option<(u64, crate::bus::AccessSize)> {
    exclusive.map(|e| (e.addr, e.size))
}

impl Aarch64 {
    fn same_state(&self, snapshot: &Snapshot) -> bool {
        snapshot.x == self.x
            && snapshot.sp == self.sp
            && snapshot.flags == [self.n, self.z, self.c, self.v]
            && snapshot.daif == self.daif
            && snapshot.el == self.el
            && snapshot.sp_sel == self.sp_sel
            && snapshot.fpsr == self.fpsr
            && snapshot.exclusive == exclusive_key(self.exclusive)
            && snapshot.simd == self.simd
    }

    fn take_snapshot(&mut self) {
        let snapshot = Snapshot {
            instructions: self.instructions,
            x: self.x,
            sp: self.sp,
            simd: self.simd,
            flags: [self.n, self.z, self.c, self.v],
            daif: self.daif,
            el: self.el,
            sp_sel: self.sp_sel,
            fpsr: self.fpsr,
            exclusive: exclusive_key(self.exclusive),
        };
        match &mut self.spin.snapshot {
            Some(slot) => **slot = snapshot,
            None => self.spin.snapshot = Some(Box::new(snapshot)),
        }
    }

    /// Called after a backward branch that translated code wants to follow
    /// on its own. True when the branch goes where the last one did with
    /// nothing done in between, so it may be a spin loop and the core
    /// should look at it with [`Aarch64::skip_spin`].
    pub(crate) fn spin_candidate(&mut self) -> bool {
        if self.no_spin_skip {
            return false;
        }
        let target = self.pc;
        if self.spin.target != target || self.spin.effects != self.effects {
            self.spin.target = target;
            self.spin.effects = self.effects;
            self.spin.count = 0;
            self.spin.snapshot_at = 1;
            return false;
        }
        true
    }

    /// Called after a backward branch, with the machine cycle of the next
    /// instruction and the cycles left in the slice. Returns the cycles
    /// skipped, which are whole iterations of a loop proven to repeat.
    pub(crate) fn skip_spin(&mut self, now: Cycles, left: Cycles) -> Cycles {
        let target = self.pc;
        if self.spin.target != target || self.spin.effects != self.effects {
            self.spin.target = target;
            self.spin.effects = self.effects;
            self.spin.count = 0;
            self.spin.snapshot_at = 1;
            return 0;
        }
        self.spin.count += 1;
        if self.spin.count == self.spin.snapshot_at {
            self.take_snapshot();
            return 0;
        }
        if self.spin.count != self.spin.snapshot_at + 1 {
            return 0;
        }
        self.spin.snapshot_at = self.spin.snapshot_at.saturating_mul(2);
        let Some(snapshot) = self.spin.snapshot.as_deref() else {
            return 0;
        };
        let length = self.instructions.wrapping_sub(snapshot.instructions);
        if length == 0 || length > 4096 || !self.same_state(snapshot) {
            return 0;
        }
        // A timer can raise an interrupt at `timer_check_at`; stop short.
        let until_timer = self.timer_check_at.saturating_sub(now);
        let room = left.min(until_timer);
        let iterations = room / length;
        if iterations == 0 {
            return 0;
        }
        let skipped = iterations * length;
        self.instructions += skipped;
        skipped
    }
}
