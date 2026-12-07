// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

pub mod gic;
pub mod uart;

pub use gic::Gic;
pub use uart::{SharedSink, UartSink, UsioUart};
