// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::sync::{Arc, Mutex};

use novem_core::irq::{IrqLines, SharedIrqLines};
use novem_core::sd::SdCard;
use novem_core::sdhci::{Sdhci, SdhciConfig, SharedSlot};
use novem_core::state::Blob;
use novem_core::{
    Aarch64, Aarch64Config, Bus, BusState, Cpu, CpuFault, Cycles, Framebuffer, Memory, RegionInfo,
    Scheduler, StateError, StubDevice, UnmappedPolicy,
};

use crate::boot::{self, BootError, BootOptions, LOADER2_LOAD, LoadedImage};
use crate::controls::{Button, InputEvent, InputState, ShutterStage};
use crate::devices::{
    Apu, ApuWindow, ClockTime, CoreControl, DisplayController, DmaWindow, Gic, GpioBlock,
    I2cController, NandController, NandDmaWindow, PanelLines, PinInputs, PmcAdc, PowerIc, Pro,
    RegisterFile, ReloadTimers, Requester, ResetController, Rule, SambaZ, SharedBattery,
    SharedCoreControl, SharedNand, SharedPanelLines, SharedPinInputs, SharedSink, SharedTouchLink,
    SpiController, SpiSlave, SystemController, SystemCounter, TouchPanel, UartSink, UsioUart,
    WfiStatus, requester_value,
};
use crate::ftl::NandArray;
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
pub const CLOCK_LEN: u64 = 0x2000;
/// The reset and clock-gate controller, which also releases the cores.
pub const RESET_CTL_BASE: u64 = 0x0d15_4000;
pub const RESET_CTL_LEN: u64 = 0x1000;
/// The cluster's WFI status word (loader1's PSCI code reads it).
pub const CPU_STATUS: u64 = 0x0c86_a010;
/// Always-on power and clock control, from loader1's power-up sequence.
pub const AON_POWER_BASE: u64 = 0x0dff_f000;
pub const AON_CLOCK_BASE: u64 = 0x0dff_e000;
pub const AON_LEN: u64 = 0x1000;
/// The two DDR PHYs (16-bit registers at a 4-byte stride) and the four
/// memory controllers at 0x11800000 + 0x800000 * n, with their broadcast
/// window at 0x13800000. 0x11000000 takes PHY writes too.
pub const DDR_PHY_BASE: u64 = 0x1000_0000;
pub const DDR_PHY_STRIDE: u64 = 0x80_0000;
pub const DDRC_BASE: u64 = 0x1100_0000;
pub const DDRC_LEN: u64 = 0x281_0000;
/// USIO channel n's receive and transmit interrupts: SPI 305 + n and
/// 314 + n in the device tree.
pub const USIO_RX_IRQ: u32 = 32 + 305;
pub const USIO_TX_IRQ: u32 = 32 + 314;
/// A ninth USIO channel in the always-on domain, entry 8 of the
/// application's USIO base table at 0x11E4B1888. Its interrupts follow the
/// same numbering as the other channels.
pub const USIO8_BASE: u64 = 0x0de0_0000;
/// The USIO channel loader1 and the application use to reach the system
/// controller.
pub const SYSCON_UART: u64 = 5;
pub const RESET_BASE: u64 = 0x1ba0_0200;
pub const RESET_LEN: u64 = 0xe00;
pub const RESET2_BASE: u64 = 0x1bb0_0e00;
pub const RESET2_LEN: u64 = 0x80;
pub const PINCTRL_BASE: u64 = 0x0d15_1000;
pub const PINCTRL_LEN: u64 = 0x1000;
pub const PMC_PINCTRL_BASE: u64 = 0x0dff_b000;
pub const PMC_PINCTRL_LEN: u64 = 0x1000;
/// The always-on pin controller's interrupt unit, the `exiu` window of
/// `pinctrl@dffb000` in Linux's device tree, whose 16 inputs raise SPI 364
/// onwards. The application numbers them 0 to 15.
pub const PMC_EXIU_BASE: u64 = 0x0dff_3000;
pub const PMC_EXIU_LEN: u64 = 0x1000;
pub const PMC_EXIU_IRQ: u32 = 32 + 364;
/// The card slot's host, channel 1 of `sdd.ko`: its UHS-I registers at
/// 0x19820000, with Linux's interrupt 221 (`sd1_uhs1`).
pub const SD1_BASE: u64 = 0x1982_0000;
pub const SD1_LEN: u64 = 0x1000;
pub const SD1_IRQ: u32 = 221;
/// SD1's DRAM window, set for Linux by loader1 through SiP call
/// 0x8200C001 (`sdd.ko`'s `Sys_Addr_Get_Hw_Addr`).
pub const SD1_DMA_WINDOW: u64 = 0x140f_c0d0;
/// What `sdd.ko` checks before it uses ADMA2 (`MD_SD1_Set_DMA_Mode`):
/// capability bit 19 and a non-zero vendor version. The real vendor
/// version hasn't been read.
const SD1_CONFIG: SdhciConfig = SdhciConfig {
    capabilities: (1 << 28) | (1 << 24) | (1 << 22) | (1 << 21) | (1 << 19) | (50 << 8) | 1,
    max_current: 0x40,
    version: 0x1002,
};
/// The card detect switch, low while a card is in. The application's key
/// scan reads it (0x11CACA960) and so does its card manager.
pub const CARD_DETECT_PIN: u32 = 176;
/// SD host controller and the Cadence NAND controller with its DMA block.
pub const SDHCI_BASE: u64 = 0x1983_0000;
pub const SDHCI_LEN: u64 = 0x4000;
pub const NAND_BASE: u64 = 0x1980_0000;
pub const NAND_LEN: u64 = 0x1_0000;
pub const SDMA_BASE: u64 = 0x1900_0000;
pub const SDMA_LEN: u64 = 0x1_0000;
/// On-chip SRAM. loader1 links at 0x08200000 and keeps its stacks up to
/// 0x0840E1A0; the application's core-release word is at 0x0840FFF0. The
/// real extent is unknown.
pub const SRAM_BASE: u64 = 0x0800_0000;
pub const SRAM_SIZE: u64 = 0x42_0000;
/// The image pipeline's PRO block (`IM_PRO` in the application). Only the
/// unit trigger registers are modelled.
pub const PRO_BASE: u64 = 0x1600_0000;
pub const PRO_LEN: u64 = 0x40_0000;
/// PRO units that finish a job as soon as it starts, with their idle
/// status.
/// - F_B2R, three at 0x220800: writing 0x100 starts one, and
///   `IM_B2R_F_B2R_Start` (0x11D383240) refuses unless bits 8-9 read 2.
const PRO_ONE_SHOT: &[(u64, u64)] = &[(0x220800, 0x200), (0x221800, 0x200), (0x222800, 0x200)];
/// The sensor-top interrupt; the application's table lists it as 182.
pub const PRO_SENTOP_IRQ: u32 = 181;
/// PRO trigger registers as (first offset, stride, units), read out of the
/// application's IM_PRO accessors: each status getter masks a register with
/// 3, and its wrapper adds a per-unit stride after a bounds check.
const PRO_TRIGGERS: &[(u64, u64, u64)] = &[
    (0x800, 0x100, 4),
    (0xc00, 0x200, 4),
    (0x2404, 0x100, 4),
    (0x2804, 0x100, 2),
    (0x2a00, 0x100, 2),
    (0x2c00, 0x100, 4),
    (0x3000, 0x200, 4),
    (0x3800, 0x100, 8),
    (0x6800, 0x100, 8),
    (0x7000, 0x100, 8),
    (0x7800, 0x800, 14),
    (0xe800, 0x100, 4),
    (0x26000, 0x100, 4),
    (0x30200, 0x1000, 8),
    (0x30300, 0x1000, 8),
    (0x30400, 0x1000, 8),
    (0x30600, 0x1000, 8),
    (0x30700, 0x1000, 8),
    (0x100100, 0x8000, 3),
    (0x100200, 0x8000, 3),
    (0x100400, 0x8000, 3),
    (0x100b00, 0x8000, 3),
    (0x102000, 0x8000, 3),
    (0x102200, 0x8000, 3),
    (0x102b00, 0x8000, 3),
    (0x102c00, 0x8000, 3),
    (0x102f00, 0x8000, 3),
    (0x103000, 0x8000, 3),
    (0x103400, 0x8000, 3),
    (0x107804, 0x8000, 3),
    (0x200200, 0x8000, 3),
    (0x200300, 0x8000, 3),
    (0x200800, 0x8000, 3),
    (0x201400, 0x8000, 3),
    (0x201800, 0x8000, 3),
    (0x207804, 0x8000, 3),
    (0x4000, 0x100, 24),
    (0x5800, 0x100, 16),
    (0x26a00, 0x100, 6),
    // B2B, three instances 0x8000 apart: getters 0x11D3B1870 to 0x11D3B34A0.
    (0x201000, 0x8000, 3),
    (0x201100, 0x8000, 3),
    (0x201200, 0x8000, 3),
    (0x201900, 0x8000, 3),
    (0x201c00, 0x8000, 3),
    (0x202a00, 0x8000, 3),
    (0x202b00, 0x8000, 3),
    (0x202c00, 0x8000, 3),
    (0x202d00, 0x8000, 3),
    (0x202f00, 0x8000, 3),
    (0x203000, 0x8000, 3),
    (0x203100, 0x8000, 3),
    (0x203200, 0x8000, 3),
    (0x203300, 0x8000, 3),
    (0x203400, 0x8000, 3),
    (0x203600, 0x8000, 3),
    (0x203700, 0x8000, 3),
    (0x203800, 0x8000, 3),
    (0x203900, 0x8000, 3),
    (0x203a00, 0x8000, 3),
    (0x203b00, 0x8000, 3),
    (0x203c00, 0x8000, 3),
    (0x220004, 0, 1),
    (0x220a80, 0x1000, 4),
    (0x220c00, 0x1000, 4),
    (0x240008, 0x2000, 4),
    (0x240408, 0x2000, 4),
    (0x240808, 0x2000, 4),
    // SRO RAM triggers, checked at 0x11D3C9350.
    (0x103e00, 0x8000, 3),
    (0x103f00, 0x8000, 3),
    // TDNR: getters at 0x11D3797B0 and 0x11D37BE50.
    (0x2c0004, 0x1000, 2),
    (0x2c0804, 0x1000, 2),
    (0x2d0050, 0, 1),
    (0x301100, 0x8_0000, 2),
    (0x301200, 0x8_0000, 2),
];
/// Top-level sync generators, named `SSG` in the application's register
/// dump table.
pub const SSG_BASE: u64 = 0x0d15_6000;
pub const SSG_LEN: u64 = 0x1000;
/// The 32-bit reload timers. Their input clock is 54 MHz: the application
/// reads it from a table of 54, 27, 18 and 13.5 MHz indexed by bits 30:28 of
/// the clock register at 0x0D152024, which read as zero. Channel n raises
/// interrupt 247 + n: the device tree gives channel 10 (`timer@e0000a0`)
/// SPI 225, and the application enables interrupt 259 when it starts
/// channel 12.
pub const TIMER32_BASE: u64 = 0x0e00_0000;
pub const TIMER32_LEN: u64 = 0x1000;
pub const TIMER32_HZ: u64 = 54_000_000;
pub const TIMER32_FIRST_IRQ: u32 = 247;
/// Where the NAND controller's DRAM DMA window is set (loader1 at
/// 0x082077F0).
pub const NAND_DMA_WINDOW: u64 = 0x1404_00b0;
/// The NAND controller's interrupt: SPI 199 in the device tree.
pub const NAND_IRQ: u32 = 32 + 199;
/// The memory-mapped system counter the application reads.
pub const COUNTER_BASE: u64 = 0x0d14_0000;
pub const COUNTER_LEN: u64 = 0x1000;
/// On-chip RAM the application keeps its NAND page buffers in: the
/// controller DMAs a page to 0x1800_2200 and the CPU reads its spare bytes
/// at 0x1800_2A00. Linux's `sdd.ko` keeps its ADMA2 descriptor tables at
/// 0x1800_6000 (SD1) and 0x1800_7000 (SD2). The real size is unknown.
pub const NF_SRAM_BASE: u64 = 0x1800_0000;
pub const NF_SRAM_SIZE: u64 = 0x1_0000;
/// The always-on ADC and its interrupt, entry 10 of the application's
/// interrupt table at 0x10FAD8400.
pub const PMC_ADC_BASE: u64 = 0x0dff_5000;
pub const PMC_ADC_LEN: u64 = 0x1000;
pub const PMC_ADC_IRQ: u32 = 394;
/// The image-stabiliser DSP: control registers, then its data and code
/// memory as the host sees them.
pub const APU_CONTROL_BASE: u64 = 0x0df8_0000;
pub const APU_CONTROL_LEN: u64 = 0x1000;
pub const APU_DATA_BASE: u64 = 0x1e00_0000;
pub const APU_CODE_BASE: u64 = 0x1e20_0000;
/// The I2C controllers, as the application's `DD_I2C` base table at
/// 0x11E4B2FB0 lists them, and their interrupts (SPI 236 onwards in the
/// device tree).
pub const I2C_BASES: [u64; 4] = [0x0e00_5000, 0x0e00_5400, 0x0e00_5800, 0x0dff_7000];
pub const I2C_LEN: u64 = 0x400;
pub const I2C_FIRST_IRQ: u32 = 268;
/// Pin levels a working camera body presents to the SoC.
/// - Pin 2 (the application's GPIO 2) high: the key scan at 0x11CACB3B0
///   treats it low for over a second as a fault and raises message 0x4A.
pub const CAMERA_PIN_LEVELS: &[(u32, bool)] = &[
    (CARD_DETECT_PIN, true),
    (TOUCH_INT_PIN, true),
    (2, true),
    (CONTROL_DIAL_PULSE_PIN, true),
    (FRONT_DIAL_A_PIN, true),
    (FRONT_DIAL_B_PIN, true),
    (SHUTTER_HALF_PIN, true),
    (SHUTTER_FULL_PIN, true),
    (VIDEO_REC_PIN, true),
    (EXPOSURE_COMP_PIN, true),
    (POWER_LEVER_PIN, true),
];
/// The power lever, low while it is at ON. Loader1 reads it at boot and
/// at power-off; the application's key scan reads it as logical pin 0x89
/// with the invert flag (`0x11CAA34A0`, `ioif_utility_power_switch.c`).
pub const POWER_LEVER_PIN: u32 = 197;
/// Loader1 drives pin 196 high early in the boot to keep the camera's
/// power on, and PSCI SYSTEM_OFF drops it to turn the camera off
/// (`pwr_hold_set` and `pwr_off_final` in loader1).
pub const POWER_HOLD_PIN: u32 = 196;
/// The four reset reason words in the clock controller. They survive a
/// chip reset, which is how loader1 tells one apart from a power-on.
pub const RESET_REASON: u64 = CLOCK_BASE + 0x200;
/// Broadcast self-refresh request to the four DRAM controllers. Loader1
/// writes 0x100 to enter self-refresh before a retention power-off and
/// 0x200 to leave it at boot.
const DDRC_REFRESH_REQUEST: u64 = 0x1380_7800;
const DDRC_ENTER_SELF_REFRESH: u64 = 0x100;
/// How long the camera gets to turn itself off after the lever goes to OFF
/// before the machine cuts the power anyway, in emulated seconds.
pub const SHUTDOWN_GRACE_SECONDS: u64 = 10;
/// Buttons on SoC pins, each pulled low while pressed. The key scan reads
/// them through the GPIO API (0x11CB52D20) and its logical pin table
/// (0x11E1BB9F0): logical 0x7A is the shutter's half-press switch, 0x79
/// the full press, 0x7B video REC and 0x4B exposure compensation.
pub const SHUTTER_HALF_PIN: u32 = 178;
pub const SHUTTER_FULL_PIN: u32 = 177;
pub const VIDEO_REC_PIN: u32 = 179;
pub const EXPOSURE_COMP_PIN: u32 = 112;
/// The main pin controller's interrupt unit, its second `reg` in Linux's
/// device tree. The application numbers its inputs 16 to 31 and registers
/// their handlers at interrupts 91 to 106 (0x11CCD5080).
pub const EXIU_BASE: u64 = 0x0c86_f000;
pub const EXIU_LEN: u64 = 0x1000;
pub const EXIU_IRQ: u32 = 91;
/// The control dial. Its handler (0x11CCD4BE0, interrupt 99, so input 8)
/// counts a detent when pin 141 is low and takes the direction from pin
/// 198: low is +1.
pub const CONTROL_DIAL_EXIU_INPUT: u32 = 8;
pub const CONTROL_DIAL_PULSE_PIN: u32 = 141;
pub const CONTROL_DIAL_DIRECTION_PIN: u32 = 198;
/// The front dial, a quadrature encoder on pins 124 (A) and 199 (B). Both
/// handlers read both pins and add or take one per edge (0x11CAC9E40):
/// the one on interrupt 100, main EXIU input 9, counts up when A and B
/// differ, the one on interrupt 411, always-on EXIU input 15, when they
/// match. The menus turn one page per count, so a detent is one edge.
pub const FRONT_DIAL_A_PIN: u32 = 124;
pub const FRONT_DIAL_B_PIN: u32 = 199;
pub const FRONT_DIAL_A_EXIU_INPUT: u32 = 9;
pub const FRONT_DIAL_B_EXIU_INPUT: u32 = 15;
/// The power ICs loader1 and the application set up.
pub const POWER_I2C_CHANNEL: usize = 1;
/// The touch panel's controller: I2C channel 2, interrupt on pin 0.
pub const TOUCH_I2C_CHANNEL: usize = 2;
pub const TOUCH_INT_PIN: u32 = 0;
pub const TOUCH_EXIU_INPUT: u32 = 0;
/// SPI controllers, per Linux's device tree. SambaZ sits on channel 1.
pub const SPI_BASES: [u64; 3] = [0x0f00_0000, 0x0f00_1000, 0x0f00_2000];
pub const SPI_LEN: u64 = 0x1000;
/// The three display controllers and their first interrupt.
pub const DISPLAY_BASE: u64 = 0x1648_0000;
pub const DISPLAY_IRQ: u32 = 140;
/// DISP1's graphics channels, offsets from `DISPLAY_BASE`. The application
/// puts the GPU's window buffer address in GRSA (`IM_DISP_Set_OSD_Area_Addr`,
/// 0x11D395D30, writes channel base + 0x440 + 8 * area).
const LCD_GRAPHICS_CHANNELS: [u64; 2] = [0x6000, 0x7000];
const GRAPHICS_TRIGGER: u64 = 0x100;
const GRAPHICS_SIZE: u64 = 0x400;
const GRAPHICS_ADDRESS: u64 = 0x440;
const GRAPHICS_STRIDE: u64 = 0x580;
/// The Vivante GPU (`galcore` in the application). Its register window,
/// 0x800 bytes, sits in the driver's literal pool at 0x11CE67F98.
pub const GPU_BASE: u64 = 0x16E0_0000;
pub const GPU_LEN: u64 = 0x800;
/// galcore's `irqLineVG`, read from its arguments at 0x11775A470 + 0x4C on
/// the camera.
pub const GPU_IRQ: u32 = 151;
/// Read-only identity and feature words, read over the USB console from a
/// running S9 (firmware 2.1). Model 0x355, revision 0x1217: a GC355 VG core.
pub const GPU_IDENTITY: &[(u64, u32)] = &[
    (0x18, 0x0301_0000),
    (0x1C, 0x1E2C_7CC8),
    (0x20, 0x0000_0355),
    (0x24, 0x0000_1217),
    (0x28, 0x2018_0929),
    (0x2C, 0x1331_0900),
    (0x30, 0x0000_0408),
    (0x34, 0x0024_207F),
    (0x74, 0x0101_0104),
    (0x84, 0x0010_0000),
    (0x98, 0x0000_0015),
    (0xA4, 0x0011_1104),
    (0xA8, 0x0300_3550),
    (0xE8, 0x0000_0000),
];
/// `IM_RDMA`: three channels 0x400 apart, each with a trigger at +0x100
/// that `IM_RDMA_Init` (0x11D3E3B50) wants stopped.
pub const RDMA_BASE: u64 = 0x164C_0000;
/// `IM_RSZ`, the resizer: its units up to the second auto-kick unit at
/// 0x1643_2000, and GIC interrupt 171.
pub const RSZ_BASE: u64 = 0x1642_0000;
pub const RSZ_LEN: u64 = 0x1_3000;
pub const RSZ_IRQ: u32 = 171;
/// How long a resize takes, in milliseconds. Not measured: about what a
/// frame takes at half a gigapixel a second.
const RSZ_JOB_MS: u64 = 2;
pub const RDMA_LEN: u64 = 0x1000;
/// The address converters (`iefw:[addrconv]` in `app_image`), from the
/// base table at 0x10F9D34F8: sixteen instances from 0x16640000. Port n's
/// trigger sits at +0x1000 + 0x400 * n; starting one writes 1 << n to +0x28
/// and 1 to the trigger, and the driver (0x10F94FB20) then wants the
/// trigger to read 2 or 3.
pub const ADDRCONV_BASE: u64 = 0x1664_0000;
pub const ADDRCONV_LEN: u64 = 0x6_0000;
const ADDRCONV_INSTANCES: [u64; 16] = [
    0x0, 0x8000, 0x1_0000, 0x1_8000, 0x2_0000, 0x4_0000, 0x4_2000, 0x4_4000, 0x4_6000, 0x4_8000,
    0x4_a000, 0x4_c000, 0x4_e000, 0x5_0000, 0x5_2000, 0x5_4000,
];
pub const DETECT_BASE: u64 = 0x1717_0000;
pub const DETECT_LEN: u64 = 0x1_0000;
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
    /// Instructions all cores have run.
    pub instructions: u64,
    pub pc: Option<u64>,
    pub regions: Vec<RegionInfo>,
    pub unmapped_accesses: usize,
    /// What the camera's real-time clock reads.
    pub clock: ClockTime,
    /// A card is in the slot.
    pub card: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Event {
    VBlank,
}

