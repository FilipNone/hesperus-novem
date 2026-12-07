// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::sync::{Arc, Mutex};

use novem_core::{
    Aarch64, Aarch64Config, Bus, Cpu, CpuFault, Cycles, Framebuffer, Memory, RegionInfo, Scheduler,
    StubDevice, UnmappedPolicy,
};

use crate::boot::{self, BootError, BootOptions, LOADER2_LOAD, LoadedImage};
use crate::controls::{InputEvent, InputState, ShutterStage};
use crate::devices::{Gic, SharedSink, UartSink, UsioUart};
use crate::spec;

pub const FRAME_RATE: u64 = 60;

/// DRAM sits above the 4 GiB line. The window is 4 GiB wide because U-Boot
/// maps that much and the application and RTOS images live at 0x4_0F926000
/// and 0x4_AC000000; the real size is still unconfirmed.
pub const DRAM_BASE: u64 = 0x0004_0000_0000;
pub const DRAM_SIZE: u64 = 0x0001_0000_0000;
/// A small window at address zero holds the glyph table, whose boot-table
/// entry loads at 0.
pub const LOW_RAM_BASE: u64 = 0x0;
pub const LOW_RAM_SIZE: u64 = 0x8_0000;
/// GICv3: distributor at 0x0d000000 and redistributors at 0x0d080000, as the
/// device tree says.
pub const GIC_BASE: u64 = 0x0d00_0000;
pub const GIC_LEN: u64 = 0x10_0000;
/// The shipping U-Boot probes for its own redistributor frame at 0x0d100000,
/// which the device tree does not describe. The emulator answers there so the
/// loader gets past its scan; the real layout is still unknown.
pub const GIC_LOADER_BASE: u64 = 0x0d10_0000;
pub const GIC_LOADER_LEN: u64 = 0x2_0000;
/// Eight Milbeaut USIO UARTs, 0x10 apart. U-Boot's console is serial7.
pub const UART_BASE: u64 = 0x0e70_0000;
pub const UART_STRIDE: u64 = 0x10;
/// Clock, reset and pin controllers, at the addresses the device tree gives.
pub const CLOCK_BASE: u64 = 0x0d15_2000;
pub const CLOCK_LEN: u64 = 0x3000;
pub const RESET_BASE: u64 = 0x1ba0_0200;
pub const RESET_LEN: u64 = 0xe00;
pub const RESET2_BASE: u64 = 0x1bb0_0e00;
pub const RESET2_LEN: u64 = 0x80;
pub const PINCTRL_BASE: u64 = 0x0d15_1000;
pub const PINCTRL_LEN: u64 = 0x1000;
pub const PINCTRL2_BASE: u64 = 0x0c86_f000;
pub const PINCTRL2_LEN: u64 = 0x1000;
pub const PMC_PINCTRL_BASE: u64 = 0x0dff_b000;
pub const PMC_PINCTRL_LEN: u64 = 0x1000;
pub const PMC_EXIU_BASE: u64 = 0x0dff_3000;
pub const PMC_EXIU_LEN: u64 = 0x1000;
/// SD host controller and the Cadence NAND controller with its DMA block.
pub const SDHCI_BASE: u64 = 0x1983_0000;
pub const SDHCI_LEN: u64 = 0x4000;
pub const NAND_BASE: u64 = 0x1980_0000;
pub const NAND_LEN: u64 = 0x1_0000;
pub const SDMA_BASE: u64 = 0x1900_0000;
pub const SDMA_LEN: u64 = 0x1_0000;
/// Generic timer rate. U-Boot writes it to CNTFRQ_EL0 on entry.
pub const COUNTER_HZ: u64 = 24_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachineConfig {
    /// Placeholder until the real SoC clock is known.
    pub cpu_hz: u64,
    pub unmapped_policy: UnmappedPolicy,
}

