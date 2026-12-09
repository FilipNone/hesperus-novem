// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The display controllers (`IM_DISP` in the application): three
//! instances 0x4000 apart from 0x16480000. DISP1 drives the LCD; its output
//! core is set up for 960 x 640.
//!
//! Each instance has a main block at +0x0000, an output core at +0x1000
//! and two graphics (OSD) channels at +0x2000 and +0x3000. From the
//! application's driver:
//! - Trigger registers at +0x100 (input layer), +0x1200 (output core),
//!   +0x1280 (write-back), +0x2100 and +0x3100 (graphics channels). Software
//!   resets at +0x0, +0x1000, +0x2000 and +0x3000 only change while the
//!   matching triggers read stopped (`IM_DISP_Set_SR`). Writing 1 starts a unit and
//!   it reads 3 while running; any other value stops it and it reads 2.
//!   `IM_DISP_Ctrl_Output` only reprograms the output while it reads 2.
//! - +0x120C and +0x1210 set up and enable interrupts, +0x1214 holds the
//!   flags, cleared by writing ones (`IM_DISP_Int_Handler`, 0x11D397130).
//!   Bit 16 is the vertical sync `IM_DISP_Wait_Vsync` waits for.
//! - Interrupts 140, 141 and 142. The application's registration table at
//!   0x10FAB5AB0 lists them as 141 to 143; its numbers run one above the
//!   GIC's, and interrupt 142 reaches the DISP2 handler.
//!
//! Register values are otherwise kept as written. While an output core
//! runs, the model raises its vertical sync once per frame.

use novem_core::Cycles;
use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;

pub const INSTANCES: usize = 3;
pub const STRIDE: u64 = 0x4000;
const TRIGGERS: [u64; 5] = [0x100, 0x1200, 0x1280, 0x2100, 0x3100];
const OUTPUT_TRIGGER: u64 = 0x1200;
const INT_ENABLE: u64 = 0x1210;
const INT_FLAGS: u64 = 0x1214;
const RUNNING: u32 = 3;
const STOPPED: u32 = 2;
const VSYNC: u32 = 1 << 16;
/// The frame event the LCD's frame task runs on: `IM_DISP` cause 0x11
/// (0x11D38AAC0), whose callback 0x11D367550 wakes the task.
const FRAME: u32 = 1 << 24;

#[derive(Debug)]
pub struct DisplayController {
    name: String,
    registers: Vec<u32>,
    lines: SharedIrqLines,
    first_irq: u32,
    frame_cycles: Cycles,
    now: Cycles,
    next_frame: [Option<Cycles>; INSTANCES],
}

impl DisplayController {
    pub fn new(
        name: impl Into<String>,
        lines: SharedIrqLines,
        first_irq: u32,
        frame_cycles: Cycles,
    ) -> Self {
        let mut display = Self {
            name: name.into(),
            registers: vec![0; (STRIDE as usize * INSTANCES) / 4],
            lines,
            first_irq,
            frame_cycles: frame_cycles.max(1),
            now: 0,
            next_frame: [None; INSTANCES],
        };
        display.reset_registers();
        display
    }

    fn reset_registers(&mut self) {
        self.registers.fill(0);
        for instance in 0..INSTANCES as u64 {
            for trigger in TRIGGERS {
                self.set(instance * STRIDE + trigger, STOPPED);
            }
        }
        self.next_frame = [None; INSTANCES];
    }

    /// A register by its offset from the first instance.
    pub fn register(&self, offset: u64) -> u32 {
        self.registers
            .get((offset / 4) as usize)
            .copied()
            .unwrap_or(0)
    }

    fn set(&mut self, offset: u64, value: u32) {
        if let Some(slot) = self.registers.get_mut((offset / 4) as usize) {
            *slot = value;
        }
    }

    fn update_line(&self, instance: usize) {
        let base = instance as u64 * STRIDE;
        let pending = self.register(base + INT_FLAGS) & self.register(base + INT_ENABLE);
        self.lines
            .set(self.first_irq + instance as u32, pending != 0);
    }

    /// Whether instance `instance`'s output core is running.
    pub fn output_running(&self, instance: usize) -> bool {
        self.register(instance as u64 * STRIDE + OUTPUT_TRIGGER) & 3 == RUNNING
    }

