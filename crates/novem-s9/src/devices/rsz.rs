// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The image pipeline's resizer (`IM_RSZ` in the application) at
//! 0x1642_0000, read out of its driver `im_rsz.c` (0x11D3E4AC0 to
//! 0x11D3EBC00):
//! - Three inputs at 0x1000 + 0x100 n and five outputs at 0x2000 + 0x100 n.
//!   The trigger is at +0x04, the interrupt enables at +0x18 and the flags
//!   at +0x1C, which the handler (0x11D3E8E80) clears by writing back the
//!   bits it served.
//! - The blend unit at 0xC000 (trigger +0x04, enables +0x14, flags +0x18)
//!   and two auto-kick units at 0x11000 + 0x1000 n (status +0x04, enables
//!   +0x10, flags +0x14).
//! - Bits 1:0 of a trigger read 2 while the unit is stopped. The driver
//!   refuses to start or reset a unit that reads anything else.
//! - An input's trigger carries a mask of the cores it feeds in bits 12:8,
//!   and output n goes with core n. Nothing writes an output's trigger, so
//!   outputs run off their input's.
//! - GIC interrupt 171 (the application's table lists it as 172).
//!
//! No pixels move. A started input raises its start flag (bit 0) and its
//! outputs' (bit 20) at once, then after [`Resizer::new`]'s job time its
//! end flag (bit 4) and theirs (bit 0), and reads stopped again.

use novem_core::Cycles;
use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;

use super::regs::{RegisterFile, Rule};

pub const INPUTS: u64 = 3;
pub const OUTPUTS: u64 = 5;
const INPUT: u64 = 0x1000;
const OUTPUT: u64 = 0x2000;
const CHANNEL: u64 = 0x100;
const TRIGGER: u64 = 0x04;
const ENABLE: u64 = 0x18;
const FLAGS: u64 = 0x1C;
const BLEND_TRIGGER: u64 = 0xC004;
const BLEND_ENABLE: u64 = 0xC014;
const BLEND_FLAGS: u64 = 0xC018;
const AKICK: u64 = 0x11000;
const AKICK_STRIDE: u64 = 0x1000;
const AKICK_UNITS: u64 = 2;
const AKICK_STATUS: u64 = 0x04;
const AKICK_ENABLE: u64 = 0x10;
const AKICK_FLAGS: u64 = 0x14;

const STATUS: u64 = 3;
const START: u64 = 1;
const STOPPED: u64 = 2;
const CORE_MASK_SHIFT: u64 = 8;

const IN_STARTED: u64 = 1 << 0;
const IN_FINISHED: u64 = 1 << 4;
const OUT_STARTED: u64 = 1 << 20;
const OUT_FINISHED: u64 = 1 << 0;

fn input_trigger(n: u64) -> u64 {
    INPUT + CHANNEL * n + TRIGGER
}

fn output_trigger(n: u64) -> u64 {
    OUTPUT + CHANNEL * n + TRIGGER
}

/// Keeps the bits above the status and makes the status read `start` when
/// that was written, stopped otherwise.
fn latch(v: u64) -> u64 {
    if v & STATUS == START {
        v
    } else {
        (v & !STATUS) | STOPPED
    }
}

/// (enable, flags) register pairs that drive the interrupt line.
fn interrupt_pairs() -> impl Iterator<Item = (u64, u64)> {
    let inputs = (0..INPUTS).map(|n| (INPUT + CHANNEL * n + ENABLE, INPUT + CHANNEL * n + FLAGS));
    let outputs =
        (0..OUTPUTS).map(|n| (OUTPUT + CHANNEL * n + ENABLE, OUTPUT + CHANNEL * n + FLAGS));
    let akick = (0..AKICK_UNITS).map(|n| {
        let base = AKICK + AKICK_STRIDE * n;
        (base + AKICK_ENABLE, base + AKICK_FLAGS)
    });
    inputs
        .chain(outputs)
        .chain(std::iter::once((BLEND_ENABLE, BLEND_FLAGS)))
        .chain(akick)
}

#[derive(Debug)]
pub struct Resizer {
    regs: RegisterFile,
    lines: SharedIrqLines,
    irq: u32,
    job_cycles: Cycles,
    now: Cycles,
    /// When each input's running job ends.
    done_at: [Option<Cycles>; INPUTS as usize],
    /// The outputs each running input started.
    feeds: [u64; INPUTS as usize],
    level: bool,
}