impl Default for MachineConfig {
    fn default() -> Self {
        Self {
            cpu_hz: 1_000_000_000,
            unmapped_policy: UnmappedPolicy::Log,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    /// No CPU core attached. The LCD shows the built-in test screen.
    NoFirmware,
    Running,
    Halted(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub powered: bool,
    pub run_state: RunState,
    pub frames: u64,
    pub cycles: Cycles,
    pub pc: Option<u64>,
    pub regions: Vec<RegionInfo>,
    pub unmapped_accesses: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    VBlank,
}

#[derive(Debug)]
pub struct Machine {
    config: MachineConfig,
    bus: Bus,
    cpu: Option<Box<dyn Cpu>>,
    scheduler: Scheduler<Event>,
    input: InputState,
    lcd: Framebuffer,
    frames: u64,
    halted: Option<String>,
    console: SharedSink,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new(MachineConfig::default())
    }
}

fn map_hardware(bus: &mut Bus, console: &SharedSink) {
    bus.map_memory("dram", DRAM_BASE, Memory::sparse_ram(DRAM_SIZE as usize))
        .expect("dram");
    bus.map_memory("low-ram", LOW_RAM_BASE, Memory::ram(LOW_RAM_SIZE as usize))
        .expect("low ram");
    bus.map_device(
        "gic",
        GIC_BASE,
        GIC_LEN,
        Box::new(Gic::new("gic", &[0, 1, 2, 3])),
    )
    .expect("gic");
    bus.map_device(
        "gic-loader",
        GIC_LOADER_BASE,
        GIC_LOADER_LEN,
        Box::new(Gic::redistributor_only("gic-loader", 3)),
    )
    .expect("gic-loader");
    for index in 0..8u64 {
        let name = format!("uart{index}");
        bus.map_device(
            name.clone(),
            UART_BASE + index * UART_STRIDE,
            UART_STRIDE,
            Box::new(UsioUart::new(name, console.clone())),
        )
        .expect("uart");
    }
    for (name, base, len) in [
        ("clock", CLOCK_BASE, CLOCK_LEN),
        ("reset", RESET_BASE, RESET_LEN),
        ("reset2", RESET2_BASE, RESET2_LEN),
        ("pinctrl", PINCTRL_BASE, PINCTRL_LEN),
        ("pinctrl2", PINCTRL2_BASE, PINCTRL2_LEN),
        ("pmc-pinctrl", PMC_PINCTRL_BASE, PMC_PINCTRL_LEN),
        ("pmc-exiu", PMC_EXIU_BASE, PMC_EXIU_LEN),
        ("sdhci", SDHCI_BASE, SDHCI_LEN),
        ("nand", NAND_BASE, NAND_LEN),
        ("sdma", SDMA_BASE, SDMA_LEN),
    ] {
        bus.map_device(name, base, len, Box::new(StubDevice::new(name)))
            .expect(name);
    }
}

impl Machine {
    pub fn new(config: MachineConfig) -> Self {
        let mut scheduler = Scheduler::new();
        scheduler.schedule_in(config.cpu_hz / FRAME_RATE, Event::VBlank);
        let mut bus = Bus::new(config.unmapped_policy);
        let console: SharedSink = Arc::new(Mutex::new(UartSink::default()));
        map_hardware(&mut bus, &console);
        Self {
            config,
            bus,
            cpu: None,
            scheduler,
            input: InputState::default(),
            lcd: Framebuffer::new(spec::LCD.width, spec::LCD.height),
            frames: 0,
            halted: None,
            console,
        }
    }

    /// The shared console output every UART writes into.
    pub fn console(&self) -> SharedSink {
        self.console.clone()
    }

    /// Boots from a raw flash image: the boot table in the `program`
    /// partition is copied into DRAM, the way the camera's first loader does,
    /// and the CPU starts in U-Boot at EL3.
    pub fn boot_from_flash(&mut self, flash: &[u8]) -> Result<Vec<LoadedImage>, BootError> {
        self.boot_from_flash_with(flash, &BootOptions::default())
    }

    pub fn boot_from_flash_with(
        &mut self,
        flash: &[u8],
        options: &BootOptions,
    ) -> Result<Vec<LoadedImage>, BootError> {
        self.boot_from_flash_at(flash, 0, options)
    }

    /// Boots from a flash image whose first byte sits at flash address `base`.
    /// A full image starts at 0; a dump that begins at the `program`
    /// partition starts at `boot::PROGRAM_FLASH_OFFSET`.
    pub fn boot_from_flash_at(
        &mut self,
        flash: &[u8],
        base: u64,
        options: &BootOptions,
    ) -> Result<Vec<LoadedImage>, BootError> {
        let start = boot::PROGRAM_FLASH_OFFSET.saturating_sub(base) as usize;
        let end = start + boot::PROGRAM_FLASH_SIZE as usize;
        let program = flash.get(start..end).ok_or(BootError::NoTable)?;
        self.boot_from_program_with(program, options)
    }

    /// Boots from a standalone `program` partition image.
    pub fn boot_from_program(&mut self, program: &[u8]) -> Result<Vec<LoadedImage>, BootError> {
        self.boot_from_program_with(program, &BootOptions::default())
    }

    pub fn boot_from_program_with(
        &mut self,
        program: &[u8],
        options: &BootOptions,
    ) -> Result<Vec<LoadedImage>, BootError> {
        let loaded = boot::load_boot_images(&mut self.bus, program)?;
        if let Some(cmdline) = &options.cmdline {
            boot::patch_device_tree(&mut self.bus, &loaded, cmdline)?;
        }
        let mut cpu = Aarch64::new(Aarch64Config {
            cpu_hz: self.config.cpu_hz,
            counter_hz: COUNTER_HZ,
            ..Aarch64Config::default()
        });
        cpu.set_reset_vector(LOADER2_LOAD);
        self.cpu = Some(Box::new(cpu));
        self.halted = None;
        Ok(loaded)
    }

    /// Steps the CPU once and services whatever is due at the new time.
    /// `Ok(None)` means there is nothing left to step: no core, or a core
    /// that shut down. A fault leaves the machine halted.
    fn step_once(&mut self) -> Result<Option<Cycles>, CpuFault> {
        let Some(cpu) = self.cpu.as_mut() else {
            return Ok(None);
        };
        let cycles = match cpu.step(&mut self.bus, self.scheduler.now()) {
            Ok(cycles) => cycles,
            Err(CpuFault::Shutdown { reason }) => {
                self.halted = Some(reason);
                return Ok(None);
            }
            Err(fault) => {
                self.halted = Some(fault.to_string());
                return Err(fault);
            }
        };
        self.scheduler.advance_by(cycles.max(1));
        self.drain_events();
        Ok(Some(cycles))
    }

    /// Runs at most `count` instructions while the machine is powered, for
    /// frontends that share the machine with a user interface. Stops early on
    /// a halt, so a caller can come back for the next slice.
    pub fn run_slice(&mut self, count: u64) -> Result<(), CpuFault> {
        if !self.input.power {
            return Ok(());
        }
        for _ in 0..count {
            if self.step_once()?.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// Steps the CPU a fixed number of instructions, for bring-up tracing.
    pub fn run_instructions(&mut self, count: u64) -> Result<(), CpuFault> {
        const SAMPLE: u64 = 1_000_000;
        let stop_console = std::env::var("NOVEM_STOP_CONSOLE").ok();
        let want_samples = std::env::var_os("NOVEM_PC_SAMPLE").is_some();
        let sample_from: u64 = std::env::var("NOVEM_SAMPLE_FROM")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let spin_limit: u64 = std::env::var("NOVEM_SPIN")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let console = self.console.clone();
        let mut samples: std::collections::BTreeMap<u64, u64> = std::collections::BTreeMap::new();
        let mut page = u64::MAX;
        let mut spin_run = 0u64;

        for index in 0..count {
            if self.step_once()?.is_none() {
                break;
            }

            if index % SAMPLE != 0 || (!want_samples && stop_console.is_none() && spin_limit == 0) {
                continue;
            }
            let pc = self.cpu.as_ref().map_or(0, |cpu| cpu.pc());
            if want_samples && index >= sample_from {
                *samples.entry(pc & !0xF).or_default() += 1;
            }
            if let Some(needle) = &stop_console
                && let Ok(sink) = console.lock()
                && sink.contains(needle)
            {
                novem_core::diag::trace(format_args!(
                    "[novem] console marker {needle:?} after {index} instructions"
                ));
                return Ok(());
            }
            if spin_limit != 0 {
                let current = pc & !0xFFF;
                if current == page {
                    spin_run += 1;
                    if spin_run >= spin_limit {
                        novem_core::diag::trace(format_args!(
                            "[novem] spin in page {page:#x} for {spin_run} samples, stopping at {index}"
                        ));
                        return Ok(());
                    }
                } else {
                    page = current;
                    spin_run = 0;
                }
            }
        }
        if want_samples {
            let mut ranked: Vec<(u64, u64)> = samples.into_iter().collect();
            ranked.sort_by_key(|(_, hits)| std::cmp::Reverse(*hits));
            for (page, hits) in ranked.into_iter().take(40) {
                novem_core::diag::trace(format_args!("[novem] pc {page:#x}: {hits} sample(s)"));
            }
        }
        Ok(())
    }

    /// Reads memory through the bus, for bring-up diagnostics.
    pub fn dump_memory(&mut self, addr: u64, len: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(len);
        let mut offset = 0usize;
        while offset < len {
            let chunk = (len - offset).min(8);
            let size = match chunk {
                8 => novem_core::AccessSize::Double,
                4 => novem_core::AccessSize::Word,
                2 => novem_core::AccessSize::Half,
                _ => novem_core::AccessSize::Byte,
            };
            let value = self.bus.read(addr + offset as u64, size).unwrap_or(0);
            bytes.extend_from_slice(&value.to_le_bytes()[..chunk]);
            offset += chunk;
        }
        bytes
    }

    /// CPU state for fault reports.
    pub fn cpu_state(&self) -> Option<String> {
        self.cpu.as_ref().map(|cpu| cpu.describe())
    }

    /// Instructions executed so far.
    pub fn instructions(&self) -> u64 {
        self.cpu.as_ref().map_or(0, |cpu| cpu.instructions())
    }

    pub fn bus(&self) -> &Bus {
        &self.bus
    }

    pub fn bus_mut(&mut self) -> &mut Bus {
        &mut self.bus
    }

    pub fn attach_cpu(&mut self, cpu: Box<dyn Cpu>) {
        self.cpu = Some(cpu);
        self.halted = None;
    }

    pub fn input(&self) -> &InputState {
        &self.input
    }

    pub fn lcd(&self) -> &Framebuffer {
        &self.lcd
    }

    pub fn send(&mut self, event: InputEvent) {
        let was_on = self.input.power;
        if !self.input.apply(event) {
            return;
        }
        if self.input.power && !was_on {
            self.halted = None;
            self.bus.reset_devices();
            if let Some(cpu) = &mut self.cpu {
                cpu.reset(&mut self.bus);
            }
        }
    }

    pub fn run_state(&self) -> RunState {
        match (&self.halted, &self.cpu) {
            (Some(reason), _) => RunState::Halted(reason.clone()),
            (None, None) => RunState::NoFirmware,
            (None, Some(_)) => RunState::Running,
        }
    }

    pub fn status(&self) -> Status {
        Status {
            powered: self.input.power,
            run_state: self.run_state(),
            frames: self.frames,
            cycles: self.scheduler.now(),
            pc: self.cpu.as_ref().map(|c| c.pc()),
            regions: self.bus.regions(),
            unmapped_accesses: self.bus.unmapped_count(),
        }
    }

    /// Runs one LCD frame worth of emulated time.
    pub fn run_frame(&mut self) -> Result<(), CpuFault> {
        let target = self.scheduler.now() + self.config.cpu_hz / FRAME_RATE;
        let result = self.run_cpu_until(target);
        self.scheduler.advance_to(target);
        self.drain_events();
        if self.cpu.is_none() {
            self.render_test_screen();
        }
        if let Err(fault) = &result {
            self.halted = Some(fault.to_string());
        }
        result
    }

    fn run_cpu_until(&mut self, target: Cycles) -> Result<(), CpuFault> {
        if !self.input.power || self.halted.is_some() {
            return Ok(());
        }
        while self.scheduler.now() < target {
            if self.step_once()?.is_none() {
                break;
            }
        }
        Ok(())
    }

    fn drain_events(&mut self) {
        while let Some((_, event)) = self.scheduler.pop_due() {
            Self::handle(&mut self.scheduler, &mut self.frames, self.config, event);
        }
    }

    fn handle(
        scheduler: &mut Scheduler<Event>,
        frames: &mut u64,
        config: MachineConfig,
        event: Event,
    ) {
        match event {
            Event::VBlank => {
                *frames += 1;
                scheduler.schedule_in(config.cpu_hz / FRAME_RATE, Event::VBlank);
            }
        }
    }

    /// Colour bars with touch and shutter feedback, drawn while no CPU core
    /// is attached, so frontends can test input and display without firmware.
    /// Like the camera, it turns the picture when the panel is upside down;
    /// touch stays in panel coordinates.
    fn render_test_screen(&mut self) {
        const BARS: [[u8; 4]; 7] = [
            [191, 191, 191, 255],
            [191, 191, 0, 255],
            [0, 191, 191, 255],
            [0, 191, 0, 255],
            [191, 0, 191, 255],
            [191, 0, 0, 255],
            [0, 0, 191, 255],
        ];
        let (w, h) = (self.lcd.width(), self.lcd.height());
        if !self.input.power {
            self.lcd.fill([0, 0, 0, 255]);
            return;
        }
        let bar_w = w.div_ceil(BARS.len());
        for (i, colour) in BARS.iter().enumerate() {
            self.lcd.fill_rect(i * bar_w, 0, bar_w, h * 2 / 3, *colour);
        }
        self.lcd
            .fill_rect(0, h * 2 / 3, w, h - h * 2 / 3, [16, 16, 16, 255]);

        let stage_colour = match self.input.shutter {
            ShutterStage::Released => None,
            ShutterStage::Half => Some([255, 191, 0, 255]),
            ShutterStage::Full => Some([255, 48, 48, 255]),
        };
        if let Some(colour) = stage_colour {
            self.lcd.fill_rect(0, 0, w, 12, colour);
            self.lcd.fill_rect(0, h - 12, w, 12, colour);
        }
        if self.input.monitor.is_upside_down() {
            self.lcd.rotate_180();
        }

        if let Some((x, y)) = self.input.touch {
            let (x, y) = (usize::from(x), usize::from(y));
            let white = [255, 255, 255, 255];
            self.lcd
                .fill_rect(x.saturating_sub(20), y.saturating_sub(1), 41, 3, white);
            self.lcd
                .fill_rect(x.saturating_sub(1), y.saturating_sub(20), 3, 41, white);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::Button;
    use novem_core::Memory;

    #[derive(Debug, Default)]
    struct CountingCpu {
        pc: u64,
    }

    impl Cpu for CountingCpu {
        fn name(&self) -> &str {
            "counting"
        }
        fn reset(&mut self, _bus: &mut Bus) {
            self.pc = 0;
        }
        fn step(&mut self, bus: &mut Bus, _now: Cycles) -> Result<Cycles, CpuFault> {
            bus.read_u32(0x4000_0000 + self.pc % 0x100)?;
            self.pc += 4;
            Ok(1000)
        }
        fn pc(&self) -> u64 {
            self.pc
        }
        fn set_irq_line(&mut self, _line: u32, _asserted: bool) {}
    }

    fn config() -> MachineConfig {
        MachineConfig {
            cpu_hz: 60_000_000,
            unmapped_policy: UnmappedPolicy::Fault,
        }
    }

    #[test]
    fn without_firmware_shows_test_screen_when_powered() {
        let mut m = Machine::new(config());
        m.run_frame().unwrap();
        assert_eq!(m.lcd().get(10, 10), Some([0, 0, 0, 255]));
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        assert_eq!(m.lcd().get(10, 10), Some([191, 191, 191, 255]));
        assert_eq!(m.run_state(), RunState::NoFirmware);
        assert_eq!(m.status().frames, 2);
    }

    #[test]
    fn shutter_and_touch_feedback_reach_the_lcd() {
        let mut m = Machine::new(config());
        m.send(InputEvent::Power(true));
        m.send(InputEvent::Shutter(ShutterStage::Half));
        m.send(InputEvent::Touch { x: 480, y: 500 });
        m.run_frame().unwrap();
        assert_eq!(m.lcd().get(480, 2), Some([255, 191, 0, 255]));
        assert_eq!(m.lcd().get(480, 500), Some([255, 255, 255, 255]));
    }

    #[test]
    fn test_screen_turns_with_the_monitor() {
        let mut m = Machine::new(config());
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        let top_left = m.lcd().get(10, 10);
        m.send(InputEvent::Monitor(crate::Monitor::SIDE));
        m.send(InputEvent::Touch { x: 10, y: 10 });
        m.run_frame().unwrap();
        assert_eq!(m.lcd().get(949, 629), top_left);
        assert_eq!(
            m.lcd().get(10, 10),
            Some([255, 255, 255, 255]),
            "touch stays put"
        );
    }

    #[test]
    fn cpu_runs_one_frame_budget_and_resets_on_power_on() {
        let mut m = Machine::new(config());
        m.bus_mut()
            .map_memory("boot", 0x4000_0000, Memory::ram(0x100))
            .unwrap();
        m.attach_cpu(Box::new(CountingCpu::default()));
        m.run_frame().unwrap();
        assert_eq!(m.status().pc, Some(0), "powered off: nothing runs");
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        assert_eq!(m.status().pc, Some(1000 * 4));
        assert_eq!(m.run_state(), RunState::Running);
    }

    #[test]
    fn cpu_fault_halts_the_machine() {
        let mut m = Machine::new(config());
        m.attach_cpu(Box::new(CountingCpu::default()));
        m.send(InputEvent::Power(true));
        assert!(
            m.run_frame().is_err(),
            "nothing mapped at the fetch address"
        );
        assert!(matches!(m.run_state(), RunState::Halted(_)));
        m.run_frame().unwrap();
        m.send(InputEvent::Power(false));
        m.send(InputEvent::Power(true));
        assert!(m.run_frame().is_err(), "power cycle clears the halt");
    }

    #[test]
    fn buttons_are_tracked() {
        let mut m = Machine::new(config());
        m.send(InputEvent::Power(true));
        m.send(InputEvent::Press(Button::QuickMenu));
        assert!(m.input().is_pressed(Button::QuickMenu));
        m.send(InputEvent::Release(Button::QuickMenu));
        assert!(!m.input().is_pressed(Button::QuickMenu));
    }
}
