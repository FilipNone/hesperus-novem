// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The 32-bit reload timers (`DD_TMR32` in the application,
//! `socionext,milbeaut-timer` in the device tree): 20 channels of 0x10
//! bytes. The application runs its scheduler tick off channel 12.
//!
//! Per channel: TMCSR at +0x0, the current count at +0x4 and the two reload
//! values at +0x8 and +0xC. TMCSR bit 0 triggers a load, bit 1 enables
//! counting, bit 2 is the underflow flag, bit 3 enables the interrupt, bit 4
//! selects reload mode and bits 11:10 the prescaler. The bit layout matches
//! the mainline Linux driver for this timer; the prescalers (2, 8, 32) come
//! from the application's `DD_TMR32_Calculate`.

use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;
use novem_core::sched::Cycles;

pub const CHANNELS: usize = 20;
const STRIDE: u64 = 0x10;

const TRG: u32 = 1 << 0;
const CNTE: u32 = 1 << 1;
const UF: u32 = 1 << 2;
const INTE: u32 = 1 << 3;
const RELD: u32 = 1 << 4;

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Channel {
    control: u32,
    count: u32,
    reload: [u32; 2],
    /// Which reload register the next underflow loads.
    next_reload: usize,
    /// Timer-clock ticks not yet applied to `count`, in input-clock units.
    remainder: u64,
    /// A one-shot channel that underflowed waits for the next trigger;
    /// CNTE stays set, which the application's handler (0x10F955FD0)
    /// checks before it clears the flag.
    waiting: bool,
}

#[derive(Debug)]
pub struct ReloadTimers {
    name: String,
    cpu_hz: u64,
    /// The timers' input clock, before the per-channel prescaler.
    input_hz: u64,
    channels: [Channel; CHANNELS],
    lines: SharedIrqLines,
    /// Interrupt ID of channel 0; channel n uses `first_irq + n`.
    first_irq: u32,
    last_tick: Cycles,
}

impl ReloadTimers {
    pub fn new(
        name: impl Into<String>,
        cpu_hz: u64,
        input_hz: u64,
        lines: SharedIrqLines,
        first_irq: u32,
    ) -> Self {
        Self {
            name: name.into(),
            cpu_hz,
            input_hz,
            channels: [Channel::default(); CHANNELS],
            lines,
            first_irq,
            last_tick: 0,
        }
    }

    /// `DD_TMR32_Calculate` only ever puts 0, 1 or 2 in bits 11:10. The
    /// application also sets bit 12 on the channels it runs freely (0 and
    /// 19); what that bit selects isn't known, so it doesn't change the rate
    /// here.
    fn prescaler(control: u32) -> Option<u64> {
        match (control >> 10) & 3 {
            0 => Some(2),
            1 => Some(8),
            2 => Some(32),
            _ => None,
        }
    }

    fn update_line(&self, index: usize) {
        let channel = &self.channels[index];
        let asserted = channel.control & UF != 0 && channel.control & INTE != 0;
        self.lines.set(self.first_irq + index as u32, asserted);
    }

    /// Advances every running channel by `cycles` machine cycles.
    fn advance(&mut self, cycles: Cycles) {
        if cycles == 0 || self.cpu_hz == 0 {
            return;
        }
        for index in 0..CHANNELS {
            let channel = &mut self.channels[index];
            if channel.control & CNTE == 0 || channel.waiting {
                continue;
            }
            let Some(prescaler) = Self::prescaler(channel.control) else {
                continue;
            };
            // Ticks of the prescaled clock, carried as input-clock * cycles
            // so nothing is lost between calls.
            let scaled =
                u128::from(cycles) * u128::from(self.input_hz) + u128::from(channel.remainder);
            let unit = u128::from(self.cpu_hz) * u128::from(prescaler);
            let mut ticks = (scaled / unit) as u64;
            channel.remainder = (scaled % unit) as u64;
            let mut underflowed = false;
            while ticks > 0 {
                if u64::from(channel.count) >= ticks {
                    channel.count -= ticks as u32;
                    break;
                }
                // Counting past zero underflows.
                ticks -= u64::from(channel.count) + 1;
                underflowed = true;
                if channel.control & RELD != 0 {
                    channel.count = channel.reload[channel.next_reload];
                    let period = u64::from(channel.count) + 1;
                    ticks %= period;
                } else {
                    channel.count = u32::MAX;
                    channel.waiting = true;
                    break;
                }
            }
            if underflowed {
                channel.control |= UF;
                self.update_line(index);
            }
        }
    }
}

