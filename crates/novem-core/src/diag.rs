// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Bring-up diagnostics.
//!
//! Traces go through here instead of `eprintln!` so the workspace lint
//! against printing to stderr keeps its meaning: everything that reaches
//! stderr is an emulator diagnostic, and it is all opt-in through the
//! `NOVEM_*` environment switches.

use std::fmt::Arguments;
use std::io::Write;

/// Writes one diagnostic line to stderr.
pub fn trace(args: Arguments<'_>) {
    let mut out = std::io::stderr().lock();
    let _ = writeln!(out, "{args}");
}

/// Reads a hexadecimal address from an environment variable, once.
pub fn env_address(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| u64::from_str_radix(value.trim_start_matches("0x"), 16).ok())
}

/// Whether a diagnostic switch is set.
pub fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_some()
}