impl Resizer {
    /// A resizer whose jobs take `job_cycles`.
    pub fn new(name: &str, lines: SharedIrqLines, irq: u32, job_cycles: Cycles) -> Self {
        let mut regs = RegisterFile::new(name);
        for n in 0..INPUTS {
            regs = regs.reset_value(input_trigger(n), STOPPED);
        }
        for n in 0..OUTPUTS {
            regs = regs
                .reset_value(output_trigger(n), STOPPED)
                .rule(output_trigger(n), Rule::OnWrite(latch));
        }
        regs = regs
            .reset_value(BLEND_TRIGGER, STOPPED)
            .rule(BLEND_TRIGGER, Rule::OnWrite(latch));
        for n in 0..AKICK_UNITS {
            let status = AKICK + AKICK_STRIDE * n + AKICK_STATUS;
            regs = regs
                .reset_value(status, STOPPED)
                .rule(status, Rule::OnWrite(latch));
        }
        for (_, flags) in interrupt_pairs() {
            regs = regs.rule(flags, Rule::WriteOneToClear(u64::from(u32::MAX)));
        }
        Self {
            regs,
            lines,
            irq,
            job_cycles: job_cycles.max(1),
            now: 0,
            done_at: [None; INPUTS as usize],
            feeds: [0; INPUTS as usize],
            level: false,
        }
    }

    fn update_line(&mut self) {
        let level = interrupt_pairs()
            .any(|(enable, flags)| self.regs.value(enable) & self.regs.value(flags) != 0);
        if level != self.level {
            self.level = level;
            self.lines.set(self.irq, level);
        }
    }

    fn input(offset: u64) -> Option<u64> {
        (0..INPUTS).find(|&n| offset == input_trigger(n))
    }

    /// The outputs in a core mask.
    fn outputs(mask: u64) -> impl Iterator<Item = u64> {
        (0..OUTPUTS).filter(move |out| mask & (1 << out) != 0)
    }

    fn flag(&mut self, offset: u64, bits: u64) {
        let value = self.regs.value(offset) | bits;
        self.regs.set_value(offset, value);
    }

    fn set_status(&mut self, offset: u64, status: u64) {
        let value = (self.regs.value(offset) & !STATUS) | status;
        self.regs.set_value(offset, value);
    }

    fn write_input_trigger(&mut self, n: u64, value: u64) {
        let running = self.done_at[n as usize].is_some();
        self.regs.set_value(input_trigger(n), latch(value));
        if value & STATUS == START {
            if running {
                return;
            }
            // The mask can change while the job runs; the job keeps the
            // outputs it started with.
            let feeds = (value >> CORE_MASK_SHIFT) & ((1 << OUTPUTS) - 1);
            self.feeds[n as usize] = feeds;
            self.done_at[n as usize] = Some(self.now + self.job_cycles);
            self.flag(INPUT + CHANNEL * n + FLAGS, IN_STARTED);
            for out in Self::outputs(feeds) {
                self.set_status(output_trigger(out), START);
                self.flag(OUTPUT + CHANNEL * out + FLAGS, OUT_STARTED);
            }
        } else if running {
            self.done_at[n as usize] = None;
            for out in Self::outputs(std::mem::take(&mut self.feeds[n as usize])) {
                self.set_status(output_trigger(out), STOPPED);
            }
        }
    }

    fn finish(&mut self, n: u64) {
        self.done_at[n as usize] = None;
        self.set_status(input_trigger(n), STOPPED);
        self.flag(INPUT + CHANNEL * n + FLAGS, IN_FINISHED);
        for out in Self::outputs(std::mem::take(&mut self.feeds[n as usize])) {
            self.set_status(output_trigger(out), STOPPED);
            self.flag(OUTPUT + CHANNEL * out + FLAGS, OUT_FINISHED);
        }
    }
}