    fn frames(&mut self) {
        for instance in 0..INSTANCES {
            let Some(due) = self.next_frame[instance] else {
                continue;
            };
            if self.now < due {
                continue;
            }
            let missed = (self.now - due) / self.frame_cycles;
            self.next_frame[instance] = Some(due + (missed + 1) * self.frame_cycles);
            let flags = instance as u64 * STRIDE + INT_FLAGS;
            self.set(flags, self.register(flags) | VSYNC | FRAME);
            self.update_line(instance);
        }
    }
}

impl Device for DisplayController {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: registers, now, next_frame)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => registers, now, next_frame)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let word = u64::from(self.register(offset & !3));
        match size {
            AccessSize::Double => word | (u64::from(self.register((offset & !3) + 4)) << 32),
            _ => (word >> (8 * (offset & 3))) & size.mask(),
        }
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        if size == AccessSize::Double {
            self.write(offset, AccessSize::Word, value & 0xFFFF_FFFF);
            self.write(offset + 4, AccessSize::Word, value >> 32);
            return;
        }
        let aligned = offset & !3;
        let shift = 8 * (offset & 3);
        let mask = (size.mask() << shift) as u32;
        let value = ((value << shift) as u32 & mask) | (self.register(aligned) & !mask);
        let instance = (aligned / STRIDE) as usize;
        let local = aligned % STRIDE;
        if TRIGGERS.contains(&local) {
            let state = if value & 3 == 1 { RUNNING } else { STOPPED };
            self.set(aligned, (value & !3) | state);
            if local == OUTPUT_TRIGGER && instance < INSTANCES {
                self.next_frame[instance] =
                    (state == RUNNING).then_some(self.now + self.frame_cycles);
            }
            return;
        }
        if local == INT_FLAGS {
            self.set(aligned, self.register(aligned) & !value);
        } else {
            self.set(aligned, value);
        }
        if (local == INT_FLAGS || local == INT_ENABLE) && instance < INSTANCES {
            self.update_line(instance);
        }
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        self.next_frame.iter().flatten().copied().min()
    }

    fn tick(&mut self, now: Cycles) {
        if now > self.now {
            self.now = now;
            self.frames();
        }
    }

    fn describe(&self) -> Option<String> {
        let mut out = String::new();
        for (index, value) in self.registers.iter().enumerate() {
            if *value != 0 {
                out.push_str(&format!("{:05x}={value:#x} ", index * 4));
            }
        }
        Some(out)
    }

    fn reset(&mut self) {
        self.reset_registers();
        for instance in 0..INSTANCES {
            self.update_line(instance);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display() -> (DisplayController, SharedIrqLines) {
        let lines = novem_core::irq::IrqLines::new();
        (
            DisplayController::new("disp", lines.clone(), 140, 1000),
            lines,
        )
    }

    #[test]
    fn triggers_read_running_or_stopped() {
        let (mut d, _) = display();
        let output = STRIDE + OUTPUT_TRIGGER;
        assert_eq!(d.read(output, AccessSize::Word) & 3, 2);
        d.write(output, AccessSize::Word, 1);
        assert_eq!(d.read(output, AccessSize::Word) & 3, 3);
        assert!(d.output_running(1));
        d.write(output, AccessSize::Word, 0);
        assert_eq!(d.read(output, AccessSize::Word) & 3, 2);
    }

    #[test]
    fn a_running_output_raises_vsync_every_frame() {
        let (mut d, lines) = display();
        let base = STRIDE;
        d.write(base + INT_ENABLE, AccessSize::Word, u64::from(VSYNC));
        d.write(base + OUTPUT_TRIGGER, AccessSize::Word, 1);
        d.tick(500);
        assert!(!lines.level(141));
        d.tick(1000);
        assert!(lines.level(141));
        assert_eq!(
            d.read(base + INT_FLAGS, AccessSize::Word),
            u64::from(VSYNC | FRAME)
        );
        d.write(base + INT_FLAGS, AccessSize::Word, u64::from(VSYNC | FRAME));
        assert!(!lines.level(141));
        d.tick(2000);
        assert!(lines.level(141));
    }
}