/// First bytes of a saved state; the last one is the format version.
const STATE_MAGIC: [u8; 8] = *b"NOVEMST\x05";

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedCore {
    running: bool,
    starts_running: bool,
    entry: Option<(u64, u8)>,
    cpu: Blob,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedMachine {
    cpu_hz: u64,
    now: Cycles,
    events: Vec<(Cycles, Event)>,
    frames: u64,
    halted: Option<String>,
    input: InputState,
    pin_changes: Vec<(Cycles, u32, bool)>,
    cores: Vec<SavedCore>,
    irq: (Vec<u64>, Vec<u64>, u64),
    panel: PanelLines,
    pins: PinInputs,
    console: Blob,
    bus: BusState,
    card: Option<Blob>,
    power: SavedPower,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedPower {
    powered: bool,
    dram_retained: bool,
    restart: bool,
    shutdown_deadline: Option<Cycles>,
}

/// Cycles each core runs before the machine moves to the next one.
pub const SLICE_CYCLES: Cycles = 2_000;

#[derive(Debug)]
struct Core {
    cpu: Box<dyn Cpu>,
    /// Running straight after power-on, rather than waiting to be started.
    starts_running: bool,
    /// Address and exception level the core starts at after power-on, for
    /// cores a loader hands over to. `None` keeps the core's reset vector.
    entry: Option<(u64, u8)>,
    running: bool,
}

/// What a round of slices did.
#[derive(Debug, Clone, Copy, Default)]
struct Round {
    ran: bool,
    instructions: u64,
}

#[derive(Debug)]
pub struct Machine {
    config: MachineConfig,
    bus: Bus,
    cores: Vec<Core>,
    scheduler: Scheduler<Event>,
    input: InputState,
    lcd: Framebuffer,
    frames: u64,
    halted: Option<String>,
    console: SharedSink,
    lines: SharedIrqLines,
    requester: Requester,
    core_control: SharedCoreControl,
    panel: SharedPanelLines,
    pins: SharedPinInputs,
    /// Touches the panel's controller hasn't reported yet.
    touch: SharedTouchLink,
    /// The battery voltage the ADCs measure.
    battery: SharedBattery,
    /// The SD card slot.
    slot: SharedSlot,
    /// Pin levels to drive later, as (cycle, pin, high): dial detents.
    pin_changes: std::collections::VecDeque<(Cycles, u32, bool)>,
    /// How far the current run goes; idle skips stop there.
    horizon: Cycles,
    /// The SoC has power. The lever in `input` asks for it; with a camera
    /// boot the firmware decides when it goes.
    powered: bool,
    /// The flash chip of a whole-camera boot, which the boot ROM reads
    /// loader1 from at each power-on.
    camera: Option<SharedNand>,
    /// DRAM was left in self-refresh when the power went, so it kept its
    /// contents.
    dram_retained: bool,
    /// The lever went back to ON while the camera was turning itself off.
    restart: bool,
    /// When the machine cuts the power if the firmware hasn't.
    shutdown_deadline: Option<Cycles>,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new(MachineConfig::default())
    }
}

/// Blocks loader1 waits on while it powers the chip up and trains the
/// DRAM. Each rule is the condition loader1's poll loop needs, read from its
/// code: a request bit the hardware clears, a status that mirrors a
/// command, or a done flag.
fn map_boot_blocks(bus: &mut Bus, core_control: &SharedCoreControl) {
    bus.map_device(
        "reset-ctl",
        RESET_CTL_BASE,
        RESET_CTL_LEN,
        Box::new(ResetController::new(core_control.clone(), 1)),
    )
    .expect("reset-ctl");
    bus.map_device(
        "cpu-status",
        CPU_STATUS,
        4,
        Box::new(WfiStatus::new(core_control.clone())),
    )
    .expect("cpu-status");
    // Power domain n is up when bits 5:4 of +0x0C echo the domain number
    // written with 0xAA00 to +0x00 (loader1 at 0x08201850).
    let power = RegisterFile::new("aon-power")
        .rule(0x0C, Rule::Computed(|regs| (regs.value(0x00) & 3) << 4));
    bus.map_device("aon-power", AON_POWER_BASE, AON_LEN, Box::new(power))
        .expect("aon-power");
    let clock = RegisterFile::new("aon-clock").rule(0x30, Rule::SelfClearing(1));
    bus.map_device("aon-clock", AON_CLOCK_BASE, AON_LEN, Box::new(clock))
        .expect("aon-clock");
    for index in 0..2u64 {
        // The PHY training firmware's mailbox: +0x340010 bit 0 reads 0
        // while a message waits, +0x3400C8 holds it (7, training done),
        // and the loader acknowledges by writing 0 to +0x3400C4 and then 1.
        let phy = RegisterFile::new(format!("ddr-phy{index}"))
            .reset_value(0x34_00C4, 1)
            .rule(
                0x34_0010,
                Rule::Computed(|regs| u64::from(regs.value(0x34_00C4) == 0)),
            )
            .rule(0x34_00C8, Rule::Fixed(7))
            .rule(0x34_00D0, Rule::Fixed(0));
        bus.map_device(
            format!("ddr-phy{index}"),
            DDR_PHY_BASE + index * DDR_PHY_STRIDE,
            DDR_PHY_STRIDE,
            Box::new(phy),
        )
        .expect("ddr-phy");
    }
    // Memory controllers: +0x7940 bit 4 follows the self-refresh request
    // written to the broadcast +0x7800. +0x7458 bit 0 is a done flag. It
    // drops while broadcast +0x7458 bit 16 starts the operation that
    // broadcast +0x7468 asks for with bit 31, and comes back when bit 16
    // clears. `ddrc_init` starts one with nothing asked for and waits for
    // done; `ddrc_enter_self_refresh` asks for 0x1F and waits for both edges.
    const BROADCAST_REQUEST: u64 = 0x13807800 - DDRC_BASE;
    const BROADCAST_START: u64 = 0x13807458 - DDRC_BASE;
    const BROADCAST_OPERATION: u64 = 0x13807468 - DDRC_BASE;
    let mut ddrc = RegisterFile::new("ddrc");
    for index in 0..4u64 {
        let base = 0x11800000 - DDRC_BASE + index * DDR_PHY_STRIDE;
        ddrc = ddrc
            .rule(
                base + 0x7458,
                Rule::Computed(|regs| {
                    let busy = regs.value(BROADCAST_START) & 0x1_0000 != 0
                        && regs.value(BROADCAST_OPERATION) & 0x8000_0000 != 0;
                    u64::from(!busy)
                }),
            )
            .rule(
                base + 0x7940,
                Rule::Computed(|regs| {
                    if regs.value(BROADCAST_REQUEST) == 0x100 {
                        1 << 4
                    } else {
                        0
                    }
                }),
            );
    }
    bus.map_device("ddrc", DDRC_BASE, DDRC_LEN, Box::new(ddrc))
        .expect("ddrc");
}

struct Wiring<'a> {
    console: &'a SharedSink,
    lines: &'a SharedIrqLines,
    requester: &'a Requester,
    core_control: &'a SharedCoreControl,
    panel: &'a SharedPanelLines,
    pins: &'a SharedPinInputs,
    touch: &'a SharedTouchLink,
    battery: &'a SharedBattery,
    slot: &'a SharedSlot,
    cpu_hz: u64,
}