impl Device for ReloadTimers {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: channels, last_tick)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => channels, last_tick)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let index = (offset / STRIDE) as usize;
        let Some(channel) = self.channels.get(index) else {
            return 0;
        };
        let value = match offset % STRIDE {
            0x0 => channel.control,
            0x4 => channel.count,
            0x8 => channel.reload[0],
            0xC => channel.reload[1],
            _ => 0,
        };
        u64::from(value) & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let index = (offset / STRIDE) as usize;
        let value = (value & size.mask()) as u32;
        let Some(channel) = self.channels.get_mut(index) else {
            return;
        };
        match offset % STRIDE {
            0x0 => {
                // The underflow flag only clears; writing one keeps it.
                let flag = channel.control & UF & value;
                channel.control = (value & !(TRG | UF)) | flag;
                if value & TRG != 0 {
                    channel.count = channel.reload[0];
                    channel.next_reload = 0;
                    channel.remainder = 0;
                    channel.waiting = false;
                }
                self.update_line(index);
            }
            0x8 => channel.reload[0] = value,
            0xC => channel.reload[1] = value,
            _ => {}
        }
    }

    fn reset(&mut self) {
        for index in 0..CHANNELS {
            self.channels[index] = Channel::default();
            self.update_line(index);
        }
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        if self.cpu_hz == 0 || self.input_hz == 0 {
            return None;
        }
        self.channels
            .iter()
            .filter(|channel| channel.control & CNTE != 0 && !channel.waiting)
            .filter_map(|channel| {
                let prescaler = Self::prescaler(channel.control)?;
                // Cycles until `count + 1` prescaled ticks have passed, the
                // inverse of `advance`.
                let unit = u128::from(self.cpu_hz) * u128::from(prescaler);
                let needed = (u128::from(channel.count) + 1) * unit;
                let needed = needed.saturating_sub(u128::from(channel.remainder));
                let cycles = needed.div_ceil(u128::from(self.input_hz));
                Some(self.last_tick.saturating_add(cycles as Cycles))
            })
            .min()
    }

    fn tick(&mut self, now: Cycles) {
        // Cores run their slices one after another from the same start
        // time, so `now` can step back; time only moves forward here.
        if now > self.last_tick {
            let elapsed = now - self.last_tick;
            self.last_tick = now;
            self.advance(elapsed);
        }
    }

    fn describe(&self) -> Option<String> {
        let mut out = String::new();
        for (index, channel) in self.channels.iter().enumerate() {
            if channel.control != 0 || channel.reload[0] != 0 {
                out.push_str(&format!(
                    "ch{index} control={:#x} count={:#x} reload={:#x}\n",
                    channel.control, channel.count, channel.reload[0]
                ));
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use novem_core::irq::IrqLines;

    const CPU_HZ: u64 = 1_000_000_000;

    #[test]
    fn reload_mode_interrupts_every_period() {
        let lines = IrqLines::new();
        let mut timers = ReloadTimers::new("tmr", CPU_HZ, 54_000_000, lines.clone(), 247);
        let base = 12 * STRIDE;
        // The application's tick: 54 MHz / 8, 6750 counts, 1 ms.
        timers.write(base + 0x8, AccessSize::Word, 6749);
        timers.write(base, AccessSize::Word, 0x41B);
        timers.tick(999_000);
        assert!(!lines.level(259));
        timers.tick(1_000_100);
        assert!(lines.level(259));
        assert_ne!(timers.read(base, AccessSize::Word) as u32 & UF, 0);
        // The handler clears the flag by writing it as zero.
        let control = timers.read(base, AccessSize::Word) & !u64::from(UF);
        timers.write(base, AccessSize::Word, control);
        assert!(!lines.level(259));
        timers.tick(2_000_200);
        assert!(lines.level(259));
    }

    #[test]
    fn one_shot_stops_after_underflow() {
        let lines = IrqLines::new();
        let mut timers = ReloadTimers::new("tmr", CPU_HZ, 54_000_000, lines.clone(), 247);
        timers.write(0x8, AccessSize::Word, 26);
        // Prescaler 2, interrupt and count enabled, no reload: 1 us.
        timers.write(0x0, AccessSize::Word, u64::from(TRG | CNTE | INTE));
        timers.tick(2_000);
        assert!(lines.level(247));
        assert_ne!(timers.read(0x0, AccessSize::Word) as u32 & CNTE, 0);
        assert_eq!(timers.read(0x4, AccessSize::Word), u64::from(u32::MAX));
        timers.tick(4_000);
        assert_eq!(
            timers.read(0x4, AccessSize::Word),
            u64::from(u32::MAX),
            "stopped"
        );
    }
}