impl Device for Resizer {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::state::encode(&(
            novem_core::state::Blob(self.regs.save_state()?),
            self.now,
            self.done_at,
            self.feeds,
            self.level,
        ))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let regs: novem_core::state::Blob;
        (regs, self.now, self.done_at, self.feeds, self.level) = novem_core::state::decode(state)?;
        self.regs.load_state(&regs.0)
    }

    fn name(&self) -> &str {
        self.regs.name()
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        self.regs.read(offset, size)
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        match Self::input(offset) {
            Some(n) => self.write_input_trigger(n, value & size.mask()),
            None => self.regs.write(offset, size, value),
        }
        self.update_line();
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        self.done_at.iter().flatten().copied().min()
    }

    fn tick(&mut self, now: Cycles) {
        if now <= self.now {
            return;
        }
        self.now = now;
        let mut finished = false;
        for n in 0..INPUTS {
            if self.done_at[n as usize].is_some_and(|due| now >= due) {
                self.finish(n);
                finished = true;
            }
        }
        if finished {
            self.update_line();
        }
    }

    fn reset(&mut self) {
        self.regs.reset();
        self.done_at = [None; INPUTS as usize];
        self.feeds = [0; INPUTS as usize];
        self.level = false;
        self.lines.set(self.irq, false);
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

    const IRQ: u32 = 171;

    fn rsz() -> (Resizer, SharedIrqLines) {
        let lines = novem_core::irq::IrqLines::new();
        (Resizer::new("rsz", lines.clone(), IRQ, 100), lines)
    }

    #[test]
    fn units_start_out_stopped() {
        let (mut r, _) = rsz();
        for offset in [
            input_trigger(2),
            output_trigger(4),
            BLEND_TRIGGER,
            AKICK + AKICK_STRIDE + AKICK_STATUS,
        ] {
            assert_eq!(r.read(offset, AccessSize::Word) & STATUS, STOPPED);
        }
    }

    #[test]
    fn a_started_input_runs_its_outputs_and_ends_with_flags() {
        let (mut r, lines) = rsz();
        let out_flags = OUTPUT + 2 * CHANNEL + FLAGS;
        let in_flags = INPUT + CHANNEL + FLAGS;
        // Input 1 feeds core 2, as Playback sets it up.
        r.write(input_trigger(1), AccessSize::Word, 0x400);
        assert_eq!(r.read(input_trigger(1), AccessSize::Word), 0x402);
        r.write(
            OUTPUT + 2 * CHANNEL + ENABLE,
            AccessSize::Word,
            OUT_FINISHED,
        );
        r.write(input_trigger(1), AccessSize::Word, 0x401);
        assert_eq!(r.read(input_trigger(1), AccessSize::Word) & STATUS, START);
        assert_eq!(r.read(output_trigger(2), AccessSize::Word) & STATUS, START);
        assert_eq!(r.read(in_flags, AccessSize::Word), IN_STARTED);
        assert!(!lines.level(IRQ), "the start flag isn't enabled");

        r.tick(99);
        assert_eq!(r.next_event(), Some(100));
        r.tick(100);
        assert_eq!(r.read(input_trigger(1), AccessSize::Word), 0x402);
        assert_eq!(
            r.read(output_trigger(2), AccessSize::Word) & STATUS,
            STOPPED
        );
        assert_eq!(r.read(in_flags, AccessSize::Word), IN_STARTED | IN_FINISHED);
        assert_eq!(
            r.read(out_flags, AccessSize::Word),
            OUT_STARTED | OUT_FINISHED
        );
        assert!(lines.level(IRQ));
        r.write(out_flags, AccessSize::Word, OUT_FINISHED);
        assert_eq!(r.read(out_flags, AccessSize::Word), OUT_STARTED);
        assert!(!lines.level(IRQ));
    }

    #[test]
    fn stopping_an_input_stops_it_at_once_without_flags() {
        let (mut r, _) = rsz();
        r.write(input_trigger(0), AccessSize::Word, 0x101);
        r.write(INPUT + FLAGS, AccessSize::Word, IN_STARTED);
        // The stop clears the core mask too; the output still stops.
        r.write(input_trigger(0), AccessSize::Word, 0);
        assert_eq!(r.read(input_trigger(0), AccessSize::Word), 2);
        assert_eq!(
            r.read(output_trigger(0), AccessSize::Word) & STATUS,
            STOPPED
        );
        r.write(input_trigger(0), AccessSize::Word, 0x101);
        r.write(INPUT + FLAGS, AccessSize::Word, IN_STARTED);
        r.write(input_trigger(0), AccessSize::Word, 0x100);
        assert_eq!(r.read(input_trigger(0), AccessSize::Word), 0x102);
        assert_eq!(
            r.read(output_trigger(0), AccessSize::Word) & STATUS,
            STOPPED
        );
        assert_eq!(r.next_event(), None);
        r.tick(1000);
        assert_eq!(r.read(INPUT + FLAGS, AccessSize::Word), 0);
    }
}