fn map_hardware(bus: &mut Bus, wiring: Wiring<'_>) {
    let Wiring {
        console,
        lines,
        requester,
        core_control,
        panel,
        pins,
        touch,
        battery,
        slot,
        cpu_hz,
    } = wiring;
    bus.map_memory("dram", DRAM_BASE, Memory::sparse_ram(DRAM_SIZE as usize))
        .expect("dram");
    bus.map_memory("low-ram", LOW_RAM_BASE, Memory::ram(LOW_RAM_SIZE as usize))
        .expect("low ram");
    bus.map_memory("sram", SRAM_BASE, Memory::ram(SRAM_SIZE as usize))
        .expect("sram");
    bus.map_memory("nf-sram", NF_SRAM_BASE, Memory::ram(NF_SRAM_SIZE as usize))
        .expect("nf-sram");
    bus.map_device(
        "gic",
        GIC_BASE,
        GIC_LEN,
        Box::new(
            Gic::new("gic", &[0, 1, 2, 3])
                .with_lines(lines.clone())
                .with_requester(requester.clone()),
        ),
    )
    .expect("gic");
    bus.map_device(
        "gic-loader",
        GIC_LOADER_BASE,
        GIC_LOADER_LEN,
        Box::new(Gic::redistributor_only("gic-loader", 3)),
    )
    .expect("gic-loader");
    bus.map_device(
        "counter",
        COUNTER_BASE,
        COUNTER_LEN,
        Box::new(SystemCounter::new("counter", cpu_hz, COUNTER_HZ)),
    )
    .expect("counter");
    // PRO: unit triggers plus the sensor-top sync generators' vertical sync.
    bus.map_device(
        "pro",
        PRO_BASE,
        PRO_LEN,
        Box::new(Pro::new(
            "pro",
            PRO_TRIGGERS,
            PRO_ONE_SHOT,
            lines.clone(),
            PRO_SENTOP_IRQ,
            cpu_hz / FRAME_RATE,
        )),
    )
    .expect("pro");
    // 0x0D153080 bits 2:0 are a request the hardware clears.
    let clock = RegisterFile::new("clock").rule(0x1080, Rule::SelfClearing(7));
    bus.map_device("clock", CLOCK_BASE, CLOCK_LEN, Box::new(clock))
        .expect("clock");
    // The top-level sync generators (`dd_ssg.c`): same trigger convention,
    // 32 channels at 0x400 + 0x20 * n.
    let mut ssg = RegisterFile::new("ssg");
    for channel in 0..32u64 {
        let trigger = 0x400 + 0x20 * channel;
        ssg = ssg
            .reset_value(trigger, 2)
            .rule(trigger, Rule::OnWrite(|v| if v & 3 == 1 { 1 } else { 2 }));
    }
    bus.map_device("ssg", SSG_BASE, SSG_LEN, Box::new(ssg))
        .expect("ssg");
    bus.map_device(
        "timer32",
        TIMER32_BASE,
        TIMER32_LEN,
        Box::new(ReloadTimers::new(
            "timer32",
            cpu_hz,
            TIMER32_HZ,
            lines.clone(),
            TIMER32_FIRST_IRQ,
        )),
    )
    .expect("timer32");
    for index in 0..8u64 {
        let name = format!("uart{index}");
        let mut uart = UsioUart::new(name.clone(), console.clone()).with_irqs(
            lines.clone(),
            USIO_RX_IRQ + index as u32,
            USIO_TX_IRQ + index as u32,
        );
        if index == SYSCON_UART {
            uart = uart.with_peer(Box::new(SystemController::new(panel.clone())));
        }
        bus.map_device(
            name,
            UART_BASE + index * UART_STRIDE,
            UART_STRIDE,
            Box::new(uart),
        )
        .expect("uart");
    }
    bus.map_device(
        "uart8",
        USIO8_BASE,
        UART_STRIDE,
        Box::new(UsioUart::new("uart8", console.clone()).with_irqs(
            lines.clone(),
            USIO_RX_IRQ + 8,
            USIO_TX_IRQ + 8,
        )),
    )
    .expect("uart8");
    bus.map_device(
        "pmc-adc",
        PMC_ADC_BASE,
        PMC_ADC_LEN,
        Box::new(PmcAdc::new(
            "pmc-adc",
            lines.clone(),
            PMC_ADC_IRQ,
            battery.clone(),
        )),
    )
    .expect("pmc-adc");
    let sd1_window = DmaWindow::default();
    bus.map_device(
        "sd1",
        SD1_BASE,
        SD1_LEN,
        Box::new(
            Sdhci::new("sd1", SD1_CONFIG, slot.clone(), lines.clone(), SD1_IRQ)
                .with_dma_map(Box::new(crate::devices::WindowMap(sd1_window.clone()))),
        ),
    )
    .expect("sd1");
    bus.map_device(
        "sd1-dma-window",
        SD1_DMA_WINDOW,
        8,
        Box::new(NandDmaWindow::named("sd1-dma-window", sd1_window)),
    )
    .expect("sd1-dma-window");
    // An unnamed block at 0x17170000 whose results the application reads
    // as 64 detection entries (0x11CCE4AE0). Writing bit 13 of +0x2000
    // starts it and the application waits for the bit to clear.
    let detect = RegisterFile::new("detect").rule(0x2000, Rule::SelfClearing(1 << 13));
    bus.map_device("detect", DETECT_BASE, DETECT_LEN, Box::new(detect))
        .expect("detect");
    let mut rdma = RegisterFile::new("rdma");
    for channel in 0..3 {
        let trigger = 0x100 + 0x400 * channel;
        rdma = rdma
            .reset_value(trigger, 2)
            .rule(trigger, Rule::OnWrite(|v| if v & 3 == 1 { 1 } else { 2 }));
    }
    bus.map_device(
        "rsz",
        RSZ_BASE,
        RSZ_LEN,
        Box::new(crate::devices::Resizer::new(
            "rsz",
            lines.clone(),
            RSZ_IRQ,
            cpu_hz * RSZ_JOB_MS / 1000,
        )),
    )
    .expect("rsz");
    bus.map_device("rdma", RDMA_BASE, RDMA_LEN, Box::new(rdma))
        .expect("rdma");
    let mut addrconv = RegisterFile::new("addrconv");
    for (index, base) in ADDRCONV_INSTANCES.iter().enumerate() {
        let end = ADDRCONV_INSTANCES
            .get(index + 1)
            .copied()
            .unwrap_or(ADDRCONV_LEN);
        for port in 0..20 {
            let trigger = base + 0x1000 + 0x400 * port;
            if trigger >= end {
                break;
            }
            addrconv = addrconv
                .reset_value(trigger, 2)
                .rule(trigger, Rule::OnWrite(|v| if v & 3 == 1 { 3 } else { 2 }));
        }
    }
    bus.map_device("addrconv", ADDRCONV_BASE, ADDRCONV_LEN, Box::new(addrconv))
        .expect("addrconv");
    // GPU: galcore's reset loop sets and clears the soft reset in +0x0,
    // then wants +0x4 to report every unit idle and bits 16-17 of +0x0
    // (3D and 2D idle) set.
    let gpu = crate::devices::Gc355::new(
        "gpu",
        GPU_IDENTITY,
        Box::new(crate::devices::VgRenderer::new()),
        lines.clone(),
        GPU_IRQ,
    );
    bus.map_device("gpu", GPU_BASE, GPU_LEN, Box::new(gpu))
        .expect("gpu");
    bus.map_device(
        "display",
        DISPLAY_BASE,
        crate::devices::display::STRIDE * crate::devices::display::INSTANCES as u64,
        Box::new(DisplayController::new(
            "display",
            lines.clone(),
            DISPLAY_IRQ,
            cpu_hz / FRAME_RATE,
        )),
    )
    .expect("display");
    // GPIO data registers: one per 16 pins, from the application's table
    // at 0x11E576A80.
    let pmc_ports = vec![(0x0, 0), (0x4, 16), (0xc, 32)];
    let ports = (0..22)
        .map(|n| (0x10 + 4 * n, 48 + 16 * n as u32))
        .collect();
    for (name, base, len, ports) in [
        ("pmc-pinctrl", PMC_PINCTRL_BASE, PMC_PINCTRL_LEN, pmc_ports),
        ("pinctrl", PINCTRL_BASE, PINCTRL_LEN, ports),
    ] {
        bus.map_device(
            name,
            base,
            len,
            Box::new(GpioBlock::new(name, ports, pins.clone())),
        )
        .expect(name);
    }
    bus.map_device(
        "exiu",
        EXIU_BASE,
        EXIU_LEN,
        Box::new(crate::devices::Exiu::new(
            "exiu",
            vec![
                (CONTROL_DIAL_EXIU_INPUT, CONTROL_DIAL_PULSE_PIN),
                (FRONT_DIAL_A_EXIU_INPUT, FRONT_DIAL_A_PIN),
            ],
            pins.clone(),
            lines.clone(),
            EXIU_IRQ,
        )),
    )
    .expect("exiu");
    bus.map_device(
        "pmc-exiu",
        PMC_EXIU_BASE,
        PMC_EXIU_LEN,
        Box::new(crate::devices::Exiu::new(
            "pmc-exiu",
            vec![
                (TOUCH_EXIU_INPUT, TOUCH_INT_PIN),
                (FRONT_DIAL_B_EXIU_INPUT, FRONT_DIAL_B_PIN),
            ],
            pins.clone(),
            lines.clone(),
            PMC_EXIU_IRQ,
        )),
    )
    .expect("pmc-exiu");
    for (channel, base) in SPI_BASES.into_iter().enumerate() {
        let name = format!("spi{channel}");
        let slave: Option<Box<dyn SpiSlave>> = match channel {
            1 => Some(Box::new(SambaZ::new())),
            _ => None,
        };
        bus.map_device(
            name.clone(),
            base,
            SPI_LEN,
            Box::new(SpiController::new(name, slave)),
        )
        .expect("spi");
    }
    for (channel, base) in I2C_BASES.into_iter().enumerate() {
        let name = format!("i2c{channel}");
        let mut controller =
            I2cController::new(name.clone(), lines.clone(), I2C_FIRST_IRQ + channel as u32);
        if channel == POWER_I2C_CHANNEL {
            for address in crate::devices::power::POWER_IC_ADDRESSES {
                controller = controller.with_slave(
                    address,
                    Box::new(PowerIc::new(format!("power-ic-{address:02x}"))),
                );
            }
        }
        if channel == TOUCH_I2C_CHANNEL {
            controller = controller.with_slave(
                crate::devices::touch::TOUCH_ADDRESS,
                Box::new(TouchPanel::new(touch.clone(), pins.clone(), TOUCH_INT_PIN)),
            );
        }
        bus.map_device(name, base, I2C_LEN, Box::new(controller))
            .expect("i2c");
    }
    let apu = crate::devices::apu::shared();
    for (window, base, len) in [
        (ApuWindow::Control, APU_CONTROL_BASE, APU_CONTROL_LEN),
        (
            ApuWindow::Data,
            APU_DATA_BASE,
            crate::devices::apu::MEMORY_LEN,
        ),
        (
            ApuWindow::Code,
            APU_CODE_BASE,
            crate::devices::apu::MEMORY_LEN,
        ),
    ] {
        let device = Apu::new(apu.clone(), window);
        let name = novem_core::device::Device::name(&device).to_owned();
        bus.map_device(name, base, len, Box::new(device))
            .expect("apu");
    }
    map_boot_blocks(bus, core_control);
    for (name, base, len) in [
        ("reset", RESET_BASE, RESET_LEN),
        ("reset2", RESET2_BASE, RESET2_LEN),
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
        let lines = IrqLines::new();
        let requester: Requester = Arc::new(std::sync::atomic::AtomicU8::new(0x80));
        let core_control = CoreControl::new();
        let panel: SharedPanelLines = Arc::new(Mutex::new(PanelLines::default()));
        let pins: SharedPinInputs = Arc::new(Mutex::new(PinInputs::default()));
        let touch = SharedTouchLink::default();
        let battery = crate::devices::power::shared_battery(InputState::default().battery);
        let slot = SharedSlot::default();
        map_hardware(
            &mut bus,
            Wiring {
                console: &console,
                lines: &lines,
                requester: &requester,
                core_control: &core_control,
                panel: &panel,
                pins: &pins,
                touch: &touch,
                battery: &battery,
                slot: &slot,
                cpu_hz: config.cpu_hz,
            },
        );
        Self {
            config,
            bus,
            cores: Vec::new(),
            scheduler,
            input: InputState::default(),
            lcd: Framebuffer::new(spec::LCD.width, spec::LCD.height),
            frames: 0,
            halted: None,
            console,
            lines,
            requester,
            core_control,
            panel,
            pins,
            touch,
            battery,
            slot,
            pin_changes: std::collections::VecDeque::new(),
            horizon: Cycles::MAX,
            powered: false,
            camera: None,
            dram_retained: false,
            restart: false,
            shutdown_deadline: None,
        }
    }

    /// Levels on the SoC's GPIO pins driven from outside.
    pub fn pin_inputs(&self) -> SharedPinInputs {
        self.pins.clone()
    }

    /// The pins the system controller reads: buttons, mode dial, battery
    /// and its clock.
    pub fn panel_lines(&self) -> SharedPanelLines {
        self.panel.clone()
    }

    /// The interrupt lines peripherals drive.
    pub fn irq_lines(&self) -> SharedIrqLines {
        self.lines.clone()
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
        self.cores = vec![Core {
            cpu: Box::new(cpu),
            starts_running: true,
            entry: None,
            running: true,
        }];
        self.halted = None;
        Ok(loaded)
    }

    /// Boots the whole camera from a full flash image, the way the boot ROM
    /// does: loader1 from the first flash block goes into on-chip SRAM and
    /// core 0 runs it at EL3. Loader1 trains the DRAM, loads the
    /// application from NAND, releases cores 1 and 2 into it, and starts
    /// core 3 in U-Boot when the application asks over PSCI.
    pub fn boot_camera(&mut self, flash: &[u8]) -> Result<Vec<LoadedImage>, BootError> {
        let loader = boot::Loader1Header::parse(flash)?;
        let code = flash
            .get(loader.offset..loader.offset + loader.size)
            .ok_or(BootError::Loader1("loader1 runs past the image"))?;
        let fail = |err: novem_core::BusError| BootError::Device(err.to_string());
        self.bus.load(loader.load, code).map_err(fail)?;
        if let Ok(mut pins) = self.pins.lock() {
            for (pin, high) in CAMERA_PIN_LEVELS {
                pins.set(*pin, *high);
            }
        }
        // Buttons already held and a card already in.
        self.drive_button_pins();
        self.bus.unmap("nand");
        self.bus.unmap("nand-dma-window");
        let window = DmaWindow::default();
        let array: SharedNand = Arc::new(Mutex::new(NandArray::from_image(flash.to_vec())));
        self.camera = Some(array.clone());
        let nand = NandController::new("nand", array, window.clone(), self.lines.clone(), NAND_IRQ);
        self.bus
            .map_device("nand", NAND_BASE, NAND_LEN, Box::new(nand))
            .map_err(fail)?;
        self.bus
            .map_device(
                "nand-dma-window",
                NAND_DMA_WINDOW,
                8,
                Box::new(NandDmaWindow::new(window)),
            )
            .map_err(fail)?;
        // The firmware drives many blocks nobody has modelled yet; let them
        // hold what it writes, like `StubDevice`.
        if self.bus.policy() == UnmappedPolicy::Log {
            self.bus.set_policy(UnmappedPolicy::Latch);
        }
        self.cores.clear();
        for affinity in 0..4u64 {
            let mut cpu = Aarch64::new(Aarch64Config {
                affinity,
                cpu_hz: self.config.cpu_hz,
                counter_hz: COUNTER_HZ,
                ..Aarch64Config::default()
            });
            let entry = (loader.entry, 3);
            let starts_running = affinity == 0;
            if starts_running {
                cpu.start_at(&mut self.bus, entry.0, entry.1);
            }
            self.cores.push(Core {
                cpu: Box::new(cpu),
                starts_running,
                entry: Some(entry),
                running: starts_running,
            });
        }
        self.core_control.take_releases();
        self.halted = None;
        Ok(vec![LoadedImage {
            index: 0,
            load: loader.load,
            size: loader.size as u64,
        }])
    }

    /// Starts the cores the reset controller released, and handles a chip
    /// reset request.
    fn service_core_control(&mut self) {
        let released = self.core_control.take_releases();
        for index in 0..self.cores.len() {
            if released & (1 << index) == 0 {
                continue;
            }
            let core = &mut self.cores[index];
            if let Some((pc, el)) = core.entry {
                core.cpu.start_at(&mut self.bus, pc, el);
                core.running = true;
            }
        }
        if self.core_control.take_chip_reset() {
            self.reset_chip();
        }
    }

    /// Runs every started core for one slice, then moves machine time on by
    /// the slice and services whatever came due. A fault leaves the machine
    /// halted.
    /// When every core sleeps, the first cycle anything can happen: a core
    /// timer, a device, a scheduled event or a queued pin change, but no
    /// later than the horizon the caller runs to.
    fn idle_until(&self, start: Cycles) -> Cycles {
        let cores = self
            .cores
            .iter()
            .filter(|core| core.running)
            .filter_map(|core| core.cpu.wake_at());
        let pins = self.pin_changes.front().map(|&(due, _, _)| due);
        cores
            .chain(self.bus.next_device_event())
            .chain(self.scheduler.next_deadline())
            .chain(pins)
            .chain(std::iter::once(self.horizon))
            .min()
            .unwrap_or(start)
    }

    fn run_round(&mut self) -> Result<Round, CpuFault> {
        if !self.powered {
            return Ok(Round::default());
        }
        let start = self.scheduler.now();
        let slice = SLICE_CYCLES;
        let mut round = Round::default();
        let mut all_idle = true;
        let mut wfi = 0;
        for (index, core) in self.cores.iter_mut().enumerate() {
            if !core.running {
                continue;
            }
            round.ran = true;
            self.requester.store(
                requester_value(index, core.cpu.is_secure()),
                std::sync::atomic::Ordering::Relaxed,
            );
            let before = core.cpu.instructions();
            let (used, steps) = match core.cpu.run_for(&mut self.bus, start, slice) {
                Ok(done) => done,
                Err(CpuFault::Shutdown { reason }) => {
                    self.halted = Some(reason);
                    return Ok(Round::default());
                }
                Err(fault) => {
                    self.halted = Some(format!("cpu{index}: {fault}"));
                    return Err(fault);
                }
            };
            core.cpu.end_slice();
            round.instructions += core.cpu.instructions() - before;
            let _ = used;
            if steps > 1 || !core.cpu.is_waiting() {
                all_idle = false;
            }
            if core.cpu.is_waiting() {
                wfi |= 1 << index;
            }
        }
        self.core_control.set_wfi(wfi);
        if !round.ran {
            return Ok(round);
        }
        let mut advance = slice;
        if all_idle {
            advance = self.idle_until(start).saturating_sub(start).max(slice);
        }
        self.scheduler.advance_by(advance);
        self.apply_pin_changes();
        self.service_core_control();
        self.bus.run_dma();
        self.bus.tick_devices(self.scheduler.now());
        self.drain_events();
        self.check_power();
        Ok(round)
    }

    /// Runs about `count` cycles while the machine is powered, for frontends
    /// that share the machine with a user interface. Stops early on a halt,
    /// so a caller can come back for the next slice.
    pub fn run_slice(&mut self, count: u64) -> Result<(), CpuFault> {
        if !self.powered || self.halted.is_some() {
            return Ok(());
        }
        let target = self.scheduler.now() + count;
        self.horizon = target;
        while self.scheduler.now() < target {
            if !self.run_round()?.ran || self.halted.is_some() {
                break;
            }
        }
        self.horizon = Cycles::MAX;
        Ok(())
    }

    /// Runs until the cores together have executed `count` instructions,
    /// for bring-up tracing.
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
        let mut samples: std::collections::BTreeMap<(usize, u64), u64> =
            std::collections::BTreeMap::new();
        let mut page = u64::MAX;
        let mut spin_run = 0u64;
        let mut index = 0u64;
        let mut next_sample = 0u64;
        let speed_every: u64 = std::env::var("NOVEM_SPEED")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let mut speed_mark = (std::time::Instant::now(), self.scheduler.now(), 0u64);
        let state_every: u64 = std::env::var("NOVEM_STATE_TRACE")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let mut next_state = 0u64;

        while index < count {
            let round = self.run_round()?;
            if !round.ran || self.halted.is_some() {
                break;
            }
            index += round.instructions.max(1);
            if index < next_sample {
                continue;
            }
            next_sample = index + SAMPLE;
            if state_every != 0 && index >= next_state {
                next_state = index + state_every;
                let hashes: Vec<String> = self
                    .cores
                    .iter()
                    .map(|core| format!("{:#x}/{:016x}", core.cpu.pc(), core.cpu.state_hash()))
                    .collect();
                novem_core::diag::trace(format_args!(
                    "[state] {index} t={} {}",
                    self.scheduler.now(),
                    hashes.join(" ")
                ));
            }
            if speed_every != 0 && index - speed_mark.2 >= speed_every {
                let wall = speed_mark.0.elapsed().as_secs_f64();
                let emulated =
                    (self.scheduler.now() - speed_mark.1) as f64 / self.config.cpu_hz as f64;
                novem_core::diag::trace(format_args!(
                    "[speed] at {index}: {:.1} MIPS, {:.3}s emulated in {wall:.2}s = {:.2}x real time",
                    (index - speed_mark.2) as f64 / wall / 1e6,
                    emulated,
                    emulated / wall
                ));
                speed_mark = (std::time::Instant::now(), self.scheduler.now(), index);
            }
            if !want_samples && stop_console.is_none() && spin_limit == 0 {
                continue;
            }
            let pc = self.primary_pc().unwrap_or(0);
            if want_samples && index >= sample_from {
                for (index, core) in self.cores.iter().enumerate() {
                    if core.running {
                        *samples.entry((index, core.cpu.pc() & !0xF)).or_default() += 1;
                    }
                }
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
            let mut ranked: Vec<((usize, u64), u64)> = samples.into_iter().collect();
            ranked.sort_by_key(|(_, hits)| std::cmp::Reverse(*hits));
            for ((core, pc), hits) in ranked.into_iter().take(60) {
                novem_core::diag::trace(format_args!(
                    "[novem] core {core} pc {pc:#x}: {hits} sample(s)"
                ));
            }
        }
        Ok(())
    }

    /// The whole machine as bytes: cores, memory, devices, pins and input.
    /// Load it into a machine booted from the same image with
    /// [`Machine::load_state`] to carry on from the same instruction.
    pub fn save_state(&self) -> Result<Vec<u8>, StateError> {
        let cores = self
            .cores
            .iter()
            .map(|core| {
                Ok(SavedCore {
                    running: core.running,
                    starts_running: core.starts_running,
                    entry: core.entry,
                    cpu: Blob(core.cpu.save_state()?),
                })
            })
            .collect::<Result<Vec<_>, StateError>>()?;
        let (levels, edges, dirty) = self.lines.snapshot();
        let lock = |what: &str| StateError::Format(format!("{what} lock poisoned"));
        let saved = SavedMachine {
            cpu_hz: self.config.cpu_hz,
            now: self.scheduler.now(),
            events: self
                .scheduler
                .pending()
                .into_iter()
                .map(|(at, event)| (at, *event))
                .collect(),
            frames: self.frames,
            halted: self.halted.clone(),
            input: self.input.clone(),
            pin_changes: self.pin_changes.iter().copied().collect(),
            cores,
            irq: (levels, edges, dirty),
            panel: self.panel.lock().map_err(|_| lock("panel"))?.clone(),
            pins: self.pins.lock().map_err(|_| lock("pins"))?.clone(),
            console: Blob(
                self.console
                    .lock()
                    .map_err(|_| lock("console"))?
                    .bytes()
                    .to_vec(),
            ),
            bus: self.bus.save_state()?,
            card: self
                .slot
                .lock()
                .map_err(|_| lock("slot"))?
                .as_ref()
                .map(|card| card.save_state().map(Blob))
                .transpose()?,
            power: SavedPower {
                powered: self.powered,
                dram_retained: self.dram_retained,
                restart: self.restart,
                shutdown_deadline: self.shutdown_deadline,
            },
        };
        let mut out = STATE_MAGIC.to_vec();
        out.extend(novem_core::state::encode(&saved)?);
        Ok(out)
    }

    /// Restores [`Machine::save_state`]. The machine has to be built and
    /// booted the same way as the one that saved, so the same devices sit
    /// at the same addresses; the state then replaces everything they hold.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), StateError> {
        let (magic, version) = STATE_MAGIC.split_at(STATE_MAGIC.len() - 1);
        let body = bytes
            .strip_prefix(magic)
            .ok_or_else(|| StateError::Format("not a Hesperus Novem state".into()))?;
        let body = body.strip_prefix(version).ok_or_else(|| {
            StateError::Mismatch(format!(
                "saved in format {}, this build reads {}",
                body.first().copied().unwrap_or(0),
                version[0]
            ))
        })?;
        let saved: SavedMachine = novem_core::state::decode(body)?;
        if saved.cpu_hz != self.config.cpu_hz || saved.cores.len() != self.cores.len() {
            return Err(StateError::Mismatch(format!(
                "saved {} cores at {} Hz, this machine has {} at {} Hz",
                saved.cores.len(),
                saved.cpu_hz,
                self.cores.len(),
                self.config.cpu_hz
            )));
        }
        let card = saved
            .card
            .as_ref()
            .map(|blob| SdCard::load_state(&blob.0))
            .transpose()?;
        self.bus.load_state(&saved.bus)?;
        for (core, state) in self.cores.iter_mut().zip(&saved.cores) {
            core.cpu.load_state(&state.cpu.0)?;
            core.running = state.running;
            core.starts_running = state.starts_running;
            core.entry = state.entry;
        }
        self.scheduler = Scheduler::restored(saved.now, saved.events);
        self.frames = saved.frames;
        self.halted = saved.halted;
        self.input = saved.input;
        crate::devices::power::set_battery(&self.battery, self.input.battery);
        self.pin_changes = saved.pin_changes.into_iter().collect();
        let (levels, edges, dirty) = &saved.irq;
        self.lines.restore(levels, edges, *dirty);
        if let Ok(mut panel) = self.panel.lock() {
            *panel = saved.panel;
        }
        if let Ok(mut pins) = self.pins.lock() {
            *pins = saved.pins;
        }
        if let Ok(mut console) = self.console.lock() {
            console.replace(saved.console.0);
        }
        if let Ok(mut slot) = self.slot.lock() {
            *slot = card;
        }
        self.core_control.take_releases();
        self.core_control.take_chip_reset();
        self.powered = saved.power.powered;
        self.dram_retained = saved.power.dram_retained;
        self.restart = saved.power.restart;
        self.shutdown_deadline = saved.power.shutdown_deadline;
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

    /// CPU state for fault reports, every core in turn.
    pub fn cpu_state(&self) -> Option<String> {
        if self.cores.is_empty() {
            return None;
        }
        let mut out = String::new();
        for (index, core) in self.cores.iter().enumerate() {
            let state = if core.running { "running" } else { "stopped" };
            out.push_str(&format!("[core {index}, {state}] {}", core.cpu.describe()));
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
        Some(out)
    }

    /// Instructions executed so far, all cores together.
    pub fn instructions(&self) -> u64 {
        self.cores.iter().map(|core| core.cpu.instructions()).sum()
    }

    /// The program counter of the first running core, or of core 0.
    fn primary_pc(&self) -> Option<u64> {
        self.cores
            .iter()
            .find(|core| core.running)
            .or(self.cores.first())
            .map(|core| core.cpu.pc())
    }

    /// Every core's program counter and whether it runs.
    pub fn core_pcs(&self) -> Vec<(bool, u64)> {
        self.cores
            .iter()
            .map(|core| (core.running, core.cpu.pc()))
            .collect()
    }

    /// Translates `vaddr` through core `index`'s MMU, for diagnostics.
    pub fn debug_translate(&mut self, index: usize, vaddr: u64) -> Option<u64> {
        let core = self.cores.get_mut(index)?;
        core.cpu.debug_translate(&mut self.bus, vaddr)
    }

    /// Releases a stopped core from reset at `entry`.
    pub fn start_core(&mut self, index: usize, entry: u64) {
        if let Some(core) = self.cores.get_mut(index) {
            core.cpu.start_at(&mut self.bus, entry, 3);
            core.running = true;
        }
    }

    pub fn bus(&self) -> &Bus {
        &self.bus
    }

    pub fn bus_mut(&mut self) -> &mut Bus {
        &mut self.bus
    }

    /// Adds a core that runs from power-on.
    pub fn attach_cpu(&mut self, cpu: Box<dyn Cpu>) {
        self.cores.push(Core {
            cpu,
            starts_running: true,
            entry: None,
            running: true,
        });
        self.halted = None;
    }

    pub fn input(&self) -> &InputState {
        &self.input
    }

    /// True while no CPU core is attached.
    pub fn cores_empty(&self) -> bool {
        self.cores.is_empty()
    }

    pub fn lcd(&self) -> &Framebuffer {
        &self.lcd
    }

    pub fn send(&mut self, event: InputEvent) {
        let was_on = self.input.power;
        if !self.input.apply(event) {
            return;
        }
        if let Ok(mut panel) = self.panel.lock() {
            panel.apply(&self.input);
        }
        self.drive_button_pins();
        match event {
            InputEvent::Rotate {
                dial: crate::controls::Dial::Control,
                detents,
            } => self.queue_control_dial(detents),
            InputEvent::Rotate {
                dial: crate::controls::Dial::Front,
                detents,
            } => self.queue_front_dial(detents),
            InputEvent::Battery(_) => {
                crate::devices::power::set_battery(&self.battery, self.input.battery);
            }
            InputEvent::Touch { .. } | InputEvent::TouchRelease => {
                if let Ok(mut link) = self.touch.lock() {
                    match event {
                        InputEvent::Touch { x, y } => link.touch(x, y),
                        _ => link.release(),
                    }
                    crate::devices::touch::drive_int(&link, &self.pins, TOUCH_INT_PIN);
                }
            }
            _ => {}
        }
        match (was_on, self.input.power) {
            (false, true) => self.lever_on(),
            (true, false) => self.lever_off(),
            _ => {}
        }
    }

    /// True while the SoC has power.
    pub fn powered(&self) -> bool {
        self.powered
    }

    /// The flash chip of a whole-camera boot.
    pub fn flash(&self) -> Option<&SharedNand> {
        self.camera.as_ref()
    }

    fn lever_on(&mut self) {
        if self.powered {
            // The firmware may stop turning itself off. If it goes off all
            // the same, the lever at ON brings it straight back.
            self.restart = true;
            self.shutdown_deadline = None;
        } else {
            self.power_on();
        }
    }

    /// A whole-camera boot gets to turn itself off. Anything else loses
    /// power at once.
    fn lever_off(&mut self) {
        self.restart = false;
        if !self.powered {
            return;
        }
        if self.camera.is_none() {
            self.power_off();
            return;
        }
        let grace = SHUTDOWN_GRACE_SECONDS * self.config.cpu_hz;
        self.shutdown_deadline = Some(self.scheduler.now() + grace);
    }

    /// Powers the SoC up. A whole-camera boot starts from a cold chip:
    /// on-chip RAM cleared, DRAM too unless it sat in self-refresh, and the
    /// boot ROM copying loader1 from flash into SRAM for core 0.
    fn power_on(&mut self) {
        self.powered = true;
        self.restart = false;
        self.shutdown_deadline = None;
        self.halted = None;
        // The controller has the power-on pending for the application to
        // read, as it does at the first boot.
        if let Ok(mut panel) = self.panel.lock() {
            panel.events |= 1;
        }
        if self.camera.is_some() {
            let keep: &[&str] = if self.dram_retained { &["dram"] } else { &[] };
            self.reset_soc(keep);
        } else {
            self.bus.reset_devices();
        }
        self.dram_retained = false;
        self.start_cores();
    }

    /// Cuts the power. DRAM keeps its contents only if loader1 put it in
    /// self-refresh first.
    fn power_off(&mut self) {
        self.powered = false;
        self.shutdown_deadline = None;
        if let Ok(mut pins) = self.pins.lock() {
            pins.release_outputs();
        }
        self.dram_retained = self.camera.is_some()
            && self
                .bus
                .read(DDRC_REFRESH_REQUEST, novem_core::AccessSize::Word)
                .is_ok_and(|request| request == DDRC_ENTER_SELF_REFRESH);
        for core in &mut self.cores {
            core.running = false;
        }
    }

    /// The firmware reset the chip: everything restarts but DRAM and the
    /// reset reason words, which loader1 reads back.
    fn reset_chip(&mut self) {
        let reasons: Vec<u64> = (0..4)
            .map(|index| {
                self.bus
                    .read(RESET_REASON + 4 * index, novem_core::AccessSize::Word)
                    .unwrap_or(0)
            })
            .collect();
        self.reset_soc(&["dram"]);
        for (index, reason) in (0u64..).zip(reasons) {
            let _ = self.bus.write(
                RESET_REASON + 4 * index,
                novem_core::AccessSize::Word,
                reason,
            );
        }
        self.halted = None;
        self.start_cores();
    }

    /// Every block of the SoC back to reset, the memories not in `keep`
    /// cleared, and loader1 in SRAM again.
    fn reset_soc(&mut self, keep: &[&str]) {
        self.lines.clear();
        self.bus.power_on_reset(keep);
        if let Ok(mut pins) = self.pins.lock() {
            pins.release_outputs();
        }
        self.core_control.take_releases();
        self.core_control.take_chip_reset();
        if let Err(error) = self.boot_rom() {
            self.halted = Some(error.to_string());
        }
    }

    /// What the boot ROM does at reset: copy loader1 from the start of
    /// flash into SRAM and point the cores at its entry.
    fn boot_rom(&mut self) -> Result<(), BootError> {
        let Some(nand) = &self.camera else {
            return Ok(());
        };
        let (header, code) = {
            let nand = nand
                .lock()
                .map_err(|_| BootError::Device("flash lock poisoned".into()))?;
            let header = boot::Loader1Header::parse(&nand.read_bytes(0, 0x20))?;
            let code = nand.read_bytes(header.offset, header.size);
            (header, code)
        };
        self.bus
            .load(header.load, &code)
            .map_err(|err| BootError::Device(err.to_string()))?;
        for core in &mut self.cores {
            core.entry = Some((header.entry, 3));
        }
        Ok(())
    }

    /// Starts the cores that run from reset; the rest wait for release.
    fn start_cores(&mut self) {
        if self.halted.is_some() {
            return;
        }
        for core in &mut self.cores {
            match core.entry {
                Some((pc, el)) => core.cpu.start_at(&mut self.bus, pc, el),
                None => core.cpu.reset(&mut self.bus),
            }
            core.running = core.starts_running;
        }
    }

    /// Follows loader1's power-hold pin, and cuts the power when the
    /// firmware drops it or takes too long after the lever went to OFF.
    fn check_power(&mut self) {
        if self.camera.is_none() || !self.powered {
            return;
        }
        let dropped = self.pins.lock().is_ok_and(|pins| {
            pins.was_raised(POWER_HOLD_PIN) && pins.driven(POWER_HOLD_PIN) == Some(false)
        });
        let overdue = self
            .shutdown_deadline
            .is_some_and(|at| self.scheduler.now() >= at);
        if !(dropped || overdue) {
            return;
        }
        if overdue && !dropped {
            novem_core::diag::trace(format_args!(
                "[novem] the camera didn't turn itself off within {SHUTDOWN_GRACE_SECONDS} s; cutting the power"
            ));
        }
        self.power_off();
        if self.restart && self.input.power {
            self.power_on();
        }
    }

    /// Drives the SoC pins of the shutter and the pin buttons from the
    /// control state, once the camera boot has claimed them.
    fn drive_button_pins(&mut self) {
        let Ok(mut pins) = self.pins.lock() else {
            return;
        };
        if pins.get(SHUTTER_HALF_PIN).is_none() {
            return;
        }
        let shutter = self.input.shutter;
        pins.set(SHUTTER_HALF_PIN, shutter == ShutterStage::Released);
        pins.set(SHUTTER_FULL_PIN, shutter != ShutterStage::Full);
        pins.set(VIDEO_REC_PIN, !self.input.is_pressed(Button::VideoRec));
        pins.set(
            EXPOSURE_COMP_PIN,
            !self.input.is_pressed(Button::ExposureComp),
        );
        pins.set(POWER_LEVER_PIN, !self.input.power);
        if pins.get(CARD_DETECT_PIN).is_some() {
            let card_in = self.slot.lock().is_ok_and(|slot| slot.is_some());
            pins.set(CARD_DETECT_PIN, !card_in);
        }
    }

    /// Queues one low pulse on the control dial's pin per detent, with the
    /// direction pin set first.
    fn queue_control_dial(&mut self, detents: i32) {
        let ms = self.config.cpu_hz / 1000;
        let mut at = self
            .pin_changes
            .back()
            .map_or(self.scheduler.now(), |&(due, _, _)| due)
            + ms;
        let forward = detents > 0;
        for _ in 0..detents.unsigned_abs() {
            self.pin_changes
                .push_back((at, CONTROL_DIAL_DIRECTION_PIN, !forward));
            self.pin_changes
                .push_back((at, CONTROL_DIAL_PULSE_PIN, false));
            self.pin_changes
                .push_back((at + 2 * ms, CONTROL_DIAL_PULSE_PIN, true));
            at += 10 * ms;
        }
    }

    /// The level `pin` will have once the queued changes are done.
    fn queued_level(&self, pin: u32) -> bool {
        self.pin_changes
            .iter()
            .rev()
            .find(|&&(_, queued, _)| queued == pin)
            .map(|&(_, _, high)| high)
            .or_else(|| self.pins.lock().ok()?.get(pin))
            .unwrap_or(true)
    }

    /// Queues one quadrature step per detent on the front dial's pins.
    /// Positive detents count up, as positive ones on the control dial do.
    fn queue_front_dial(&mut self, detents: i32) {
        let ms = self.config.cpu_hz / 1000;
        let mut at = self
            .pin_changes
            .back()
            .map_or(self.scheduler.now(), |&(due, _, _)| due)
            + ms;
        let (mut a, mut b) = (
            self.queued_level(FRONT_DIAL_A_PIN),
            self.queued_level(FRONT_DIAL_B_PIN),
        );
        for _ in 0..detents.unsigned_abs() {
            // Counting up, A moves away from B, then B catches up.
            let move_a = (a == b) == (detents > 0);
            if move_a {
                a = !a;
                self.pin_changes.push_back((at, FRONT_DIAL_A_PIN, a));
            } else {
                b = !b;
                self.pin_changes.push_back((at, FRONT_DIAL_B_PIN, b));
            }
            at += 2 * ms;
        }
    }

    fn apply_pin_changes(&mut self) {
        let now = self.scheduler.now();
        let Ok(mut pins) = self.pins.lock() else {
            return;
        };
        while let Some(&(due, pin, high)) = self.pin_changes.front()
            && due <= now
        {
            pins.set(pin, high);
            self.pin_changes.pop_front();
        }
    }

    pub fn run_state(&self) -> RunState {
        match &self.halted {
            Some(reason) => RunState::Halted(reason.clone()),
            None if self.cores.is_empty() => RunState::NoFirmware,
            None => RunState::Running,
        }
    }

    pub fn status(&self) -> Status {
        Status {
            instructions: self.instructions(),
            powered: self.powered,
            run_state: self.run_state(),
            frames: self.frames,
            cycles: self.scheduler.now(),
            pc: self.primary_pc(),
            regions: self.bus.regions(),
            unmapped_accesses: self.bus.unmapped_count(),
            clock: self.clock(),
            card: self.slot.lock().is_ok_and(|slot| slot.is_some()),
        }
    }

    /// Emulated cycles per second.
    pub fn cpu_hz(&self) -> u64 {
        self.config.cpu_hz
    }

    /// Runs one LCD frame worth of emulated time.
    pub fn run_frame(&mut self) -> Result<(), CpuFault> {
        let target = self.scheduler.now() + self.config.cpu_hz / FRAME_RATE;
        let result = self.run_cpu_until(target);
        self.scheduler.advance_to(target);
        self.drain_events();
        if self.cores.is_empty() {
            self.render_test_screen();
        } else {
            self.scan_out();
        }
        if let Err(fault) = &result
            && self.halted.is_none()
        {
            self.halted = Some(fault.to_string());
        }
        result
    }

    fn run_cpu_until(&mut self, target: Cycles) -> Result<(), CpuFault> {
        if !self.powered || self.halted.is_some() {
            return Ok(());
        }
        self.horizon = target;
        while self.scheduler.now() < target {
            if !self.run_round()?.ran || self.halted.is_some() {
                break;
            }
        }
        self.horizon = Cycles::MAX;
        Ok(())
    }

    fn drain_events(&mut self) {
        while let Some((at, event)) = self.scheduler.pop_due() {
            match event {
                Event::VBlank => {
                    self.frames += 1;
                    self.scheduler
                        .schedule_in(self.config.cpu_hz / FRAME_RATE, Event::VBlank);
                    if let Ok(mut panel) = self.panel.lock() {
                        panel.tick(at, self.config.cpu_hz);
                    }
                }
            }
        }
    }

    /// Puts a card in the slot, replacing any that was there.
    pub fn insert_card(&mut self, card: SdCard) -> Option<SdCard> {
        let old = self.slot.lock().ok()?.replace(card);
        self.drive_button_pins();
        old
    }

    /// Takes the card out of the slot.
    pub fn eject_card(&mut self) -> Option<SdCard> {
        let card = self.slot.lock().ok()?.take();
        self.drive_button_pins();
        card
    }

    /// The card slot, to read a card's blocks while the machine runs.
    pub fn card_slot(&self) -> SharedSlot {
        self.slot.clone()
    }

    /// Sets the sub-microcontroller's real-time clock, which keeps running
    /// with machine time.
    pub fn set_clock(&mut self, time: ClockTime) {
        if let Ok(mut panel) = self.panel.lock() {
            panel.clock = time;
            panel.clock_mark = self.scheduler.now();
            panel.now = self.scheduler.now();
        }
    }

    /// What the real-time clock reads now.
    pub fn clock(&self) -> ClockTime {
        self.panel
            .lock()
            .map(|mut panel| {
                panel.tick(self.scheduler.now(), self.config.cpu_hz);
                panel.clock
            })
            .unwrap_or_default()
    }

    /// Copies what DISP1 shows to the LCD: its graphics channels, composed
    /// in order over black. Both channels hold 32-bit pixels with bytes R,
    /// G, B, A, the GPU's A8B8G8R8 window format.
    pub fn scan_out(&mut self) {
        let (w, h) = (self.lcd.width(), self.lcd.height());
        if !self.powered {
            self.lcd.fill([0, 0, 0, 255]);
            return;
        }
        let mut frame = vec![[0u8, 0, 0, 255]; w * h];
        let mut row = Vec::new();
        for channel in LCD_GRAPHICS_CHANNELS {
            let reg = |bus: &mut Bus, offset: u64| {
                bus.read_u32(DISPLAY_BASE + channel + offset).unwrap_or(0)
            };
            if reg(&mut self.bus, GRAPHICS_TRIGGER) & 3 != 3 {
                continue;
            }
            let address = u64::from(reg(&mut self.bus, GRAPHICS_ADDRESS));
            let stride = reg(&mut self.bus, GRAPHICS_STRIDE) as usize;
            let size = reg(&mut self.bus, GRAPHICS_SIZE);
            let cw = ((size & 0xFFFF) as usize).min(w);
            let ch = ((size >> 16) as usize).min(h);
            if address == 0 || stride < cw * 4 {
                continue;
            }
            row.resize(cw * 4, 0);
            for y in 0..ch {
                let at = DRAM_BASE + address + (y * stride) as u64;
                if self.bus.read_block(at, &mut row).is_err() {
                    break;
                }
                for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                    let a = u16::from(px[3]);
                    let out = &mut frame[y * w + x];
                    for k in 0..3 {
                        let blended = u16::from(px[k]) * a + u16::from(out[k]) * (255 - a);
                        out[k] = (blended / 255) as u8;
                    }
                }
            }
        }
        for (i, px) in frame.into_iter().enumerate() {
            self.lcd.set(i % w, i / w, px);
        }
        if self.input.monitor.is_upside_down() {
            self.lcd.rotate_180();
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
        if !self.powered {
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
    fn shutter_and_pin_buttons_pull_their_pins_low() {
        let mut machine = Machine::default();
        let pins = machine.pin_inputs();
        for &(pin, high) in CAMERA_PIN_LEVELS {
            pins.lock().unwrap().set(pin, high);
        }
        let level = |pin| pins.lock().unwrap().get(pin);
        machine.send(InputEvent::Shutter(ShutterStage::Half));
        assert_eq!(level(SHUTTER_HALF_PIN), Some(false));
        assert_eq!(level(SHUTTER_FULL_PIN), Some(true));
        machine.send(InputEvent::Shutter(ShutterStage::Full));
        assert_eq!(level(SHUTTER_FULL_PIN), Some(false));
        machine.send(InputEvent::Press(Button::VideoRec));
        assert_eq!(level(VIDEO_REC_PIN), Some(false));
        machine.send(InputEvent::Shutter(ShutterStage::Released));
        machine.send(InputEvent::Release(Button::VideoRec));
        assert_eq!(level(SHUTTER_HALF_PIN), Some(true));
        assert_eq!(level(VIDEO_REC_PIN), Some(true));
        assert_eq!(level(EXPOSURE_COMP_PIN), Some(true));
    }

    #[test]
    fn the_battery_reaches_both_adcs_and_the_clock_runs() {
        let mut machine = Machine::default();
        machine.send(InputEvent::Battery(20));
        assert_eq!(
            machine.battery.load(std::sync::atomic::Ordering::Relaxed),
            714
        );
        assert_eq!(machine.panel.lock().unwrap().adc[2], 714 * 4);

        machine.set_clock(ClockTime {
            year: 2026,
            month: 3,
            day: 1,
            hour: 9,
            minute: 0,
            second: 0,
        });
        for _ in 0..=FRAME_RATE * 2 {
            machine.run_frame().unwrap();
        }
        assert_eq!(machine.clock().second, 2);
    }

    #[test]
    fn front_dial_steps_its_pins_in_gray_code() {
        let mut machine = Machine::default();
        let steps = |machine: &Machine| -> Vec<(u32, bool)> {
            machine
                .pin_changes
                .iter()
                .map(|&(_, pin, high)| (pin, high))
                .collect()
        };
        let (a, b) = (FRONT_DIAL_A_PIN, FRONT_DIAL_B_PIN);
        machine.send(InputEvent::Rotate {
            dial: crate::controls::Dial::Front,
            detents: 3,
        });
        assert_eq!(steps(&machine), [(a, false), (b, false), (a, true)]);
        machine.send(InputEvent::Rotate {
            dial: crate::controls::Dial::Front,
            detents: -2,
        });
        assert_eq!(
            steps(&machine)[3..],
            [(a, false), (b, true)],
            "back the way it came"
        );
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
    fn saved_state_loads_into_a_fresh_machine() {
        let mut machine = Machine::default();
        machine.send(InputEvent::Power(true));
        machine.send(InputEvent::Press(Button::QuickMenu));
        machine.run_frame().unwrap();
        machine
            .bus_mut()
            .write_u32(DRAM_BASE + 0x100, 0xCAFE)
            .unwrap();
        let mut store = novem_core::sd::SparseStore::new(4096);
        novem_core::sd::BlockStore::write_block(&mut store, 7, &[0x77; 512]);
        machine.insert_card(SdCard::new(Box::new(store)));
        let bytes = machine.save_state().unwrap();

        let mut other = Machine::default();
        other.load_state(&bytes).unwrap();
        assert!(other.input().is_pressed(Button::QuickMenu));
        assert_eq!(other.status().frames, 1);
        assert_eq!(other.bus_mut().read_u32(DRAM_BASE + 0x100).unwrap(), 0xCAFE);
        let slot = other.card_slot();
        let mut slot = slot.lock().unwrap();
        let mut block = [0u8; 512];
        let card = slot.as_mut().expect("the card comes back with the state");
        card.store_mut().read_block(7, &mut block);
        assert_eq!(block, [0x77; 512]);
        drop(slot);
        assert!(other.load_state(&bytes[1..]).is_err());
    }

    /// What the synthetic loader1 below does once it holds the power on.
    #[derive(Clone, Copy, PartialEq)]
    enum Ending {
        Sleep,
        DropPower,
        DropPowerRetained,
    }

    const BOOT_COUNT: u64 = SRAM_BASE + 0x30_0000;

    fn mov(rd: u32, value: u64) -> [u32; 4] {
        let part = |shift: u32| ((value >> (16 * shift)) & 0xFFFF) as u32;
        [
            0xD280_0000 | part(0) << 5 | rd,
            0xF2A0_0000 | part(1) << 5 | rd,
            0xF2C0_0000 | part(2) << 5 | rd,
            0xF2E0_0000 | part(3) << 5 | rd,
        ]
    }

    /// A flash image whose loader1 drives the power-hold pin high, counts
    /// its boots in SRAM and then sleeps or drops the pin again.
    fn power_flash(ending: Ending) -> Vec<u8> {
        const LOAD: u32 = 0x0820_0000;
        const CODE: usize = 0x800;
        let hold_port = PINCTRL_BASE + 0x34;
        let bit = 1u64 << (POWER_HOLD_PIN - 192);
        let mut code: Vec<u32> = Vec::new();
        code.extend(mov(0, hold_port));
        code.extend(mov(1, bit << 16 | bit));
        code.push(0xB900_0001); // str w1, [x0]
        code.extend(mov(2, BOOT_COUNT));
        code.push(0xB940_0043); // ldr w3, [x2]
        code.push(0x1100_0463); // add w3, w3, #1
        code.push(0xB900_0043); // str w3, [x2]
        match ending {
            Ending::Sleep => code.extend([0xD503_207F, 0x17FF_FFFF]), // wfi; b .-4
            Ending::DropPower | Ending::DropPowerRetained => {
                if ending == Ending::DropPowerRetained {
                    code.extend(mov(4, DDRC_REFRESH_REQUEST));
                    code.extend(mov(5, DDRC_ENTER_SELF_REFRESH));
                    code.push(0xB900_0085); // str w5, [x4]
                }
                code.extend(mov(1, bit << 16));
                code.push(0xB900_0001); // str w1, [x0]
                code.push(0x1400_0000); // b .
            }
        }
        let mut flash = vec![0xFF; 0x4_0000];
        let size = 4 * code.len() as u32;
        for (index, word) in [1, LOAD, LOAD, size, CODE as u32].into_iter().enumerate() {
            flash[4 * index..4 * index + 4].copy_from_slice(&word.to_le_bytes());
        }
        for (index, word) in code.into_iter().enumerate() {
            flash[CODE + 4 * index..CODE + 4 * index + 4].copy_from_slice(&word.to_le_bytes());
        }
        flash
    }

    fn camera(ending: Ending) -> Machine {
        let mut m = Machine::default();
        m.boot_camera(&power_flash(ending)).unwrap();
        m
    }

    fn boots(m: &mut Machine) -> u32 {
        m.bus_mut().read_u32(BOOT_COUNT).unwrap()
    }

    fn run_seconds(m: &mut Machine, seconds: u64) {
        for _ in 0..seconds * FRAME_RATE {
            m.run_frame().unwrap();
        }
    }

    #[test]
    fn the_firmware_turns_the_camera_off_and_on_starts_it_cold() {
        let mut m = camera(Ending::DropPower);
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        assert!(!m.powered(), "loader1 dropped the hold pin");
        assert!(!m.status().powered);
        assert_eq!(boots(&mut m), 1);
        m.run_frame().unwrap();
        assert_eq!(boots(&mut m), 1, "nothing runs while off");

        m.send(InputEvent::Power(false));
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        assert_eq!(boots(&mut m), 1, "SRAM starts out cleared");
    }

    #[test]
    fn dram_survives_only_a_retention_power_off() {
        for (ending, kept) in [(Ending::DropPower, 0), (Ending::DropPowerRetained, 0xCAFE)] {
            let mut m = camera(ending);
            m.send(InputEvent::Power(true));
            m.bus_mut().write_u32(DRAM_BASE + 0x100, 0xCAFE).unwrap();
            m.run_frame().unwrap();
            assert!(!m.powered());
            m.send(InputEvent::Power(false));
            m.send(InputEvent::Power(true));
            assert_eq!(m.bus_mut().read_u32(DRAM_BASE + 0x100).unwrap(), kept);
        }
    }

    #[test]
    fn the_lever_gives_the_firmware_time_to_turn_off() {
        let mut m = camera(Ending::Sleep);
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        let held = m.pin_inputs().lock().unwrap().driven(POWER_HOLD_PIN);
        assert_eq!(held, Some(true));
        m.send(InputEvent::Power(false));
        run_seconds(&mut m, 1);
        assert!(m.powered(), "still shutting down");
        run_seconds(&mut m, SHUTDOWN_GRACE_SECONDS);
        assert!(!m.powered(), "the machine cut the power");
        assert_eq!(m.pin_inputs().lock().unwrap().driven(POWER_HOLD_PIN), None);
    }

    #[test]
    fn the_lever_back_on_during_shutdown_leaves_it_to_the_firmware() {
        let mut m = camera(Ending::Sleep);
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        m.send(InputEvent::Power(false));
        m.send(InputEvent::Power(true));
        run_seconds(&mut m, SHUTDOWN_GRACE_SECONDS + 1);
        assert!(m.powered(), "it never turned off");
        assert_eq!(boots(&mut m), 1);

        // The firmware goes off all the same: it comes straight back.
        let marker = SRAM_BASE + 0x30_0100;
        m.bus_mut().write_u32(marker, 0xCAFE).unwrap();
        let bit = 1u64 << (POWER_HOLD_PIN - 192);
        m.bus_mut()
            .write(PINCTRL_BASE + 0x34, novem_core::AccessSize::Word, bit << 16)
            .unwrap();
        run_seconds(&mut m, 1);
        assert!(m.powered());
        assert_eq!(m.bus_mut().read_u32(marker).unwrap(), 0, "a fresh boot");
        assert_eq!(boots(&mut m), 1);
    }

    #[test]
    fn power_state_survives_a_saved_state() {
        let mut m = camera(Ending::Sleep);
        m.send(InputEvent::Power(true));
        m.run_frame().unwrap();
        m.send(InputEvent::Power(false));
        let bytes = m.save_state().unwrap();
        let mut other = camera(Ending::Sleep);
        other.load_state(&bytes).unwrap();
        assert!(other.powered());
        run_seconds(&mut other, SHUTDOWN_GRACE_SECONDS + 1);
        assert!(!other.powered(), "the shutdown deadline came along");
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
