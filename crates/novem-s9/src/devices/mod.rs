// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

pub mod apu;
pub mod counter;
pub mod display;
pub mod exiu;
pub mod gic;
pub mod gpio;
pub mod gpu;
pub mod i2c;
pub mod nand;
pub mod pmc_adc;
pub mod power;
pub mod pro;
pub mod raster;
pub mod regs;
pub mod reset;
pub mod rsz;
pub mod spi;
pub mod submicon;
pub mod timer32;
pub mod touch;
pub mod uart;
pub mod vg;

pub use apu::{Apu, ApuWindow};
pub use counter::SystemCounter;
pub use display::DisplayController;
pub use exiu::Exiu;
pub use gic::{Gic, Requester, requester_value};
pub use gpio::{GpioBlock, PinInputs, SharedPinInputs};
pub use gpu::{Gc355, NullPipe, VgPipe};
pub use i2c::{I2cController, I2cSlave};
pub use nand::{DmaWindow, NandController, NandDmaWindow, SharedNand, WindowMap};
pub use pmc_adc::PmcAdc;
pub use power::{PowerIc, SharedBattery};
pub use pro::Pro;
pub use regs::{RegisterFile, Rule};
pub use reset::{CoreControl, ResetController, SharedCoreControl, WfiStatus};
pub use rsz::Resizer;
pub use spi::{SambaZ, SpiController, SpiSlave};
pub use submicon::{ClockTime, PanelLines, SharedPanelLines, SystemController};
pub use timer32::ReloadTimers;
pub use touch::{SharedTouchLink, TouchLink, TouchPanel};
pub use uart::{SharedSink, UartSink, UsioUart};
pub use vg::VgRenderer;
